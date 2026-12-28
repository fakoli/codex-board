//! Reusable roles, scoped project bindings and exact committed Git inputs.
use crate::files::{
    atomic_json, clean_command, digest, private_dir, private_lock, read_json, refuse_links,
    relative, run_bounded, write_new,
};
use crate::runtime::{capabilities, check_scope, checked_tools, settings};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::Duration;

const MAX_SOURCE_BYTES: usize = 64 * 1024 * 1024;
const PRESETS: [(&str, &str, &str, &str, u64); 4] = [
    (
        "implementer",
        "implementation",
        "Implement the requested change and identify checks for Codex.",
        "medium",
        131072,
    ),
    (
        "reviewer",
        "review",
        "Review for concrete defects and cite the affected files and lines.",
        "medium",
        131072,
    ),
    (
        "tester",
        "validation",
        "Write focused checks for the requested behavior and report coverage gaps.",
        "low",
        65536,
    ),
    (
        "researcher",
        "research",
        "Compare the supplied evidence and separate findings from open questions.",
        "medium",
        262144,
    ),
];

pub fn worker_name(name: &str) -> Result<()> {
    ensure!(
        (1..=48).contains(&name.len())
            && name.as_bytes()[0].is_ascii_alphanumeric()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte)),
        "Use a short name with letters, digits, underscores or hyphens"
    );
    Ok(())
}

fn canonical_project(project: &Path) -> Result<PathBuf> {
    let resolved = std::fs::canonicalize(project).context("Expected a project directory")?;
    ensure!(resolved.is_dir(), "Expected a project directory");
    Ok(resolved)
}

pub fn directory(root: &Path, project: &Path, name: &str) -> Result<PathBuf> {
    worker_name(name)?;
    let project = canonical_project(project)?;
    let key = digest(project.as_os_str().as_encoded_bytes());
    Ok(root.join("projects").join(key).join(name))
}

pub fn scope_files(paths: &Value) -> Result<Vec<String>> {
    let list = paths.as_array().context("Expected a list of file paths")?;
    ensure!(
        list.len() <= 128,
        "Specify up to 128 distinct paths per list"
    );
    let mut seen = BTreeSet::new();
    for item in list {
        let path = item.as_str().context("File names must be printable")?;
        relative(path)?;
        ensure!(
            path.encode_utf16().count() <= 1024
                && !path.chars().any(|ch| matches!(ch,
            '\u{200b}'..='\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}')),
            "File names must be printable and within native bounds"
        );
        let private = path.split('/').any(|part| {
            let part = part.to_lowercase();
            matches!(
                part.as_str(),
                ".pi" | ".env" | ".git" | ".anvil-rs" | ".codex-board" | ".ssh"
            ) || part.starts_with(".env.")
                || part.ends_with(".pem")
                || part.ends_with(".key")
        });
        ensure!(!private, "Private files cannot be staged");
        ensure!(
            seen.insert(path.to_owned()),
            "Specify up to 128 distinct paths per list"
        );
    }
    Ok(seen.into_iter().collect())
}

pub fn roles(root: &Path) -> Result<Value> {
    let mut profiles = Map::new();
    for &(name, kind, role, thinking, window) in &PRESETS {
        profiles.insert(
            name.to_string(),
            json!({
                "name": name,
                "kind": kind,
                "role": role,
                "thinking": thinking,
                "context_window": window,
                "prompt": "",
                "idle_seconds": 300,
                "tools": Value::Null,
                "model": Value::Null,
            }),
        );
    }
    let folder = root.join("roles");
    refuse_links(&folder)?;
    if folder.try_exists()? {
        for entry in fs::read_dir(private_dir(&folder)?)? {
            let path = entry?.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .context("Invalid role file name")?;
            worker_name(stem)?;
            let profile = read_json(&path)?;
            ensure!(
                profile["name"] == stem && !profiles.contains_key(stem),
                "Conflicting worker role"
            );
            profiles.insert(stem.to_owned(), profile);
        }
    }
    Ok(Value::Object(profiles))
}

