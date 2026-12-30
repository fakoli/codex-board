//! One observer per run. Browsers read shared samples and never invoke Board commands.
use crate::{board::Board, files};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    os::unix::{fs::MetadataExt, io::OwnedFd, net::UnixStream, process::CommandExt},
    path::Path,
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const UNAVAILABLE: &str = "Viewer unavailable. Retry with codex-board web.";
const TIMEOUT: Duration = Duration::from_secs(2);
const MAX_FEED_BYTES: usize = 1024 * 1024;
const MAX_CLIENTS: usize = 16;

pub fn attach(root: &Path, repo: &Path, result: &mut Value, reveal: bool) {
    let url = result["run_id"].as_str().and_then(|run| {
        Board::watching(root, repo, run)
            .and_then(|board| open(&board))
            .ok()
    });
    match url {
        None => result["viewer_error"] = json!(UNAVAILABLE),
        Some(url) if reveal => result["viewer_url"] = json!(url),
        _ => {}
    }
}

pub fn link(root: &Path, repo: &Path) -> Result<Value> {
    let board = Board::selected_view(root, repo)
        .map_err(|_| anyhow::anyhow!("No active run in this checkout"))?;
    let url = open(&board).map_err(|_| anyhow::anyhow!(UNAVAILABLE))?;
    Ok(board.with_session(json!({"viewer_url":url})))
}

fn open(board: &Board) -> Result<String> {
    let dir = board.viewer_directory();
    // Only launching/recovering the observer is serialized. This lock never guards work.
    let launch = files::private_lock(&dir.join("viewer.launch"))?;
    let start = Instant::now();
    loop {
        match launch.try_lock() {
            Ok(()) => break,
            Err(fs::TryLockError::WouldBlock) if start.elapsed() < TIMEOUT => {
                thread::sleep(Duration::from_millis(15))
            }
            Err(error) => return Err(error.into()),
        }
    }
    let lease = files::private_lock(&dir.join("viewer.lock"))?;
    match lease.try_lock() {
        Err(fs::TryLockError::WouldBlock) => {}
        Err(error) => return Err(error.into()),
        Ok(()) => {
            drop(lease);
            let (mut ready, notify) = UnixStream::pair()?;
            ready.set_read_timeout(Some(TIMEOUT))?;
            let mut child = files::clean_command(env::current_exe()?)
                .arg("__viewer")
                .arg(&board.root)
                .arg(&board.run.repo)
                .arg(&board.run.id)
                .current_dir(&board.run.repo)
                .process_group(0)
                .stdout(Stdio::from(OwnedFd::from(notify)))
                .stderr(Stdio::null())
                .spawn()?;
            thread::spawn(move || {
                let _ = child.wait();
            });
            let mut ack = [0];
            ready.read_exact(&mut ack)?;
            ensure!(ack == [1], UNAVAILABLE);
        }
    }
    let metadata = dir.join("viewer.json");
    let info = metadata.symlink_metadata()?;
    ensure!(
        info.mode() & 0o777 == 0o600 && info.uid() == dir.metadata()?.uid(),
        UNAVAILABLE
    );
    let record = files::read_json(&metadata)?;
    let port = record["port"]
        .as_u64()
        .filter(|port| (1..=65535).contains(port))
        .context(UNAVAILABLE)?;
    let key = record["key"].as_str().context(UNAVAILABLE)?;
    ensure!(
        record["run"] == board.run.id
            && key.len() == 32
            && key.bytes().all(|c| c.is_ascii_hexdigit()),
        UNAVAILABLE
    );
    Ok(format!("http://127.0.0.1:{port}/#{key}"))
}

struct Viewer {
    root: std::path::PathBuf,
    repo: std::path::PathBuf,
    run: String,
    host: String,
    key: String,
    last_request: AtomicU64,
}

impl Viewer {
    fn board(&self) -> Result<Board> {
        Board::watching(&self.root, &self.repo, &self.run)
    }
}

type Reader = fn(&Board) -> Result<Value>;
const SOURCES: [(&str, u64, Reader); 3] = [
    ("events", 450, |board| board.journal.viewer_events()),
    ("telemetry", 750, Board::viewer_workers),
    ("anvil", 2000, Board::viewer_tasks),
];

