//! Owner-private controls, scoped paths and subprocess boundaries.
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{Read, Seek, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub fn id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}
pub fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn refuse_links(path: &Path) -> Result<()> {
    ensure!(
        // Registry and installer ownership are compared as exact strings.
        // Path components alone silently collapse dots and extra separators.
        path.is_absolute()
            && path.components().collect::<PathBuf>().as_os_str() == path.as_os_str()
            && !path
                .components()
                .any(|part| matches!(part, Component::ParentDir)),
        "Use an absolute normalized path"
    );
    for parent in path.ancestors() {
        match parent.symlink_metadata() {
            Ok(meta) => ensure!(!meta.is_symlink(), "Unexpected link in file path"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn owner(meta: &fs::Metadata, mode: u32) -> Result<()> {
    // SAFETY: geteuid has no arguments or preconditions.
    ensure!(
        meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o777 == mode,
        "Expected an owner-only path with mode {mode:o}"
    );
    Ok(())
}
pub fn private_dir(path: &Path) -> Result<PathBuf> {
    refuse_links(path)?;
    DirBuilder::new().recursive(true).mode(0o700).create(path)?;
    let info = path.symlink_metadata()?;
    ensure!(info.is_dir(), "Expected an owner-private directory");
    owner(&info, 0o700)?;
    Ok(path.into())
}
pub fn private_lock(path: &Path) -> Result<File> {
    refuse_links(path)?;
    let lock = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let info = lock.metadata()?;
    ensure!(
        info.is_file() && info.nlink() == 1,
        "Expected a private regular lock file"
    );
    owner(&info, 0o600)?;
    Ok(lock)
}
pub fn relative(path: &str) -> Result<()> {
    ensure!(
        !path.is_empty()
            && !path.contains('\\')
            && !path
                .chars()
                .any(|c| c.is_control() || (c != ' ' && c.is_whitespace()))
            && path
                .split('/')
                .all(|part| !matches!(part, "" | "." | "..") && !part.eq_ignore_ascii_case(".git")),
        "Expected a normalized relative file path"
    );
    Ok(())
}

const LIMIT: u64 = 1024 * 1024;
pub fn read_json(path: &Path) -> Result<Value> {
    refuse_links(path)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.nlink() <= 1,
        "Expected a regular JSON file"
    );
    let mut bytes = vec![];
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= LIMIT, "Control file too large");
    serde_json::from_slice(&bytes).context("Invalid control JSON")
}
fn store(path: &Path, data: &Value, replace: bool) -> Result<()> {
    refuse_links(path)?;
    if let Ok(info) = path.symlink_metadata() {
        ensure!(
            info.is_file() && info.nlink() <= 1,
            "Expected a single regular control file"
        );
        owner(&info, 0o600)?;
    }
    let mut bytes = serde_json::to_vec(data)?;
    bytes.push(b'\n');
    ensure!(bytes.len() as u64 <= LIMIT, "Control file too large");
    let dir = path.parent().context("Expected a control directory")?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    if replace {
        file.persist(path)?;
    } else {
        file.persist_noclobber(path)?;
    }
    File::open(dir)?.sync_all()?;
    Ok(())
}
pub fn atomic_json(path: &Path, data: &Value) -> Result<()> {
    store(path, data, true)
}
pub fn write_new(path: &Path, data: &Value) -> Result<()> {
    store(path, data, false)
}
pub fn snapshot(root: &Path) -> Result<BTreeMap<String, Vec<u8>>> {
    refuse_links(root)?;
    let mut todo = vec![root.to_owned()];
    let mut files = BTreeMap::new();
    let mut left = 64 * LIMIT;
    while let Some(folder) = todo.pop() {
        for entry in fs::read_dir(folder)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_dir() {
                todo.push(path);
                continue;
            }
            let name = path
                .strip_prefix(root)?
                .to_str()
                .context("Expected UTF-8 file")?;
            relative(name)?;
            ensure!(
                kind.is_file() && files.len() < 10_000,
                "Unexpected file or workspace too large"
            );
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&path)?;
            let info = file.metadata()?;
            ensure!(
                info.is_file() && info.nlink() == 1,
                "Expected an unlinked regular workspace file"
            );
            let mut content = vec![];
            file.take(left + 1).read_to_end(&mut content)?;
            left = left
                .checked_sub(content.len() as u64)
                .context("Workspace exceeds 64 MiB")?;
            files.insert(name.to_string(), content);
        }
    }
    Ok(files)
}

pub fn clean_command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    command.env_clear().stdin(Stdio::null());
    for key in [
        "HOME",
        "PATH",
        "LANG",
        "LC_ALL",
        "TMPDIR",
        "ANVIL_RS_HOME",
        "ANVIL_RS_CLOSING",
        "XDG_STATE_HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command
        .env("ANVIL_WEB_AUTO_ENROLL", "0")
        .env("GIT_TERMINAL_PROMPT", "0");
    command
}
pub fn git(repo: &Path, args: &[&str]) -> Result<String> {
    let result = run_bounded(
        clean_command("git").args(args).current_dir(repo),
        None,
        Duration::from_secs(30),
        64 * 1024 * 1024,
    )?;
    ensure!(
        result.status.success(),
        "git {} failed in this checkout",
        args.first().copied().unwrap_or("command")
    );
    Ok(String::from_utf8(result.stdout)?
        .trim_end_matches(['\r', '\n'])
        .to_owned())
}

