//! Installed CLI, real Anvil, isolated JSONL workers, and no model calls.
mod common;
#[path = "common/pi.rs"]
mod pi;

use anyhow::{Context, Result, anyhow, ensure};
use codex_board::{
    anvil::Anvil,
    files::{clean_command, git, run_bounded, write_new},
};
use common::{Fixture, PRD, unplanned_fixture};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    net::TcpStream,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

// Both candidates exit successfully. Independent review must also check what they print.
const EXCHANGE: &str = r#"
    if (process.env.CODEX_THREAD_ID !== undefined) process.exit(13);
    if (profile.kind === "review") {
      if (profile.writable_paths.length || profile.tools.join() !== "read,run_checks" ||
          /AUTHOR_PRIVATE|PEER_PRIVATE|Print one instead/.test(message + profile.prompt)) process.exit(2);
      const {candidate} = JSON.parse(message.split("\nRequired JSON shape:")[0]);
      if (!profile.commit || candidate.commit !== profile.commit || candidate.files.length !== 1 ||
          candidate.files[0] !== profile.context.join()) process.exit(3);
      return ask("run_checks", {});
    }
    globalThis.rework = message.includes("Print one instead");
    globalThis.stage = "packet";
    return ask("anvil_packet", {});
  case "extension_ui_response": {
    if (profile.kind === "review") {
      const check = JSON.parse(value);
      if (!check.passed || check.head_commit !== profile.commit) process.exit(4);
      const source = fs.readFileSync(profile.context[0], "utf8").trim();
      const ok = source === "console.log(1);";
      return settle(JSON.stringify({
        verdict:ok ? "pass" : "changes_required",
        summary:ok ? "Verified candidate prints one." : "Print one instead",
        evidence:{C1:"Ran checks on " + profile.commit + " and read " + source}
      }));
    }
    const next = (stage, tool, args) => { globalThis.stage = stage; return ask(tool, args); };
    const inbox = () => next("inbox", "board_inbox", {timeout:30});
    const file = profile.writable_paths.includes("refill.mjs") ? "refill.mjs" : profile.writable_paths[0];
    switch (globalThis.stage) {
      case "packet": {
        const {task_id} = JSON.parse(value);
        if (task_id === "beta:T001") return next("begin", "ask_codex", {question:"Begin exchange?"});
        if (task_id === "alpha:T001" && !globalThis.rework) return inbox();
        if (task_id === "join:T001") {
          for (const input of ["alpha.mjs", "refill.mjs", "beta.mjs"])
            if (fs.readFileSync(input, "utf8").trim() !== "console.log(1);") process.exit(5);
        }
        if (task_id === "one:T001" || task_id === "two:T001") {
          const source = task_id === "one:T001" ? "console.log(0);\n" : "console.log(1);\n";
          if (count !== 1 || fs.readFileSync("sample.mjs", "utf8") !== source) process.exit(11);
          if (task_id === "one:T001") {
            globalThis.firstSession = sessionId;
            fs.writeFileSync("sample.mjs", "console.log(1);\n");
          } else {
            if (sessionId === globalThis.firstSession) process.exit(12);
            fs.writeFileSync("sample.mjs", "console.log(1);\n\n");
          }
          return next("checked", "run_checks", {});
        }
        break;
      }
      case "begin":
        if (value !== "Yes") process.exit(6);
        return next("sent","board_post",{kind:"question",to:"implementer",body:"PEER_PRIVATE Which value?"});
      case "sent":
        if (!value.startsWith("Posted question")) process.exit(9);
        return inbox();
      case "inbox": {
        const incoming = JSON.parse(value);
        if (!incoming.length) process.exit(10);
        const peer = incoming.find(row => row.sender !== "codex");
        if (!peer) return inbox();
        if (peer.kind === "question")
          return next("answered","board_post",{kind:"answer",to:"tester",reply_to:peer.id,body:"Print one."});
        if (peer.kind !== "answer" || peer.body !== "Print one.") process.exit(7);
        return next("released","ask_codex",{question:"Finish beta?"});
      }
      case "checked":
        if (!JSON.parse(value).passed) process.exit(8);
        return settle("AUTHOR_PRIVATE checked " + file);
    }
    fs.writeFileSync(file, globalThis.stage === "answered" ? "console.log(2);\n" : "console.log(1);\n");
    return next("checked","run_checks",{});
  }
"#;

struct Client<'a> {
    fixture: &'a Fixture,
    binary: PathBuf,
    thread: Option<&'a str>,
}

impl<'a> Client<'a> {
    fn install(fixture: &'a Fixture) -> Result<Self> {
        fs::create_dir(fixture.root.join("client"))?;
        let mut cli = Self {
            fixture,
            thread: None,
            binary: env!("CARGO_BIN_EXE_codex-board").into(),
        };
        let installed = cli.run(&["install"])?;
        cli.binary = installed["binary"]
            .as_str()
            .context("Installed executable")?
            .into();
        assert_eq!(
            cli.binary,
            PathBuf::from(installed["plugin"].as_str().unwrap()).join("bin/codex-board")
        );
        Ok(cli)
    }

