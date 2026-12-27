//! Native isolation for the trusted Pi executable and disposable local checks.
use crate::files::run_bounded;
use anyhow::{Context, Result, bail, ensure};
use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

fn resolve(path: &Path) -> Result<PathBuf> {
    fs::canonicalize(path).with_context(|| format!("resolve isolation path {}", path.display()))
}

fn launcher_path() -> Result<&'static str> {
    let path = match std::env::consts::OS {
        "linux" => "/usr/bin/bwrap",
        "macos" => "/usr/bin/sandbox-exec",
        _ => bail!("Native isolation requires Linux or macOS"),
    };
    ensure!(
        fs::metadata(path).is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0),
        "Native isolation is unavailable. Install or enable {path}"
    );
    Ok(path)
}

fn path_filter(path: &Path) -> Result<String> {
    let mode = if path.is_dir() { "subpath" } else { "literal" };
    let text = path.to_str().context("Isolation path is not valid UTF-8")?;
    let quoted = serde_json::to_string(text)?;
    Ok(format!("({mode} {quoted})"))
}

pub fn isolated(
    command: &Command,
    workspace: &Path,
    writable: bool,
    reads: &[PathBuf],
    scratch: Option<&Path>,
    network: bool,
    checks: &[PathBuf],
) -> Result<Command> {
    let mut sandbox = Command::new(launcher_path()?);
    let workspace = resolve(workspace)?;
    let mut readable = reads
        .iter()
        .map(|path| resolve(path))
        .collect::<Result<Vec<_>>>()?;
    let mut writes = checks
        .iter()
        .map(|path| resolve(path))
        .collect::<Result<Vec<_>>>()?;

    if !checks.is_empty() && (network || writable || scratch.is_none()) {
        bail!("Anvil checks need an offline read-only worktree and a private temporary directory");
    }
    let scratch = scratch.map(resolve).transpose()?;
    if let Some(path) = &scratch {
        writes.push(path.clone());
    }
    if writable {
        writes.push(workspace.clone());
    } else {
        readable.push(workspace.clone());
    }

    let temp = scratch.as_deref().unwrap_or_else(|| Path::new("/tmp"));
    let mut path_env = "/usr/bin:/bin".to_owned();
    let node = if checks.is_empty() {
        None
    } else {
        which::which("node").ok().map(|p| resolve(&p)).transpose()?
    };

    if cfg!(target_os = "linux") {
        sandbox.args([
            "--new-session",
            "--die-with-parent",
            "--unshare-pid",
            "--unshare-ipc",
            "--unshare-uts",
            "--ro-bind",
            "/usr",
            "/usr",
            "--symlink",
            "usr/lib",
            "/lib",
            "--symlink",
            "usr/lib64",
            "/lib64",
            "--symlink",
            "usr/bin",
            "/bin",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--tmpfs",
            "/tmp",
        ]);
        if let Some(node) = node {
            sandbox
                .arg("--ro-bind")
                .arg(node)
                .arg("/run/board/bin/node");
            path_env = "/run/board/bin:/usr/bin:/bin".into();
        }
        if network {
            readable.extend([
                PathBuf::from("/etc/resolv.conf"),
                PathBuf::from("/etc/hosts"),
                PathBuf::from("/etc/ssl/certs"),
            ]);
        } else {
            sandbox.arg("--unshare-net");
        }
        let mut seen = HashSet::new();
        for path in &readable {
            if seen.insert(path) && !path.starts_with("/usr") {
                sandbox.arg("--ro-bind").arg(path).arg(path);
            }
        }
        for path in &writes {
            sandbox.arg("--bind").arg(path).arg(path);
        }
        sandbox.arg("--chdir").arg(&workspace);
    } else {
        let resolved_program = resolve(Path::new(command.get_program()))?;
        let mut profile = vec![
            "(version 1)".to_string(),
            "(deny default)".to_string(),
            "(import \"system.sb\")".to_string(),
            "(allow sysctl-read mach-lookup file-read-metadata file-map-executable)".to_string(),
            "(allow file-read* (subpath \"/usr\") (subpath \"/bin\") (subpath \"/System\") (subpath \"/dev\") (subpath \"/opt/homebrew\"))".to_string(),
            "(allow file-write* (literal \"/dev/null\"))".to_string(),
            format!("(allow process-exec {})", path_filter(&resolved_program)?),
        ];
        if !checks.is_empty() {
            path_env = "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin".into();
            if let Some(node) = node {
                profile.push(format!("(allow process-exec {})", path_filter(&node)?));
                let parent = node
                    .parent()
                    .and_then(Path::to_str)
                    .context("Expected a Node installation directory")?;
                ensure!(!parent.contains(':'), "Invalid Node installation directory");
                path_env = format!("{parent}:{path_env}");
                readable.push(node);
            }
            profile.extend([
                "(allow process-fork)".to_string(),
                "(allow process-exec (subpath \"/bin\") (subpath \"/usr\") (subpath \"/opt/homebrew\") (subpath \"/Applications/Xcode.app\") (subpath \"/Library/Developer\"))".to_string(),
                "(allow file-read* (subpath \"/Applications/Xcode.app\") (subpath \"/Library/Developer\") (subpath \"/var/db/xcode_select_link\"))".to_string(),
            ]);
        }
        if network {
            profile.extend([
                "(allow network-outbound process-fork)".to_string(),
                "(allow process-exec (literal \"/bin/sh\") (literal \"/bin/bash\") (literal \"/bin/cat\") (literal \"/bin/zsh\"))".to_string(),
            ]);
        }
        for path in readable.iter().chain(writes.iter()) {
            profile.push(format!("(allow file-read* {})", path_filter(path)?));
        }
        for path in &writes {
            profile.push(format!("(allow file-write* {})", path_filter(path)?));
        }
        sandbox.arg("-p").arg(profile.join("\n"));
    }

    sandbox
        .arg(command.get_program())
        .args(command.get_args())
        .env_clear()
        .env("PATH", path_env)
        .env("LANG", "en_US.UTF-8")
        .env("HOME", temp.as_os_str())
        .env("TMPDIR", temp.as_os_str())
        .current_dir(&workspace);
    Ok(sandbox)
}