pub fn run_bounded(
    command: &mut Command,
    input: Option<&[u8]>,
    timeout: Duration,
    limit: usize,
) -> Result<Output> {
    let stdin = if let Some(bytes) = input {
        let mut file = tempfile::tempfile()?;
        file.write_all(bytes)?;
        file.rewind()?;
        Stdio::from(file)
    } else {
        Stdio::null()
    };
    let mut out = tempfile::tempfile()?;
    let mut err = tempfile::tempfile()?;
    let mut child = command
        .process_group(0)
        .stdin(stdin)
        .stdout(out.try_clone()?)
        .stderr(err.try_clone()?)
        .spawn()?;
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let elapsed = start.elapsed();
        if elapsed >= timeout
            || out.metadata()?.len() > limit as u64
            || err.metadata()?.len() > limit as u64
        {
            // SAFETY: the unreaped direct child leads the new, dedicated process group.
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.kill();
            child.wait()?;
            bail!("Command exceeded its time or output limit")
        }
        std::thread::sleep(Duration::from_millis(if elapsed.as_millis() < 25 {
            1
        } else {
            10
        }));
    };
    let read = |file: &mut File| -> Result<Vec<u8>> {
        let mut data = vec![];
        file.rewind()?;
        file.take(limit as u64 + 1).read_to_end(&mut data)?;
        ensure!(data.len() <= limit, "Command output too large");
        Ok(data)
    };
    Ok(Output {
        status,
        stdout: read(&mut out)?,
        stderr: read(&mut err)?,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};

    fn root() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(tmp.path()).unwrap();
        let dir = private_dir(&base.join("state")).unwrap();
        (tmp, dir)
    }

    #[test]
    fn refuses_unsafe_paths_links_and_modes() {
        let (_tmp, dir) = root();
        assert!(refuse_links(Path::new("relative/file")).is_err());
        assert!(refuse_links(&dir.join("a/../b")).is_err());
        for alias in ["a/./b", "a//b", "a/b/", "a/b/."] {
            assert!(refuse_links(&dir.join(alias)).is_err(), "{alias}");
        }
        refuse_links(&dir.join("a/b")).unwrap();
        assert!(relative("a/../b").is_err());
        assert!(relative(".git/config").is_err());
        let target = dir.join("target.json");
        atomic_json(&target, &json!({"ok": true})).unwrap();
        let link = dir.join("link.json");
        symlink(&target, &link).unwrap();
        assert!(atomic_json(&link, &json!({"ok": false})).is_err());
        assert!(read_json(&link).is_err());
        let lock_path = dir.join("lock");
        let mut lock = private_lock(&lock_path).unwrap();
        lock.write_all(b"held").unwrap();
        let alias = dir.join("alias");
        fs::hard_link(&lock_path, &alias).unwrap();
        assert!(private_lock(&alias).is_err());
        assert!(atomic_json(&alias, &json!({})).is_err());
        let system = fs::metadata("/").unwrap();
        if system.uid() != unsafe { libc::geteuid() } {
            assert!(owner(&system, system.mode() & 0o777).is_err());
        }
        let bad_dir = dir.join("bad-dir");
        fs::create_dir(&bad_dir).unwrap();
        fs::set_permissions(&bad_dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(private_dir(&bad_dir).is_err());
        let bad_file = dir.join("bad-file");
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&bad_file)
            .unwrap();
        fs::set_permissions(&bad_file, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(private_lock(&bad_file).is_err());
    }

    #[test]
    fn writes_atomic_json_and_no_clobber_private_files() {
        let (_tmp, dir) = root();
        let path = dir.join("control.json");
        atomic_json(&path, &json!({"n": 1})).unwrap();
        assert_eq!(read_json(&path).unwrap(), json!({"n": 1}));
        let mode = fs::symlink_metadata(&path).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o600);
        atomic_json(&path, &json!({"n": 2})).unwrap();
        assert_eq!(read_json(&path).unwrap(), json!({"n": 2}));
        let fresh = dir.join("fresh.json");
        write_new(&fresh, &json!({"first": true})).unwrap();
        let before = read_json(&fresh).unwrap();
        assert!(write_new(&fresh, &json!({"second": true})).is_err());
        assert_eq!(read_json(&fresh).unwrap(), before);
        assert_eq!(fs::symlink_metadata(&fresh).unwrap().mode() & 0o777, 0o600);
    }

    #[test]
    fn concurrent_writer_and_reader_see_whole_values() {
        let (_tmp, dir) = root();
        let path = dir.join("shared.json");
        atomic_json(&path, &json!({"n": 0})).unwrap();
        std::thread::scope(|scope| {
            let writer = scope.spawn(|| {
                for i in 1..=40u64 {
                    atomic_json(&path, &json!({"n": i})).unwrap();
                    std::thread::sleep(Duration::from_millis(1));
                }
            });
            for _ in 0..80 {
                let value = read_json(&path).unwrap();
                let obj = value.as_object().unwrap();
                assert_eq!(obj.len(), 1);
                assert!(obj.get("n").and_then(Value::as_u64).is_some());
                if writer.is_finished() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            writer.join().unwrap();
        });
        assert_eq!(read_json(&path).unwrap(), json!({"n": 40}));
    }

    #[test]
    fn bounds_child_time_and_output() {
        let timeout = run_bounded(
            Command::new("sleep").arg("5"),
            None,
            Duration::from_millis(100),
            1024,
        );
        assert!(timeout.is_err());
        let output = run_bounded(
            Command::new("printf").arg("1234567890"),
            None,
            Duration::from_secs(5),
            5,
        );
        assert!(output.is_err());
        let ok = run_bounded(
            Command::new("printf").arg("ok"),
            None,
            Duration::from_secs(5),
            10,
        )
        .unwrap();
        assert!(ok.status.success());
        assert_eq!(ok.stdout, b"ok");
    }
}