    // A new coordinator process for every command. Nothing can rely on a warm session.
    fn run(&self, args: &[&str]) -> Result<Value> {
        self.run_with(self.thread, args)
    }

    fn run_as(&self, thread_id: &str, args: &[&str]) -> Result<Value> {
        self.run_with(Some(thread_id), args)
    }

    fn run_with(&self, thread_id: Option<&str>, args: &[&str]) -> Result<Value> {
        let root = &self.fixture.root;
        let mut cmd = clean_command(&self.binary);
        cmd.current_dir(&self.fixture.repo)
            .env("CODEX_HOME", root.join("client"))
            .env("ALL_PROXY", "http://127.0.0.1:1")
            .arg("--root")
            .arg(root.join("registry"))
            .args(args);
        if let Some(thread_id) = thread_id {
            cmd.env("CODEX_THREAD_ID", thread_id);
        }
        let output = run_bounded(&mut cmd, None, Duration::from_secs(45), 1 << 20)?;
        ensure!(
            output.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    }

    fn wait_for(&self, task_id: &str, phase: &str) -> Result<Value> {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let status = self.run(&["status"])?;
            let row = task(&status, task_id);
            for entry in status["tasks"].as_array().unwrap() {
                let failed = matches!(
                    entry["phase"].as_str(),
                    Some("refused" | "review_blocked" | "reconcile")
                );
                ensure!(!failed || entry["writer"] == true, "Phase error: {entry}");
            }
            if row["phase"] == phase
                && (matches!(phase, "waiting" | "working") || row["writer"] == false)
            {
                return Ok(status);
            }
            ensure!(
                Instant::now() < deadline,
                "Timeout waiting for {task_id} {phase}: {}",
                status["tasks"]
            );
            if row["next_step"] == "resume" {
                self.run(&["resume"])?;
            } else {
                thread::sleep(Duration::from_millis(40));
            }
        }
    }

    // Only this disposable test driver merges checked commits into main.
    fn merge_checked(&self, anvil: &Anvil, status: &Value, id: &str) -> Result<()> {
        let row = task(status, id);
        let checked = anvil.show(id)?["checked_commit"].clone();
        assert_eq!(row["commit"], checked);
        assert_eq!(row["submitted"], true);
        assert_eq!(row["integrated"], false);
        assert_eq!(row["verdict"], "pass");
        assert_ne!(row["verifier"], row["session_id"]);
        git(
            &self.fixture.repo,
            &["merge", "--no-ff", "--no-edit", checked.as_str().unwrap()],
        )?;
        Ok(())
    }

    fn reply(&self, status: &Value, body: &str) -> Result<Value> {
        let question = status["questions"][0]["id"]
            .as_str()
            .context("Pending question")?;
        self.run(&["reply", question, body])
    }
}

fn task<'a>(status: &'a Value, id: &str) -> &'a Value {
    status["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["task_id"] == id)
        .unwrap()
}
fn viewer_url(response: &Value) -> Result<&str> {
    response["viewer_url"]
        .as_str()
        .context("Missing viewer URL")
}
fn viewer_parts(url: &str) -> Result<(u16, &str)> {
    let (port, fragment) = url
        .strip_prefix("http://127.0.0.1:")
        .context("Invalid viewer URL")?
        .split_once("/#")
        .context("Invalid viewer URL")?;
    let port = port.parse::<u16>().context("Invalid viewer port")?;
    ensure!(
        !fragment.is_empty() && !fragment.bytes().any(|b| b.is_ascii_whitespace()),
        "Invalid viewer credential"
    );
    Ok((port, fragment))
}
fn view_get(url: &str, credentials: Option<&str>) -> Result<(u16, Value)> {
    let (port, fragment) = viewer_parts(url)?;
    let token = credentials.unwrap_or(fragment);
    let mut stream =
        TcpStream::connect(("127.0.0.1", port)).map_err(|_| anyhow!("Viewer connect failed"))?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    write!(
        stream,
        "GET /api/view HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    )?;
    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .context("Viewer connection stayed open")?;
    let response = String::from_utf8(raw)?;
    let (head, body) = response
        .split_once("\r\n\r\n")
        .context("Malformed HTTP response")?;
    let status: u16 = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .context("Missing HTTP status")?
        .parse()
        .context("Invalid HTTP status")?;
    let length = head
        .lines()
        .find_map(|line| {
            line.split_once(':')
                .filter(|(key, _)| key.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, value)| value.trim().parse::<usize>().ok())
        })
        .context("Missing Content-Length")?;
    for required in [
        "Cache-Control: no-store",
        "Referrer-Policy: no-referrer",
        "X-Content-Type-Options: nosniff",
        "frame-ancestors 'none'",
    ] {
        assert!(head.contains(required));
    }
    assert!(
        !head
            .to_ascii_lowercase()
            .contains("access-control-allow-origin")
    );
    ensure!(body.len() == length, "Content-Length mismatch");
    Ok((
        status,
        if status == 200 {
            serde_json::from_str(body).context("Invalid viewer JSON")?
        } else {
            json!({})
        },
    ))
}
fn wait_view(url: &str, ready: impl Fn(&Value) -> bool) -> Result<Value> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let (status, view) = view_get(url, None)?;
        ensure!(status == 200, "Viewer rejected valid credentials");
        if ready(&view) {
            return Ok(view);
        }
        ensure!(
            Instant::now() < deadline,
            "Viewer state did not refresh within 5s"
        );
        thread::sleep(Duration::from_millis(50));
    }
}
fn listener_open(url: &str) -> bool {
    let Ok((port, _)) = viewer_parts(url) else {
        return false;
    };
    TcpStream::connect(("127.0.0.1", port)).is_ok()
}
fn wait_dropped(url: &str) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    while listener_open(url) {
        ensure!(
            Instant::now() < deadline,
            "Viewer listener stayed open after close"
        );
        thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}