fn sample(board: &Board, read: Reader) -> Result<Value> {
    let started = files::now_ms();
    let mut value = read(board)?;
    value["sampled_at"] = json!(started);
    value["available"] = json!(true);
    ensure!(
        serde_json::to_vec(&value)?.len() <= MAX_FEED_BYTES,
        "Oversize viewer source"
    );
    Ok(value)
}

pub fn serve(args: &[String]) -> Result<()> {
    let [root, repo, run] = args else {
        bail!("Expected a bound viewer")
    };
    let board = Board::watching(Path::new(root), Path::new(repo), run)?;
    let dir = board.viewer_directory();
    let lock_path = dir.join("viewer.lock");
    let lease = files::private_lock(&lock_path)?;
    lease.try_lock()?;
    let lock_id = lease.metadata()?.ino();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    listener.set_nonblocking(true)?;
    let address = listener.local_addr()?;
    let viewer = Arc::new(Viewer {
        root: root.into(),
        repo: repo.into(),
        run: run.clone(),
        host: address.to_string(),
        key: files::id(),
        last_request: AtomicU64::new(0),
    });
    let mut snapshot = board.viewer_header();
    let (sender, samples) = mpsc::sync_channel(SOURCES.len());
    for (name, interval, read) in SOURCES {
        snapshot[name] = json!({"available":false,"sampled_at":null,"rows":[]});
        let sender = sender.clone();
        let observer = viewer.clone();
        thread::Builder::new().spawn(move || {
            loop {
                // A quiet run needs no Anvil subprocesses. One reader per feed, however many tabs.
                if files::now_ms().saturating_sub(observer.last_request.load(Ordering::Relaxed))
                    > 5000
                {
                    thread::sleep(Duration::from_millis(150));
                    continue;
                }
                let Ok(board) = observer.board() else { break };
                if sender.send((name, sample(&board, read).ok())).is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(interval));
            }
        })?;
    }
    let mut bytes = Arc::new(serde_json::to_vec(&snapshot)?);
    let metadata = dir.join("viewer.json");
    let record = json!({"run":run,"port":address.port(),"key":viewer.key});
    files::atomic_json(&metadata, &record)?;
    // A disconnected starter does not own this run's lifetime.
    let mut ready = std::io::stdout();
    let _ = ready.write_all(&[1]).and_then(|_| ready.flush());
    let mut checked = Instant::now();
    loop {
        let mut changed = false;
        if checked.elapsed() >= Duration::from_millis(100) {
            let Ok(current) = viewer.board() else { break };
            if lock_path.symlink_metadata().map(|lock| lock.ino()).ok() != Some(lock_id)
                || files::read_json(&metadata).ok().as_ref() != Some(&record)
            {
                break;
            }
            let paused = current.viewer_header()["paused"].clone();
            if snapshot["paused"] != paused {
                snapshot["paused"] = paused;
                changed = true;
            }
            checked = Instant::now();
        }
        for (name, value) in samples.try_iter() {
            if let Some(value) = value {
                snapshot[name] = value;
            } else {
                snapshot[name]["available"] = json!(false);
            }
            changed = true;
        }
        if changed {
            bytes = Arc::new(serde_json::to_vec(&snapshot)?);
        }
        for _ in 0..MAX_CLIENTS {
            let (socket, _) = match listener.accept() {
                Ok(connection) => connection,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            };
            // The main loop and source readers have one reference each. Bound stalled clients.
            if Arc::strong_count(&viewer) > SOURCES.len() + MAX_CLIENTS {
                continue;
            }
            let viewer = viewer.clone();
            let data = bytes.clone();
            let _ = thread::Builder::new().spawn(move || {
                let _ = respond(socket, &viewer, &data);
            });
        }
        thread::sleep(Duration::from_millis(20));
    }
    drop(listener);
    if files::read_json(&metadata).ok().as_ref() == Some(&record) {
        let _ = fs::remove_file(metadata);
    }
    Ok(())
}

#[derive(Debug, PartialEq)]
enum Resource {
    Page,
    Script,
    Styles,
    Snapshot,
}