fn probe_cp(scope: &Path, source: &str, destination: &str, should_succeed: bool) -> Result<()> {
    let mut cp = Command::new("/bin/cp");
    cp.args([source, destination]);
    let mut command = isolated(
        &cp,
        scope,
        true,
        &[PathBuf::from("/bin/cp")],
        None,
        false,
        &[],
    )?;
    let status = run_bounded(&mut command, None, Duration::from_secs(15), 4096)?.status;

    if should_succeed {
        ensure!(
            status.success(),
            "Isolation probe allowed operation failed: {status}"
        );
    } else {
        ensure!(
            !status.success(),
            "Isolation probe denied operation unexpectedly succeeded"
        );
        ensure!(
            status.code().is_some(),
            "Isolation probe denied operation did not exit normally"
        );
    }
    Ok(())
}

pub fn probe() -> Result<()> {
    let directory = tempfile::Builder::new()
        .prefix("board-probe-")
        .tempdir()
        .context("create isolation probe directory")?;
    let root = resolve(directory.path())?;
    let scope = root.join("allowed");
    fs::create_dir(&scope)?;
    fs::write(scope.join("input"), b"readable")?;
    let sibling = root.join("sibling");
    fs::create_dir(&sibling)?;
    fs::write(sibling.join("outside"), b"private")?;

    probe_cp(&scope, "input", "output", true)?;
    let output = fs::read(scope.join("output")).context("read isolation probe output")?;
    ensure!(
        output == b"readable",
        "Isolation probe allowed read or write failed"
    );

    probe_cp(&scope, "../sibling/outside", "leaked", false)?;
    probe_cp(&scope, "input", "../sibling/denied", false)?;

    ensure!(
        !scope.join("leaked").exists(),
        "Isolation probe leaked denied path"
    );
    ensure!(
        !sibling.join("denied").exists(),
        "Isolation probe wrote denied path"
    );
    let outside = fs::read(sibling.join("outside")).context("read denied probe path")?;
    ensure!(outside == b"private", "Isolation probe changed denied path");
    Ok(())
}
