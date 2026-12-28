#[path = "common/pi.rs"]
mod pi;

use anyhow::{Context, Result, ensure};
use codex_board::{files, profiles, workers};
use serde_json::{Value, json};
use std::{
    path::Path,
    thread,
    time::{Duration, Instant},
};

#[test]
fn progress_and_automatic_reply_deadline() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let project = temp.path().canonicalize()?;
    let root = project.join("registry".repeat(16));
    pi::configure(
        &root,
        r#"
      if (message === "auto") { globalThis.post = true; return ask("anvil_packet", {}); }
      if (message === "deliberate") return ask("board_inbox", {timeout:1});
      if (message === "park") return ask("board_inbox", {park:true});
      if (message === "quiet") return setTimeout(() => settle(message), 6300);
      return settle(message);
    case "extension_ui_response":
      if (globalThis.post) {
        globalThis.post = false;
        return ask("board_post",{to:"codex",kind:"progress",body:"complete"});
      }
      return settle(value);
    "#,
        false,
    )?;
    let name = "implementer";
    let profile = profiles::bind(
        &root,
        &project,
        &json!({"name":name,"tools":["anvil_packet","board_inbox","board_post"]}),
    )?;
    let folder = profiles::directory(&root, &project, name)?;
    let assert_timing = |state: &Value| {
        let elapsed = state["elapsed_ms"].as_u64().unwrap();
        assert!(elapsed >= state["stage_elapsed_ms"].as_u64().unwrap());
        assert!(state["heartbeat_age_ms"].as_u64().unwrap() <= 5000);
        assert!(state["activity_age_ms"].as_u64().unwrap() <= elapsed);
    };
    let result = workers::converse(&root, &profile, "auto", |question, state| {
        let index = state["slow_replies"]
            .as_array()
            .context("Missing reply metrics")?
            .len();
        assert_eq!(state["status"], "waiting");
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let waiting = workers::snapshot(&folder)?;
            if waiting["slow_replies"][index]["stage"] == question["tool"] {
                assert_eq!(waiting["status"], "waiting");
                assert_eq!(waiting["stage"], question["tool"]);
                assert_eq!(
                    waiting["slow_replies"][index]["question_id"],
                    question["id"]
                );
                assert_timing(&waiting);
                break;
            }
            ensure!(Instant::now() < deadline, "No immediate slow reply record");
            thread::sleep(Duration::from_millis(10));
        }
        Ok("receipt".into())
    })?;
    assert_eq!(result["result"], "receipt");
    assert_eq!(result["slow_replies"].as_array().map(Vec::len), Some(2));
    assert_eq!(result["slow_replies"][0]["stage"], "anvil_packet");
    assert_eq!(result["slow_replies"][1]["stage"], "board_post");
    assert!(
        result["timings"]["anvil_packet"][0]
            .as_f64()
            .is_some_and(|ms| ms > 100.0)
    );
    for stage in ["cold", "first_output", "model", "handoff"] {
        assert!(result["timings"][stage][0].is_number(), "{stage}");
    }
    for wait in ["deliberate", "park"] {
        let waited = workers::converse(&root, &profile, wait, |_, _| {
            let waiting = workers::snapshot(&folder)?;
            assert_eq!(waiting["stage"], "peer_wait");
            assert_timing(&waiting);
            thread::sleep(Duration::from_millis(150));
            Ok("[]".into())
        })?;
        assert_eq!(waited["slow_replies"], json!([]));
        assert!(
            waited["timings"]["peer_wait"][0]
                .as_f64()
                .is_some_and(|ms| ms > 100.0)
        );
    }
    thread::scope(|scope| -> Result<()> {
        let running = scope.spawn(|| {
            workers::request(
                &root,
                &project,
                name,
                &json!({"action":"run","message":"quiet"}),
            )
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let state = workers::snapshot(&folder)?;
            if state["delayed"] == true {
                assert_eq!(state["status"], "busy");
                assert_eq!(state["stage"], "model");
                assert!(state["heartbeat_at"].as_f64() > state["last_activity_at"].as_f64());
                assert_timing(&state);
                assert!(
                    state["activity_age_ms"]
                        .as_u64()
                        .is_some_and(|age| (5000..=5800).contains(&age))
                );
                break;
            }
            ensure!(
                Instant::now() < deadline,
                "No heartbeat during slow model work"
            );
            thread::sleep(Duration::from_millis(30));
        }
        assert_eq!(
            running.join().expect("worker panicked")?["reason"],
            "complete"
        );
        Ok(())
    })
}

