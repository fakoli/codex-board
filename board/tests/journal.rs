pub use codex_board::files;
#[path = "../src/journal.rs"]
mod journal;
#[path = "../src/timing.rs"]
mod timing;
use journal::Journal;

use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use serde_json::{Value, json};
use tempfile::tempdir;

const PROJECT: &str = "demo";
const RUN: &str = "run-a";
const TASK: &str = "demo:T001";

fn seq(value: &Value) -> Result<u64> {
    value["seq"].as_u64().context("event sequence")
}

fn bind(journal: &Journal, name: &str, attempt: &str, revision: u64) -> Result<()> {
    let _guard = journal.coordinator()?;
    journal.set_binding(name, TASK, attempt, revision)
}

#[test]
fn private_directory_and_identity() -> Result<()> {
    let workspace = tempdir()?;
    let directory = workspace.path().canonicalize()?.join("journal");
    let journal = Journal::open(&directory, PROJECT, RUN)?;
    assert_eq!(
        fs::metadata(&directory)?.permissions().mode() & 0o777,
        0o700
    );
    for entry in fs::read_dir(&directory)? {
        assert_eq!(fs::metadata(entry?.path())?.permissions().mode() & 0o077, 0);
    }
    let link = workspace.path().canonicalize()?.join("jlink");
    symlink(&directory, &link)?;
    assert!(Journal::open(&link, PROJECT, RUN).is_err());
    assert!(Journal::open(&directory, "other", RUN).is_err());
    assert!(Journal::open(&directory, PROJECT, "other").is_err());
    let database = directory.join("journal.sqlite3");
    let outside = workspace.path().join("outside.db");
    fs::hard_link(&database, &outside)?;
    assert!(journal.participants().is_err());
    fs::remove_file(&database)?;
    symlink(&outside, &database)?;
    assert!(Journal::open(&directory, PROJECT, RUN).is_err());
    Ok(())
}

#[test]
fn unknown_version_preserved_on_reopen_and_live_access() -> Result<()> {
    let workspace = tempdir()?;
    let directory = workspace.path().canonicalize()?.join("journal");
    let journal = Journal::open(&directory, PROJECT, RUN)?;
    let database = directory.join("journal.sqlite3");
    rusqlite::Connection::open(&database)?.execute("UPDATE meta SET version=999", [])?;
    let original = fs::read(&database)?;
    assert!(Journal::open(&directory, PROJECT, RUN).is_err());
    assert!(journal.participants().is_err());
    assert!(bind(&journal, "alice", "a1", 1).is_err());
    assert_eq!(fs::read(database)?, original);
    let other = files::private_dir(&workspace.path().canonicalize()?.join("other"))?;
    let database = other.join("journal.sqlite3");
    files::private_lock(&database)?;
    rusqlite::Connection::open(&database)?.execute_batch("PRAGMA user_version=2")?;
    assert!(Journal::open(&other, PROJECT, RUN).is_err());
    Ok(())
}

#[test]
fn custody_and_lock_contention() -> Result<()> {
    let workspace = tempdir()?;
    let directory = workspace.path().canonicalize()?.join("journal");
    let journal = Journal::open(&directory, PROJECT, RUN)?;
    assert!(journal.set_binding("alice", TASK, "a1", 1).is_err());
    assert!(journal.retire("alice", "a1").is_err());
    let event;
    {
        let guard = journal.coordinator()?;
        journal.set_binding("alice", TASK, "a1", 1)?;
        journal.set_binding("alice", TASK, "a1", 1)?;
        for task in [
            "T001",
            "demo:T12",
            "demo:T001.1.2.3.4.5",
            ".demo:T123",
            "demo:T123.",
        ] {
            assert!(journal.set_binding("invalid", task, "new", 1).is_err());
        }
        assert!(journal.set_binding("invalid", TASK, "new", 0).is_err());
        assert!(
            journal
                .set_binding("invalid", TASK, "new", u64::MAX)
                .is_err()
        );
        assert!(journal.set_binding("codex", TASK, "new", 1).is_err());
        assert!(journal.set_binding("worker", TASK, "codex", 1).is_err());
        assert!(journal.set_binding("alice", TASK, "a1", 2).is_err());
        let other = Journal::open(&directory, PROJECT, RUN)?;
        assert!(other.coordinator().is_err());
        assert!(other.set_binding("bob", TASK, "b1", 1).is_err());
        assert!(
            other
                .post("codex", "codex", "alice", "message", "x", "m1", None)
                .is_err()
        );
        event = other.post("alice", "a1", "codex", "progress", "working", "w1", None)?;
        assert!(other.ack("codex", "codex", seq(&event)?).is_err());
        assert_eq!(
            journal.events("codex", "codex", None, 100)?,
            vec![event.clone()]
        );
        journal.ack("codex", "codex", seq(&event)?)?;
        journal.retire("alice", "a1")?;
        assert!(journal.set_binding("alice", TASK, "a1", 1).is_err());
        journal.set_binding("alice", TASK, "a2", 2)?;
        drop(guard);
    }
    assert!(journal.retire("alice", "a2").is_err());
    assert_eq!(journal.events("codex", "codex", Some(0), 100)?, vec![event]);
    Ok(())
}