fn assert_absent(view: &Value, secrets: &[String]) {
    let text = view.to_string();
    for secret in secrets {
        assert!(
            !secret.is_empty() && !text.contains(secret.as_str()),
            "Viewer leaked private value or ID"
        );
    }
}

fn init(cli: &Client<'_>) -> Result<()> {
    let standin = cli.fixture.root.join("standin");
    let models = pi::configure(&standin, EXCHANGE, false)?;
    let program = standin.join("pi-coding-agent/dist/bundle/cli.js");
    cli.run(&[
        "init",
        "--trust-local",
        "--pi",
        program.to_str().unwrap(),
        "--models-file",
        models.to_str().unwrap(),
        "--allow-model",
        "fixture/fixture",
    ])?;
    Ok(())
}

fn prepare(cli: &Client<'_>) -> Result<PathBuf> {
    let fixture = cli.fixture;
    let plan = |name: &str| PRD.replace("sample.mjs", &format!("{name}.mjs"));
    let refill = plan("refill")
        .split_once("## Tasks")
        .unwrap()
        .1
        .replace("T001", "T002")
        .replace(
            "**Likely files:** refill.mjs",
            "**Likely files:** refill.mjs, alpha.mjs",
        );
    fixture.add_plan("alpha", &(plan("alpha") + &refill))?;
    fixture.add_plan("beta", &plan("beta"))?;
    // Approve this synthetic downstream plan early so the board must still
    // withhold it until each prerequisite is checked and integrated.
    let join = fixture.root.join("join.md");
    fs::write(
        &join,
        plan("join").replace(
            "## Requirements",
            "## Prerequisites\n- alpha\n- beta\n## Requirements",
        ),
    )?;
    let path = join.to_str().unwrap();
    fixture.anvil(&["prd", "parse", "--file", path, "--prd", "join"])?;
    fixture.anvil(&["prd", "approve", "--prd", "join", "--force"])?;
    fixture.anvil(&["plan", "--qualify", "--prd", "join"])?;
    fixture.add_plan("other", &plan("other"))?;

    init(cli)?;
    cli.run(&["worker", "define", "refill", "Implement the next sample."])?;
    let brief = fixture.root.join("brief.json");
    write_new(
        &brief,
        &json!({
            "alpha:T001":{"name":"implementer","options":{"prompt":"AUTHOR_PRIVATE"}},
            "alpha:T002":{"name":"refill"},
            "beta:T001":{"name":"tester"},
            "join:T001":{"options":{"context":["alpha.mjs","refill.mjs","beta.mjs"]}}
        }),
    )?;
    Ok(brief)
}