// All routes require a loopback Host. A browser may omit Origin for a same-origin GET.
fn route(request: &httparse::Request<'_, '_>, host: &str, key: &str) -> Option<Resource> {
    if request.method != Some("GET") || request.version != Some(1) {
        return None;
    }
    let mut found_host = false;
    let mut authorized = false;
    let mut has_origin = false;
    let mut fetch_site = None;
    let mut fetch_mode = None;
    let mut fetch_destination = None;
    for header in request.headers.iter() {
        let value = std::str::from_utf8(header.value).ok()?;
        match header.name.to_ascii_lowercase().as_str() {
            "host" if !found_host && value == host => found_host = true,
            "authorization" if !authorized && value.strip_prefix("Bearer ") == Some(key) => {
                authorized = true
            }
            "origin" if !has_origin && value.strip_prefix("http://") == Some(host) => {
                has_origin = true
            }
            "sec-fetch-site" if fetch_site.is_none() => fetch_site = Some(value),
            "sec-fetch-mode" if fetch_mode.is_none() => fetch_mode = Some(value),
            "sec-fetch-dest" if fetch_destination.is_none() => fetch_destination = Some(value),
            "origin" | "sec-fetch-site" | "sec-fetch-mode" | "sec-fetch-dest" | "host"
            | "authorization" | "transfer-encoding" | "content-length" | "upgrade" => {
                return None;
            }
            _ => {}
        }
    }
    if !found_host {
        return None;
    }
    // Links from chat may navigate to the empty HTML only. The feed stays same-origin.
    match fetch_site {
        None | Some("none" | "same-origin") => {}
        Some("same-site" | "cross-site")
            if request.path == Some("/")
                && !has_origin
                && fetch_mode == Some("navigate")
                && fetch_destination == Some("document") =>
        {
            return Some(Resource::Page);
        }
        _ => return None,
    }
    match request.path? {
        "/" => Some(Resource::Page),
        "/viewer.js" => Some(Resource::Script),
        "/viewer.css" => Some(Resource::Styles),
        "/api/view" if authorized => Some(Resource::Snapshot),
        _ => None,
    }
}

fn request(socket: &mut TcpStream, viewer: &Viewer) -> Result<Option<Resource>> {
    let mut buffer = [0u8; 8192];
    let mut used = 0;
    let started = Instant::now();
    while used < buffer.len() && started.elapsed() < TIMEOUT {
        socket.set_read_timeout(Some(TIMEOUT.saturating_sub(started.elapsed())))?;
        let count = socket.read(&mut buffer[used..])?;
        if count == 0 {
            break;
        }
        used += count;
        let mut headers = [httparse::EMPTY_HEADER; 40];
        let mut parsed = httparse::Request::new(&mut headers);
        match parsed.parse(&buffer[..used]) {
            Ok(httparse::Status::Partial) => continue,
            Ok(httparse::Status::Complete(length)) if length == used => {
                return Ok(route(&parsed, &viewer.host, &viewer.key));
            }
            _ => break,
        }
    }
    Ok(None)
}

fn respond(mut socket: TcpStream, viewer: &Viewer, snapshot: &[u8]) -> Result<()> {
    // Restore blocking mode so per-client timeouts apply on every platform.
    socket.set_nonblocking(false)?;
    let (status, kind, body): (_, _, &[u8]) = match request(&mut socket, viewer)? {
        Some(Resource::Page) => ("200 OK", "text/html", include_bytes!("../web/index.html")),
        Some(Resource::Script) => (
            "200 OK",
            "text/javascript",
            include_bytes!("../web/viewer.js"),
        ),
        Some(Resource::Styles) => ("200 OK", "text/css", include_bytes!("../web/viewer.css")),
        Some(Resource::Snapshot) if viewer.board().is_ok() => {
            viewer
                .last_request
                .store(files::now_ms(), Ordering::Relaxed);
            ("200 OK", "application/json", snapshot)
        }
        _ => ("403 Forbidden", "text/plain", b"Forbidden"),
    };
    socket.set_write_timeout(Some(TIMEOUT))?;
    write!(
        socket,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}; charset=utf-8\r\nContent-Length: {}\r\n\
        Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\n\
        Cross-Origin-Resource-Policy: same-origin\r\nX-Frame-Options: DENY\r\n\
        Content-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'\r\n\
        Connection: close\r\n\r\n",
        body.len()
    )?;
    let start = Instant::now();
    let mut rest = body;
    while !rest.is_empty() {
        socket.set_write_timeout(Some(TIMEOUT.saturating_sub(start.elapsed())))?;
        let written = socket.write(rest)?;
        ensure!(written > 0, "Connection closed");
        rest = &rest[written..];
    }
    Ok(())
}