#[test]
fn posts_replay_and_one_answer() -> Result<()> {
    let workspace = tempdir()?;
    let journal = Journal::open(
        &workspace.path().canonicalize()?.join("journal"),
        PROJECT,
        RUN,
    )?;
    bind(&journal, "alice", "a1", 1)?;
    bind(&journal, "bob", "b1", 2)?;
    let post = |body: &str| journal.post("codex", "codex", "alice", "message", body, "m1", None);
    let event = post("hello")?;
    for (key, val) in [
        ("sender", "codex"),
        ("attempt", "codex"),
        ("recipient", "alice"),
        ("recipient_attempt", "a1"),
        ("kind", "message"),
        ("body", "hello"),
    ] {
        assert_eq!(event[key].as_str(), Some(val));
    }
    assert_eq!(event["reply_to"], Value::Null);
    assert!(event["id"].as_str().is_some_and(|id| !id.is_empty()));
    assert_eq!(post("hello")?, event);
    assert!(post("changed").is_err());
    let question = journal.post("codex", "codex", "alice", "question", "why?", "q1", None)?;
    journal.post("codex", "codex", "alice", "message", "note", "n1", None)?;
    assert_eq!(journal.questions()?, vec![question.clone()]);
    let question_id = question["id"].as_str().context("question id")?;
    let reply = |body: &str, request: &str| {
        journal.post(
            "alice",
            "a1",
            "codex",
            "answer",
            body,
            request,
            Some(question_id),
        )
    };
    let answer = reply("because", "ans1")?;
    assert_eq!(answer["task"], TASK);
    assert_eq!(answer["revision"], 1);
    assert_eq!(answer["recipient"], "codex");
    assert_eq!(answer["recipient_attempt"], "codex");
    assert_eq!(answer["reply_to"], question_id);
    assert!(journal.questions()?.is_empty());
    assert_eq!(reply("because", "ans1")?, answer);
    assert!(reply("changed", "ans1").is_err());
    assert!(reply("second", "ans2").is_err());
    let second_question = journal.post(
        "codex",
        "codex",
        "alice",
        "question",
        "again?",
        "second_question",
        None,
    )?;
    let second_id = second_question["id"].as_str().context("question id")?;
    let ev_id = event["id"].as_str().context("event id")?;
    let bad = [
        ("codex", "codex", "alice", "bogus", "x", None),
        ("codex", "codex", "alice", "message", "   ", None),
        ("codex", "codex", "alice", "answer", "x", None),
        ("codex", "codex", "alice", "message", "x", Some(ev_id)),
        ("mallory", "a1", "codex", "message", "x", None),
        ("alice", "a1", "nobody", "message", "x", None),
        ("alice", "a1", "codex", "answer", "x", Some(ev_id)),
        (
            "bob",
            "b1",
            "codex",
            "answer",
            "wrong sender",
            Some(second_id),
        ),
        (
            "alice",
            "a1",
            "bob",
            "answer",
            "wrong recipient",
            Some(second_id),
        ),
    ];
    for (sender, attempt, to, kind, body, reply) in bad {
        assert!(
            journal
                .post(sender, attempt, to, kind, body, "bad", reply)
                .is_err()
        );
    }
    let send = |body: &str, request: &str| {
        journal.post("alice", "a1", "codex", "progress", body, request, None)
    };
    let max = "🎯".repeat(4000);
    send(&max, "max")?;
    assert!(send(&format!("{max}x"), "long").is_err());
    Ok(())
}