#[test]
fn viewer_recovers_without_dispatch_and_ends_with_its_run() -> Result<()> {
    common::fixture(|fixture| {
        let cli = Client::install(fixture)?;
        init(&cli)?;
        let anvil = Anvil::new(&fixture.repo)?;
        // Keep this task unavailable without starting any Pi processes.
        let _lease = fixture.claim(&anvil)?;
        let first = cli.run(&["start", "demo"])?;
        assert_eq!(first["dispatched"], json!([]));
        let url = viewer_url(&first)?;
        let data = wait_view(url, |v| {
            v["anvil"]["available"] == true && v["events"]["available"] == true
        })?;
        assert_eq!(data["anvil"]["rows"][0]["task_id"], "demo:T001");
        for response in [
            &first,
            &data,
            &cli.run(&["status"])?,
            &cli.run(&["messages"])?,
        ] {
            assert_eq!(response["session_code"], "local");
            assert_eq!(response["plans"], json!(["demo"]));
        }
        assert_eq!(view_get(url, Some("local"))?.0, 403);
        assert_eq!(data["telemetry"]["rows"], json!([]));
        let parent = fixture
            .root
            .join("registry/runs")
            .join(codex_board::files::digest(
                fixture.repo.as_os_str().as_encoded_bytes(),
            ));
        let directory = parent.join(first["run_id"].as_str().context("Run ID")?);
        let record = directory.join("viewer.json");
        use std::os::unix::fs::MetadataExt;
        assert_eq!(record.metadata()?.mode() & 0o777, 0o600);

        // A reader that cannot get the journal keeps the last sample, ages it
        // explicitly, and continues to refresh the other sources.
        let journal = rusqlite::Connection::open(directory.join("journal.sqlite3"))?;
        journal.execute_batch("BEGIN EXCLUSIVE")?;
        let stale = wait_view(url, |v| {
            v["events"]["available"] == false
                && v["events"]["sampled_at"].is_number()
                && v["telemetry"]["sampled_at"] != data["telemetry"]["sampled_at"]
                && v["anvil"]["sampled_at"] != data["anvil"]["sampled_at"]
        })?;
        journal.execute_batch("ROLLBACK")?;
        wait_view(url, |v| {
            v["events"]["available"] == true
                && v["events"]["sampled_at"] != stale["events"]["sampled_at"]
        })?;
        drop(journal);

        fs::remove_file(&record)?;
        wait_dropped(url)?;
        let lock = directory.join("viewer.lock");
        fs::remove_file(&lock)?;
        fs::create_dir(&lock)?;
        let degraded = cli.run(&["resume"])?;
        assert!(degraded["viewer_error"].is_string());
        assert_eq!(degraded["run_id"], first["run_id"]);
        fs::remove_dir(&lock)?;
        let restored = cli.run(&["resume"])?;
        assert!(restored.get("viewer_error").is_none() && restored.get("viewer_url").is_none());
        let web = cli.run(&["web"])?;
        let renewed = viewer_url(&web)?;
        for response in [&web, &restored, &view_get(renewed, None)?.1] {
            assert_eq!(response["session_code"], "local");
            assert_eq!(response["plans"], json!(["demo"]));
        }
        let old_key = viewer_parts(url)?.1;
        assert_eq!(view_get(renewed, Some(old_key))?.0, 403);
        thread::scope(|threads| {
            for _ in 0..4 {
                threads.spawn(|| {
                    let other = cli.run(&["web"]).unwrap();
                    assert!(viewer_url(&other).unwrap() == renewed);
                });
            }
        });
        let _stalled = TcpStream::connect(("127.0.0.1", viewer_parts(renewed)?.0))?;
        assert_eq!(view_get(renewed, None)?.0, 200);
        cli.run(&["close"])?;
        wait_dropped(renewed)?;
        assert!(cli.run(&["web"]).is_err());

        let second = cli.run(&["start", "demo", "--more"])?;
        let next = viewer_url(&second)?;
        assert_eq!(view_get(next, Some(old_key))?.0, 403);
        let pointer = parent.join("current.json");
        codex_board::files::atomic_json(&pointer, &first["run_id"])?;
        wait_dropped(next)?;
        codex_board::files::atomic_json(&pointer, &second["run_id"])?;
        let web = cli.run(&["web"])?;
        fs::remove_file(&pointer)?;
        wait_dropped(viewer_url(&web)?)?;
        codex_board::files::atomic_json(&pointer, &second["run_id"])?;
        cli.run(&["close"])?;
        assert_eq!(anvil.status()?["active_claim_count"], 1);
        Ok(())
    })
}

