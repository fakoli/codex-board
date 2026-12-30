//! A coordinator chooses the next phases. Each attempt has a single writer.
//! The journal and Anvil retain conversations and claims independently.
mod session;
mod view;

use crate::{
    anvil::Anvil,
    assignment::{attempt_id, text},
    dispatch,
    files::{self, atomic_json, private_dir, private_lock, read_json},
    journal::{Coordinator, Journal},
    profiles, runtime, scheduler, timing, workers,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{BufRead, BufReader, Seek, SeekFrom, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Run {
    version: u8,
    pub id: String,
    pub repo: PathBuf,
    identity: [u64; 4],
    project: String,
    state: PathBuf,
    plans: Vec<String>,
    jobs: usize,
    // In a retained run each name points to the latest attempt, even after expiry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    slots: Option<BTreeMap<String, String>>,
    contract: String,
    provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session: Option<session::Session>,
    pub brief: Value,
    pub attempts: BTreeMap<String, String>,
    #[serde(default)]
    archived: Vec<String>,
    cursor: Option<String>,
    paused: bool,
    pub closed: bool,
}

pub struct Board {
    pub root: PathBuf,
    directory: PathBuf,
    pub run: Run,
    pub journal: Journal,
}

fn identity(repo: &Path) -> Result<[u64; 4]> {
    let path = repo.metadata()?;
    let git = repo
        .join(".git")
        .symlink_metadata()
        .context("Open the original Git checkout")?;
    ensure!(
        !git.is_symlink(),
        "Expected an unlinked Git directory or worktree file"
    );
    Ok([path.dev(), path.ino(), git.dev(), git.ino()])
}

fn id(value: &str) -> Result<&str> {
    ensure!(
        value.len() == 32 && value.bytes().all(|c| c.is_ascii_hexdigit()),
        "Invalid Board identifier"
    );
    Ok(value)
}
fn parent(root: &Path, repo: &Path) -> PathBuf {
    root.join("runs")
        .join(files::digest(repo.as_os_str().as_encoded_bytes()))
}

// Only search history when the pointer is missing or closed. Never adopt a run
// from the scan. During start the checkout lock also covers the pointer write.
fn ensure_no_open_run(parent: &Path, repo: &Path, pointer: &Path) -> Result<()> {
    crate::journal::existing_private_dir(parent)?;
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if id(name).is_err() {
            continue;
        }
        let path = entry.path();
        crate::journal::existing_private_dir(&path)?;
        // An interrupted start can leave a directory before its first save.
        let run_json = path.join("run.json");
        match fs::symlink_metadata(&run_json) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        }
        let run: Run = serde_json::from_value(read_json(&run_json)?)?;
        ensure!(
            run.version == 1 && run.id == name && run.repo == repo,
            "Unknown run format or different checkout"
        );
        ensure!(
            run.closed || run.pointer(parent)? != pointer,
            "An open run exists for this session. Restore its pointer before continuing."
        );
    }
    Ok(())
}

fn tasks(schedule: &Value) -> Result<&Vec<Value>> {
    schedule["tasks"].as_array().context("Invalid task list")
}

fn contract(schedule: &Value) -> Result<String> {
    let mut revisions = BTreeMap::new();
    for task in tasks(schedule)? {
        revisions.insert(
            text(task, "task_id")?,
            json!([
                task["revision"],
                task["task_revision"],
                task["source_sha256"],
                task["checks"],
                task["conflict_files"],
                task["depends_on"],
                task["prerequisites"]
            ]),
        );
    }
    Ok(files::digest(&serde_json::to_vec(&revisions)?))
}

fn fingerprint(root: &Path) -> Result<String> {
    Ok(files::digest(&serde_json::to_vec(&runtime::settings(
        root,
    )?)?))
}

impl Run {
    fn pointer(&self, parent: &Path) -> Result<PathBuf> {
        session::pointer(
            parent,
            self.session.as_ref().map(|session| session.key.as_str()),
        )
    }

    fn check_binding(&self, parent: &Path) -> Result<()> {
        if let Some(session) = &self.session {
            session.validate(parent)?;
        }
        ensure!(
            read_json(&self.pointer(parent)?)? == self.id,
            "The current run changed. Refresh status."
        );
        Ok(())
    }
}

