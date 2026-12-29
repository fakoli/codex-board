mod installation {
    use anyhow::{Context, Result, ensure};
    use codex_board::files::{run_bounded, snapshot};
    use serde_json::{Value, json};
    use std::ffi::OsStr;
    use std::fs;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::Duration;

    const BOARD: &str = env!("CARGO_BIN_EXE_codex-board");

    fn command(home: &Path, program: impl AsRef<OsStr>) -> Command {
        let mut cmd = Command::new(program);
        cmd.env_clear()
            .env("HOME", home)
            .env("CODEX_HOME", home.join("client"))
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("LANG", "C")
            .env("ALL_PROXY", "http://127.0.0.1:1")
            .current_dir(home);
        cmd
    }

    fn run(cmd: &mut Command) -> Result<Value> {
        let output = run_bounded(cmd, None, Duration::from_secs(45), 1024 * 1024)?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    }

    // A fresh process per project proves discovery without a warm session or skill cache.
    fn discover(home: &Path, project: &Path) -> Result<Vec<Value>> {
        let mut server = command(home, "codex")
            .args([
                "app-server",
                "--disable",
                "remote_plugin",
                "--disable",
                "in_app_updates",
            ])
            .current_dir(project)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut input = server.stdin.take().unwrap();
        let output = server.stdout.take().unwrap();
        let (send, receive) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if let Ok(response) = serde_json::from_str::<Value>(&line)
                    && response["id"].is_number()
                    && send.send(response).is_err()
                {
                    break;
                }
            }
        });
        let response = (|| -> Result<Value> {
            let mut result = Value::Null;
            for request in [
                json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"board_test","version":"1.0"}}}),
                json!({"method":"initialized","params":{}}),
                json!({"id":2,"method":"skills/list","params":{"cwds":[project],"forceReload":true}}),
            ] {
                writeln!(input, "{request}")?;
                if request["id"].is_number() {
                    let reply = receive.recv_timeout(Duration::from_secs(15))?;
                    ensure!(
                        reply["id"] == request["id"] && reply.get("result").is_some(),
                        "Codex app-server rejected {}",
                        request["method"]
                    );
                    result = reply["result"].clone();
                }
            }
            Ok(result)
        })();
        drop(input);
        let _ = server.kill();
        server.wait()?;
        let result = response?;
        let row = &result["data"][0];
        assert_eq!(row["cwd"], json!(project));
        Ok(row["skills"]
            .as_array()
            .context("Missing skills")?
            .iter()
            .filter(|skill| skill["pluginId"] == "codex-board@codex-board")
            .cloned()
            .collect())
    }

    #[test]
    fn install_reinstall_discover_and_remove() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let home = temporary.path().canonicalize()?;
        let client = home.join("client");
        let registry = home.join("private state");
        let first = home.join("first");
        let second = home.join("second");
        for path in [&client, &first, &second] {
            fs::create_dir(path)?;
        }
        let config = client.join("config.toml");
        fs::write(&config, "[plugins.\"unrelated@local\"]\nenabled = true\n")?;
        let unrelated = client.join("plugins/cache/local/unrelated/0.1.0");
        fs::create_dir_all(&unrelated)?;
        fs::write(unrelated.join("marker"), "untouched")?;
        let setup = |root: &Path, action: &str| {
            run(command(&home, BOARD).arg("--root").arg(root).arg(action))
        };
        let result = setup(&registry, "install")?;
        assert_eq!(result["installed"], true);
        let plugin = Path::new(result["plugin"].as_str().unwrap());
        let installed = plugin.join("bin/codex-board");
        let distribution = registry.join("distribution");
        assert_eq!(result["binary"], json!(installed));
        assert_eq!(result["distribution"], json!(distribution));
        assert_eq!(registry.metadata()?.permissions().mode() & 0o777, 0o700);
        fs::write(registry.join("journal"), "private state")?;
        let other_client = home.join("other-client");
        fs::create_dir(&other_client)?;
        for action in ["install", "uninstall"] {
            assert!(setup(&home.join("other"), action).is_err());
            assert!(
                run(command(&home, BOARD)
                    .env("CODEX_HOME", &other_client)
                    .arg("--root")
                    .arg(&registry)
                    .arg(action))
                .is_err()
            );
        }
        for extra in [
            distribution.join("plugin/unmanaged"),
            plugin.join("unmanaged"),
        ] {
            fs::write(&extra, "preserve")?;
            for action in ["install", "uninstall"] {
                assert!(setup(&registry, action).is_err());
                assert_eq!(fs::read_to_string(&extra)?, "preserve");
            }
            fs::remove_file(extra)?;
        }
        assert_eq!(setup(&registry, "install")?, result);
        // Stage older and newer fixture versions with the real Codex CLI.
        // The in-place installer must validate the version it is replacing.
        for version in ["0.0.9", "0.2.0"] {
            for name in [".codex-plugin/plugin.json", "package.json"] {
                let path = distribution.join("plugin").join(name);
                let mut descriptor: Value = serde_json::from_slice(&fs::read(&path)?)?;
                descriptor["version"] = json!(version);
                fs::write(path, serde_json::to_vec(&descriptor)?)?;
            }
            let replaced = run(command(&home, "codex").args([
                "plugin",
                "add",
                "codex-board@codex-board",
                "--json",
            ]))?;
            let previous = plugin.parent().unwrap().join(version);
            assert_eq!(replaced["installedPath"], json!(previous));
            let extra = previous.join("unmanaged");
            fs::write(&extra, "preserve")?;
            assert!(setup(&registry, "install").is_err());
            assert_eq!(fs::read_to_string(&extra)?, "preserve");
            fs::remove_file(extra)?;
            assert_eq!(setup(&registry, "install")?, result);
            assert!(!previous.exists());
        }
        let mut files = snapshot(plugin)?;
        assert_eq!(files.len(), 9);
        for name in [
            ".codex-plugin/plugin.json",
            "skills/codex-board/SKILL.md",
            "skills/codex-board/agents/openai.yaml",
            "extensions/coordination.js",
            "extensions/worker.mjs",
            "package.json",
            "LICENSE",
            "NOTICE",
            "bin/codex-board",
        ] {
            let original = if name == "bin/codex-board" {
                Path::new(BOARD).to_owned()
            } else {
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../plugin")
                    .join(name)
            };
            ensure!(
                files.remove(name).context("Missing plugin file")? == fs::read(original)?,
                "Unexpected installed bytes for {name}"
            );
        }
        assert!(
            command(&home, &installed)
                .current_dir(&second)
                .arg("--help")
                .output()?
                .status
                .success()
        );
        for project in [&first, &second] {
            let skills = discover(&home, project)?;
            assert_eq!(skills.len(), 1);
            assert_eq!(skills[0]["name"], "codex-board:codex-board");
            assert_eq!(skills[0]["enabled"], true);
            assert_eq!(
                skills[0]["path"],
                json!(plugin.join("skills/codex-board/SKILL.md"))
            );
        }
        let removed = run(command(&home, &installed)
            .arg("--root")
            .arg(&registry)
            .arg("uninstall"))?;
        assert_eq!(removed["installed"], false);
        assert_eq!(setup(&registry, "uninstall")?, removed);
        assert!(!plugin.exists() && !distribution.exists());
        assert!(discover(&home, &first)?.is_empty());
        let preserved = fs::read_to_string(config)?;
        assert!(preserved.contains("unrelated@local") && !preserved.contains("codex-board"));
        assert_eq!(fs::read_to_string(unrelated.join("marker"))?, "untouched");
        assert_eq!(
            fs::read_to_string(registry.join("journal"))?,
            "private state"
        );
        Ok(())
    }
}
#[path = "common/pi.rs"]
mod pi;

