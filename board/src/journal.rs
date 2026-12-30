//! Private conversations for one project run. Anvil owns task state.
use crate::{files, timing};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    fs::{self, File, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process, thread,
    time::{Duration, Instant},
};

const SCHEMA: &str = "
CREATE TABLE meta (version INTEGER, project TEXT, run_id TEXT);
CREATE TABLE participants (
    attempt TEXT PRIMARY KEY, name TEXT NOT NULL, task TEXT NOT NULL,
    revision INTEGER NOT NULL, active INTEGER DEFAULT 1, seen INTEGER DEFAULT 0
);
CREATE UNIQUE INDEX live_names ON participants(name) WHERE active=1;
CREATE TABLE events (
    seq INTEGER PRIMARY KEY, id TEXT UNIQUE NOT NULL,
    sender TEXT NOT NULL, attempt TEXT NOT NULL REFERENCES participants,
    task TEXT NOT NULL, revision INTEGER NOT NULL,
    recipient TEXT NOT NULL, recipient_attempt TEXT NOT NULL REFERENCES participants,
    kind TEXT NOT NULL, body TEXT NOT NULL, request_id TEXT UNIQUE NOT NULL,
    reply_to TEXT UNIQUE REFERENCES events(id), at TEXT DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);
INSERT INTO participants(attempt,name,task,revision) VALUES ('codex','codex','coordinator',0);
";

pub struct Journal {
    database: PathBuf,
    lock: PathBuf,
    project: String,
    run_id: String,
    owner: Cell<Option<u32>>,
}

#[must_use = "keep the coordinator guard alive for the entire dispatch"]
pub struct Coordinator<'a> {
    owner: &'a Cell<Option<u32>>,
    _lock: File,
}

impl Drop for Coordinator<'_> {
    fn drop(&mut self) {
        // A forked child must not release its parent's lock; close remains the fallback.
        if self.owner.get() == Some(process::id()) {
            let _ = self._lock.unlock();
        }
        self.owner.set(None);
    }
}

enum Access {
    Initialize,
    Write,
    Read,
    Viewer,
}

fn text(value: &str, limit: usize) -> Result<()> {
    ensure!(
        !value.trim().is_empty() && !value.contains('\0') && value.chars().count() <= limit,
        "Expected bounded nonempty text"
    );
    Ok(())
}

fn qualified_task(value: &str) -> bool {
    let Some((plan, number)) = value.split_once(":T") else {
        return false;
    };
    if !plan.starts_with(|c: char| c.is_ascii_alphanumeric())
        || !plan
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return false;
    }
    let mut parts = number.split('.');
    let Some(main) = parts.next() else {
        return false;
    };
    (3..=9).contains(&main.len())
        && main.bytes().all(|b| b.is_ascii_digit())
        && parts.enumerate().all(|(depth, part)| {
            depth < 4 && (1..=4).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit())
        })
}

fn participant(row: &Row<'_>) -> rusqlite::Result<Value> {
    Ok(json!({
        "attempt": row.get::<_, String>("attempt")?,
        "name": row.get::<_, String>("name")?,
        "task": row.get::<_, String>("task")?,
        "revision": row.get::<_, i64>("revision")?,
        "active": row.get::<_, i64>("active")?,
        "seen": row.get::<_, i64>("seen")?,
    }))
}

fn event(row: &Row<'_>) -> rusqlite::Result<Value> {
    let kind = row.get::<_, String>("kind")?;
    let mut event = json!({
        "seq": row.get::<_, i64>("seq")?,
        "id": row.get::<_, String>("id")?,
        "sender": row.get::<_, String>("sender")?,
        "attempt": row.get::<_, String>("attempt")?,
        "task": row.get::<_, String>("task")?,
        "revision": row.get::<_, i64>("revision")?,
        "recipient": row.get::<_, String>("recipient")?,
        "recipient_attempt": row.get::<_, String>("recipient_attempt")?,
        "kind": kind.strip_prefix("queued:").unwrap_or(&kind),
        "body": row.get::<_, String>("body")?,
        "request_id": row.get::<_, String>("request_id")?,
        "reply_to": row.get::<_, Option<String>>("reply_to")?,
        "at": row.get::<_, String>("at")?,
    });
    if kind.starts_with("queued:") {
        event["queued_for_codex"] = json!(true);
        event["original_recipient"] = event["recipient"].take();
        event["original_attempt"] = event["recipient_attempt"].take();
        event["recipient"] = json!("codex");
        event["recipient_attempt"] = json!("codex");
    }
    Ok(event)
}