#[test]
fn separate_codex_threads_own_independent_runs() -> Result<()> {
    const ALPHA: &str = "thread-alpha-1a2b3c";
    const BETA: &str = "thread-beta-4d5e6f";
    const GAMMA: &str = "thread-gamma-7a8b9c";
    common::fixture(|fixture| {
        let cli = Client::install(fixture)?;
        init(&cli)?;
        let anvil = Anvil::new(&fixture.repo)?;
        let _lease = fixture.claim(&anvil)?;
        let start = |thread| cli.run_as(thread, &["start", "demo"]);
        let (first, second) = thread::scope(|threads| {
            let a = threads.spawn(|| start(ALPHA));
            let b = start(BETA);
            (a.join().unwrap(), b)
        });
        let (first, second) = (first?, second?);
        assert_ne!(first["run_id"], second["run_id"]);
        let (first_url, second_url) = (viewer_url(&first)?, viewer_url(&second)?);
        let (first_port, first_key) = viewer_parts(first_url)?;
        let (second_port, second_key) = viewer_parts(second_url)?;
        assert_ne!(first_port, second_port);
        assert!(first_key != second_key);
        assert_eq!(view_get(first_url, Some(second_key))?.0, 403);
        assert_eq!(view_get(second_url, Some(first_key))?.0, 403);
        assert_ne!(first["session_code"], second["session_code"]);
        let alpha = codex_board::files::digest(ALPHA.as_bytes());
        let beta = codex_board::files::digest(BETA.as_bytes());
        for (thread, started, code) in [(ALPHA, &first, &alpha[..10]), (BETA, &second, &beta[..10])]
        {
            assert_eq!(started["dispatched"], json!([]));
            let status = cli.run_as(thread, &["status"])?;
            assert_eq!(status["run_id"], started["run_id"]);
            let web = cli.run_as(thread, &["web"])?;
            assert!(viewer_url(&web)? == viewer_url(started)?);
            let data = wait_view(viewer_url(&web)?, |v| v["anvil"]["available"] == true)?;
            let messages = cli.run_as(thread, &["messages"])?;
            let resumed = cli.run_as(thread, &["resume"])?;
            assert_eq!(view_get(viewer_url(started)?, Some(code))?.0, 403);
            for value in [started, &status, &web, &data, &messages, &resumed] {
                assert_eq!(value["session_code"], code);
                assert_eq!(value["plans"], json!(["demo"]));
                assert_absent(
                    value,
                    &[ALPHA.into(), BETA.into(), alpha.clone(), beta.clone()],
                );
                let mut outside_link = value.clone();
                outside_link.as_object_mut().unwrap().remove("viewer_url");
                assert_absent(&outside_link, &[first_key.into(), second_key.into()]);
            }
            assert!(start(thread).is_err());
        }
        for other in [Some(GAMMA), None] {
            assert!(cli.run_with(other, &["status"])?["run_id"].is_null());
            for operation in ["pause", "resume", "close", "web", "messages"] {
                assert!(cli.run_with(other, &[operation]).is_err());
            }
        }
        for invalid in ["", "bad marker", "non-ascii-ø", &"a".repeat(129)] {
            assert!(cli.run_as(invalid, &["status"]).is_err());
        }
        cli.run_as(ALPHA, &["pause"])?;
        assert_eq!(cli.run_as(ALPHA, &["status"])?["paused"], true);
        assert_eq!(cli.run_as(BETA, &["status"])?["paused"], false);
        assert_eq!(cli.run_as(ALPHA, &["resume"])?["run_id"], first["run_id"]);
        cli.run_as(ALPHA, &["close"])?;
        wait_dropped(first_url)?;
        let parent = fixture
            .root
            .join("registry/runs")
            .join(codex_board::files::digest(
                fixture.repo.as_os_str().as_encoded_bytes(),
            ));
        // Simulate an interruption between creating a run directory and saving it.
        codex_board::files::private_dir(&parent.join(codex_board::files::id()))?;
        let replacement = start(ALPHA)?;
        assert_ne!(replacement["run_id"], first["run_id"]);
        assert_eq!(replacement["session_code"], first["session_code"]);
        let replacement_url = viewer_url(&replacement)?.to_owned();
        assert_eq!(view_get(&replacement_url, Some(first_key))?.0, 403);
        assert_eq!(cli.run_as(BETA, &["status"])?["run_id"], second["run_id"]);
        assert_eq!(view_get(second_url, None)?.0, 200);
        let pointer = parent.join(format!("current-{alpha}.json"));
        let original_pointer = codex_board::files::read_json(&pointer)?;
        assert_eq!(original_pointer.as_str(), replacement["run_id"].as_str());
        // A missing pointer must not permit a second open run for this thread.
        fs::remove_file(&pointer)?;
        assert!(start(ALPHA).is_err());
        assert!(cli.run_as(ALPHA, &["status"]).is_err());
        assert!(!pointer.try_exists()?);
        wait_dropped(&replacement_url)?;
        // A stale pointer to the closed run must not hide the open replacement.
        codex_board::files::atomic_json(&pointer, &first["run_id"])?;
        assert!(start(ALPHA).is_err());
        assert!(cli.run_as(ALPHA, &["status"]).is_err());
        assert!(cli.run_as(ALPHA, &["messages"]).is_err());
        assert_eq!(
            codex_board::files::read_json(&pointer)?.as_str(),
            first["run_id"].as_str()
        );
        codex_board::files::atomic_json(&pointer, &original_pointer)?;
        assert_eq!(
            cli.run_as(ALPHA, &["status"])?["run_id"],
            replacement["run_id"]
        );
        let web = cli.run_as(ALPHA, &["web"])?;
        let renewed = viewer_url(&web)?.to_owned();
        assert_eq!(view_get(&renewed, None)?.0, 200);
        assert_eq!(cli.run_as(BETA, &["status"])?["run_id"], second["run_id"]);
        assert_eq!(view_get(second_url, None)?.0, 200);
        cli.run_as(ALPHA, &["close"])?;
        cli.run_as(BETA, &["close"])?;
        wait_dropped(&renewed)?;
        wait_dropped(second_url)?;
        assert_eq!(anvil.status()?["active_claim_count"], 1);
        Ok(())
    })
}

fn check_exchange(cli: &Client<'_>) -> Result<()> {
    let messages = cli.run(&["messages", "--after", "0"])?;
    let events = messages["events"].as_array().unwrap();
    let question = events
        .iter()
        .find(|row| row["body"] == "PEER_PRIVATE Which value?")
        .context("Peer question")?;
    assert_eq!(question["sender"], "tester");
    assert_eq!(question["recipient"], "implementer");
    assert!(
        events
            .iter()
            .any(|row| row["reply_to"] == question["id"] && row["body"] == "Print one.")
    );
    let seq = &events.last().unwrap()["seq"];
    assert_eq!(cli.run(&["ack", &seq.to_string()])?["acknowledged"], *seq);
    // A quiet long poll should still identify the blocked worker within five seconds.
    let heartbeat = cli.run(&["wait", "--timeout", "5"])?;
    assert_eq!(heartbeat["events"], json!([]));
    assert_eq!(heartbeat["active"][0]["task_id"], "beta:T001");
    assert_eq!(heartbeat["active"][0]["phase"], "waiting");
    assert!(heartbeat["wait_ms"].as_u64().unwrap() <= 5000);
    Ok(())
}