pub fn selections(args: &Value, profile: &mut Value, catalog: &Value) -> Result<()> {
    ensure!(
        profile.is_object() && args.is_object(),
        "Expected a worker profile and settings"
    );
    let grants = profile["tools"].clone();
    let using_preset = PRESETS.iter().any(|preset| profile["name"] == preset.0);
    for key in [
        "thinking",
        "context_window",
        "prompt",
        "idle_seconds",
        "model",
        "tools",
    ] {
        if !args[key].is_null() {
            profile[key] = args[key].clone();
        }
    }
    ensure!(
        profile["prompt"]
            .as_str()
            .is_some_and(|p| p.chars().count() <= 16000),
        "Worker prompt exceeds 16000 characters"
    );
    ensure!(
        profile["idle_seconds"]
            .as_u64()
            .is_some_and(|n| (1..=86400).contains(&n)),
        "Invalid idle timeout"
    );
    let model = profile["model"]
        .as_str()
        .context("Select an approved model")?;
    let limits = &catalog[model];
    // Fit built-in defaults to a smaller or non-reasoning local model. Never
    // downgrade an explicit choice or a saved custom profile.
    if using_preset {
        if args["thinking"].is_null() && limits["thinking"] == json!(["off"]) {
            profile["thinking"] = json!("off");
        }
        if args["context_window"].is_null()
            && let (Some(window), Some(max)) = (
                profile["context_window"].as_u64(),
                limits["context_window"].as_u64(),
            )
        {
            profile["context_window"] = json!(window.min(max));
        }
    }
    ensure!(
        limits["thinking"]
            .as_array()
            .is_some_and(|levels| levels.contains(&profile["thinking"])),
        "Select an approved model and supported thinking level from capabilities"
    );
    let maximum = limits["context_window"]
        .as_u64()
        .context("Missing context limit")?;
    ensure!(
        profile["context_window"]
            .as_u64()
            .is_some_and(|n| (32768..=maximum).contains(&n)),
        "Context window must be between 32768 and the selected model limit"
    );
    let kind = profile["kind"].as_str().context("Unknown worker kind")?;
    ensure!(
        PRESETS.iter().any(|preset| preset.1 == kind),
        "Unknown worker kind"
    );
    let tools = match &profile["tools"] {
        Value::Null => return Ok(()),
        Value::String(text) if text == "none" => json!([]),
        Value::String(text) => json!(text.split(',').collect::<Vec<_>>()),
        tools => tools.clone(),
    };
    let requested = checked_tools(&tools, kind)?;
    if !grants.is_null() {
        let allowed = checked_tools(&grants, kind)?;
        ensure!(
            requested.iter().all(|tool| allowed.contains(tool)),
            "Requested tools exceed the named role's grants"
        );
    }
    profile["tools"] = json!(requested);
    Ok(())
}

pub fn define(root: &Path, args: &Value) -> Result<Value> {
    let name = args["name"].as_str().context("Missing worker name")?;
    worker_name(name)?;
    let profiles = roles(root)?;
    ensure!(profiles.get(name).is_none(), "Role name is already defined");
    ensure!(
        args["role"]
            .as_str()
            .is_some_and(|text| !text.trim().is_empty() && text.chars().count() <= 2048),
        "Provide a nonempty role up to 2048 characters"
    );
    let kind = if args["kind"].is_null() {
        "implementation"
    } else {
        args["kind"].as_str().context("Unknown worker kind")?
    };
    let preset = PRESETS
        .iter()
        .find(|preset| preset.1 == kind)
        .context("Unknown worker kind")?;
    let mut profile = profiles[preset.0].clone();
    profile["role"] = args["role"].clone();
    profile["model"] = settings(root)?["allowed_models"][0].clone();
    selections(args, &mut profile, &capabilities(root)?)?;
    profile["name"] = json!(name);
    let folder = private_dir(&root.join("roles"))?;
    write_new(&folder.join(format!("{name}.json")), &profile)?;
    Ok(profile)
}

pub fn bind(root: &Path, project: &Path, args: &Value) -> Result<Value> {
    bind_from(root, project, args, None)
}

/// The run owns a fixed sandbox. A claim's worktree supplies only the approved inputs.
pub fn bind_slot(root: &Path, run: &Path, source: &Path, args: &Value) -> Result<Value> {
    bind_from(root, run, args, Some(source))
}