fn binding(db: &Connection, name: &str, attempt: Option<&str>) -> Result<Value> {
    text(name, 200)?;
    let row = db
        .query_one(
            "SELECT * FROM participants WHERE active=1 AND name=?",
            [name],
            participant,
        )
        .optional()?
        .context("Unknown or inactive participant")?;
    if let Some(attempt) = attempt {
        text(attempt, 200)?;
        ensure!(row["attempt"] == attempt, "Stale participant");
    }
    Ok(row)
}

fn destination(db: &Connection, name: &str, attempt: Option<&str>) -> Result<Value> {
    text(name, 200)?;
    if let Some(attempt) = attempt {
        text(attempt, 64)?;
    }
    let mut query = db.prepare(
        "SELECT * FROM participants WHERE name=?1 AND (?2 IS NULL OR attempt=?2) LIMIT 2",
    )?;
    let mut matches = query.query_map(params![name, attempt], participant)?;
    let target = matches.next().context("Unknown worker or attempt")??;
    ensure!(
        matches.next().transpose()?.is_none(),
        "Name reassigned. Read status and specify the recipient attempt."
    );
    Ok(target)
}

fn handed_off(db: &Connection, attempt: &str) -> Result<bool> {
    Ok(db
        .prepare("SELECT 1 FROM events WHERE attempt=? AND recipient='codex' AND kind='handoff'")?
        .exists([attempt])?)
}

pub(crate) fn existing_private_dir(path: &Path) -> Result<()> {
    files::refuse_links(path)?;
    let info = path
        .symlink_metadata()
        .context("Missing journal directory")?;
    ensure!(
        info.is_dir() && info.mode() & 0o777 == 0o700 && info.uid() == unsafe { libc::geteuid() },
        "Expected an owner-private journal directory"
    );
    Ok(())
}

pub(crate) fn attempt_label(attempt: &str) -> String {
    if attempt == "codex" {
        "codex".to_owned()
    } else {
        files::digest(attempt.as_bytes())[..8].to_owned()
    }
}

fn viewer_row(row: &Row<'_>) -> rusqlite::Result<Value> {
    let event = event(row)?;
    Ok(json!({
        "seq":event["seq"], "at":event["at"], "sender":event["sender"], "recipient":event["recipient"],
        "task":event["task"], "kind":event["kind"], "body":event["body"],
        "sender_attempt":attempt_label(event["attempt"].as_str().unwrap()),
        "recipient_attempt":attempt_label(event["recipient_attempt"].as_str().unwrap()),
        "queued_for_codex":event["queued_for_codex"] == true,
        "original_recipient":event["original_recipient"],
        "original_attempt":event["original_attempt"].as_str().map(attempt_label),
        "reply_seq":row.get::<_,Option<i64>>("reply_seq")?,
    }))
}

const VIEWER_SELECT: &str =
    "SELECT e.*, r.seq AS reply_seq FROM events e LEFT JOIN events r ON r.id=e.reply_to";
const VIEWER_PENDING: &str = "e.kind='question' AND NOT EXISTS
                (SELECT 1 FROM events a WHERE a.reply_to=e.id) AND EXISTS
                (SELECT 1 FROM participants p WHERE p.attempt=e.attempt AND p.active=1)";

// Reserve space in the 1 MiB viewer sample for field names, counts and freshness.
const VIEWER_ARRAY_BYTES: usize = 1024 * 1024 - 256;

impl Journal {
    pub(crate) fn paths(directory: &Path, project: &str, run_id: &str) -> Result<Self> {
        text(project, 200)?;
        text(run_id, 200)?;
        Ok(Self {
            database: directory.join("journal.sqlite3"),
            lock: directory.join("coordinator.lock"),
            project: project.into(),
            run_id: run_id.into(),
            owner: Cell::new(None),
        })
    }