#[test]
fn late_answer_and_cross_run_refused() -> Result<()> {
    let workspace = tempdir()?;
    let journal = Journal::open(
        &workspace.path().canonicalize()?.join("journal"),
        PROJECT,
        RUN,
    )?;
    bind(&journal, "alice", "a1", 1)?;
    bind(&journal, "bob", "b1", 2)?;
    let ask = || {
        journal.post(
            "codex",
            "codex",
            "alice",
            "question",
            "late?",
            "question-late",
            None,
        )
    };
    let question = ask()?;
    let guard = journal.coordinator()?;
    journal.retire("alice", "a1")?;
    journal.set_binding("alice", TASK, "a2", 2)?;
    drop(guard);
    let question_id = question["id"].as_str().context("question id")?;
    let reply = |run: &Journal, attempt: &str| {
        run.post(
            "alice",
            attempt,
            "codex",
            "answer",
            "late",
            "late-answer",
            Some(question_id),
        )
    };
    assert!(reply(&journal, "a2").is_err());
    assert!(ask().is_err());
    assert_eq!(journal.questions()?, vec![question.clone()]);
    let other_run = Journal::open(
        &workspace.path().canonicalize()?.join("run-b"),
        PROJECT,
        "run-b",
    )?;
    bind(&other_run, "alice", "a1", 1)?;
    assert!(reply(&other_run, "a1").is_err());
    assert!(journal.events("alice", "a1", None, 100).is_err());
    assert!(journal.events("alice", "a2", None, 100)?.is_empty());
    bind(&journal, "eve", "e1", 1)?;
    let message = journal.post("alice", "a2", "bob", "message", "peer", "peer1", None)?;
    assert_eq!(message["revision"], 2);
    assert!(journal.events("eve", "e1", None, 100)?.is_empty());
    for (name, attempt) in [("alice", "a2"), ("bob", "b1"), ("codex", "codex")] {
        let seen = journal.events(name, attempt, Some(0), 100)?;
        assert_eq!(seen.iter().filter(|e| e["id"] == message["id"]).count(), 1);
    }
    Ok(())
}