use anyhow::{Context, Result, ensure};
use codex_board::files::{clean_command, private_dir, run_bounded};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

fn invoke(root: &Path, project: &Path, args: &[&str]) -> Result<std::process::Output> {
    run_bounded(
        clean_command(env!("CARGO_BIN_EXE_codex-board"))
            .arg("--root")
            .arg(root)
            .arg("--project")
            .arg(project)
            .args(["--json", "worker"])
            .args(args),
        None,
        Duration::from_secs(20),
        1024 * 1024,
    )
}

fn direct(root: &Path, project: &Path, args: &[&str]) -> Result<Value> {
    let output = invoke(root, project, args)?;
    ensure!(
        output.status.success(),
        "Worker command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[test]
fn direct_worker_commands() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let project = temp.path().canonicalize()?;
    let other = private_dir(&project.join("other"))?;
    let root = project.join("registry");
    pi::configure(&root, "", false)?;
    let call = |args: &[&str]| direct(&root, &project, args);
    assert_eq!(call(&["list"])?, json!([]));
    assert_eq!(call(&["roles"])?["implementer"]["idle_seconds"], 300);
    assert_eq!(
        call(&["capabilities"])?["fixture/fixture"]["context_window"],
        262144
    );
    assert_eq!(
        call(&[
            "define",
            "sketch",
            "private-role",
            "--kind",
            "validation",
            "--thinking",
            "low",
            "--model",
            "fixture/fixture",
            "--tools",
            "ask_codex",
            "--context-window",
            "65536",
            "--prompt",
            "private-prompt",
            "--idle-seconds",
            "12"
        ])?["name"],
        "sketch"
    );
    let binding = call(&["bind", "sketch"])?;
    assert_eq!(binding["thinking"], "low");
    assert_eq!(binding["context_window"], 65536);
    assert_eq!(binding["tools"], json!(["ask_codex"]));
    assert_eq!(binding["idle_seconds"], 12);
    assert_eq!(binding["prompt"], "private-prompt");
    let second = direct(&root, &other, &["bind", "sketch"])?;
    assert_ne!(binding["workspace"], second["workspace"]);
    assert_eq!(call(&["list"])?.as_array().map(Vec::len), Some(1));
    assert_eq!(call(&["list", "--all"])?.as_array().map(Vec::len), Some(2));
    call(&["bind", "reviewer", "--tools", "ask_codex"])?;
    for args in [
        &["run", "sketch", "first", "sketch", "second"][..],
        &["run", "sketch", "first", "reviewer"],
        &["run", "sketch", "first", "missing", "second"],
        &["run", "sketch", "first", "reviewer", "   "],
        &["show", "../invalid"],
        &["last", "sketch"],
    ] {
        assert!(call(args).is_err());
    }
    assert_eq!(call(&["history", "sketch"])?, json!([]));
    assert_eq!(call(&["show", "sketch"])?["status"], "new");

    let results = call(&[
        "run",
        "--more",
        "sketch",
        "private-handoff",
        "reviewer",
        "ask",
    ])?;
    assert_eq!(results[0]["name"], "sketch");
    assert_eq!(results[0]["result"], "private-handoff");
    assert_eq!(results[1]["name"], "reviewer");
    assert_eq!(results[1]["status"], "waiting");
    let list = call(&["list", "--all"])?;
    assert_eq!(list.as_array().map(Vec::len), Some(3));
    for private in [
        "private-role",
        "private-prompt",
        "private-handoff",
        "Continue?",
        "source_hashes",
        "partial_result",
        "question",
        "requests",
        "tool_calls",
    ] {
        assert!(
            !list.to_string().contains(private),
            "Roster exposed {private}"
        );
    }
    let session = results[1]["session_id"]
        .as_str()
        .context("Missing session")?;
    let question = results[1]["question"]["id"]
        .as_str()
        .context("Missing question")?;
    assert!(call(&["reply", "reviewer", session, "wrong"]).is_err());
    assert!(call(&["cancel", "reviewer", question]).is_err());
    assert_eq!(
        call(&["steer", "reviewer", session, "correction"])?["accepted"],
        true
    );
    assert_eq!(
        call(&["follow", "reviewer", session, "follow-up"])?["queued"],
        true
    );
    assert_eq!(
        call(&["reply", "reviewer", question, "accepted"])?["result"],
        "accepted"
    );
    for result in results.as_array().context("Missing results")? {
        assert_eq!(
            call(&[
                "close",
                result["name"].as_str().context("Missing name")?,
                result["session_id"].as_str().context("Missing session")?
            ])?["reason"],
            "explicit_close"
        );
    }
    assert_eq!(call(&["last", "sketch"])?["result"], "private-handoff");
    assert_eq!(call(&["history", "sketch"])?[0]["reason"], "explicit_close");
    assert_eq!(direct(&root, &other, &["history", "sketch"])?, json!([]));
    let next = call(&["run", "sketch", "ask"])?;
    assert_ne!(next["session_id"], results[0]["session_id"]);
    let mixed = invoke(
        &root,
        &project,
        &["run", "sketch", "refuse", "reviewer", "independent"],
    )?;
    assert!(!mixed.status.success());
    let batch: Value = serde_json::from_slice(&mixed.stdout)?;
    assert!(batch[0]["error"].is_string());
    assert_eq!(batch[1]["result"], "independent");
    assert_eq!(
        call(&[
            "cancel",
            "sketch",
            next["session_id"].as_str().context("Missing session")?
        ])?["reason"],
        "cancelled"
    );
    assert_eq!(call(&["last", "sketch"])?["result"], "private-handoff");
    assert_ne!(
        call(&["bind", "sketch", "--fresh"])?["scope"],
        binding["scope"]
    );
    assert!(
        call(&["list", "--all"])?
            .as_array()
            .context("Missing list")?
            .iter()
            .all(|r| r["running"] == false)
    );
    Ok(())
}

#[test]
fn multi_worker_batch_starts_before_either_finishes() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let project = temp.path().canonicalize()?;
    let root = project.join("registry");
    pi::configure(&root, "", false)?;
    let call = |args: &[&str]| direct(&root, &project, args);
    call(&["bind", "tester"])?;
    call(&["bind", "reviewer"])?;
    std::thread::scope(|scope| -> Result<()> {
        let batch = scope.spawn(|| call(&["run", "tester", "slow", "reviewer", "slow"]));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !call(&["list"])?
            .as_array()
            .context("Missing worker roster")?
            .iter()
            .all(|row| row["status"] == "busy")
        {
            ensure!(
                !batch.is_finished() && std::time::Instant::now() < deadline,
                "Workers did not overlap"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let results = batch.join().expect("batch thread failed")?;
        assert_eq!(results[0]["name"], "tester");
        assert_eq!(results[1]["name"], "reviewer");
        assert_eq!(results[0]["reason"], "complete");
        assert_eq!(results[1]["reason"], "complete");
        Ok(())
    })
}

mod common;

// Each CLI invocation exits. The same run, journal and pending Pi RPC must survive.
const RECONNECT: &str = r#"
    globalThis.stage=0;
    return ask(profile.kind==="review" ? "run_checks" : "anvil_packet",{});
  case "extension_ui_response":
    if(profile.kind==="review"){
        if(!JSON.parse(value).passed) process.exit(1);
        return settle(JSON.stringify({verdict:"pass",summary:"Checked the sample",evidence:{C1:"Observed the expected 1"}}));
    }
    switch(++globalThis.stage) {
      case 1:return ask("board_post",{to:"codex",kind:"question",body:"Which fixture?"});
      case 2:return ask("ask_codex",{question:"Which output?"});
      case 3:
        if(value!=="one") process.exit(2);
        return ask("board_inbox",{park:true});
      case 4:
        if (JSON.parse(value).map(e=>e.body).join(",") !== "Sample,Allowed") process.exit(3);
        return ask("board_inbox",{park:true});
      case 5:
        if (JSON.parse(value).length !== 1 || JSON.parse(value)[0].body !== "Next") process.exit(4);
        fs.writeFileSync("sample.mjs","console.log(1); // candidate\n");
        return ask("run_checks",{});
      case 6: return settle("Edited the sample.");
    }
"#;

#[test]
fn independent_clients_recover_without_automatic_submission() -> Result<()> {
    use codex_board::files::write_new;
    use std::{fs, os::unix::fs::PermissionsExt, thread, time::Instant};
    common::fixture(|fixture| {
        let root = fixture.root.join("registry");
        pi::configure(&root, RECONNECT, false)?;
        let path = std::env::var_os("PATH").context("PATH")?;
        let invoke_with = |args: &[&str], path: &std::ffi::OsStr| -> Result<Value> {
            let result = run_bounded(
                clean_command(env!("CARGO_BIN_EXE_codex-board"))
                    .arg("--root")
                    .arg(&root)
                    .arg("--project")
                    .arg(&fixture.repo)
                    .env("PATH", path)
                    .args(args),
                None,
                Duration::from_secs(30),
                1024 * 1024,
            )?;
            ensure!(
                result.status.success(),
                "{args:?} failed: {}",
                String::from_utf8_lossy(&result.stderr)
            );
            Ok(serde_json::from_slice(&result.stdout)?)
        };
        let invoke = |args: &[&str]| invoke_with(args, &path);
        let status = || invoke(&["status"]);
        let until = |expected: &str| -> Result<Value> {
            let start = Instant::now();
            loop {
                let state = status()?;
                let row = &state["tasks"][0];
                if row["phase"] == expected
                    // A completed wait can appear while Pi is entering its second park.
                    && (expected != "parked"
                        || (row["activity"]["stage"] == "peer_wait"
                            && row["activity"]["timings"]["peer_wait"][0].is_number()))
                    && (matches!(expected, "waiting" | "parked") || row["writer"] != true)
                {
                    return Ok(state);
                }
                ensure!(
                    start.elapsed() < Duration::from_secs(30)
                        && !matches!(
                            row["phase"].as_str(),
                            Some("refused" | "reconcile" | "review_blocked")
                        ),
                    "Expected {expected}, got {row}"
                );
                thread::sleep(Duration::from_millis(40));
            }
        };
        assert!(status()?["run_id"].is_null());
        for path in ["registry", "elsewhere/../registry"] {
            let denied = clean_command(env!("CARGO_BIN_EXE_codex-board"))
                .current_dir(&fixture.repo)
                .args(["--root", path, "worker", "list"])
                .output()?;
            assert!(!denied.status.success());
            assert!(!fixture.repo.join("registry").exists());
        }
        assert!(invoke(&["doctor"])?["models"]["fixture/fixture"].is_object());
        let bin = tempfile::tempdir_in(&fixture.root)?;
        let selector = bin.path().join("anvil-rs");
        std::os::unix::fs::symlink(codex_board::anvil::require_cli()?, bin.path().join("real"))?;
        fs::write(
            &selector,
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then exec cat "${0%/*}/banner"; fi
exec "${0%/*}/real" "$@"
"#,
        )?;
        fs::set_permissions(&selector, fs::Permissions::from_mode(0o700))?;
        let selected_path = std::env::join_paths(
            std::iter::once(bin.path().to_owned()).chain(std::env::split_paths(&path)),
        )?;
        for version in ["0.1.0", "0.2.0"] {
            fs::write(bin.path().join("banner"), format!(" anvil-rs {version}\n"))?;
            assert_eq!(
                invoke_with(&["doctor"], &selected_path)?["anvil_rs"],
                version
            );
        }
        for invalid in [
            "",
            "0.2.0",
            "anvil-rs 0.2.0-rc1",
            "anvil-rs 0.3.0",
            "anvil-rs 0.2.0\nextra",
        ] {
            fs::write(bin.path().join("banner"), invalid)?;
            let error = invoke_with(&["doctor"], &selected_path).unwrap_err();
            assert!(
                error.to_string().contains("Expected Anvil State-RS"),
                "{error}"
            );
        }
        assert!(invoke(&["preview", "demo", "demo"]).is_err());
        assert!(invoke(&["start", "demo", "--jobs", "0"]).is_err());
        for (index, invalid) in [
            json!({"other:T001":{}}),
            json!({"demo:T001":{"review":{"node":true}}}),
            json!({"demo:T001":{"options":{"tools":["write"]}}}),
            json!({"demo:T001":{"name":"reviewer"}}),
            json!({"demo:T001":{"options":{"context":["absent"]}}}),
            json!({"demo:T001":{"review":{"thinking":"unavailable"}}}),
        ]
        .into_iter()
        .enumerate()
        {
            let path = fixture.root.join(format!("brief-{index}.json"));
            write_new(&path, &invalid)?;
            assert!(invoke(&["start", "demo", "--brief", path.to_str().unwrap()]).is_err());
        }
        assert!(status()?["run_id"].is_null());
        assert_eq!(fixture.anvil(&["status"])?["active_claim_count"], 0);
        let anvil = codex_board::anvil::Anvil::new(&fixture.repo)?;
        // Occupy the same files in an unselected plan so start cannot dispatch.
        fixture.add_plan("hold", common::PRD)?;
        let lease = anvil.claim("hold:T001", "other", "hold-1", 1, &fixture.head()?)?;
        invoke(&[
            "worker",
            "define",
            "short",
            "Complete the assignment.",
            "--idle-seconds",
            "1",
        ])?;
        let brief = fixture.root.join("brief.json");
        write_new(&brief, &json!({"demo:T001":{"name":"short"}}))?;
        let start = [
            "start",
            "demo",
            "--more",
            "--brief",
            brief.to_str().unwrap(),
        ];
        let race = thread::scope(|scope| {
            let a = scope.spawn(|| invoke(&start));
            let b = scope.spawn(|| invoke(&start));
            [a.join().unwrap(), b.join().unwrap()]
        });
        assert_eq!(race.iter().filter(|r| r.is_ok()).count(), 1, "{race:?}");
        let run_id = race.iter().flatten().next().unwrap()["run_id"]
            .as_str()
            .unwrap();
        let directory = root
            .join("runs")
            .join(codex_board::files::digest(
                fixture.repo.as_os_str().as_encoded_bytes(),
            ))
            .join(run_id);
        let metadata = directory.join("run.json");
        let mut run = codex_board::files::read_json(&metadata)?;
        assert_eq!(run["attempts"], json!({}));
        anvil.release(&lease, "Release the fixture reservation")?;
        // Recreate an interruption between persisting this offer and publishing
        // its journal binding. Only resume can issue the first dispatch ticket.
        let task = "demo:T001";
        let attempt = codex_board::files::id();
        let mut pending = run["brief"][task].clone();
        pending["offer"] = invoke(&["preview", "demo"])?["offers"][0].clone();
        pending["task_id"] = json!(task);
        pending["name"] = json!("short");
        pending["attempt"] = json!(attempt);
        pending["run_id"] = json!(run_id);
        pending["phase"] = json!("offered");
        let record_path = directory.join(format!("attempts/{attempt}.json"));
        write_new(&record_path, &pending)?;
        run["attempts"][task] = json!(attempt);
        run["slots"]["short"] = json!(attempt);
        codex_board::files::atomic_json(&metadata, &run)?;
        assert_eq!(status()?["tasks"][0]["next_step"], "resume");
        // A persisted launch ticket without a live writer is still resumable.
        pending["ticket"] = json!(codex_board::files::id());
        codex_board::files::atomic_json(&record_path, &pending)?;
        assert_eq!(status()?["tasks"][0]["next_step"], "resume");
        assert_eq!(invoke(&["resume"])?["dispatched"][0]["attempt"], attempt);
        assert_eq!(invoke(&["resume"])?["dispatched"], json!([]));
        let state = until("waiting")?;
        assert_eq!(state["tasks"][0]["activity"]["stage"], "ask_codex");
        let update = invoke(&["wait", "--timeout", "0"])?;
        assert_eq!(update["active"][0]["activity"]["stage"], "ask_codex");
        let detail = invoke(&["diagnose", task, "--anvil"])?;
        assert_eq!(detail["notice"], "waiting_for_answer");
        assert_eq!(detail["router"]["status"], "unavailable");
        assert!(detail["elapsed_ms"].is_number() && detail["stage_elapsed_ms"].is_number());
        assert!(detail.get("question").is_none() && detail.get("session_id").is_none());
        // An asynchronous question and a blocking decision need separate answers.
        let message = state["questions"][0]["id"]
            .as_str()
            .context("Missing inbox question")?;
        assert_eq!(state["questions"][0]["body"], "Which fixture?");
        invoke(&["reply", message, "Sample"])?;
        let question = state["questions"][1]["id"]
            .as_str()
            .context("Missing question")?;
        assert!(invoke(&["close"]).is_err());
        assert_eq!(invoke(&["pause"])?["paused"], true);
        // Hold a real journal write open. The client must flag the stage
        // before the lock clears, then continue with the same request.
        let mut database = rusqlite::Connection::open(directory.join("journal.sqlite3"))?;
        let guard = database.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut delayed = clean_command(env!("CARGO_BIN_EXE_codex-board"))
            .arg("--root")
            .arg(&root)
            .arg("--project")
            .arg(&fixture.repo)
            .args(["post", "short", "Allowed", "--request-id", "same"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        let stderr = delayed.stderr.take().context("diagnostic stream")?;
        let (send_line, line) = std::sync::mpsc::channel();
        thread::spawn(move || {
            use std::io::BufRead;
            let mut text = String::new();
            let _ = std::io::BufReader::new(stderr).read_line(&mut text);
            let _ = send_line.send(text);
        });
        let alert = line.recv_timeout(Duration::from_secs(3))?;
        assert!(alert.contains("Slow Board reply at post"), "{alert}");
        assert!(delayed.try_wait()?.is_none());
        guard.commit()?;
        assert!(delayed.wait()?.success());
        let send = || invoke(&["post", "short", "Allowed", "--request-id", "same"]);
        assert_eq!(send()?, send()?);
        assert_eq!(status()?["questions"][0]["id"], question);
        assert!(invoke(&["reply", "stale", "one"]).is_err());
        invoke(&["reply", question, "one"])?;
        assert!(invoke(&["reply", question, "two"]).is_err());
        // The first park consumes the earlier post and asynchronous answer.
        // The replay and the decision already delivered by ask_codex stay out.
        let parked = until("parked")?;
        let row = &parked["tasks"][0];
        assert_eq!(row["next_step"], "post");
        assert_eq!(row["activity"]["stage"], "peer_wait");
        assert!(row["session_id"].is_string());
        assert!(row["activity"]["model_turns"].is_number());
        assert_eq!(
            invoke(&["diagnose", task])?["notice"],
            "waiting_for_message"
        );
        assert_eq!(row["session_id"], state["tasks"][0]["session_id"]);
        let sent = send()?;
        assert_eq!(sent["recipient_attempt"], attempt);
        assert!(invoke(&["post", "short", "Wrong", "--attempt", "stale"]).is_err());
        let still = invoke(&["wait", "--timeout", "0"])?;
        assert_eq!(still["active"][0]["phase"], "parked");
        assert_eq!(
            still["active"][0]["activity"]["model_turns"],
            row["activity"]["model_turns"]
        );
        // A parked author stays active beyond its one-second idle limit.
        thread::sleep(Duration::from_millis(1200));
        let held = status()?;
        let slot = &held["slots"]["short"];
        assert_eq!(slot["running"], true);
        assert!(slot["idle_until"].is_null());
        assert_eq!(slot["session_id"], row["session_id"]);
        let held_row = &held["tasks"][0];
        assert_eq!(held_row["phase"], "parked");
        assert_eq!(held_row["session_id"], row["session_id"]);
        assert_eq!(
            held_row["activity"]["model_turns"],
            row["activity"]["model_turns"]
        );
        let wake = || {
            invoke(&[
                "post",
                "short",
                "Next",
                "--attempt",
                &attempt,
                "--request-id",
                "next",
            ])
        };
        let received = wake()?;
        let candidate = until("candidate")?;
        assert_eq!(wake()?, received);
        assert_eq!(candidate["tasks"][0]["session_id"], row["session_id"]);
        let late = invoke(&["post", "short", "Later", "--attempt", &attempt])?;
        assert_eq!(late["queued_for_codex"], true);
        assert_eq!(late["original_attempt"], attempt);
        assert_eq!(
            status()?["tasks"][0]["commit"],
            candidate["tasks"][0]["commit"]
        );
        assert_eq!(candidate["paused"], true);
        assert_eq!(candidate["tasks"][0]["status"], "claimed");
        let events = invoke(&["messages"])?;
        let seq = events["events"].as_array().unwrap().last().unwrap()["seq"].to_string();
        invoke(&["ack", &seq])?;
        assert_eq!(invoke(&["messages"])?["events"], json!([]));
        assert_eq!(invoke(&["wait", "--timeout", "0"])?["events"], json!([]));
        let interrupted_launch = |stage: &str| -> Result<()> {
            let mut record = codex_board::files::read_json(&record_path)?;
            record["phase"] = json!(stage);
            record["ticket"] = json!(codex_board::files::id());
            codex_board::files::atomic_json(&record_path, &record)?;
            // A live child may be accepting the ticket. Leave it alone.
            let writer = codex_board::files::private_lock(&record_path.with_extension("lock"))?;
            writer.lock()?;
            assert_eq!(invoke(&["resume"])?["dispatched"], json!([]));
            assert_eq!(codex_board::files::read_json(&record_path)?, record);
            drop(writer);
            assert_eq!(status()?["tasks"][0]["next_step"], "resume");
            let next = invoke(&["resume"])?;
            assert_eq!(next["dispatched"].as_array().unwrap().len(), 1);
            assert_eq!(next["dispatched"][0]["phase"], stage);
            Ok(())
        };
        interrupted_launch("verifying")?;
        let verified = until("verified")?;
        let row = &verified["tasks"][0];
        assert_ne!(row["session_id"], row["verifier"]);
        assert_eq!(row["verdict"], "pass");
        assert_eq!(row["status"], "claimed");
        // Pause a single status reader after Anvil has listed the claim.
        // Submit through the ordinary clients while that reply is in flight.
        let done = thread::scope(|scope| -> Result<Value> {
            let gate = tempfile::tempdir_in(&fixture.root)?;
            let bin = gate.path();
            std::os::unix::fs::symlink(codex_board::anvil::require_cli()?, bin.join("real"))?;
            let selector = bin.join("anvil-rs");
            fs::write(
                &selector,
                r#"#!/bin/sh
set -eu
dir=${0%/*}
case " $* " in
    *" list --prd demo "*)
        "$dir/real" "$@" > "$dir/list"
        : > "$dir/ready"
        while [ -f "$dir/ready" ]; do sleep 0.02; done
        exec cat "$dir/list" ;;
    *) exec "$dir/real" "$@" ;;
esac
"#,
            )?;
            fs::set_permissions(&selector, fs::Permissions::from_mode(0o700))?;
            let gated_path = std::env::join_paths(
                std::iter::once(bin.to_owned()).chain(std::env::split_paths(&path)),
            )?;
            let reader = scope.spawn(move || invoke_with(&["status"], &gated_path));
            let ready = bin.join("ready");
            let start = Instant::now();
            while !ready.try_exists()? {
                ensure!(
                    !reader.is_finished() && start.elapsed() < Duration::from_secs(15),
                    "Status did not capture the Anvil list"
                );
                thread::sleep(Duration::from_millis(10));
            }

            let mut accepted = codex_board::files::read_json(&record_path)?;
            // Local completion alone cannot authorize integration.
            let mut inconsistent = accepted.clone();
            inconsistent["phase"] = json!("done");
            codex_board::files::atomic_json(&record_path, &inconsistent)?;
            let snapshot = status()?;
            let row = &snapshot["tasks"][0];
            assert_eq!(row["status"], "claimed");
            assert_eq!(row["phase"], "reconcile");
            assert_eq!(row["next_step"], "reconcile");
            assert_eq!(row["integrated"], false);
            // A child that already consumed its ticket may have submitted.
            accepted["phase"] = json!("submitting");
            assert_eq!(accepted.get("ticket"), Some(&Value::Null));
            codex_board::files::atomic_json(&record_path, &accepted)?;
            assert_eq!(status()?["tasks"][0]["next_step"], "reconcile");
            assert_eq!(invoke(&["resume"])?["dispatched"], json!([]));
            interrupted_launch("submitting")?;
            let done = until("done")?;
            fs::remove_file(ready)?;
            let before = reader.join().expect("status reader panicked")?;
            assert_eq!(before["tasks"][0]["phase"], "verified");
            assert_eq!(before["tasks"][0]["status"], "claimed");
            assert_eq!(before["tasks"][0]["next_step"], "resume");
            Ok(done)
        })?;
        assert_eq!(done["tasks"][0]["status"], "done");
        assert_eq!(done["tasks"][0]["integrated"], false);
        assert_eq!(done["timing"]["handler_ms"]["post"]["count"], 7);
        assert!(
            done["timing"]["handler_ms"]["post"]["misses"]
                .as_u64()
                .unwrap()
                > 0
        );
        assert_eq!(done["timing"]["handler_ms"]["reply"]["count"], 2);
        assert_eq!(done["tasks"][0]["commit"], candidate["tasks"][0]["commit"]);
        assert_eq!(invoke(&["resume"])?["dispatched"], json!([]));
        assert_eq!(invoke(&["close"])?["closed"], true);
        assert!(invoke(&["post", "short", "After close", "--attempt", &attempt]).is_err());
        assert!(invoke(&["resume"]).is_err());
        assert_eq!(fixture.anvil(&["status"])?["active_claim_count"], 0);
        Ok(())
    })
}