#[test]
fn installed_board_runs_two_plans_then_their_dependent() -> Result<()> {
    unplanned_fixture(|fixture| {
        let cli = Client::install(fixture)?;
        let brief = format!("--brief={}", prepare(&cli)?.display());
        let anvil = Anvil::new(&fixture.repo)?;
        let base = fixture.head()?;
        let select = |command, jobs| cli.run(&[command, "alpha", "beta", "join", jobs, &brief]);
        // Even a spare slot cannot admit a second writer to alpha.mjs.
        let preview = select("preview", "--jobs=3")?;
        assert_eq!(preview["offers"].as_array().unwrap().len(), 2);
        assert_eq!(
            task(&preview, "alpha:T002")["blockers"],
            json!(["conflict:alpha:T001"])
        );
        assert_eq!(anvil.status()?["active_claim_count"], 0);
        let start = select("start", "--jobs=2")?;
        let viewer = viewer_url(&start)?.to_owned();
        let fragment = viewer_parts(&viewer)?.1.to_owned();
        cli.wait_for("alpha:T001", "working")?;
        let waiting = cli.wait_for("beta:T001", "waiting")?;
        assert_eq!(task(&waiting, "alpha:T001")["owner"], "implementer");
        assert_eq!(task(&waiting, "beta:T001")["owner"], "tester");
        let blocked = task(&waiting, "alpha:T002");
        assert!(blocked["attempt"].is_null() && blocked["claim_id"].is_null());
        assert_eq!(blocked["blockers"], json!(["conflict:alpha:T001"]));
        assert_eq!(anvil.status()?["active_claim_count"], 2);
        cli.run(&["pause"])?;
        let reconnect = cli.run(&["status"])?;
        assert_eq!(reconnect["paused"], true);
        assert_eq!(reconnect["run_id"], start["run_id"]);
        assert_eq!(reconnect["questions"], waiting["questions"]);
        let paused = wait_view(&viewer, |v| {
            let Some(workers) = v["telemetry"]["rows"].as_array() else {
                return false;
            };
            v["paused"] == true
                && v["anvil"]["available"] == true
                && v["events"]["pending"][0]["body"] == "Begin exchange?"
                && workers.len() == 2
                && workers
                    .iter()
                    .any(|w| w["task_id"] == "alpha:T001" && w["phase"] == "working")
                && workers
                    .iter()
                    .any(|w| w["task_id"] == "beta:T001" && w["phase"] == "waiting")
        })?;
        let viewed = paused["anvil"]["rows"]
            .as_array()
            .context("Missing tasks")?;
        assert!(
            viewed
                .iter()
                .any(|t| t["task_id"] == "alpha:T001" && t["status"] == "claimed")
                && viewed
                    .iter()
                    .any(|t| t["task_id"] == "beta:T001" && t["status"] == "claimed")
        );
        assert!(viewed.iter().any(
            |t| t["task_id"] == "alpha:T002" && t["blockers"] == json!(["conflict:alpha:T001"])
        ));
        assert!(
            viewed
                .iter()
                .all(|t| !t["task_id"].as_str().unwrap().starts_with("other:"))
        );
        let mut secrets = vec![
            "AUTHOR_PRIVATE".to_owned(),
            "session_id".to_owned(),
            "request_id".to_owned(),
            fragment.clone(),
        ];
        for id in [
            reconnect["run_id"].clone(),
            reconnect["questions"][0]["id"].clone(),
            task(&reconnect, "alpha:T001")["claim_id"].clone(),
            task(&reconnect, "alpha:T001")["session_id"].clone(),
            task(&reconnect, "beta:T001")["claim_id"].clone(),
        ] {
            if let Some(id) = id.as_str() {
                secrets.push(id.to_owned());
            }
        }
        assert_absent(&paused, &secrets);
        let after_view = cli.run(&["status"])?;
        assert!(after_view["paused"] == true && after_view["questions"] == reconnect["questions"]);
        let refusal = cli.run(&["retry", "alpha:T001"]).unwrap_err();
        assert!(refusal.to_string().contains("paused"));
        cli.run(&["post", "tester", "Coordinate.", "--request-id", "note-1"])?;
        assert!(cli.run(&["close"]).is_err());
        assert_eq!(view_get(&viewer, None)?.0, 200);
        let resumed = cli.run(&["resume"])?;
        assert!(
            resumed.get("viewer_url").is_none()
                && !resumed.to_string().contains("127.0.0.1:")
                && !resumed.to_string().contains(fragment.as_str())
        );
        let web = cli.run(&["web"])?;
        let recovered = viewer_url(&web)?.to_owned();
        assert!(recovered == viewer);
        wait_view(&recovered, |v| v["paused"] == false)?;
        cli.reply(&reconnect, "Yes")?;

        let rejected = cli.wait_for("alpha:T001", "changes_required")?;
        let bad = task(&rejected, "alpha:T001");
        assert_eq!(bad["verdict"], "changes_required");
        assert_eq!(bad["summary"], "Print one instead");
        assert_eq!(bad["submitted"], false);
        assert!(bad["claim_id"].is_string());
        let rejected_file = format!("{}:alpha.mjs", bad["commit"].as_str().unwrap());
        assert_eq!(
            git(&fixture.repo, &["show", &rejected_file])?,
            "console.log(2);"
        );
        assert_eq!(cli.run(&["resume"])?["dispatched"], json!([]));
        assert_eq!(
            anvil.show("alpha:T001")?["active_claim_id"],
            bad["claim_id"]
        );
        cli.run(&["retry", "alpha:T001"])?;
        let passed = cli.wait_for("alpha:T001", "verified")?;
        let good = task(&passed, "alpha:T001");
        assert_eq!(good["claim_id"], bad["claim_id"]);
        for key in ["attempt", "session_id", "commit", "verifier"] {
            assert!(good[key].is_string() && bad[key].is_string());
            assert_ne!(good[key], bad[key], "Retry reused {key}");
        }
        assert_eq!(good["verdict"], "pass");
        cli.wait_for("alpha:T001", "done")?;

        cli.run(&["resume"])?;
        let refilled = cli.wait_for("alpha:T002", "done")?;
        assert_eq!(task(&refilled, "beta:T001")["phase"], "waiting");
        assert_eq!(refilled["questions"][0]["body"], "Finish beta?");
        check_exchange(&cli)?;
        cli.reply(&refilled, "Finish")?;
        let done = cli.wait_for("beta:T001", "done")?;
        assert_eq!(fixture.head()?, base);

        cli.merge_checked(&anvil, &done, "alpha:T001")?;
        cli.merge_checked(&anvil, &done, "alpha:T002")?;
        assert_eq!(cli.run(&["resume"])?["dispatched"], json!([]));
        let blocked = cli.run(&["status"])?;
        assert_eq!(
            task(&blocked, "join:T001")["blockers"],
            json!(["missing-base:beta:T001"])
        );
        cli.merge_checked(&anvil, &done, "beta:T001")?;
        cli.run(&["resume"])?;
        let joined = cli.wait_for("join:T001", "done")?;
        cli.merge_checked(&anvil, &joined, "join:T001")?;
        assert_eq!(cli.run(&["resume"])?["dispatched"], json!([]));
        let finished = cli.run(&["status"])?;
        let tasks = finished["tasks"].as_array().unwrap();
        assert_eq!(tasks.len(), 4);
        assert!(
            tasks
                .iter()
                .all(|row| row["integrated"] == true && row["verdict"] == "pass")
        );
        let integrated = wait_view(&recovered, |view| {
            view["anvil"]["rows"].as_array().is_some_and(|rows| {
                rows.len() == 4
                    && rows
                        .iter()
                        .all(|t| t["status"] == "done" && t["integrated"] == true)
            })
        })?;
        let peer = integrated["events"]["rows"]
            .as_array()
            .context("Journal rows")?;
        let seq = &peer
            .iter()
            .find(|e| e["body"] == "PEER_PRIVATE Which value?")
            .context("Missing peer message")?["seq"];
        assert!(
            peer.iter()
                .any(|e| e["reply_seq"] == *seq && e["body"] == "Print one.")
        );
        assert_eq!(finished["more"], false);
        assert_eq!(finished["slots"], json!({}));
        assert_eq!(finished["timing"]["stages"]["submit_checks"]["count"], 4);
        // Include the rejected attempt as well as its replacement.
        assert_eq!(finished["timing"]["stages"]["anvil_packet"]["count"], 5);
        assert_eq!(finished["timing"]["stages"]["board_post"]["count"], 2);
        assert_eq!(finished["timing"]["warm"]["count"], 7);
        assert_eq!(anvil.status()?["active_claim_count"], 0);
        assert_eq!(anvil.show("other:T001")?["status"], "ready");
        assert_eq!(cli.run(&["close"])?["closed"], true);
        wait_dropped(&recovered)?;
        let listing = cli.run(&["worker", "list", "--all"])?;
        let workers = listing.as_array().unwrap();
        assert!(!workers.is_empty() && workers.iter().all(|row| row["running"] == false));
        assert_eq!(cli.run(&["uninstall"])?["installed"], false);
        Ok(())
    })
}