#[test]
fn durable_unread_ack_and_wait() -> Result<()> {
    let workspace = tempdir()?;
    let directory = workspace.path().canonicalize()?.join("journal");
    let journal = Journal::open(&directory, PROJECT, RUN)?;
    bind(&journal, "alice", "a1", 1)?;
    bind(&journal, "bob", "b1", 2)?;
    let first = journal.post("codex", "codex", "alice", "message", "one", "e1", None)?;
    let second = journal.post("alice", "a1", "bob", "message", "two", "e2", None)?;
    let sequences: Vec<u64> = journal
        .events("codex", "codex", Some(0), 100)?
        .iter()
        .filter_map(|e| e["seq"].as_u64())
        .collect();
    assert!(sequences.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(
        journal.events("codex", "codex", Some(seq(&first)?), 1)?,
        vec![second.clone()]
    );
    assert!(journal.ack("bob", "b1", seq(&first)?).is_err());
    journal.ack("codex", "codex", seq(&second)?)?;
    let reopened = Journal::open(&directory, PROJECT, RUN)?;
    assert!(reopened.events("codex", "codex", None, 100)?.is_empty());
    let third = reopened.post("codex", "codex", "alice", "message", "three", "e3", None)?;
    assert_eq!(
        reopened.events("codex", "codex", None, 100)?,
        vec![third.clone()]
    );
    assert!(
        reopened
            .wait("codex", "codex", seq(&third)?, Duration::ZERO)?
            .is_empty()
    );
    assert!(
        reopened
            .wait("codex", "codex", 0, Duration::from_secs(301))
            .is_err()
    );
    assert!(
        reopened
            .events("codex", "codex", Some(u64::MAX), 1)
            .is_err()
    );
    assert!(reopened.events("codex", "codex", None, 1001).is_err());
    let fourth = reopened.post("codex", "codex", "alice", "message", "four", "e4", None)?;
    assert_eq!(
        reopened.wait("codex", "codex", seq(&third)?, Duration::ZERO)?,
        vec![fourth]
    );
    reopened.ack("codex", "codex", seq(&first)?)?;
    assert_eq!(reopened.events("codex", "codex", None, 100)?.len(), 2);
    Ok(())
}

#[test]
fn concurrent_replay_and_interrupted_wait_deliver_once() -> Result<()> {
    let workspace = tempdir()?;
    let directory = workspace.path().canonicalize()?.join("journal");
    let reader = Journal::open(&directory, PROJECT, RUN)?;
    bind(&reader, "alice", "a1", 1)?;
    let first = Journal::open(&directory, PROJECT, RUN)?;
    let second = Journal::open(&directory, PROJECT, RUN)?;
    let retry =
        |writer: Journal| writer.post("alice", "a1", "codex", "message", "hello", "r1", None);
    let worker = std::thread::spawn(move || retry(first));
    let competing = std::thread::spawn(move || retry(second));
    let received = reader.wait("codex", "codex", 0, Duration::from_secs(2))?;
    let duplicate = competing.join().expect("worker panicked")?;
    assert_eq!(worker.join().expect("worker panicked")?, duplicate);
    assert_eq!(received, [duplicate]);
    // A wait never advances the durable cursor. Recover the same event after disconnect.
    let resumed = Journal::open(&directory, PROJECT, RUN)?;
    assert_eq!(resumed.events("codex", "codex", None, 100)?, received);
    Ok(())
}

#[test]
fn interrupted_coordinator_releases_lock() -> Result<()> {
    if let Some(folder) = std::env::var_os("BOARD_JOURNAL_CHILD") {
        let journal = Journal::open(folder.as_ref(), "project", "disconnect")?;
        let _guard = journal.coordinator()?;
        journal.set_binding("author", "plan:T001", "attempt", 1)?;
        journal.post("author", "attempt", "codex", "handoff", "done", "h1", None)?;
        assert_eq!(journal.wait("codex", "codex", 0, Duration::ZERO)?.len(), 1);
        std::process::exit(0);
    }
    let folder = tempfile::tempdir()?;
    let directory = folder.path().canonicalize()?.join("journal");
    let child = files::clean_command(std::env::current_exe()?)
        .env("BOARD_JOURNAL_CHILD", &directory)
        .args(["--exact", "interrupted_coordinator_releases_lock"])
        .output()?;
    assert!(child.status.success());
    let journal = Journal::open(&directory, "project", "disconnect")?;
    let _guard = journal.coordinator()?;
    assert_eq!(journal.participants()?.len(), 2);
    let recovered = journal.post("author", "attempt", "codex", "handoff", "done", "h1", None)?;
    assert_eq!(journal.events("codex", "codex", None, 100)?, [recovered]);
    Ok(())
}

#[test]
fn nearest_rank_and_individual_delays() {
    assert_eq!(timing::PROGRESS_MS, 5_000);
    assert_eq!(timing::TARGET_MS, 100);
    assert_eq!(
        timing::summary(&[]),
        json!({"count":0, "p50_ms":null, "p95_ms":null, "max_ms":null, "misses":0})
    );
    let mut samples = vec![100.1, 100.0];
    samples.extend((1..=18).rev().map(f64::from));
    assert_eq!(
        timing::summary(&samples),
        json!({"count":20, "p50_ms":10.0, "p95_ms":100.0, "max_ms":100.1, "misses":1})
    );
    assert!(!timing::flag_slow("synthetic", Duration::from_millis(100)));
    assert!(timing::flag_slow(
        "synthetic",
        Duration::from_micros(100_001)
    ));
}

#[test]
fn synthetic_journal_round_trips() -> Result<()> {
    let root = tempfile::tempdir()?;
    let journal = Journal::open(
        &root.path().canonicalize()?.join("messages"),
        "project",
        "benchmark",
    )?;
    let _guard = journal.coordinator()?;
    journal.set_binding("author", "demo:T001", "attempt", 1)?;
    let mut samples = Vec::new();
    for index in 0..100 {
        let started = Instant::now();
        let event = journal.post(
            "author",
            "attempt",
            "codex",
            "progress",
            "ready",
            &index.to_string(),
            None,
        )?;
        let seq = event["seq"].as_u64().context("missing sequence")?;
        assert_eq!(journal.events("codex", "codex", None, 1)?, [event]);
        journal.ack("codex", "codex", seq)?;
        let elapsed = started.elapsed();
        timing::flag_slow("synthetic_post_inbox_ack", elapsed);
        samples.push(elapsed.as_secs_f64() * 1000.0);
    }
    let summary = timing::summary(&samples);
    eprintln!("Synthetic journal post, inbox and durable acknowledgment {summary}");
    assert!(summary["p95_ms"].as_f64().context("missing percentile")? <= timing::TARGET_MS as f64);
    Ok(())
}

#[test]
fn service_targets_exclude_model_startup_and_intentional_waits() {
    let result = timing::report(
        &[10.0, 101.0],
        &[
            json!({"board_post":[30.0],"model":[7000.0],"ask_codex":[3200.0],"startup":[800.0]}),
            json!({"board_inbox":[6.0],"peer_wait":[800.0],"anvil_packet":[2.0],
               "extra_test":[5200.0],"run_checks":[2060.0]}),
        ],
    );
    assert_eq!(result["cli"]["misses"], 1);
    assert_eq!(result["warm"]["count"], 3);
    assert_eq!(result["warm"]["p95_ms"], 30.0);
    assert_eq!(result["warm"]["misses"], 0);
    assert_eq!(result["stages"]["model"]["max_ms"], 7000.0);
    assert!(result["stages"]["run_checks"].get("misses").is_none());
}

#[test]
fn attempt_scoped_delivery_and_late_messages() -> Result<()> {
    let workspace = tempdir()?;
    let directory = workspace.path().canonicalize()?.join("journal");
    let journal = Journal::open(&directory, PROJECT, RUN)?;
    bind(&journal, "alice", "a1", 1)?;
    bind(&journal, "bob", "b1", 2)?;
    journal.post("alice", "a1", "codex", "handoff", "done", "h1", None)?;
    let queued = |event: &Value| {
        assert_eq!(event["recipient"], "codex");
        assert_eq!(event["queued_for_codex"], true);
        assert_eq!(event["original_recipient"], "alice");
        assert_eq!(event["original_attempt"], "a1");
    };
    let late = journal.post_to(
        "codex",
        "codex",
        ("alice", Some("a1")),
        "question",
        "late?",
        "q-old",
        None,
    )?;
    let peer = journal.post_to(
        "bob",
        "b1",
        ("alice", Some("a1")),
        "message",
        "peer",
        "peer-old",
        None,
    )?;
    queued(&late);
    queued(&peer);
    assert!(journal.ack("alice", "a1", seq(&late)?).is_err());
    assert!(journal.questions()?.iter().all(|q| q["id"] != late["id"]));
    let inbox = |name: &str, attempt: &str| journal.events(name, attempt, Some(0), 100);
    let old = inbox("alice", "a1")?;
    assert!(
        old.iter()
            .all(|e| e["id"] != late["id"] && e["id"] != peer["id"])
    );
    assert!(
        inbox("codex", "codex")?
            .iter()
            .any(|e| e["id"] == peer["id"])
    );
    assert!(inbox("bob", "b1")?.iter().any(|e| e["id"] == peer["id"]));
    {
        let _guard = journal.coordinator()?;
        journal.retire("alice", "a1")?;
        journal.set_binding("alice", TASK, "a2", 2)?;
    }
    assert!(
        journal
            .post("codex", "codex", "alice", "message", "now", "u-old", None)
            .is_err()
    );
    let send = |journal: &Journal, attempt: &str, body: &str, key: &str| {
        journal.post_to(
            "codex",
            "codex",
            ("alice", Some(attempt)),
            "message",
            body,
            key,
            None,
        )
    };
    assert!(send(&journal, "missing", "bad", "bad").is_err());
    let old_again = send(&journal, "a1", "queued", "old-q")?;
    queued(&old_again);
    let current = send(&journal, "a2", "fresh", "new-q")?;
    assert_eq!(current["recipient"], "alice");
    let reopened = Journal::open(&directory, PROJECT, RUN)?;
    assert_eq!(send(&reopened, "a1", "queued", "old-q")?, old_again);
    assert!(send(&reopened, "a2", "queued", "old-q").is_err());
    assert_eq!(send(&reopened, "a2", "fresh", "new-q")?, current);
    let delivered = reopened.events("alice", "a2", Some(0), 100)?;
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0]["id"], current["id"]);
    assert!(
        reopened
            .events("codex", "codex", Some(0), 100)?
            .iter()
            .any(|e| e["id"] == old_again["id"])
    );
    Ok(())
}