#[test]
fn refuses_drift_before_prompt_and_during_handoff() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let project = temp.path().canonicalize()?;
    let root = project.join("registry");
    let models = pi::configure(
        &root,
        r#"
      if (message === "marker") fs.writeFileSync("marker", "prompted");
      if (message === "session") sessionId = "another-session";
      if (message === "model") model.id = "another-model";
      if (message === "tool") return ask("extra_test", {});
      if (message === "router") notify("HTTP 200 bad-request-id");
      if (message === "retry") notify("HTTP 503 req_" + "ab".repeat(16));
    "#,
        false,
    )?;
    let name = "implementer";
    let initial = profiles::bind(
        &root,
        &project,
        &json!({
           "name":name,"prompt":"simulate-bad-model","write":["marker"],"tools":["write"]
        }),
    )?;
    let call = |command: Value| workers::request(&root, &project, name, &command);
    let failed = call(json!({"action":"run","message":"marker"}))?;
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["turns"], 0);
    assert!(
        !Path::new(initial["workspace"].as_str().context("Missing workspace")?)
            .join("marker")
            .exists()
    );

    profiles::bind(
        &root,
        &project,
        &json!({"name":name,"fresh":true,"tools":["ask_codex"]}),
    )?;
    assert!(call(json!({"action":"run","message":"ignore","scope":initial["scope"]})).is_err());
    for message in ["session", "model", "tool", "router"] {
        let failed = call(json!({"action":"run","message":message}))?;
        assert_eq!(failed["status"], "failed", "{message}");
        assert!(failed["result"].is_null());
    }
    let retried = call(json!({"action":"run","message":"retry"}))?;
    assert_eq!(retried["http_errors"], json!([503]));
    assert_eq!(retried["http_responses"], 1);
    let waiting = call(json!({"action":"run","message":"ask"}))?;
    let mut changed = files::read_json(&models)?;
    changed["providers"]["fixture"]["baseUrl"] = json!("http://127.0.0.1:8889/v1");
    files::atomic_json(&models, &changed)?;
    let failed =
        call(json!({"action":"reply","id":waiting["question"]["id"],"message":"continue"}))?;
    assert_eq!(failed["status"], "failed");
    assert!(
        failed["error"]
            .as_str()
            .is_some_and(|s| s.contains("configuration changed"))
    );
    Ok(())
}

#[test]
fn disconnected_caller_can_recover_complete_handoff() -> Result<()> {
    use std::{io::Write, os::unix::net::UnixStream};
    let temp = tempfile::tempdir()?;
    let project = temp.path().canonicalize()?;
    let root = project.join("registry");
    pi::configure(&root, "", false)?;
    let name = "implementer";
    let profile = profiles::bind(&root, &project, &json!({"name":name}))?;
    let folder = profiles::directory(&root, &project, name)?;
    let first = workers::request(
        &root,
        &project,
        name,
        &json!({"action":"run","message":"first","more":true}),
    )?;
    assert_eq!(first["status"], "idle");
    assert!(workers::converse(&root, &profile, "must be fresh", |_, _| unreachable!()).is_err());
    assert_eq!(workers::snapshot(&folder)?["turns"], 1);
    let control = files::read_json(&folder.join("control.json"))?;
    let socket = Path::new("/tmp")
        .join(control["socket"].as_str().context("Missing socket")?)
        .join("control");
    let mut client = UnixStream::connect(socket)?;
    let command = json!({"action":"run","message":"slow","scope":first["scope"]});
    writeln!(client, "{command}")?;
    drop(client);
    let deadline = Instant::now() + Duration::from_secs(5);
    while workers::snapshot(&folder)?["running"] == true {
        ensure!(
            Instant::now() < deadline,
            "Disconnected worker did not finish"
        );
        thread::sleep(Duration::from_millis(20));
    }
    let last = files::read_json(&folder.join("last.json"))?;
    assert_eq!(last["turns"], 2);
    assert_eq!(last["result"], "slow");
    assert_eq!(last["session_id"], first["session_id"]);
    assert!(!folder.join("agent/models.json").exists());
    Ok(())
}

const IDLE_SECONDS: u64 = 3;