#[test]
fn opted_in_run_reuses_author_slot_across_plans() -> Result<()> {
    unplanned_fixture(|fixture| {
        let mut cli = Client::install(fixture)?;
        cli.thread = Some("thread-using-retained-slots");
        fs::write(fixture.repo.join("sample.mjs"), "console.log(0);\n")?;
        git(&fixture.repo, &["add", "sample.mjs"])?;
        git(&fixture.repo, &["commit", "-m", "seed zero"])?;
        fixture.add_plan("one", PRD)?;
        fixture.add_plan("two", PRD)?;
        init(&cli)?;
        let select = |action| cli.run(&[action, "one", "two", "--jobs=1", "--more"]);
        let preview = select("preview")?;
        assert_eq!(preview["more"], true);
        let start = select("start")?;
        assert_eq!(start["more"], true);
        assert_eq!(start["plans"], json!(["one", "two"]));
        let opened = viewer_url(&start)?.to_owned();
        let web = cli.run(&["web"])?;
        let recovered = viewer_url(&web)?.to_owned();
        assert!(opened == recovered);
        let fragment = viewer_parts(&recovered)?.1;
        assert_eq!(
            view_get(&recovered, Some(&format!("{fragment}-wrong")))?.0,
            403
        );
        wait_view(&recovered, |v| {
            v["anvil"]["available"] == true
                && v["anvil"]["rows"]
                    .as_array()
                    .is_some_and(|rows| rows.len() == 2)
        })?;
        let anvil = Anvil::new(&fixture.repo)?;
        let first_done = cli.wait_for("one:T001", "done")?;
        let slot = &first_done["slots"]["implementer"];
        assert_eq!(slot["status"], "idle");
        assert_eq!(slot["reason"], "first_use");
        assert!(slot["sandbox_pid"].is_number() && slot["idle_until"].is_number());
        assert!(!slot.to_string().contains("AUTHOR_PRIVATE"));
        assert!(slot.get("prompt").is_none() && slot.get("model").is_none());
        let first = task(&first_done, "one:T001");
        assert_eq!(first["process_reused"], false);
        cli.merge_checked(&anvil, &first_done, "one:T001")?;
        let resumed = cli.run(&["resume"])?;
        assert!(
            resumed.get("viewer_url").is_none()
                && !resumed.to_string().contains("127.0.0.1:")
                && !resumed.to_string().contains(fragment)
        );
        assert_eq!(view_get(&recovered, None)?.0, 200);
        let second_done = cli.wait_for("two:T001", "done")?;
        wait_view(&recovered, |view| {
            view["telemetry"]["rows"].as_array().is_some_and(|rows| {
                rows.iter()
                    .any(|w| w["task_id"] == "two:T001" && w["slot"] == "idle")
                    && rows
                        .iter()
                        .any(|w| w["task_id"] == "one:T001" && w["slot"].is_null())
            })
        })?;
        let slot2 = &second_done["slots"]["implementer"];
        assert_eq!(slot2["status"], "idle");
        assert_eq!(slot2["reason"], "compatible");
        assert_eq!(slot2["task_id"], "two:T001");
        assert_eq!(slot2["sandbox_pid"], slot["sandbox_pid"]);
        let second = task(&second_done, "two:T001");
        assert_eq!(second["process_reused"], true);
        assert_eq!(second_done["more"], true);
        assert_eq!(second_done["timing"]["stages"]["submit_checks"]["count"], 2);
        assert_eq!(second_done["timing"]["stages"]["reset"]["count"], 1);
        assert_eq!(second_done["timing"]["stages"]["cold"]["count"], 3);
        for key in ["session_id", "attempt", "verifier"] {
            assert!(first[key].is_string() && second[key].is_string());
            assert_ne!(first[key], second[key], "Reused {key}");
        }
        cli.merge_checked(&anvil, &second_done, "two:T001")?;
        assert_eq!(cli.run(&["resume"])?["dispatched"], json!([]));
        assert_eq!(cli.run(&["close"])?["closed"], true);
        wait_dropped(&recovered)?;
        let closed = cli.run(&["status"])?;
        assert_eq!(closed["slots"]["implementer"]["running"], false);
        assert_eq!(closed["slots"]["implementer"]["reason"], "explicit_close");
        assert_eq!(anvil.status()?["active_claim_count"], 0);
        Ok(())
    })
}