#[test]
fn observe_projection_links_and_ack_independence() -> Result<()> {
    let workspace = tempdir()?;
    let directory = workspace.path().canonicalize()?.join("journal");
    let journal = Journal::open(&directory, PROJECT, RUN)?;
    bind(&journal, "alice", "a1", 1)?;
    bind(&journal, "bob", "b1", 2)?;
    let question = journal.post("codex", "codex", "alice", "question", "why?", "q1", None)?;
    let question_id = question["id"].as_str().context("question id")?;
    let answer = journal.post(
        "alice",
        "a1",
        "codex",
        "answer",
        "because",
        "ans1",
        Some(question_id),
    )?;
    let peer = journal.post("alice", "a1", "bob", "message", "peer", "peer1", None)?;
    let backward = journal.post("bob", "b1", "codex", "progress", "done", "p1", None)?;
    let to_bob = journal.post("codex", "codex", "bob", "question", "bob?", "q2", None)?;
    {
        let guard = journal.coordinator()?;
        journal.retire("alice", "a1")?;
        journal.set_binding("alice", TASK, "a2", 2)?;
        drop(guard);
    }
    let late_question = journal.post_to(
        "codex",
        "codex",
        ("alice", Some("a1")),
        "question",
        "late?",
        "q-late",
        None,
    )?;
    let late_message = journal.post_to(
        "bob",
        "b1",
        ("alice", Some("a1")),
        "message",
        "late message",
        "m-late",
        None,
    )?;
    let database = directory.join("journal.sqlite3");
    let before = fs::read(&database)?;
    let participants_before = journal.participants()?;
    let guard = journal.coordinator()?;
    let view = Journal::observe(&directory, PROJECT, RUN)?;
    drop(guard);
    assert_eq!(fs::read(&database)?, before);
    assert_eq!(journal.participants()?, participants_before);

    let rows = view["rows"].as_array().context("rows")?;
    assert_eq!(view["omitted"], 0);
    assert_eq!(view["pending_count"], 1);
    assert_eq!(view["pending"][0]["seq"], to_bob["seq"]);
    for (original, row) in [
        &question,
        &answer,
        &peer,
        &backward,
        &to_bob,
        &late_question,
        &late_message,
    ]
    .into_iter()
    .zip(rows)
    {
        for field in ["seq", "at", "task", "sender", "recipient", "kind", "body"] {
            assert_eq!(row[field], original[field]);
        }
        assert_eq!(row.as_object().unwrap().len(), 13);
        if row["queued_for_codex"] != true {
            assert_eq!(row["original_attempt"], Value::Null);
        }
        for key in ["attempt", "request_id", "reply_to", "id"] {
            assert!(row.get(key).is_none());
        }
    }
    assert_eq!(rows.len(), 7);
    assert_eq!(rows[1]["reply_seq"], question["seq"]);
    assert_eq!(rows[1]["sender_attempt"], rows[0]["recipient_attempt"]);
    assert_eq!(rows[2]["sender_attempt"], &files::digest(b"a1")[..8]);
    assert_eq!(rows[2]["recipient_attempt"], &files::digest(b"b1")[..8]);
    for queued in &rows[5..] {
        assert_eq!(queued["queued_for_codex"], true);
        assert_eq!(queued["original_recipient"], "alice");
        assert_eq!(queued["original_attempt"], &files::digest(b"a1")[..8]);
        assert_eq!(queued["recipient"], "codex");
        assert_eq!(queued["recipient_attempt"], "codex");
    }
    journal.ack("bob", "b1", seq(&peer)?)?;
    assert_eq!(journal.viewer_events()?, view);
    Ok(())
}