fn fixture() -> Result<(tempfile::TempDir, std::path::PathBuf, std::path::PathBuf)> {
    let temp = tempfile::tempdir()?;
    let project = temp.path().canonicalize()?;
    let root = project.join("registry");
    pi::configure(
        &root,
        r#"if (message === "past-idle") {
          return setTimeout(() => settle(message), (profile.idle_seconds + 1) * 1000);
        }"#,
        false,
    )?;
    for name in ["implementer", "reviewer"] {
        profiles::bind(
            &root,
            &project,
            &json!({"name":name,"idle_seconds":IDLE_SECONDS,"tools":["ask_codex"]}),
        )?;
    }
    Ok((temp, root, project))
}

#[test]
fn concurrent_sessions_and_exact_controls() -> Result<()> {
    let (_temp, root, project) = fixture()?;
    let call = |command: Value| workers::request(&root, &project, "reviewer", &command);
    let retained = call(json!({"action":"run","message":"first","more":true}))?;
    let waiting = thread::scope(|scope| -> Result<Value> {
        let slow = scope.spawn(|| {
            workers::request(
                &root,
                &project,
                "implementer",
                &json!({"action":"run","message":"past-idle"}),
            )
        });
        let waiting = call(json!({"action":"run","message":"ask"}))?;
        assert_eq!(waiting["session_id"], retained["session_id"]);
        assert_eq!(waiting["status"], "waiting");
        assert!(waiting["idle_until"].is_null());
        assert!(!slow.is_finished());
        let finished = slow.join().expect("slow thread panicked")?;
        assert_eq!(finished["result"], "past-idle");
        assert_eq!(finished["reason"], "complete");
        assert_ne!(finished["session_id"], waiting["session_id"]);
        Ok(waiting)
    })?;

    let sid = &waiting["session_id"];
    let question = &waiting["question"]["id"];
    assert_ne!(question, "call-1");
    assert_ne!(question, "ui-call-1");
    for action in ["reply", "steer", "follow_up", "cancel"] {
        assert!(call(json!({"action":action,"id":"expired","message":"ignore"})).is_err());
    }
    for (action, key) in [("steer", "accepted"), ("follow_up", "queued")] {
        let acknowledged = call(json!({"action":action,"id":sid,"message":"next"}))?;
        assert_eq!(&acknowledged["session_id"], sid);
        assert_eq!(acknowledged[key], true);
    }
    let reply = call(json!({"action":"reply","message":"yes","id":question}))?;
    assert_eq!(reply["result"], "yes");
    assert_eq!(reply["http_responses"], 1);
    assert_eq!(reply["requests"], json!([]));
    assert_eq!(&reply["session_id"], sid);
    assert_eq!(reply["status"], "closed");
    Ok(())
}

#[test]
fn same_name_start_race_and_cancellation() -> Result<()> {
    let (_temp, root, project) = fixture()?;
    let call = |command: Value| workers::request(&root, &project, "reviewer", &command);
    let ask = || call(json!({"action":"run","message":"ask"}));
    let barrier = std::sync::Barrier::new(2);
    let results = thread::scope(|scope| {
        let race = || {
            barrier.wait();
            ask()
        };
        let first = scope.spawn(race);
        let second = race();
        [first.join().expect("worker thread panicked"), second]
    });
    assert_eq!(results.iter().filter(|r| r.is_err()).count(), 1);
    let waiting = results
        .into_iter()
        .flatten()
        .next()
        .context("No start succeeded")?;
    assert_eq!(waiting["status"], "waiting");
    assert!(profiles::bind(&root, &project, &json!({"name":"reviewer","fresh":true})).is_err());
    let cancelled = call(json!({"action":"cancel","id":waiting["session_id"]}))?;
    assert_eq!(cancelled["reason"], "cancelled");
    let second = ask()?;
    assert_ne!(waiting["question"]["id"], second["question"]["id"]);
    assert!(
        call(json!({"action":"reply","message":"late","id":waiting["question"]["id"]})).is_err()
    );
    assert!(call(json!({"action":"cancel","id":waiting["session_id"]})).is_err());
    assert_eq!(
        call(json!({"action":"cancel","id":second["session_id"]}))?["reason"],
        "cancelled"
    );
    Ok(())
}

#[test]
fn concurrent_snapshot_does_not_make_idle_worker_running() -> Result<()> {
    let (_temp, root, project) = fixture()?;
    let directory = profiles::directory(&root, &project, "reviewer")?;
    let owner = files::private_lock(&directory.join("owner"))?;
    owner.lock_shared()?;
    let state = workers::snapshot(&directory)?;
    assert_eq!(state["status"], "new");
    assert_eq!(state["running"], false);
    Ok(())
}