impl Board {
    pub fn start(
        root: &Path,
        repo: &Path,
        plans: Vec<String>,
        jobs: usize,
        settings: Value,
        more: bool,
    ) -> Result<Value> {
        let thread = session::thread_key()?;
        let anvil = Anvil::new(repo)?;
        let preview = scheduler::schedule(&anvil, &plans, jobs, &[], &[], None)?;
        let brief = dispatch::prepare(root, repo, &preview, &settings)?;
        let root = private_dir(root)?;
        let parent = private_dir(&parent(&root, repo))?;
        let lock = private_lock(&parent.join("start.lock"))?;
        lock.lock()?;
        if let Some(previous) = Self::selected(&root, repo)? {
            ensure!(
                previous.run.closed,
                "A run exists. Inspect status and resume it before starting another."
            );
        }
        let run = Run {
            version: 1,
            id: files::id(),
            repo: repo.into(),
            identity: identity(repo)?,
            project: anvil.project.clone(),
            state: anvil.state.clone(),
            plans,
            jobs,
            slots: more.then(BTreeMap::new),
            contract: contract(&preview)?,
            provider: fingerprint(&root)?,
            session: thread
                .map(|key| session::Session::allocate(&parent, key))
                .transpose()?,
            brief,
            attempts: BTreeMap::new(),
            archived: vec![],
            cursor: None,
            paused: false,
            closed: false,
        };
        let directory = private_dir(&parent.join(&run.id))?;
        private_dir(&directory.join("attempts"))?;
        let journal = Journal::open(&directory, &run.project, &run.id)?;
        let board = Self {
            root,
            directory,
            run,
            journal,
        };
        let _guard = board.journal.coordinator()?;
        board.save(&board.run)?;
        atomic_json(&board.run.pointer(&parent)?, &json!(board.run.id))?;
        drop(lock);
        board.schedule(&anvil, None)
    }

    pub(crate) fn selected_view(root: &Path, repo: &Path) -> Result<Self> {
        let board = Self::selected(root, repo)?.context("Missing run")?;
        ensure!(!board.run.closed, "Run ended");
        Ok(board)
    }

    pub fn current(root: &Path, repo: &Path) -> Result<Option<Self>> {
        let Some(mut board) = Self::selected(root, repo)? else {
            return Ok(None);
        };
        board.journal = Journal::open(&board.directory, &board.run.project, &board.run.id)?;
        Ok(Some(board))
    }

    fn selected(root: &Path, repo: &Path) -> Result<Option<Self>> {
        let parent = parent(root, repo);
        let pointer = session::pointer(&parent, session::thread_key()?.as_deref())?;
        files::refuse_links(&pointer)?;
        if !pointer.try_exists()? {
            if parent.try_exists()? {
                ensure_no_open_run(&parent, repo, &pointer)?;
            }
            return Ok(None);
        }
        let selected = read_json(&pointer)?;
        let board = Self::bound(
            root,
            repo,
            selected.as_str().context("Unknown run pointer")?,
        )?;
        ensure!(
            board.run.pointer(&parent)? == pointer,
            "Run belongs to a different session"
        );
        if board.run.closed {
            ensure_no_open_run(&parent, repo, &pointer)?;
        }
        Ok(Some(board))
    }