#[test]
fn respond_waits_for_a_delayed_request_on_a_nonblocking_socket() -> Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let address = listener.local_addr()?;
    let mut client = TcpStream::connect(address)?;
    let (socket, _) = listener.accept()?;
    socket.set_nonblocking(true)?;
    let viewer = Viewer {
        root: std::path::PathBuf::new(),
        repo: std::path::PathBuf::new(),
        run: String::new(),
        host: address.to_string(),
        key: String::new(),
        last_request: AtomicU64::new(0),
    };
    let response = thread::spawn(move || respond(socket, &viewer, b""));
    thread::sleep(Duration::from_millis(50));
    let get = format!("GET / HTTP/1.1\r\nHost: {address}\r\n\r\n");
    client.write_all(get.as_bytes())?;
    client.set_read_timeout(Some(TIMEOUT))?;
    let mut received = Vec::new();
    client.read_to_end(&mut received)?;
    assert!(received.starts_with(b"HTTP/1.1 200 OK\r\n"));
    response.join().unwrap()
}

#[test]
fn viewer_routes_require_local_host_and_private_data_requires_a_key() {
    let parse = |raw: &str| {
        let mut headers = [httparse::EMPTY_HEADER; 40];
        let mut request = httparse::Request::new(&mut headers);
        assert!(request.parse(raw.as_bytes()).unwrap().is_complete());
        route(&request, "127.0.0.1:1234", "example")
    };
    let get = "GET /api/view HTTP/1.1\r\nHost: 127.0.0.1:1234\r\n";
    let valid = format!("{get}Authorization: Bearer example\r\n\r\n");
    assert_eq!(parse(&valid), Some(Resource::Snapshot));
    assert_eq!(
        parse(&valid.replace(
            "Authorization",
            "Origin: http://127.0.0.1:1234\r\nAuthorization"
        )),
        Some(Resource::Snapshot)
    );
    assert_eq!(parse(&format!("{get}\r\n")), None);
    for (path, resource) in [
        ("/", Resource::Page),
        ("/viewer.css", Resource::Styles),
        ("/viewer.js", Resource::Script),
    ] {
        assert_eq!(
            parse(&format!("{}\r\n", get.replace("/api/view", path))),
            Some(resource)
        );
    }
    for (before, after) in [
        ("GET", "POST"),
        ("GET", "OPTIONS"),
        ("example", "wrong"),
        ("127.0.0.1", "other.invalid"),
        ("/api/view", "/api/view?project=other"),
        ("/api/view", "/../run.json"),
        ("Host:", "Host: 127.0.0.1:1234\r\nHost:"),
        ("Host:", "Origin: null\r\nHost:"),
        ("Host:", "Sec-Fetch-Site: cross-site\r\nHost:"),
        ("Host:", "Origin: http://127.0.0.1:5678\r\nHost:"),
    ] {
        assert_eq!(parse(&valid.replace(before, after)), None);
    }

    // Following the link from a chat opens a document before the page reads its feed.
    let click = "GET / HTTP/1.1\r\nHost: 127.0.0.1:1234\r\nSec-Fetch-Site: cross-site\r\n\
                 Sec-Fetch-Mode: navigate\r\nSec-Fetch-Dest: document\r\n\r\n";
    assert_eq!(parse(click), Some(Resource::Page));
    assert_eq!(
        parse(&click.replace("cross-site", "same-site")),
        Some(Resource::Page)
    );
    for (before, after) in [
        ("navigate", "cors"),
        ("document", "iframe"),
        ("Host:", "Origin: null\r\nHost:"),
        ("/ ", "/viewer.js "),
        ("Host:", "Sec-Fetch-Site: same-origin\r\nHost:"),
        (
            "GET / HTTP/1.1",
            "GET /api/view HTTP/1.1\r\nAuthorization: Bearer example",
        ),
    ] {
        assert_eq!(parse(&click.replace(before, after)), None);
    }
}