fn bind_from(root: &Path, project: &Path, args: &Value, source: Option<&Path>) -> Result<Value> {
    let name = args["name"].as_str().context("Missing worker name")?;
    let project = canonical_project(project)?;
    let folder = directory(root, &project, name)?;
    let mut profile = roles(root)?
        .get(name)
        .context("Unknown worker role. See roles or define a name first.")?
        .clone();
    if profile["model"].is_null() {
        profile["model"] = settings(root)?["allowed_models"][0].clone();
    }
    selections(args, &mut profile, &capabilities(root)?)?;
    let paths = |key: &str| {
        if args[key].is_null() {
            Ok(vec![])
        } else {
            scope_files(&args[key])
        }
    };
    let context = paths("context")?;
    let writes = paths("write")?;
    if profile["tools"].is_null() {
        profile["tools"] = if writes.is_empty() {
            json!(["ask_codex", "read"])
        } else {
            json!(["ask_codex", "edit", "read", "write"])
        };
    }
    profile["context"] = json!(context);
    profile["writable_paths"] = json!(writes);
    check_scope(&profile)?;
    let revision = match &args["revision"] {
        Value::Null => None,
        value => Some(value.as_str().context("Revision must be text")?),
    };
    ensure!(
        revision.is_none() || !context.is_empty(),
        "A revision requires context files"
    );
    let (commit, files, executables) =
        context_files(source.unwrap_or(&project), &context, &writes, revision)?;
    profile["project"] = serde_json::to_value(&project)?;
    profile["commit"] = json!(commit);
    profile["source_hashes"] = json!(
        files
            .iter()
            .map(|(name, bytes)| (name, digest(bytes)))
            .collect::<BTreeMap<_, _>>()
    );

    let folder = private_dir(&folder)?;
    let path = folder.join("profile.json");
    ensure!(
        args["fresh"].is_null() || args["fresh"].is_boolean(),
        "fresh must be a boolean"
    );
    let admission = private_lock(&folder.join("admission"))?;
    let owner = private_lock(&folder.join("owner"))?;
    admission.lock()?;
    if source.is_some() {
        ensure!(
            matches!(
                profile["kind"].as_str(),
                Some("implementation" | "validation")
            ),
            "Only authors can retain a run slot"
        );
        profile["slot"] = json!(true);
        profile["executables"] = json!(executables);
        if path.try_exists()? {
            let current = crate::workers::snapshot_under_admission(&folder)?;
            ensure!(current["slot"] == true, "Not a managed author slot");
            if current["running"] == true {
                ensure!(current["status"] == "idle", "Author slot is busy");
                let binding = read_json(&path)?;
                profile["scope"] = current["scope"].clone();
                profile["workspace"] = current["workspace"].clone();
                if args["fresh"] != true
                    && matches_binding(&binding, &profile)
                    && crate::rpc::matching_inputs(&folder, &binding, &profile["source_hashes"])?
                        .is_some()
                {
                    profile["previous_session"] = current["session_id"].clone();
                    return Ok(profile);
                }
                // Close goes through normal admission with this exact scope and session.
                admission.unlock()?;
                crate::workers::close_idle(root, &project, name, &current)?;
                admission.lock()?;
                ensure!(
                    read_json(&path)?["scope"] == current["scope"],
                    "Slot changed during close"
                );
            }
        }
    }
    if source.is_none() && path.try_exists()? && args["fresh"] != true {
        let existing = read_json(&path)?;
        let scope = existing["scope"]
            .as_str()
            .context("Worker profile has no scope")?;
        let workspace = folder.join(scope);
        ensure!(
            scope.starts_with("work-") && !scope.contains('/') && workspace.is_dir(),
            "Invalid worker workspace"
        );
        profile["scope"] = json!(scope);
        profile["workspace"] = serde_json::to_value(private_dir(&workspace)?)?;
        ensure!(
            existing == profile,
            "Binding differs. Close the worker and use bind --fresh with the complete new scope."
        );
        return Ok(profile);
    }
    owner.try_lock().context("Cannot rebind a live worker")?;
    let work = tempfile::Builder::new()
        .prefix("work-")
        .tempdir_in(&folder)?;
    fs::set_permissions(work.path(), fs::Permissions::from_mode(0o700))?;
    for (name, data) in &files {
        let target = work.path().join(name);
        private_dir(target.parent().context("Missing target directory")?)?;
        let mode = if executables.contains(name) {
            0o700
        } else {
            0o600
        };
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&target)?;
        file.write_all(data)?;
    }
    profile["scope"] = json!(
        work.path()
            .file_name()
            .and_then(|name| name.to_str())
            .context("Invalid workspace name")?
    );
    profile["workspace"] = serde_json::to_value(work.path())?;
    atomic_json(&path, &profile)?;
    let _ = work.keep();
    Ok(profile)
}

