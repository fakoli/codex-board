//! Admit a private brief, then run exactly one approved phase per detached child.
use crate::{
    anvil::Anvil,
    assignment::{self, attempt_id, text},
    board::Board,
    files, profiles, runtime, verification,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    env,
    io::{Read, Write},
    os::unix::process::CommandExt,
    path::Path,
    process::Stdio,
    time::Instant,
};

fn fields(data: &Value, permitted: &[&str]) -> Result<()> {
    ensure!(
        data.as_object().is_some_and(|obj| obj
            .iter()
            .all(|(key, value)| permitted.contains(&key.as_str()) && !value.is_null())),
        "Unexpected, null or unsupported brief field"
    );
    Ok(())
}

/// Resolve defaults once. A changed registry must never silently retarget an offer.
pub fn prepare(root: &Path, repo: &Path, preview: &Value, brief: &Value) -> Result<Value> {
    let settings = runtime::settings(root)?;
    let catalog = runtime::capabilities(root)?;
    let roles = profiles::roles(root)?;
    let mut entries = json!({});
    let provided = brief
        .as_object()
        .context("Expected a brief keyed by qualified task IDs")?;
    for task in preview["tasks"]
        .as_array()
        .context("Missing planned tasks")?
    {
        let id = text(task, "task_id")?;
        ensure!(
            task["checks"]
                .as_array()
                .is_some_and(|checks| !checks.is_empty()),
            "{id} needs planned checks before dispatch"
        );
        let supplied = provided.get(id).cloned().unwrap_or_else(|| json!({}));
        fields(&supplied, &["name", "options", "review", "decisions"])?;
        let mut entry = json!({"name":null,"options":{},"review":{},"decisions":[]});
        for (key, value) in supplied.as_object().context("Invalid brief")? {
            entry[key] = value.clone();
        }
        fields(
            &entry["options"],
            &["context", "prompt", "model", "thinking", "context_window"],
        )?;
        fields(
            &entry["review"],
            &[
                "profile",
                "context",
                "node",
                "focus",
                "model",
                "thinking",
                "context_window",
            ],
        )?;
        ensure!(
            entry["decisions"]
                .as_array()
                .is_some_and(|list| list.iter().all(|item| item
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= 4000))),
            "Expected a list of binding decisions for {id}"
        );
        let node = entry["review"]
            .get("node")
            .map_or(Some(false), Value::as_bool)
            .context("Expected review.node boolean")?;
        ensure!(
            !node || settings["allow_node_tests"] == true,
            "Node probes require explicit operator consent"
        );
        if let Some(focus) = entry["review"].get("focus") {
            ensure!(
                focus
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= 12000),
                "Invalid review focus"
            );
        }
        let author = supplied
            .get("name")
            .map_or(Some("implementer"), Value::as_str)
            .context("Expected a worker name")?;
        let reviewer = supplied["review"]
            .get("profile")
            .map_or(Some("reviewer"), Value::as_str)
            .context("Expected a reviewer profile")?;
        ensure!(
            author != "codex" && reviewer != "codex" && reviewer != author,
            "Choose distinct Pi roles and reserve codex for the coordinator"
        );
        entry["review"]["profile"] = json!(reviewer);
        let mut inputs = BTreeSet::new();
        for (key, name) in [("options", author), ("review", reviewer)] {
            profiles::worker_name(name)?;
            let mut role = roles
                .get(name)
                .context("Define the selected worker role before dispatch")?
                .clone();
            text(&role, "role")?;
            if key == "options" {
                assignment::author_tools(&role)?;
            } else {
                ensure!(
                    role["kind"] == "review",
                    "Expected an independent review role"
                );
                if !role["tools"].is_null() {
                    let tools = runtime::checked_tools(&role["tools"], "review")?;
                    for required in ["read", "run_checks"]
                        .into_iter()
                        .chain(node.then_some("extra_test"))
                    {
                        ensure!(
                            tools.iter().any(|tool| tool == required),
                            "Reviewer lacks {required}"
                        );
                    }
                }
            }
            if let Some(files) = entry[key].get("context") {
                let paths = profiles::scope_files(files)?;
                for path in paths {
                    if key == "options"
                        || !task["conflict_files"]
                            .as_array()
                            .is_some_and(|files| files.iter().any(|file| file == &path))
                    {
                        inputs.insert(path);
                    }
                }
            }
            if role["model"].is_null() {
                role["model"] = settings["allowed_models"][0].clone();
            }
            profiles::selections(&entry[key], &mut role, &catalog)?;
            for field in ["model", "thinking", "context_window"] {
                entry[key][field] = role[field].clone();
            }
            entry[format!("{key}_role")] = json!(files::digest(&serde_json::to_vec(&roles[name])?));
        }
        if !inputs.is_empty() && task["status"] == "ready" && task["blockers"] == json!([]) {
            profiles::context_files(
                repo,
                &inputs.into_iter().collect::<Vec<_>>(),
                &[],
                Some(text(preview, "base")?),
            )?;
        }
        entries[id] = entry;
    }
    ensure!(
        provided.keys().all(|id| entries.get(id).is_some()),
        "Brief references an unselected task"
    );
    Ok(entries)
}