    // Detached processes have a clean environment. Use the launcher's pinned run
    // and verify that its own thread still points to it, even while a sibling starts.
    pub(crate) fn bound(root: &Path, repo: &Path, expected: &str) -> Result<Self> {
        let parent = parent(root, repo);
        let directory = parent.join(id(expected)?);
        ensure!(
            directory.is_dir() && directory.join("journal.sqlite3").is_file(),
            "Missing run data. Restore the private registry."
        );
        let run: Run = serde_json::from_value(read_json(&directory.join("run.json"))?)?;
        ensure!(
            run.version == 1
                && run.id == expected
                && run.repo == repo
                && run.identity == identity(repo)?,
            "Unknown run format or different checkout. Restore the original project."
        );
        run.check_binding(&parent)?;
        for path in [root, &parent, &directory] {
            crate::journal::existing_private_dir(path)?;
        }
        // A busy journal must not delay telemetry, Anvil reads or shutdown.
        let journal = Journal::paths(&directory, &run.project, &run.id)?;
        Ok(Self {
            root: root.into(),
            directory,
            run,
            journal,
        })
    }
    fn save(&self, run: &Run) -> Result<()> {
        atomic_json(
            &self.directory.join("run.json"),
            &serde_json::to_value(run)?,
        )
    }
    fn guard(&self) -> Result<Coordinator<'_>> {
        let guard = self.journal.coordinator()?;
        ensure!(
            !self.run.closed
                && read_json(&self.directory.join("run.json"))? == serde_json::to_value(&self.run)?,
            "The run changed or is closed. Refresh status."
        );
        self.run
            .check_binding(&parent(&self.root, &self.run.repo))?;
        Ok(guard)
    }
    pub fn authority(&self) -> Result<Anvil> {
        ensure!(
            fingerprint(&self.root)? == self.run.provider,
            "The pinned runtime changed. Restore the selected settings."
        );
        anvil_with_identity(&self.run)
    }
    fn path(&self, attempt: &str) -> Result<PathBuf> {
        Ok(self
            .directory
            .join("attempts")
            .join(format!("{}.json", id(attempt)?)))
    }
    pub fn record(&self, task: &str) -> Result<Value> {
        let attempt = self.run.attempts.get(task).context("Unknown assignment")?;
        let record = read_json(&self.path(attempt)?)?;
        ensure!(
            attempt_id(&record)? == attempt
                && record["task_id"] == task
                && record["run_id"] == self.run.id,
            "Assignment identity mismatch"
        );
        Ok(record)
    }
    pub fn save_record(&self, record: &Value) -> Result<()> {
        atomic_json(&self.path(attempt_id(record)?)?, record)
    }
    pub fn writer(&self, attempt: &str) -> Result<File> {
        private_lock(&self.path(attempt)?.with_extension("lock"))
    }
    fn try_writer(&self, task: &str) -> Result<Option<File>> {
        let attempt = self.run.attempts.get(task).context("Unknown assignment")?;
        let file = self.writer(attempt)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(error)) => Err(error.into()),
        }
    }

    // The child clears the ticket before it can claim, verify or submit.
    // A consumed ticket is never evidence that replay is safe.
    fn unaccepted_phase(record: &Value) -> Option<&'static str> {
        id(record["ticket"].as_str()?).ok()?;
        match record["phase"].as_str()? {
            "offered" => Some("offered"),
            "verifying" => Some("candidate"),
            "submitting" => Some("verified"),
            _ => None,
        }
    }

    // Under coordinator custody, revoke a late child's ticket while holding
    // the same writer lock that it must acquire before accepting the phase.
    fn recover(&self, task: &str) -> Result<(Value, bool)> {
        let lock = self.try_writer(task)?;
        let mut record = self.record(task)?;
        if lock.is_some()
            && let Some(phase) = Self::unaccepted_phase(&record)
        {
            record["phase"] = json!(phase);
            record
                .as_object_mut()
                .context("Invalid assignment")?
                .remove("ticket");
            self.save_record(&record)?;
        }
        Ok((record, lock.is_none()))
    }

    pub(crate) fn with_session(&self, mut value: Value) -> Value {
        value["session_code"] = json!(
            self.run
                .session
                .as_ref()
                .map_or("local", |session| session.code.as_str())
        );
        value["plans"] = json!(self.run.plans);
        value
    }
    pub fn messages(&self, after: Option<u64>, limit: usize) -> Result<Value> {
        let events = self.journal.events("codex", "codex", after, limit)?;
        Ok(self.with_session(json!({"run_id":self.run.id,"events":events})))
    }
    pub fn ack(&self, seq: u64) -> Result<Value> {
        self.journal.ack("codex", "codex", seq)?;
        Ok(json!({"acknowledged":seq}))
    }
    pub fn post(
        &self,
        name: &str,
        attempt: Option<&str>,
        body: &str,
        request_id: Option<String>,
    ) -> Result<Value> {
        ensure!(name != "codex", "Select an author");
        let _guard = self.guard()?;
        let key = request_id.unwrap_or_else(files::id);
        self.journal.post_to(
            "codex",
            "codex",
            (name, attempt),
            "message",
            body,
            &key,
            None,
        )
    }
    pub fn reply(&self, question: &str, body: &str) -> Result<Value> {
        let _guard = self.guard()?;
        let pending = self
            .journal
            .questions()?
            .into_iter()
            .find(|row| row["id"] == question && row["recipient"] == "codex")
            .context("No matching unanswered coordinator question")?;
        self.journal.post(
            "codex",
            "codex",
            text(&pending, "sender")?,
            "answer",
            body,
            &format!("answer-{question}"),
            Some(question),
        )
    }
    fn questions(&self) -> Result<Vec<Value>> {
        let participants = self.journal.participants()?;
        let active = |key: &Value| participants.iter().any(|worker| worker["attempt"] == *key);
        let mut pending = Vec::new();
        for mut question in self.journal.questions()? {
            if !active(&question["attempt"]) {
                continue;
            }
            if question["recipient"] != "codex" {
                let sent = chrono::DateTime::parse_from_rfc3339(text(&question, "at")?)?;
                let elapsed = chrono::Utc::now().signed_duration_since(sent);
                question["escalated"] =
                    json!(!active(&question["recipient_attempt"]) || elapsed.num_seconds() >= 30);
            }
            pending.push(question);
        }
        Ok(pending)
    }
    pub(crate) fn slot_directory(&self, record: &Value) -> Result<Option<&Path>> {
        let Some(slots) = &self.run.slots else {
            return Ok(None);
        };
        ensure!(
            slots.get(text(record, "name")?).map(String::as_str) == Some(attempt_id(record)?),
            "This attempt no longer owns its author slot"
        );
        Ok(Some(&self.directory))
    }

    fn slot(&self, name: &str) -> Result<Value> {
        let directory = profiles::directory(&self.root, &self.directory, name)?;
        if !directory.join("profile.json").try_exists()? {
            return Ok(Value::Null);
        }
        let snapshot = workers::snapshot(&directory)?;
        ensure!(snapshot["slot"] == true, "Expected a managed author slot");
        Ok(snapshot)
    }

    fn worker_state(&self, record: &Value) -> Result<Value> {
        if record["phase"] != "verifying"
            && let Some(slots) = &self.run.slots
        {
            let name = text(record, "name")?;
            if slots.get(name).map(String::as_str) != record["attempt"].as_str() {
                return Ok(Value::Null);
            }
            let state = self.slot(name)?;
            // An idle process isn't work in progress. Show it separately in the roster.
            if state["status"] == "idle"
                || state["scope"] != record["scope"]
                || (record["session_id"].is_string() && record["session_id"] != state["session_id"])
                || (state["session_id"].is_string()
                    && record["previous_session"] == state["session_id"])
            {
                return Ok(Value::Null);
            }
            return Ok(state);
        }
        let Some(tree) = record["lease"]["worktree_path"].as_str() else {
            return Ok(Value::Null);
        };
        if !Path::new(tree).is_dir() {
            return Ok(Value::Null);
        }
        let key = if record["phase"] == "verifying" {
            text(&record["review"], "profile")?
        } else {
            text(record, "name")?
        };
        let directory = profiles::directory(&self.root, Path::new(tree), key)?;
        if !directory.join("profile.json").try_exists()? {
            return Ok(Value::Null);
        }
        let snapshot = workers::snapshot(&directory)?;
        if record["phase"] == "verifying" {
            // Never display an earlier review as the current one during startup.
            if snapshot["commit"] != record["candidate"]["commit"] || snapshot["running"] != true {
                return Ok(Value::Null);
            }
        } else if snapshot["scope"] != record["scope"] {
            return Ok(Value::Null);
        }
        Ok(snapshot)
    }

    pub fn observation(&self, task: &str) -> Result<(String, Value)> {
        let record = self.record(task)?;
        let phase = text(&record, "phase")?.to_owned();
        let mut state = match phase.as_str() {
            "working" | "waiting" | "parked" | "verifying" => self.worker_state(&record)?,
            "submitting" | "offered" | "claimed" => Value::Null,
            _ if record["receipt"]["session_id"].is_string() => record["receipt"].clone(),
            _ => record.clone(),
        };
        if state.is_null() {
            state = Self::phase_progress(&record);
        } else if state["status"].is_null() {
            state["stage"] = json!(phase);
            state["running"] = json!(false);
        }
        Ok((phase, state))
    }

    fn phase_progress(record: &Value) -> Value {
        let phase = record["phase"].as_str().unwrap_or("unknown");
        let stage = match phase {
            "submitting" => "submit_checks",
            "offered" | "claimed" => "claim",
            "working" if record["timings"]["handoff"].is_array() => "handoff",
            _ => phase,
        };
        // Dispatch time cannot tell us when a later handoff or wait began.
        let started = match phase {
            "offered" | "claimed" | "submitting" | "verifying" => {
                record["phase_started_at_ms"].as_u64()
            }
            _ => None,
        };
        json!({"stage":stage,"stage_elapsed_ms":started.map(|start| files::now_ms().saturating_sub(start))})
    }

    fn activity(&self, record: &Value) -> Result<Value> {
        let snapshot = self.worker_state(record)?;
        if snapshot.is_null() || (record["phase"] == "submitting" && snapshot["running"] != true) {
            return Ok(Self::phase_progress(record));
        }
        let mut activity = json!({"name":snapshot["name"]});
        for key in [
            "status",
            "running",
            "heartbeat_at",
            "stage",
            "stage_elapsed_ms",
            "elapsed_ms",
            "heartbeat_age_ms",
            "model_turns",
            "http_responses",
            "last_activity_at",
            "last_activity",
            "activity_age_ms",
            "delayed",
            "slow_replies",
            "model",
            "session_id",
            "timings",
        ] {
            activity[key] = snapshot[key].clone();
        }
        if snapshot["stage"] == "peer_wait" || snapshot["stage"] == "ask_codex" {
            activity["delayed"] = json!(false);
        }
        Ok(activity)
    }
    pub fn wait(&self, after: Option<u64>, timeout: Duration) -> Result<Value> {
        let started = Instant::now();
        let mut events = self.journal.events("codex", "codex", after, 100)?;
        if events.is_empty() && !self.run.closed {
            let cursor = match after {
                Some(seq) => seq,
                None => self
                    .journal
                    .participants()?
                    .into_iter()
                    .find(|p| p["name"] == "codex")
                    .and_then(|p| p["seen"].as_u64())
                    .context("Invalid coordinator cursor")?,
            };
            let remaining = timeout
                .min(Duration::from_millis(timing::PROGRESS_MS - 300))
                .saturating_sub(started.elapsed());
            events = self.journal.wait("codex", "codex", cursor, remaining)?;
        }
        let mut active = vec![];
        for task in self.run.attempts.keys() {
            let record = self.record(task)?;
            if self.try_writer(task)?.is_none() {
                active.push(json!({"task_id":task,"phase":record["phase"],"activity":self.activity(&record)?}));
            }
        }
        Ok(
            json!({"events":events,"active":active,"questions":self.questions()?,"heartbeat_ms":files::now_ms(),
            "wait_ms":started.elapsed().as_millis(),"run_id":self.run.id}),
        )
    }

    pub fn pause(&self) -> Result<Value> {
        let _guard = self.guard()?;
        let mut next = self.run.clone();
        next.paused = true;
        self.save(&next)?;
        Ok(json!({"paused":true,"run_id":next.id}))
    }
    pub fn advance(&self, retry: Option<(String, bool, Option<String>)>) -> Result<Value> {
        let _guard = self.guard()?;
        ensure!(
            retry.is_none() || !self.run.paused,
            "Resume this paused run first"
        );
        self.schedule(&self.authority()?, retry)
    }

    fn retire(&self, record: &Value) -> Result<()> {
        let attempt = attempt_id(record)?;
        if self
            .journal
            .participants()?
            .iter()
            .any(|p| p["attempt"] == attempt)
        {
            self.journal.retire(text(record, "name")?, attempt)?;
        }
        Ok(())
    }

    pub fn close(&self) -> Result<Value> {
        if self.run.closed {
            return Ok(json!({"closed":true,"run_id":self.run.id}));
        }
        let _guard = self.guard()?;
        let anvil = anvil_with_identity(&self.run)?;
        for task in self.run.attempts.keys() {
            let (record, writing) = self.recover(task)?;
            ensure!(
                !writing && self.activity(&record)?["running"] != true,
                "A worker is still active for {task}. Preserve the run."
            );
            let live = anvil.show(task)?;
            let claim = &live["active_claim"];
            ensure!(
                claim.is_null()
                    || (claim["session_id"] != record["attempt"]
                        && claim["claim_id"] != record["lease"]["claim"]["claim_id"]),
                "Reconcile the open claim for {task} in Anvil before closing"
            );
        }
        if let Some(slots) = &self.run.slots {
            for name in slots.keys() {
                workers::close_slot(&self.root, &self.directory, name)?;
            }
        }
        for task in self.run.attempts.keys() {
            self.retire(&self.record(task)?)?;
        }
        let mut next = self.run.clone();
        next.closed = true;
        self.save(&next)?;
        Ok(json!({"closed":true,"run_id":next.id}))
    }

    fn schedule(
        &self,
        anvil: &Anvil,
        retry: Option<(String, bool, Option<String>)>,
    ) -> Result<Value> {
        let mut next = self.run.clone();
        next.paused = false;
        let mut busy = BTreeSet::new();
        let mut occupied = vec![];
        let mut refused = vec![];
        let mut queue = vec![];
        let mut holds = vec![];
        let mut settled = vec![];
        for task in self.run.attempts.keys() {
            let (mut record, writing) = self.recover(task)?;
            let phase = text(&record, "phase")?.to_owned();
            let name = text(&record, "name")?.to_owned();
            let target = retry.as_ref().filter(|(id, _, _)| id == task);
            if writing {
                ensure!(
                    target.is_none(),
                    "The previous phase is still saving its handoff"
                );
                occupied.push(task.clone());
                busy.insert(name);
                continue;
            }
            if matches!(phase.as_str(), "done" | "refused" | "declined") {
                ensure!(
                    target.is_none(),
                    "Choose an assignment pending correction or review"
                );
                if phase == "refused" {
                    refused.push(task.clone());
                    record["phase"] = json!("declined");
                }
                settled.push(record);
                continue;
            }
            occupied.push(task.clone());
            ensure!(busy.insert(name), "Duplicate active worker");
            // A saved offer without a ticket has no authorized child.
            if phase == "offered" && record.get("ticket").is_none() && retry.is_none() {
                queue.push((record, "offered"));
                continue;
            }
            let held = record
                .get("lease")
                .is_some_and(|lease| anvil.current(lease).is_ok());
            if !held || self.activity(&record)?["running"] == true {
                ensure!(
                    target.is_none(),
                    "Reconcile this assignment in Anvil before retrying"
                );
                holds.push(task.clone());
                continue;
            }
            if let Some((_, review, feedback)) = target {
                if *review {
                    ensure!(
                        phase == "review_blocked",
                        "Only a blocked review can be repeated"
                    );
                    record["error"] = Value::Null;
                    if let Some(previous) = record["receipt"].get("timings").cloned() {
                        let previous_reviews = record
                            .as_object_mut()
                            .context("Invalid assignment")?
                            .entry("review_timings")
                            .or_insert_with(|| json!([]));
                        previous_reviews
                            .as_array_mut()
                            .context("Invalid review history")?
                            .push(previous);
                    }
                    record["receipt"] = Value::Null;
                    queue.push((record, "verifying"));
                } else {
                    ensure!(
                        phase == "changes_required",
                        "Wait for a verdict requesting changes"
                    );
                    let reason = feedback
                        .as_deref()
                        .unwrap_or(text(&record["receipt"], "summary")?);
                    ensure!(
                        !reason.trim().is_empty() && reason.chars().count() <= 4000,
                        "Provide concise correction feedback"
                    );
                    let mut draft = self.offer(&record["offer"], text(&record, "name")?)?;
                    draft["feedback"] = json!(reason);
                    draft["previous_head"] = record["candidate"]["commit"].clone();
                    draft["lease"] = record["lease"].clone();
                    settled.push(record);
                    queue.push((draft, "offered"));
                }
            } else if retry.is_none() {
                match phase.as_str() {
                    "candidate" => queue.push((record, "verifying")),
                    "verified" => queue.push((record, "submitting")),
                    _ => holds.push(task.clone()),
                }
            }
        }
        if let Some((task, _, _)) = &retry {
            ensure!(
                self.run.attempts.contains_key(task) && queue.len() == 1,
                "Select one active task in this run"
            );
        }

        let mut view = scheduler::schedule(
            anvil,
            &next.plans,
            next.jobs,
            &occupied,
            &refused,
            next.cursor.as_deref(),
        )?;
        ensure!(
            contract(&view)? == next.contract,
            "Plan or task definition changed. Reconcile before starting another run."
        );
        if retry.is_none() {
            // Skip a busy explicitly named worker and immediately offer the
            // vacant slot to another eligible task, including another plan.
            let mut explicit = BTreeSet::new();
            for entry in next
                .brief
                .as_object()
                .context("Missing worker brief")?
                .values()
            {
                if let Some(name) = entry["name"].as_str() {
                    explicit.insert(name.to_owned());
                }
            }
            loop {
                let mut unavailable = false;
                for offer in view["offers"].as_array().context("Missing offers")? {
                    let task = text(offer, "task_id")?;
                    let assigned = &next.brief[task]["name"];
                    let name = if let Some(name) = assigned.as_str() {
                        if busy.contains(name) {
                            refused.push(task.to_string());
                            unavailable = true;
                            break;
                        }
                        name.to_string()
                    } else {
                        dispatch::auto_name(&self.root, &busy.union(&explicit).cloned().collect())?
                    };
                    busy.insert(name.clone());
                    occupied.push(task.to_owned());
                    next.cursor = Some(text(offer, "prd_id")?.into());
                    queue.push((self.offer(offer, &name)?, "offered"));
                }
                if !unavailable {
                    break;
                }
                view = scheduler::schedule(
                    anvil,
                    &next.plans,
                    next.jobs,
                    &occupied,
                    &refused,
                    next.cursor.as_deref(),
                )?;
                ensure!(
                    contract(&view)? == next.contract,
                    "Plan changed during dispatch"
                );
            }
        }
        if let Some(slots) = &next.slots {
            // Each busy name reserves one capacity unit, including offers whose
            // children have not started. Spare capacity alone can stay warm.
            let mut spare = next.jobs.saturating_sub(busy.len());
            for name in slots.keys().filter(|name| !busy.contains(*name)) {
                let state = self.slot(name)?;
                if state["running"] != true {
                    continue;
                }
                ensure!(
                    state["status"] == "idle",
                    "Reconcile active author {name} before dispatch"
                );
                if spare == 0 {
                    workers::close_idle(&self.root, &self.directory, name, &state)?;
                } else {
                    spare -= 1;
                }
            }
        }
        for record in settled {
            self.retire(&record)?;
            if record["phase"] == "declined" {
                self.save_record(&record)?;
            }
        }
        // Save all assignments before exposing names. Repeating a partially
        // published batch is safe until a dispatch ticket has been issued.
        for (entry, stage) in &queue {
            if *stage == "offered" {
                let task = text(entry, "task_id")?;
                let attempt = attempt_id(entry)?;
                if let Some(slots) = &mut next.slots {
                    slots.insert(text(entry, "name")?.to_owned(), attempt.to_owned());
                }
                self.save_record(entry)?;
                if let Some(previous) = next.attempts.insert(task.to_owned(), attempt.to_owned())
                    && previous != attempt
                {
                    next.archived.push(previous);
                }
            }
        }
        self.save(&next)?;
        for (entry, stage) in &queue {
            if *stage == "offered" {
                self.journal.set_binding(
                    text(entry, "name")?,
                    text(entry, "task_id")?,
                    attempt_id(entry)?,
                    entry["offer"]["revision"]
                        .as_u64()
                        .context("Missing task revision")?,
                )?;
            }
        }
        let mut launched = vec![];
        for (mut record, stage) in queue {
            let task = text(&record, "task_id")?.to_owned();
            dispatch::launch(self, &mut record, stage)?;
            launched.push(json!({"task_id":task,"name":record["name"],"attempt":record["attempt"],"phase":stage}));
        }
        Ok(self.with_session(json!({"run_id":next.id,"more":next.slots.is_some(),"paused":false,"dispatched":launched,"held":holds,"skipped":refused})))
    }

    fn offer(&self, offer: &Value, name: &str) -> Result<Value> {
        let task = text(offer, "task_id")?;
        let mut record = self.run.brief[task].clone();
        if record["name"].is_null() {
            let roles = profiles::roles(&self.root)?;
            record["options_role"] = json!(files::digest(&serde_json::to_vec(&roles[name])?));
        }
        record["name"] = json!(name);
        record["task_id"] = json!(task);
        record["offer"] = offer.clone();
        record["run_id"] = json!(self.run.id);
        record["attempt"] = json!(files::id());
        record["phase"] = json!("offered");
        Ok(record)
    }

    // Entry-to-ack times are useful during a run. Only the external installation
    // trial can also include process creation, loader and first invocation time.
    pub fn record_reply(&self, stage: &str, elapsed: Duration) -> Result<()> {
        let mut log = private_lock(&self.directory.join("replies.jsonl"))?;
        log.lock()?;
        log.seek(SeekFrom::End(0))?;
        writeln!(log, "{}", json!([stage, elapsed.as_secs_f64() * 1000.0]))?;
        Ok(())
    }

    fn handler_summary(&self) -> Result<Value> {
        let path = self.directory.join("replies.jsonl");
        let mut replies = BTreeMap::<String, Vec<f64>>::new();
        if path.try_exists()? {
            let log = private_lock(&path)?;
            log.lock_shared()?;
            for line in BufReader::new(log).lines() {
                let (stage, elapsed): (String, f64) =
                    serde_json::from_str(&line?).context("Invalid reply timing")?;
                replies.entry(stage).or_default().push(elapsed);
            }
        }
        let mut summary = json!({});
        for (key, samples) in replies {
            summary[key] = timing::summary(&samples);
        }
        Ok(summary)
    }

    fn roster(&self) -> Result<Value> {
        let mut entries = json!({});
        if let Some(slots) = &self.run.slots {
            for (name, attempt) in slots {
                let record = read_json(&self.path(attempt)?)?;
                ensure!(
                    record["name"] == *name
                        && record["attempt"] == *attempt
                        && record["run_id"] == self.run.id,
                    "Slot identity mismatch"
                );
                let state = self.slot(name)?;
                let reason = match state["reason"].as_str() {
                    Some(reason @ ("idle_timeout" | "explicit_close" | "cancelled")) => {
                        Some(reason)
                    }
                    _ => record["start_reason"].as_str(),
                };
                let mut entry = json!({
                    "task_id":record["task_id"],"attempt":attempt,"phase":record["phase"],
                    "running":state["running"] == true, "status":state["status"].as_str().unwrap_or("reserved"),
                    "reason":reason,
                    "idle_until":if state["status"]=="idle" {state["idle_until"].clone()} else {Value::Null}
                });
                if state["scope"] == record["scope"]
                    && state["session_id"] != record["previous_session"]
                {
                    for key in [
                        "stage",
                        "session_id",
                        "sandbox_pid",
                        "controller_pid",
                        "process_reused",
                        "timings",
                        "last_activity_at",
                    ] {
                        entry[key] = state[key].clone();
                    }
                }
                entries[name] = entry;
            }
        }
        Ok(entries)
    }

    pub fn status(&self) -> Result<Value> {
        let anvil = anvil_with_identity(&self.run)?;
        // A worker publishes completion after Anvil confirms it. Read in the
        // reverse order so a new completion cannot precede an old claim.
        let mut attempts = BTreeMap::new();
        for task in self.run.attempts.keys() {
            let lock = self.try_writer(task)?;
            attempts.insert(task.as_str(), (self.record(task)?, lock.is_none()));
        }
        let view = scheduler::schedule(
            &anvil,
            &self.run.plans,
            self.run.jobs,
            &[],
            &[],
            self.run.cursor.as_deref(),
        )?;
        let current = contract(&view)? == self.run.contract;
        let base = text(&view, "base")?;
        let mut rows = vec![];
        let mut timings = vec![];
        for attempt in &self.run.archived {
            let previous = read_json(&self.path(attempt)?)?;
            ensure!(
                previous["run_id"] == self.run.id && previous["attempt"] == *attempt,
                "Archived attempt identity mismatch"
            );
            record_timings(&previous, &mut timings);
        }
        for task in tasks(&view)? {
            let key = text(task, "task_id")?;
            let mut row = json!({"task_id":key,"owner":task["holder"],"status":task["status"],
                "claim_id":task["active_claim_id"],"phase":task["status"],"next_step":task["next_step"],
                "blockers":task["blockers"],"integrated":false});
            if let Some((record, working)) = attempts.remove(key) {
                let phase = text(&record, "phase")?;
                let activity = self.activity(&record)?;
                for field in ["name", "attempt", "phase", "model", "session_id", "error"] {
                    row[field] = record[field].clone();
                }
                row["writer"] = json!(working);
                if self.run.slots.is_some() {
                    for field in [
                        "process_reused",
                        "start_reason",
                        "sandbox_pid",
                        "controller_pid",
                    ] {
                        row[field] = record[field].clone();
                    }
                }
                row["commit"] = record["candidate"]["commit"].clone();
                row["verdict"] = record["receipt"]["verdict"].clone();
                row["verifier"] = record["receipt"]["session_id"].clone();
                row["summary"] = record["receipt"]["summary"].clone();
                row["submitted"] = json!(record["submission"]["commit"].is_string());
                let claim = &record["lease"]["claim"];
                let lost = !claim.is_null()
                    && task["status"] != "done"
                    && (task["active_claim_id"] != claim["claim_id"]
                        || task["holder"] != record["name"]
                        || claim["lease_expires_at"]
                            .as_str()
                            .and_then(|date| chrono::DateTime::parse_from_rfc3339(date).ok())
                            .is_none_or(|expiry| expiry <= chrono::Utc::now()))
                    && anvil.current(&record["lease"]).is_err();
                let unconfirmed = phase == "done" && task["status"] != "done";
                row["next_step"] = json!(if !lost
                    && !working
                    && (Self::unaccepted_phase(&record).is_some()
                        || (phase == "offered" && record.get("ticket").is_none()))
                {
                    "resume"
                } else if lost
                    || unconfirmed
                    || (!working
                        && matches!(
                            phase,
                            "offered"
                                | "claimed"
                                | "working"
                                | "waiting"
                                | "parked"
                                | "submitting"
                                | "verifying"
                        ))
                {
                    row["phase"] = json!("reconcile");
                    "reconcile"
                } else if working && !matches!(phase, "waiting" | "parked") {
                    "wait"
                } else {
                    match phase {
                        "verified" | "candidate" | "refused" | "declined" => "resume",
                        "waiting" => "reply",
                        "parked" => "post",
                        "changes_required" => "retry",
                        "review_blocked" => "reverify",
                        "done" => "integrate",
                        _ => "reconcile",
                    }
                });
                record_timings(&record, &mut timings);
                if working {
                    if (phase == "verifying" && record["receipt"].is_null())
                        || (record["timings"].is_null()
                            && matches!(phase, "working" | "waiting" | "parked"))
                    {
                        timings.push(activity["timings"].clone());
                    }
                    row["activity"] = activity;
                }
            }
            if task["status"] == "done" {
                let checked = anvil.show(key)?;
                if let Some(commit) = checked["checked_commit"].as_str() {
                    let integrated = scheduler::contains(&self.run.repo, base, commit);
                    row["integrated"] = json!(integrated);
                    row["commit"] = json!(commit);
                    row["next_step"] = json!(if integrated { "complete" } else { "integrate" });
                }
            }
            rows.push(row);
        }
        let mut measured = timing::report(&[], &timings);
        measured["cli"] = json!({"measurement":"external release trial"});
        measured["handler_ms"] = self.handler_summary()?;
        Ok(self.with_session(json!({"run_id":self.run.id,"paused":self.run.paused,"closed":self.run.closed,
            "more":self.run.slots.is_some(),"slots":self.roster()?,
            "jobs":self.run.jobs,"current":current,"base":base,"tasks":rows,"questions":self.questions()?,
            "timing":measured})))
    }
}