#[test]
fn retained_reuse_explicit_close_and_idle_expiry() -> Result<()> {
    let (_temp, root, project) = fixture()?;
    let directory = profiles::directory(&root, &project, "reviewer")?;
    let call = |command: Value| workers::request(&root, &project, "reviewer", &command);
    let run = |message: &str| call(json!({"action":"run","message":message,"more":true}));
    let retained = run("first")?;
    let original_expiry = retained["idle_until"]
        .as_f64()
        .context("Missing retained idle deadline")?;
    let again = run("past-idle")?;
    assert_eq!(again["session_id"], retained["session_id"]);
    assert_eq!(again["turns"], 2);
    assert_eq!(again["result"], "past-idle");
    assert_eq!(again["status"], "idle");
    let renewed_expiry = again["idle_until"]
        .as_f64()
        .context("Missing rearmed idle deadline")?;
    let settled_at = again["last_activity_at"]
        .as_f64()
        .context("Missing second handoff time")?;
    assert!(settled_at >= original_expiry);
    // The controller timestamps expiry and settlement in consecutive clock reads.
    assert!((renewed_expiry - settled_at - IDLE_SECONDS as f64).abs() < 0.1);
    let deadline = Instant::now() + Duration::from_secs(IDLE_SECONDS + 5);
    loop {
        let state = workers::snapshot(&directory)?;
        if state["running"] == false {
            assert_eq!(state["reason"], "idle_timeout");
            assert!(state["updated_at"].as_f64().unwrap() >= renewed_expiry);
            break;
        }
        ensure!(Instant::now() < deadline, "Idle worker did not expire");
        thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(
        files::read_json(&directory.join("last.json"))?["result"],
        "past-idle"
    );
    let fresh = run("fresh")?;
    assert_ne!(fresh["session_id"], retained["session_id"]);
    assert_eq!(fresh["turns"], 1);
    assert!(call(json!({"action":"close","id":again["session_id"]})).is_err());
    assert_eq!(
        call(json!({"action":"close","id":fresh["session_id"]}))?["reason"],
        "explicit_close"
    );
    assert_eq!(workers::snapshot(&directory)?["running"], false);
    Ok(())
}

#[test]
fn partial_files_and_text_recovery() -> Result<()> {
    let (_temp, root, project) = fixture()?;
    let name = "implementer";
    profiles::bind(
        &root,
        &project,
        &json!({"name":name,"tools":["write"],"fresh":true,"write":["draft.txt"]}),
    )?;
    let directory = profiles::directory(&root, &project, name)?;
    let run = |message: &str| {
        workers::request(
            &root,
            &project,
            name,
            &json!({"action":"run","message":message}),
        )
    };
    let previous = run("baseline")?;
    assert_eq!(previous["result"], "baseline");
    for message in ["bad-message", "bad-stats", "interrupt", "drift", "partial"] {
        let failed = run(message)?;
        assert_eq!(failed["status"], "failed", "{message}");
        assert!(failed["result"].is_null());
        assert_eq!(workers::snapshot(&directory)?["running"], false);
    }
    let state = workers::snapshot(&directory)?;
    assert_eq!(state["partial_result"], "unfinished");
    assert!(!state.to_string().contains("synthetic thought"));
    assert_eq!(state["partial_files"], json!(["draft.txt"]));
    let workspace = Path::new(state["workspace"].as_str().context("Missing workspace")?);
    assert_eq!(
        std::fs::read_to_string(workspace.join("draft.txt"))?,
        "in progress"
    );
    let history = std::fs::read_to_string(directory.join("history.jsonl"))?;
    assert!(!history.contains("unfinished"));
    assert_eq!(files::read_json(&directory.join("last.json"))?, previous);
    Ok(())
}

#[test]
fn closing_reports_heartbeat_until_pi_exits() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let project = temp.path().canonicalize()?;
    let root = project.join("registry");
    pi::configure(
        &root,
        r#"process.stdin.on("end", () => setTimeout(() => process.exit(0), 4800));"#,
        false,
    )?;
    let name = "reviewer";
    profiles::bind(&root, &project, &json!({"name":name}))?;
    let directory = profiles::directory(&root, &project, name)?;
    thread::scope(|scope| -> Result<()> {
        let client = scope.spawn(|| {
            workers::request(
                &root,
                &project,
                name,
                &json!({"action":"run","message":"close"}),
            )
        });
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let state = workers::snapshot(&directory)?;
            if state["status"] == "closing"
                && state["heartbeat_at"].as_f64() > state["last_activity_at"].as_f64()
                && state["activity_age_ms"]
                    .as_u64()
                    .is_some_and(|age| age >= 3900)
            {
                assert_eq!(state["running"], true);
                assert!(!directory.join("last.json").exists());
                break;
            }
            ensure!(
                Instant::now() < deadline && !client.is_finished(),
                "No closing heartbeat before worker exit"
            );
            thread::sleep(Duration::from_millis(30));
        }
        assert_eq!(
            client.join().expect("client panicked")?["reason"],
            "complete"
        );
        assert_eq!(workers::snapshot(&directory)?["running"], false);
        Ok(())
    })
}