pub fn grants(root: &Path, entries: &Value) -> Result<Value> {
    let roles = profiles::roles(root)?;
    let mut summary = json!({});
    for (task, entry) in entries.as_object().context("Missing assignments")? {
        let name = entry["name"].as_str().unwrap_or("implementer");
        let mut review_tools = vec!["read", "run_checks"];
        if entry["review"]["node"] == true {
            review_tools.push("extra_test");
        }
        let limits = |profile: &Value| json!({"model":profile["model"],"thinking":profile["thinking"],"context_window":profile["context_window"]});
        summary[task] = json!({"name":entry["name"],"role":name,"author":limits(&entry["options"]),
            "tools":assignment::author_tools(&roles[name])?,"reviewer":entry["review"]["profile"],
            "review":limits(&entry["review"]),"review_tools":review_tools});
    }
    Ok(summary)
}

/// Automatically selected workers reuse the built-in role only. Never adopt an
/// unrelated custom worker just because it has a convenient number.
pub fn auto_name(root: &Path, busy: &BTreeSet<String>) -> Result<String> {
    let roles = profiles::roles(root)?;
    if !busy.contains("implementer") {
        return Ok("implementer".to_string());
    }
    let mut role = roles["implementer"].clone();
    role["model"] = runtime::settings(root)?["allowed_models"][0].clone();
    profiles::selections(&json!({}), &mut role, &runtime::capabilities(root)?)?;
    for number in 2.. {
        let name = format!("implementer-{number}");
        if busy.contains(&name) {
            continue;
        }
        role["name"] = json!(name);
        match roles.get(&name) {
            Some(saved) if saved != &role => continue,
            Some(_) => (),
            None => {
                profiles::define(root, &role)?;
            }
        }
        return Ok(name);
    }
    unreachable!()
}

fn check_roles(board: &Board, record: &Value) -> Result<()> {
    let roles = profiles::roles(&board.root)?;
    let entry = &board.run.brief[text(record, "task_id")?];
    for (field, name) in [
        ("options_role", text(record, "name")?),
        ("review_role", text(&record["review"], "profile")?),
    ] {
        ensure!(
            record[field] == files::digest(&serde_json::to_vec(&roles[name])?),
            "Worker role changed after selection"
        );
    }
    ensure!(
        entry["review"] == record["review"]
            && entry["options"] == record["options"]
            && entry["decisions"] == record["decisions"],
        "Assignment differs from the selected brief"
    );
    Ok(())
}