#[test]
fn viewer_limits_and_pending_counts() -> Result<()> {
    let workspace = tempdir()?;
    let directory = workspace.path().canonicalize()?.join("journal");
    let journal = Journal::open(&directory, PROJECT, RUN)?;
    bind(&journal, "author", "attempt-raw", 1)?;
    let _guard = journal.coordinator()?;
    let mut last = Value::Null;
    for index in 0..25 {
        last = journal.post(
            "codex",
            "codex",
            "author",
            "question",
            "why?",
            &format!("q-{index}"),
            None,
        )?;
    }
    for index in 0..110 {
        journal.post(
            "author",
            "attempt-raw",
            "codex",
            "progress",
            "reading",
            &format!("m-{index}"),
            None,
        )?;
    }
    let view = journal.viewer_events()?;
    for (key, expected) in [("rows", 36..=135), ("pending", 6..=25)] {
        let numbers = view[key]
            .as_array()
            .context("rows")?
            .iter()
            .map(seq)
            .collect::<Result<Vec<_>>>()?;
        assert!(numbers.into_iter().eq(expected));
    }
    assert_eq!(view["omitted"], 35);
    assert_eq!(view["pending_count"], 25);
    journal.post(
        "author",
        "attempt-raw",
        "codex",
        "answer",
        "answered",
        "answer-latest",
        last["id"].as_str(),
    )?;
    let next = journal.viewer_events()?;
    assert_eq!(next["pending_count"], 24);
    assert_eq!(next["pending"][19]["seq"], 24);
    assert_eq!(next["rows"][99]["reply_seq"], 25);
    Ok(())
}