    pub fn open(directory: &Path, project: &str, run_id: &str) -> Result<Self> {
        let journal = Self::paths(directory, project, run_id)?;
        files::private_dir(directory)?;
        files::private_lock(&journal.lock)?;
        // Create exclusively: opening and closing another fd on an existing SQLite
        // inode can release the process's POSIX locks during a concurrent write.
        if let Err(error) = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&journal.database)
            && error.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(error.into());
        }
        journal.access("journal_open", Access::Initialize, |_| Ok(()))?;
        Ok(journal)
    }

    fn access<T>(
        &self,
        stage: &str,
        access: Access,
        operation: impl FnOnce(&Connection) -> Result<T>,
    ) -> Result<T> {
        let start = Instant::now();
        let result = (|| -> Result<T> {
            let metadata = fs::symlink_metadata(&self.database)?;
            let parent = self
                .database
                .parent()
                .context("Missing journal directory")?;
            if matches!(access, Access::Viewer) {
                existing_private_dir(parent)?;
            } else {
                files::private_dir(parent)?;
            }
            ensure!(
                metadata.is_file()
                    && metadata.nlink() == 1
                    && metadata.mode() & 0o777 == 0o600
                    && metadata.uid() == parent.symlink_metadata()?.uid(),
                "Expected a private journal"
            );
            let flags = if matches!(access, Access::Viewer) {
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW
            } else {
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW
            };
            let mut connection = Connection::open_with_flags(&self.database, flags)?;
            if matches!(access, Access::Viewer) {
                connection.busy_timeout(Duration::from_millis(100))?;
                connection.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF")?;
            } else {
                connection.execute_batch("PRAGMA foreign_keys=ON; PRAGMA trusted_schema=OFF")?;
            }
            let db = connection.transaction_with_behavior(match access {
                Access::Read | Access::Viewer => TransactionBehavior::Deferred,
                _ => TransactionBehavior::Immediate,
            })?;
            let identity = [&self.project, &self.run_id];
            if matches!(access, Access::Initialize)
                && metadata.len() == 0
                && !db.prepare("SELECT 1 FROM sqlite_master")?.exists([])?
            {
                db.execute_batch(SCHEMA)?;
                db.execute("INSERT INTO meta VALUES(1,?,?)", identity)?;
            }
            ensure!(
                db.query_one(
                    "SELECT version=1 AND project=? AND run_id=? FROM meta",
                    identity,
                    |row| row.get::<_, bool>(0)
                )?,
                "Unexpected journal format, project or run"
            );
            let result = operation(&db)?;
            db.commit()?;
            Ok(result)
        })();
        timing::flag_slow(stage, start.elapsed());
        if let Err(error) = &result
            && let Some(sql) = error.downcast_ref::<rusqlite::Error>()
        {
            if sql.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation) {
                bail!("Duplicate attempt, active name or reply");
            }
            bail!("Cannot use this journal. Preserve it for recovery.");
        }
        result
    }

    pub fn coordinator(&self) -> Result<Coordinator<'_>> {
        let lock = files::private_lock(&self.lock)?;
        lock.try_lock().context("Coordinator lock already held")?;
        self.owner.set(Some(process::id()));
        Ok(Coordinator {
            owner: &self.owner,
            _lock: lock,
        })
    }

    fn owns_lock(&self) -> bool {
        self.owner.get() == Some(process::id())
    }

    fn custody(&self, name: &str) -> Result<Option<Coordinator<'_>>> {
        (name == "codex" && !self.owns_lock())
            .then(|| self.coordinator())
            .transpose()
    }

    pub fn set_binding(&self, name: &str, task: &str, attempt: &str, revision: u64) -> Result<()> {
        ensure!(self.owns_lock(), "Acquire coordinator custody first");
        for value in [name, task, attempt] {
            text(value, 200)?;
        }
        ensure!(
            qualified_task(task)
                && (1..=i64::MAX as u64).contains(&revision)
                && name != "codex"
                && attempt != "codex",
            "Expected a qualified task, revision and worker identity"
        );
        self.access("journal_bind", Access::Write, |db| {
            db.execute("INSERT INTO participants(name,task,attempt,revision)
                SELECT ?1,?2,?3,?4 WHERE NOT EXISTS (
                    SELECT 1 FROM participants WHERE active=1 AND name=?1 AND task=?2 AND attempt=?3 AND revision=?4)",
                params![name, task, attempt, revision as i64])?;
            Ok(())
        })
    }

    pub fn retire(&self, name: &str, attempt: &str) -> Result<()> {
        ensure!(self.owns_lock(), "Acquire coordinator custody first");
        ensure!(name != "codex", "Cannot retire the coordinator");
        self.access("journal_retire", Access::Write, |db| {
            binding(db, name, Some(attempt))?;
            db.execute(
                "UPDATE participants SET active=0 WHERE attempt=?",
                [attempt],
            )?;
            Ok(())
        })
    }

    pub fn participants(&self) -> Result<Vec<Value>> {
        self.access("journal_participants", Access::Read, |db| {
            Ok(db
                .prepare("SELECT * FROM participants WHERE active=1")?
                .query_map([], participant)?
                .collect::<rusqlite::Result<_>>()?)
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn post(
        &self,
        sender: &str,
        attempt: &str,
        to: &str,
        kind: &str,
        body: &str,
        request_id: &str,
        reply_to: Option<&str>,
    ) -> Result<Value> {
        self.post_to(
            sender,
            attempt,
            (to, None),
            kind,
            body,
            request_id,
            reply_to,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn post_to(
        &self,
        sender: &str,
        attempt: &str,
        (to, target_attempt): (&str, Option<&str>),
        kind: &str,
        body: &str,
        request_id: &str,
        reply_to: Option<&str>,
    ) -> Result<Value> {
        ensure!(
            matches!(
                kind,
                "progress"
                    | "message"
                    | "question"
                    | "answer"
                    | "handoff"
                    | "decision"
                    | "blocked"
                    | "verification"
                    | "system"
            ),
            "Invalid message kind"
        );
        ensure!(
            (kind == "answer") == reply_to.is_some(),
            "Use a question ID only for answers"
        );
        text(body, 4000)?;
        text(request_id, 200)?;
        if let Some(question) = reply_to {
            text(question, 200)?;
        }
        let _guard = self.custody(sender)?;
        self.access("journal_post", Access::Write, |db| {
            let source = binding(db, sender, Some(attempt))?;
            // An answer identifies its recipient through the original question.
            let question_author: Option<String> = if let Some(question) = reply_to {
                Some(db.query_row(
                    "SELECT attempt FROM events WHERE id=? AND kind='question' AND recipient_attempt=?",
                    [question, attempt],
                    |row| row.get(0),
                ).optional()?.context("Question missing or addressed to a different attempt")?)
            } else {
                None
            };
            let target = destination(db, to, target_attempt.or(question_author.as_deref()))?;
            let recipient = target["attempt"].as_str().context("Invalid recipient")?;
            ensure!(
                question_author.as_deref().is_none_or(|author| author == recipient),
                "Answer belongs to a different attempt"
            );
            if let Some(original) = db.query_one(
                "SELECT * FROM events WHERE request_id=?", [request_id], event
            ).optional()? {
                ensure!(
                    original["sender"] == sender && original["attempt"] == attempt
                        && original.get("original_recipient").unwrap_or(&original["recipient"]) == to
                        && original.get("original_attempt").unwrap_or(&original["recipient_attempt"]) == recipient
                        && original["kind"] == kind && original["body"] == body
                        && original["reply_to"].as_str() == reply_to,
                    "Request does not match the original post"
                );
                return Ok(original);
            }
            ensure!(
                to == "codex" || sender == "codex" || !handed_off(db, attempt)?,
                "The sender has already handed off"
            );
            // Resolve the destination in this write transaction. The queue marker
            // keeps the original address and requires no schema change on resume.
            let queue = to != "codex" && (target["active"] != 1 || handed_off(db, recipient)?);
            ensure!(!(queue && sender == "codex" && kind == "answer"), "Question is no longer active");
            let stored_kind = if queue { format!("queued:{kind}") } else { kind.to_owned() };
            let participant = if sender == "codex" { &target } else { &source };
            Ok(db.query_one("INSERT INTO events(id,task,revision,sender,attempt,recipient,
                recipient_attempt,kind,body,request_id,reply_to) VALUES(?,?,?,?,?,?,?,?,?,?,?) RETURNING *",
                params![files::id(), participant["task"].as_str(), participant["revision"].as_i64(),
                    sender, attempt, to, recipient, stored_kind, body, request_id, reply_to], event)?)
        })
    }

    pub fn observe(directory: &Path, project: &str, run_id: &str) -> Result<Value> {
        Self::paths(directory, project, run_id)?.viewer_events()
    }

    pub fn viewer_events(&self) -> Result<Value> {
        self.access("journal_viewer", Access::Viewer, |db| {
            let pending = db
                .prepare(&format!(
                    "SELECT * FROM ({VIEWER_SELECT} WHERE {VIEWER_PENDING} ORDER BY e.seq DESC LIMIT 20) ORDER BY seq"
                ))?
                .query_map([], viewer_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let pending_count: i64 = db.query_row(
                &format!("SELECT count(*) FROM events e WHERE {VIEWER_PENDING}"),
                [],
                |row| row.get(0),
            )?;
            let total: i64 = db.query_row("SELECT count(*) FROM events", [], |row| row.get(0))?;
            // Keep pending decisions intact, then take the newest complete messages that fit.
            let mut remaining = VIEWER_ARRAY_BYTES.saturating_sub(serde_json::to_vec(&pending)?.len());
            let mut recent = db.prepare(&format!("{VIEWER_SELECT} ORDER BY e.seq DESC LIMIT 100"))?;
            let mut rows = Vec::new();
            for row in recent.query_map([], viewer_row)? {
                let row = row?;
                let bytes = serde_json::to_vec(&row)?.len() + 1; // Include a separator.
                if bytes > remaining {
                    break;
                }
                remaining -= bytes;
                rows.push(row);
            }
            rows.reverse();
            Ok(json!({
                "rows": rows,
                "omitted": total.saturating_sub(rows.len() as i64),
                "pending": pending,
                "pending_count": pending_count,
            }))
        })
    }

    pub fn questions(&self) -> Result<Vec<Value>> {
        self.access("journal_questions", Access::Read, |db| {
            Ok(db
                .prepare(
                    "SELECT * FROM events q WHERE kind='question' AND NOT EXISTS
                (SELECT 1 FROM events a WHERE a.reply_to=q.id) ORDER BY seq",
                )?
                .query_map([], event)?
                .collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn events(
        &self,
        name: &str,
        attempt: &str,
        after: Option<u64>,
        limit: usize,
    ) -> Result<Vec<Value>> {
        ensure!(
            after.is_none_or(|seq| seq <= i64::MAX as u64) && (1..=1000).contains(&limit),
            "Invalid position or limit"
        );
        self.access("journal_events", Access::Read, |db| {
            let participant = binding(db, name, Some(attempt))?;
            let cursor = after
                .or_else(|| participant["seen"].as_u64())
                .context("Invalid cursor")?;
            Ok(db
                .prepare(
                    "SELECT * FROM events WHERE seq>?1 AND
                (?2='codex' OR attempt=?3 OR (recipient_attempt=?3 AND kind NOT LIKE 'queued:%'))
                ORDER BY seq LIMIT ?4",
                )?
                .query_map(
                    params![i64::try_from(cursor)?, name, attempt, limit as i64],
                    event,
                )?
                .collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn ack(&self, name: &str, attempt: &str, seq: u64) -> Result<()> {
        ensure!(
            (1..=i64::MAX as u64).contains(&seq),
            "Invalid event sequence"
        );
        let _guard = self.custody(name)?;
        self.access("journal_ack", Access::Write, |db| {
            binding(db, name, Some(attempt))?;
            ensure!(
                db.prepare(
                    "SELECT 1 FROM events WHERE seq=?1 AND
                (?2='codex' OR attempt=?3 OR (recipient_attempt=?3 AND kind NOT LIKE 'queued:%'))"
                )?
                .exists(params![seq as i64, name, attempt])?,
                "Cannot acknowledge an unseen event"
            );
            db.execute(
                "UPDATE participants SET seen=max(seen,?) WHERE attempt=?",
                params![seq as i64, attempt],
            )?;
            Ok(())
        })
    }

    pub fn wait(
        &self,
        name: &str,
        attempt: &str,
        after: u64,
        timeout: Duration,
    ) -> Result<Vec<Value>> {
        ensure!(
            timeout <= Duration::from_secs(300),
            "Maximum wait is 300 seconds"
        );
        let deadline = Instant::now() + timeout;
        loop {
            let found = self.events(name, attempt, Some(after), 100)?;
            let remaining = deadline.saturating_duration_since(Instant::now());
            if !found.is_empty() || remaining.is_zero() {
                return Ok(found);
            }
            thread::sleep(remaining.min(Duration::from_millis(50)));
        }
    }
}

#[cfg(test)]
#[test]
fn duplicated_lock_descriptor_does_not_pin_coordinator() -> Result<()> {
    let workspace = tempfile::tempdir()?;
    let directory = workspace.path().canonicalize()?.join("journal");
    let journal = Journal::open(&directory, "project", "run")?;
    let other = Journal::open(&directory, "project", "run")?;
    let guard = journal.coordinator()?;
    let duplicate = guard._lock.try_clone()?;
    assert!(other.coordinator().is_err());
    drop(guard);
    let successor = other.coordinator()?;
    assert!(journal.coordinator().is_err());
    drop(duplicate);
    assert!(journal.coordinator().is_err());
    drop(successor);
    assert!(journal.coordinator().is_ok());
    Ok(())
}