fn anvil_with_identity(run: &Run) -> Result<Anvil> {
    let anvil = Anvil::new(&run.repo)?;
    ensure!(
        anvil.project == run.project && anvil.state == run.state,
        "Anvil selected a different workspace. Restore the original state path."
    );
    Ok(anvil)
}

fn record_timings(record: &Value, sessions: &mut Vec<Value>) {
    sessions.push(record["timings"].clone());
    sessions.push(record["receipt"]["timings"].clone());
    if let Some(reviews) = record["review_timings"].as_array() {
        sessions.extend(reviews.iter().cloned());
    }
    if let Some(ms) = record["submission_ms"].as_f64() {
        sessions.push(json!({"submit_checks":[ms]}));
    }
}

#[test]
fn saving_a_retained_result_is_not_process_startup() {
    let mut record = json!({"phase":"working","phase_started_at_ms":1,"timings":{"handoff":[8.0]}});
    let saving = Board::phase_progress(&record);
    assert_eq!(saving["stage"], "handoff");
    assert!(saving["stage_elapsed_ms"].is_null());
    record["phase"] = json!("candidate");
    let candidate = Board::phase_progress(&record);
    assert_eq!(candidate["stage"], "candidate");
    assert!(candidate["stage_elapsed_ms"].is_null());
}