#[test]
fn viewer_event_json_stays_within_feed_budget() -> Result<()> {
    let workspace = tempdir()?;
    let directory = workspace.path().canonicalize()?.join("journal");
    let journal = Journal::open(&directory, PROJECT, RUN)?;
    bind(&journal, "author", "attempt-raw", 1)?;
    let _guard = journal.coordinator()?;
    let question_body = "🎯".repeat(4000);
    for index in 0..25 {
        journal.post(
            "codex",
            "codex",
            "author",
            "question",
            &question_body,
            &format!("q-{index}"),
            None,
        )?;
    }
    let message_body = "\u{0001}".repeat(4000);
    for index in 0..70 {
        journal.post(
            "author",
            "attempt-raw",
            "codex",
            "progress",
            &message_body,
            &format!("m-{index}"),
            None,
        )?;
    }
    let mut feed = journal.viewer_events()?;
    feed["sampled_at"] = json!(u64::MAX);
    feed["available"] = json!(true);
    let bytes = serde_json::to_vec(&feed)?.len();
    assert!(bytes <= 1024 * 1024, "event feed bytes {bytes}");

    let rows = feed["rows"].as_array().context("rows")?;
    let omitted = feed["omitted"].as_u64().context("omitted")?;
    assert!(!rows.is_empty() && omitted > 25);
    assert!(
        rows.iter()
            .map(seq)
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .eq(omitted + 1..=95)
    );
    assert!(rows.iter().all(|row| row["body"] == message_body));
    assert_eq!(feed["pending_count"], 25);
    let pending = feed["pending"].as_array().context("pending")?;
    assert!(
        pending
            .iter()
            .map(seq)
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .eq(6..=25)
    );
    assert!(
        pending
            .iter()
            .all(|question| question["body"] == question_body)
    );
    Ok(())
}