#[test]
fn idle_author_yields_capacity_and_expired_name_can_return() -> Result<()> {
    unplanned_fixture(|fixture| {
        let cli = Client::install(fixture)?;
        init(&cli)?;
        for name in ["red", "silver", "yellow"] {
            fixture.add_plan(name, &PRD.replace("sample.mjs", &format!("{name}.mjs")))?;
        }
        cli.run(&[
            "worker",
            "define",
            "short",
            "Complete the assignment.",
            "--idle-seconds",
            "1",
        ])?;
        let brief = fixture.root.join("authors.json");
        write_new(
            &brief,
            &json!({
                "red:T001":{"name":"implementer"},
                "silver:T001":{"name":"short"},
                "yellow:T001":{"name":"short"}
            }),
        )?;
        cli.run(&[
            "start",
            "red",
            "silver",
            "yellow",
            "--jobs=1",
            "--more",
            "--brief",
            brief.to_str().unwrap(),
        ])?;
        let first = cli.wait_for("red:T001", "done")?;
        assert_eq!(first["slots"]["implementer"]["status"], "idle");
        cli.run(&["resume"])?;
        let mut status = cli.wait_for("silver:T001", "done")?;
        assert_eq!(status["slots"]["implementer"]["reason"], "explicit_close");
        let deadline = Instant::now() + Duration::from_secs(10);
        while status["slots"]["short"]["running"] == true {
            ensure!(Instant::now() < deadline, "Retained author did not expire");
            thread::sleep(Duration::from_millis(75));
            status = cli.run(&["status"])?;
        }
        assert_eq!(status["slots"]["short"]["reason"], "idle_timeout");
        cli.run(&["resume"])?;
        let done = cli.wait_for("yellow:T001", "done")?;
        let last = task(&done, "yellow:T001");
        assert_eq!(last["start_reason"], "idle_timeout");
        assert_eq!(last["process_reused"], false);
        assert_ne!(last["session_id"], task(&done, "silver:T001")["session_id"]);
        cli.run(&["close"])?;
        assert!(
            cli.run(&["worker", "list", "--all"])?
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["running"] == false)
        );
        Ok(())
    })
}