/// A slot keeps its OS workspace and grants. Only the claim's input revision may advance.
pub(crate) fn matches_binding(saved: &Value, selected: &Value) -> bool {
    saved.as_object().is_some_and(|fields| {
        fields.iter().all(|(key, value)| {
            selected.get(key) == Some(value)
                || (saved["slot"] == true && matches!(key.as_str(), "commit" | "source_hashes"))
        })
    }) && saved["slot"] == selected["slot"]
}

fn git_capture(project: &Path, args: &[&str]) -> Result<Output> {
    let mut command = clean_command(which::which("git").context("Install Git on PATH")?);
    command
        .current_dir(project)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .args(["--literal-pathspecs", "--no-replace-objects"])
        .args(args);
    run_bounded(
        &mut command,
        None,
        Duration::from_secs(30),
        MAX_SOURCE_BYTES,
    )
}

type ContextFiles = (Option<String>, BTreeMap<String, Vec<u8>>, BTreeSet<String>);

pub fn context_files(
    project: &Path,
    context: &[String],
    writes: &[String],
    revision: Option<&str>,
) -> Result<ContextFiles> {
    let context = scope_files(&json!(context))?;
    let writes = scope_files(&json!(writes))?;
    let unseeded: Vec<_> = writes
        .iter()
        .filter(|name| !context.contains(name))
        .collect();
    for name in &unseeded {
        let target = project.join(name);
        ensure!(
            !target.is_symlink() && !target.try_exists()?,
            "Add --context {name} to edit an existing file from Git"
        );
    }
    if context.is_empty() && unseeded.is_empty() {
        return Ok(ContextFiles::default());
    }
    let revision_spec = format!("{}^{{commit}}", revision.unwrap_or("HEAD"));
    let resolved = git_capture(
        project,
        &["rev-parse", "--verify", "--end-of-options", &revision_spec],
    )?;
    if !resolved.status.success() && context.is_empty() && revision.is_none() {
        return Ok(ContextFiles::default());
    }
    let commit = std::str::from_utf8(&resolved.stdout)?.trim();
    ensure!(
        resolved.status.success()
            && matches!(commit.len(), 40 | 64)
            && commit
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()),
        "Expected a committed Git revision for context"
    );
    let mut args = vec!["ls-tree", "-z", "-l", commit, "--"];
    args.extend(context.iter().chain(unseeded).map(String::as_str));
    let listing = git_capture(project, &args)?;
    ensure!(
        listing.status.success(),
        "Could not inspect the selected revision"
    );
    let mut files = BTreeMap::new();
    let mut executables = BTreeSet::new();
    let mut remaining = MAX_SOURCE_BYTES;
    for entry in std::str::from_utf8(&listing.stdout)?.split_terminator('\0') {
        let (fields, name) = entry.split_once('\t').context("Malformed Git tree")?;
        ensure!(
            context.iter().any(|path| path == name),
            "Add --context {name} to edit an existing file from Git"
        );
        let fields: Vec<_> = fields.split_ascii_whitespace().collect();
        let [mode @ ("100644" | "100755"), "blob", oid, size] = fields.as_slice() else {
            bail!("Context requires regular files, without links or submodules");
        };
        let size = size.parse::<usize>()?;
        remaining = remaining
            .checked_sub(size)
            .context("Context exceeds the workspace size limit")?;
        let blob = git_capture(project, &["cat-file", "blob", oid])?;
        ensure!(
            blob.status.success() && blob.stdout.len() == size,
            "Failed to read a committed file"
        );
        if *mode == "100755" {
            executables.insert(name.to_owned());
        }
        files.insert(name.to_owned(), blob.stdout);
    }
    ensure!(
        files.len() == context.len(),
        "Each context file must exist at the selected revision"
    );
    Ok((
        (!context.is_empty()).then(|| commit.to_owned()),
        files,
        executables,
    ))
}