#[test]
fn managed_slot_reuses_process_with_fresh_session_and_exact_controls() -> Result<()> {
    let (_temp, root, project) = fixture()?;
    let run_dir = root.join("test-run");
    files::private_dir(&run_dir)?;
    let name = "implementer";
    let bind = || {
        profiles::bind_slot(
            &root,
            &run_dir,
            &project,
            &json!({"name":name,"tools":["ask_codex"]}),
        )
    };
    let profile = bind()?;
    let first = workers::converse(&root, &profile, "ask", |question, _| {
        assert_eq!(question["tool"], "ask_codex");
        assert!(bind().is_err());
        assert!(workers::close_slot(&root, &run_dir, name).is_err());
        Ok("one".to_owned())
    })?;
    assert_eq!(first["status"], "idle");
    assert_eq!(first["process_reused"], false);
    assert_eq!(first["turns"], 1);
    assert!(first["sandbox_pid"].is_number());
    assert!(first["controller_pid"].is_number());
    let profile = bind()?;
    let second = workers::converse(&root, &profile, "two", |_, _| unreachable!())?;
    assert_eq!(second["status"], "idle");
    assert_eq!(second["process_reused"], true);
    assert_eq!(second["sandbox_pid"], first["sandbox_pid"]);
    assert_eq!(second["controller_pid"], first["controller_pid"]);
    assert_ne!(second["session_id"], first["session_id"]);
    assert!(second["timings"]["cold"].is_null());
    assert!(workers::converse(&root, &profile, "stale", |_, _| unreachable!()).is_err());
    assert_eq!(second["turns"], 1);
    assert!(
        second["timings"]["reset"]
            .as_array()
            .is_some_and(|samples| !samples.is_empty())
    );
    assert!(
        workers::request(
            &root,
            &run_dir,
            name,
            &json!({"action":"cancel","id":first["session_id"]})
        )
        .is_err()
    );
    assert!(
        workers::request(
            &root,
            &run_dir,
            name,
            &json!({"action":"run","message":"direct"})
        )
        .is_err()
    );
    let changed = profiles::bind_slot(
        &root,
        &run_dir,
        &project,
        &json!({"name":name,"tools":["read"]}),
    )?;
    assert_ne!(changed["scope"], profile["scope"]);
    let third = workers::converse(&root, &changed, "three", |_, _| unreachable!())?;
    assert_eq!(third["process_reused"], false);
    assert_eq!(third["active_tools"], json!(["read"]));
    workers::close_slot(&root, &run_dir, name)?;
    assert_eq!(
        workers::snapshot(&profiles::directory(&root, &run_dir, name)?)?["running"],
        false
    );
    Ok(())
}