#[test]
fn retired_attempt_question_no_longer_pending() -> Result<()> {
    let workspace = tempdir()?;
    let directory = workspace.path().canonicalize()?.join("journal");
    let journal = Journal::open(&directory, PROJECT, RUN)?;
    bind(&journal, "alice", "a1", 1)?;
    bind(&journal, "bob", "b1", 2)?;
    let alice_question = journal.post(
        "alice", "a1", "codex", "question", "to codex", "q-alice", None,
    )?;
    let bob_question = journal.post("bob", "b1", "alice", "question", "to alice", "q-bob", None)?;
    let pending = journal.viewer_events()?;
    assert_eq!(pending["pending_count"], 2);
    assert_eq!(pending["pending"].as_array().context("pending")?.len(), 2);
    {
        let _guard = journal.coordinator()?;
        journal.retire("alice", "a1")?;
        journal.set_binding("alice", TASK, "a2", 2)?;
    }
    let view = journal.viewer_events()?;
    assert_eq!(view["pending_count"], 1);
    let pending = view["pending"].as_array().context("pending")?;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["seq"], bob_question["seq"]);
    let rows = view["rows"].as_array().context("rows")?;
    assert!(rows.iter().any(|row| row["seq"] == alice_question["seq"]));
    assert!(rows.iter().any(|row| row["seq"] == bob_question["seq"]));
    Ok(())
}

#[test]
fn observe_is_existing_only_and_refuses_bad_storage_identity() -> Result<()> {
    let workspace = tempdir()?;
    let base = workspace.path().canonicalize()?;
    let missing = base.join("missing");
    assert!(Journal::observe(&missing, PROJECT, RUN).is_err());
    assert!(missing.symlink_metadata().is_err());

    let empty = files::private_dir(&base.join("empty"))?;
    assert!(Journal::observe(&empty, PROJECT, RUN).is_err());
    assert_eq!(fs::read_dir(&empty)?.count(), 0);

    let directory = files::private_dir(&base.join("journal"))?;
    let journal = Journal::open(&directory, PROJECT, RUN)?;
    bind(&journal, "alice", "a1", 1)?;
    journal.post("alice", "a1", "codex", "progress", "x", "r1", None)?;
    let database = directory.join("journal.sqlite3");
    let original = fs::read(&database)?;
    assert!(Journal::observe(&directory, "other", RUN).is_err());
    assert!(Journal::observe(&directory, PROJECT, "other").is_err());
    assert_eq!(fs::read(&database)?, original);

    let link = base.join("jlink");
    symlink(&directory, &link)?;
    assert!(Journal::observe(&link, PROJECT, RUN).is_err());

    rusqlite::Connection::open(&database)?.execute("UPDATE meta SET version=999", [])?;
    let corrupted = fs::read(&database)?;
    assert!(Journal::observe(&directory, PROJECT, RUN).is_err());
    assert!(journal.viewer_events().is_err());
    assert_eq!(fs::read(&database)?, corrupted);
    rusqlite::Connection::open(&database)?.execute("UPDATE meta SET version=1", [])?;

    fs::set_permissions(&database, fs::Permissions::from_mode(0o644))?;
    assert!(Journal::observe(&directory, PROJECT, RUN).is_err());
    assert!(journal.viewer_events().is_err());
    fs::set_permissions(&database, fs::Permissions::from_mode(0o600))?;

    fs::set_permissions(&directory, fs::Permissions::from_mode(0o755))?;
    assert!(Journal::observe(&directory, PROJECT, RUN).is_err());
    assert!(journal.viewer_events().is_err());
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))?;

    let outside = base.join("outside.db");
    fs::hard_link(&database, &outside)?;
    assert!(Journal::observe(&directory, PROJECT, RUN).is_err());
    assert!(journal.viewer_events().is_err());
    fs::remove_file(&outside)?;

    let backup = base.join("backup.db");
    fs::rename(&database, &backup)?;
    symlink(&backup, &database)?;
    assert!(Journal::observe(&directory, PROJECT, RUN).is_err());
    assert!(journal.viewer_events().is_err());
    fs::remove_file(&database)?;
    fs::rename(&backup, &database)?;
    assert!(Journal::observe(&directory, PROJECT, RUN).is_ok());
    Ok(())
}