pub fn launch(board: &Board, record: &mut Value, stage: &str) -> Result<()> {
    let ticket = files::id();
    record["phase"] = json!(stage);
    record["ticket"] = json!(ticket);
    record["phase_started_at_ms"] = json!(files::now_ms());
    board.save_record(record)?;
    let mut child = files::clean_command(env::current_exe()?)
        .arg("__phase")
        .arg(&board.root)
        .arg(&board.run.repo)
        .arg(&board.run.id)
        .arg(text(record, "task_id")?)
        .arg(attempt_id(record)?)
        .arg(ticket)
        .process_group(0)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    // The child confirms durable custody, never task success. No subsequent
    // phase is scheduled by this process after the caller disconnects.
    let mut ack = [0u8; 1];
    child
        .stdout
        .take()
        .context("Missing phase output")?
        .read_exact(&mut ack)
        .context("No phase acknowledgment. Inspect status before resuming.")?;
    ensure!(ack == [1], "Worker could not accept the phase");
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn execute(board: &Board, record: &mut Value, stage: &str) -> Result<()> {
    let anvil = board.authority()?;
    check_roles(board, record)?;
    match stage {
        "offered" => assignment::author(
            &anvil,
            &board.journal,
            &board.root,
            board.slot_directory(record)?,
            record,
            |current| board.save_record(current),
        ),
        "verifying" => {
            let receipt = verification::verify(&anvil, &board.root, record)?;
            record["phase"] = json!(match text(&receipt, "verdict")? {
                "pass" => "verified",
                "changes_required" => "changes_required",
                "blocked" => "review_blocked",
                _ => bail!("Unknown verdict"),
            });
            record["receipt"] = receipt;
            Ok(())
        }
        "submitting" => submit(&anvil, board, record),
        _ => bail!("Unexpected phase"),
    }
}

fn submit(anvil: &Anvil, board: &Board, record: &mut Value) -> Result<()> {
    let head = verification::authorize(anvil, &board.root, record, &record["receipt"])?;
    let start = Instant::now();
    let submitted = anvil.submit(&record["lease"], &head)?;
    record["submission_ms"] = json!(start.elapsed().as_secs_f64() * 1000.);
    record["submission"] = json!({"commit":submitted["commit_sha"],"tree":submitted["tree_sha"],"status":submitted["status"]});
    board.save_record(record)?;
    let current = anvil.show(text(record, "task_id")?)?;
    ensure!(
        submitted["status"] == "done"
            && current["status"] == "done"
            && current["checked_commit"] == head
            && current["active_claim_id"].is_null(),
        "Check the current submission in Anvil before resuming"
    );
    record["phase"] = json!("done");
    Ok(())
}

pub fn phase(args: &[String]) -> Result<()> {
    let [root, repo, run, task, attempt, ticket] = args else {
        bail!("Expected a bound phase")
    };
    let load = || -> Result<Board> {
        let board = Board::bound(Path::new(root), Path::new(repo), run)?;
        ensure!(
            !board.run.closed && board.run.attempts.get(task) == Some(attempt),
            "Stale dispatch"
        );
        Ok(board)
    };
    let lock = load()?.writer(attempt)?;
    // Recheck custody after waiting for a reader or the previous phase.
    lock.lock()?;
    let board = load()?;
    let mut record = board.record(task)?;
    ensure!(
        record["ticket"] == *ticket && !ticket.is_empty(),
        "Already dispatched"
    );
    let stage = text(&record, "phase")?.to_string();
    record["ticket"] = Value::Null;
    board.save_record(&record)?;
    let _ = std::io::stdout().write_all(&[1]);
    let _ = std::io::stdout().flush();
    let result = execute(&board, &mut record, &stage);
    if let Err(error) = result {
        record["error"] = json!(error.to_string().chars().take(512).collect::<String>());
        record["phase"] = json!(match stage.as_str() {
            "verifying" => "review_blocked",
            "offered" if record["lease"].is_null() => "refused",
            _ => "reconcile",
        });
    }
    board.save_record(&record)?;
    let status = text(&record, "phase")?;
    let body = format!("{} {status}", task);
    let kind = match status {
        "review_blocked" | "refused" | "reconcile" => "blocked",
        "verified" | "changes_required" => "verification",
        _ => "progress",
    };
    board.journal.post(
        text(&record, "name")?,
        attempt,
        "codex",
        kind,
        &body,
        &files::id(),
        None,
    )?;
    Ok(())
}