#[test]
fn stale_slot_handle_cannot_restart_after_explicit_close() -> Result<()> {
    let (_temp, root, project) = fixture()?;
    let run_dir = root.join("test-run");
    files::private_dir(&run_dir)?;
    let name = "implementer";
    let bind = || {
        profiles::bind_slot(
            &root,
            &run_dir,
            &project,
            &json!({"name":name,"idle_seconds":1,"tools":["ask_codex"]}),
        )
    };
    let directory = profiles::directory(&root, &run_dir, name)?;
    let cold = bind()?;
    let first = workers::converse(&root, &cold, "one", |_, _| unreachable!())?;
    assert_eq!(first["status"], "idle");
    let warm = bind()?;
    assert_eq!(warm["scope"], cold["scope"]);
    workers::close_slot(&root, &run_dir, name)?;
    assert_eq!(workers::snapshot(&directory)?["running"], false);

    for (profile, message) in [(&cold, "stale-cold"), (&warm, "stale-warm")] {
        let result = workers::converse(&root, profile, message, |_, _| unreachable!());
        if workers::snapshot(&directory)?["running"] == true {
            let _ = workers::close_slot(&root, &run_dir, name);
        }
        assert!(result.is_err(), "{message}");
        assert_eq!(
            workers::snapshot(&directory)?["running"],
            false,
            "{message}"
        );
    }

    let fresh = bind()?;
    let resumed = workers::converse(&root, &fresh, "fresh", |_, _| unreachable!())?;
    assert_eq!(resumed["status"], "idle");
    assert_ne!(resumed["session_id"], first["session_id"]);
    let force = |value: Value| {
        profiles::bind_slot(
            &root,
            &run_dir,
            &project,
            &json!({"name":name,"idle_seconds":1,"tools":["ask_codex"],"fresh":value}),
        )
    };
    assert!(force(json!("true")).is_err());
    assert_eq!(bind()?["scope"], fresh["scope"]);
    assert_ne!(force(json!(true))?["scope"], fresh["scope"]);
    workers::close_slot(&root, &run_dir, name)?;
    assert_eq!(workers::snapshot(&directory)?["running"], false);
    Ok(())
}

#[test]
fn slot_rechecks_claim_files_before_reuse_and_dispatch() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let (_temp, root, project) = fixture()?;
    std::fs::write(project.join("seed"), "input")?;
    for args in [
        &["init", "-q"][..],
        &["add", "seed"],
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            "Initial",
        ],
    ] {
        assert!(
            files::clean_command("git")
                .current_dir(&project)
                .args(args)
                .status()?
                .success()
        );
    }
    let run = files::private_dir(&root.join("run"))?;
    let bind = || {
        profiles::bind_slot(
            &root,
            &run,
            &project,
            &json!({"name":"implementer","context":["seed"],"write":["new.txt"],"idle_seconds":3}),
        )
    };
    let assign = |profile: &Value| workers::converse(&root, profile, "one", |_, _| unreachable!());
    let initial = bind()?;
    assign(&initial)?;
    let seed = Path::new(initial["workspace"].as_str().unwrap()).join("seed");
    std::fs::set_permissions(seed, std::fs::Permissions::from_mode(0o644))?;
    let first = bind()?;
    assert_ne!(first["scope"], initial["scope"]);
    assign(&first)?;
    let file = |profile: &Value| Path::new(profile["workspace"].as_str().unwrap()).join("new.txt");
    std::fs::write(file(&first), "old output")?;
    let second = bind()?;
    assert_ne!(second["scope"], first["scope"]);
    assert!(!file(&second).exists());
    assign(&second)?;
    let third = bind()?;
    assert_eq!(third["scope"], second["scope"]);
    std::fs::write(file(&third), "late output")?;
    assert!(assign(&third).is_err());
    let state = workers::snapshot(&profiles::directory(&root, &run, "implementer")?)?;
    assert_eq!(state["turns"], 0);
    assert_eq!(state["running"], false);
    Ok(())
}

#[test]
fn failed_reset_never_prompts_old_session() -> Result<()> {
    let (_temp, root, project) = fixture()?;
    let run_dir = root.join("test-run");
    files::private_dir(&run_dir)?;
    for (prompt, name) in [
        ("repeat-session", "implementer"),
        ("cancel-reset", "tester"),
        ("uncleared-reset", "implementer"),
    ] {
        let bind = || {
            profiles::bind_slot(
                &root,
                &run_dir,
                &project,
                &json!({"name":name,"tools":["ask_codex"],"prompt":prompt}),
            )
        };
        let profile = bind()?;
        let first = workers::converse(&root, &profile, "one", |_, _| unreachable!())?;
        assert_eq!(first["status"], "idle");
        assert_eq!(first["turns"], 1);
        let profile = bind()?;
        let failed = workers::converse(&root, &profile, "two", |_, _| unreachable!());
        assert!(failed.is_err(), "{prompt}");
        let state = workers::snapshot(&profiles::directory(&root, &run_dir, name)?)?;
        assert_eq!(state["turns"], 0, "{prompt}");
        assert_ne!(state["result"], json!("two"), "{prompt}");
    }
    Ok(())
}
