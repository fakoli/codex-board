//! Opt-in real Pi acceptance. No hosted model defaults, credentials or public transcripts.
mod common;
use anyhow::{Context, Result, ensure};
use codex_board::{
    files::{self, git},
    timing,
};
use common::Fixture;
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::BTreeSet,
    env, fs,
    io::{BufRead, BufReader, Read},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[test]
#[ignore = "requires explicit local Pi approval and actual five-minute idle expiry"]
fn native_release() -> Result<()> {
    ensure!(
        env::var("CODEX_BOARD_LIVE").as_deref() == Ok("1"),
        "Only run after opting in to real local inference"
    );
    let path = PathBuf::from(
        env::var_os("CODEX_BOARD_LIVE_CONFIG").context("Specify a private trial configuration")?,
    );
    files::refuse_links(&path)?;
    let info = path.symlink_metadata()?;
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .context("Source checkout")?
        .canonicalize()?;
    ensure!(
        info.is_file() && info.mode() & 0o777 == 0o600 && !path.starts_with(&repo),
        "Expected a private trial JSON outside the repository (0600)"
    );
    if let Some(root) = env::var_os("CODEX_BOARD_TRIAL_ROOT") {
        let root = PathBuf::from(root);
        ensure!(
            root == env::current_dir()?
                && root.file_name().is_some_and(|name| name == "scratch")
                && root.join("client")
                    == env::var_os("CODEX_HOME").context("Missing disposable Codex client")?
                && info.uid() == root.metadata()?.uid()
                && root.join("home") == env::var_os("HOME").context("Missing trial home")?
                && root.join("state")
                    == env::var_os("ANVIL_RS_HOME").context("Missing disposable Anvil state")?,
            "Invalid trial environment"
        );
        let fixture = Fixture {
            repo: root.join("project"),
            prd: root.join("demo.md"),
            root,
        };
        fs::create_dir(&fixture.repo)?;
        git(&fixture.repo, &["init", "-b", "main"])?;
        git(&fixture.repo, &["config", "user.name", "Fixture"])?;
        git(
            &fixture.repo,
            &["config", "user.email", "fixture@example.invalid"],
        )?;
        fs::write(fixture.repo.join("word.txt"), "indigo\n")?;
        git(&fixture.repo, &["add", "word.txt"])?;
        git(&fixture.repo, &["commit", "-m", "Start disposable project"])?;
        fixture.anvil(&["init"])?;
        let mut trial = Trial {
            fixture,
            binary: env!("CARGO_BIN_EXE_codex-board").into(),
            cli: RefCell::new(vec![]),
            reported_delays: RefCell::default(),
        };
        trial.install(&files::read_json(&path)?)?;
        let root = trial.registry();
        let end = std::thread::scope(|scope| -> Result<Value> {
            let binary = &trial.binary;
            let repo = &trial.fixture.repo;
            let idle = scope.spawn(|| live_idle(binary, &root, repo));
            let result = trial.workflow();
            if let Err(error) = &result {
                eprintln!("Inspect live trial: {error}");
            }
            idle.join()
                .map_err(|_| anyhow::anyhow!("Idle trial interrupted"))??;
            result
        })?;
        trial.finish(&end)?;
        trial.call(&["uninstall"])?;
        return Ok(());
    }
    let directory = tempfile::Builder::new().prefix("board-live-").tempdir()?;
    fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700))?;
    let receipt_dir = directory.path().canonicalize()?;
    let root = files::private_dir(&receipt_dir.join("scratch"))?;
    for sub in ["home", "client", "state", "tmp"] {
        files::private_dir(&root.join(sub))?;
    }
    // Preserve interrupted work for reconciliation, including live claims.
    let _ = directory.keep();
    eprintln!("Keep this local trial private: {}", receipt_dir.display());
    let result = Command::new(env::current_exe()?)
        .env_clear()
        .env("PATH", env::var_os("PATH").context("PATH")?)
        .env("LANG", "en_US.UTF-8")
        .env("HOME", root.join("home"))
        .env("TMPDIR", root.join("tmp"))
        .env("CODEX_HOME", root.join("client"))
        .env("ANVIL_RS_HOME", root.join("state"))
        .env("ANVIL_WEB_AUTO_ENROLL", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("CODEX_BOARD_LIVE", "1")
        .env("CODEX_BOARD_LIVE_CONFIG", path)
        .env("CODEX_BOARD_TRIAL_ROOT", &root)
        .current_dir(&root)
        .args(["--exact", "native_release", "--ignored", "--nocapture"])
        .status()?;
    ensure!(
        result.success() && root.join("registry/live-idle.json").is_file(),
        "Trial failed. Preserve its private records for reconciliation."
    );
    files::private_dir(&receipt_dir.join("registry"))?;
    for name in ["registry/live-idle.json", "installed.json", "evidence.json"] {
        fs::rename(root.join(name), receipt_dir.join(name))?;
    }
    // Only the parent removes the scratch directory it created, after closeout.
    fs::remove_dir_all(root)?;
    Ok(())
}

struct Trial {
    fixture: Fixture,
    binary: PathBuf,
    cli: RefCell<Vec<(&'static str, f64)>>,
    reported_delays: RefCell<BTreeSet<String>>,
}
impl Trial {
    fn registry(&self) -> PathBuf {
        self.fixture.root.join("registry")
    }
    fn call(&self, args: &[&str]) -> Result<Value> {
        let mut cmd = files::clean_command(&self.binary);
        cmd.current_dir(&self.fixture.repo)
            .env("CODEX_HOME", self.fixture.root.join("client"))
            .args(["--root"])
            .arg(self.registry())
            .args(args);
        match args[0] {
            "post" => return self.measure_ack(cmd, "post"),
            "reply" => return self.measure_ack(cmd, "reply"),
            "ack" => return self.measure_ack(cmd, "ack"),
            _ => (),
        }
        let output = files::run_bounded(&mut cmd, None, Duration::from_secs(120), 4 << 20)?;
        ensure!(
            output.status.success(),
            "Installed {} failed: {}",
            args[0],
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    }
    fn measure_ack(&self, mut cmd: Command, stage: &'static str) -> Result<Value> {
        cmd.stdout(Stdio::piped());
        let (send, reply) = std::sync::mpsc::channel();
        let start = Instant::now();
        let mut child = cmd.spawn()?;
        let pipe = child.stdout.take().context("Missing Board reply stream")?;
        std::thread::spawn(move || {
            let mut line = Vec::new();
            let read = BufReader::new(pipe.take(4 << 20)).read_until(b'\n', &mut line);
            let _ = send.send((start.elapsed(), read, line));
        });
        let threshold = Duration::from_millis(timing::TARGET_MS);
        let first = reply.recv_timeout(threshold.saturating_sub(start.elapsed()));
        let alerted = first.is_err() && timing::flag_slow(stage, start.elapsed());
        let Ok((elapsed, read, line)) =
            first.or_else(|_| reply.recv_timeout(Duration::from_secs(120)))
        else {
            let _ = child.kill();
            child.wait()?;
            anyhow::bail!("No installed Board acknowledgment at {stage}");
        };
        if !alerted {
            timing::flag_slow(stage, elapsed);
        }
        let status = child.wait()?;
        read?;
        ensure!(
            status.success() && line.last() == Some(&b'\n'),
            "Installed {stage} did not acknowledge"
        );
        self.cli
            .borrow_mut()
            .push((stage, elapsed.as_secs_f64() * 1000.0));
        Ok(serde_json::from_slice(&line)?)
    }

    fn install(&mut self, config: &Value) -> Result<()> {
        ensure!(
            config["trust_local"] == true
                && config["allow_node_tests"] == true
                && config["allow_model"]
                    .as_array()
                    .is_some_and(|items| items.len() == 1)
                && config
                    .as_object()
                    .is_some_and(|obj| obj.keys().all(|key| matches!(
                        key.as_str(),
                        "trust_local"
                            | "allow_node_tests"
                            | "allow_model"
                            | "anvil_origin"
                            | "models_file"
                            | "pi"
                    ))),
            "Choose one explicitly approved local model and opt in to disposable Node probes"
        );
        let install = self.call(&["install"])?;
        let installed = PathBuf::from(
            install["binary"]
                .as_str()
                .context("Missing installed CLI")?,
        );
        ensure!(
            fs::read(&installed)? == fs::read(&self.binary)?,
            "Installed binary differs from the candidate"
        );
        self.binary = installed;
        let model = config["allow_model"][0]
            .as_str()
            .context("Select a model")?;
        let mut args = vec![
            "init",
            "--trust-local",
            "--allow-node-tests",
            "--allow-model",
            model,
        ];
        for (key, flag) in [
            ("models_file", "--models-file"),
            ("pi", "--pi"),
            ("anvil_origin", "--anvil-origin"),
        ] {
            if key == "models_file" || config.get(key).is_some() {
                let value = config[key]
                    .as_str()
                    .context("Invalid live configuration field")?;
                ensure!(
                    key == "anvil_origin" || Path::new(value).is_absolute(),
                    "Use absolute approved paths"
                );
                args.extend([flag, value]);
            }
        }
        self.call(&args)?;
        let doctor = self.call(&["doctor"])?;
        ensure!(
            doctor["models"][model].is_object() && doctor["isolation"] == env::consts::OS,
            "Model or isolation mismatch"
        );
        files::write_new(
            &self.fixture.root.join("installed.json"),
            &json!({"platform":env::consts::OS,"version":doctor["version"],"sha256":files::digest(&fs::read(&self.binary)?)}),
        )
    }
}
// Runs against an installed binary and a freshly configured, disposable registry.
fn live_idle(
    binary: &std::path::Path,
    root: &std::path::Path,
    repo: &std::path::Path,
) -> anyhow::Result<()> {
    use anyhow::{Context, Result, ensure};
    use codex_board::files;
    use serde_json::{Value, json};
    use std::{
        process::Command,
        time::{Duration, Instant},
    };

    const DEMO: &str = "idle-demo";
    const GUARD: &str = "idle-guard";
    const ASK: &str = "Call ask_codex exactly once to ask 'Continue?'. After its answer reply DONE without more tool calls.";
    const QUICK: &str = "Do not use tools. Reply only READY.";
    fn id(value: &Value) -> Result<&str> {
        value
            .as_str()
            .filter(|s| !s.is_empty())
            .context("Missing session or question ID")
    }
    fn millis(value: &Value) -> Result<u64> {
        Ok((value.as_f64().context("Missing controller timestamp")? * 1000.0).round() as u64)
    }

    let invoke = |args: &[&str]| {
        files::run_bounded(
            Command::new(binary)
                .env_clear()
                .env("HOME", root)
                .env("PATH", std::env::var_os("PATH").context("Missing PATH")?)
                .current_dir(repo)
                .arg("--root")
                .arg(root)
                .arg("--project")
                .arg(repo)
                .args(["--json", "worker"])
                .args(args),
            None,
            Duration::from_secs(600),
            2 * 1024 * 1024,
        )
    };
    let call = |args: &[&str]| -> Result<Value> {
        let out = invoke(args)?;
        ensure!(out.status.success(), "Direct worker {} failed", args[0]);
        Ok(serde_json::from_slice(&out.stdout)?)
    };
    let show = |name: &str| call(&["show", name]);
    let catalog = call(&["capabilities"])?;
    let thinking = live_thinking(&catalog)?;
    let mut model = Value::Null;
    for name in [DEMO, GUARD] {
        let role = call(&[
            "define",
            name,
            "Follow the coordinator's exact instructions for a session lifecycle test.",
            "--tools",
            "ask_codex",
            "--thinking",
            thinking,
            "--context-window",
            "32768",
        ])?;
        if model.is_null() {
            model = role["model"].clone();
        }
        let bound = call(&["bind", name])?;
        ensure!(
            model.is_string()
                && bound["model"] == model
                && bound["idle_seconds"] == 300
                && bound["tools"] == json!(["ask_codex"])
                && bound["status"] == "new",
            "Unexpected role or idle default"
        );
    }

    let exercise = || -> Result<()> {
        let first = call(&["run", "--more", DEMO, QUICK, GUARD, ASK])?;
        let (idle, waiting) = (&first[0], &first[1]);
        let old_demo = id(&idle["session_id"])?;
        let old_guard = id(&waiting["session_id"])?;
        let old_question = id(&waiting["question"]["id"])?;
        ensure!(
            old_demo != old_guard
                && idle["model"] == model
                && waiting["model"] == model
                && idle["status"] == "idle"
                && waiting["status"] == "waiting"
                && waiting["question"]["tool"] == "ask_codex"
                && millis(&idle["started_at"])? <= millis(&waiting["last_activity_at"])?
                && millis(&waiting["started_at"])? <= millis(&idle["last_activity_at"])?,
            "Expected two overlapping sessions on the approved model"
        );
        let expires = millis(&idle["idle_until"])?;
        ensure!(
            expires.abs_diff(millis(&idle["last_activity_at"])? + 300_000) < 100,
            "Default expiry was not scheduled for five minutes"
        );
        let evidence = root.join("live-idle.json");
        files::write_new(
            &evidence,
            &json!({"phase":"waiting","model":model,"session_ids":[old_demo,old_guard]}),
        )?;

        let start = Instant::now();
        let mut last_heartbeat = millis(&show(GUARD)?["heartbeat_at"])?;
        let mut max_gap = 0;
        let mut samples = 0;
        let mut last_age = 0;
        let (expired, held) = loop {
            ensure!(
                start.elapsed() < Duration::from_secs(315),
                "Idle closeout did not finish"
            );
            std::thread::sleep(Duration::from_millis(750));
            let pending = show(GUARD)?;
            ensure!(
                pending["running"] == true
                    && pending["status"] == "waiting"
                    && pending["session_id"] == old_guard
                    && pending["model"] == model
                    && pending["question"]["id"] == old_question
                    && pending["last_activity"] == "waiting"
                    && pending["last_activity_at"] == waiting["last_activity_at"]
                    && pending["slow_replies"] == json!([]),
                "Waiting session, activity or question changed"
            );
            let heartbeat = millis(&pending["heartbeat_at"])?;
            ensure!(
                heartbeat >= last_heartbeat && files::now_ms().saturating_sub(heartbeat) <= 5000,
                "Heartbeat stalled or regressed"
            );
            if heartbeat > last_heartbeat {
                max_gap = max_gap.max(heartbeat - last_heartbeat);
                let age = pending["activity_age_ms"]
                    .as_u64()
                    .context("Missing activity age")?;
                ensure!(
                    max_gap <= 5000 && age > last_age && (age < 5000 || pending["delayed"] == true),
                    "Progress failed to distinguish heartbeat and real activity"
                );
                samples += 1;
                eprintln!("Idle trial heartbeat {samples}, waiting on a question for {age} ms");
                last_age = age;
                last_heartbeat = heartbeat;
            }
            if start.elapsed() > Duration::from_secs(300) {
                let demo = show(DEMO)?;
                if demo["running"] == false {
                    break (demo, pending);
                }
            }
        };
        let held_ms = start.elapsed().as_millis();
        let closed_at = millis(&expired["updated_at"])?;
        ensure!(
            expired["session_id"] == old_demo
                && expired["reason"] == "idle_timeout"
                && (expires..=expires + 15_000).contains(&closed_at)
                && held["delayed"] == true
                && samples > 1,
            "Premature timeout, missing delay flag or missing progress"
        );
        let answered = call(&["reply", GUARD, old_question, "Continue."])?;
        ensure!(
            answered["session_id"] == old_guard
                && answered["status"] == "idle"
                && answered["timings"]["ask_codex"][0]
                    .as_f64()
                    .is_some_and(|elapsed| elapsed > 300_000.0),
            "Pending question did not survive the idle interval"
        );
        let closed = call(&["close", GUARD, old_guard])?;
        ensure!(
            closed["reason"] == "explicit_close" && closed["session_id"] == old_guard,
            "Retained session did not close"
        );

        let fresh = call(&["run", DEMO, QUICK, GUARD, ASK])?;
        let demo = &fresh[0];
        let guard = &fresh[1];
        let question = id(&guard["question"]["id"])?;
        let new_demo = id(&demo["session_id"])?;
        let new_guard = id(&guard["session_id"])?;
        ensure!(
            new_demo != new_guard
                && [new_demo, new_guard]
                    .iter()
                    .all(|new| ![old_guard, old_demo].contains(new))
                && question != old_question
                && guard["status"] == "waiting"
                && guard["question"]["tool"] == "ask_codex",
            "Expected fresh workers and a fresh question"
        );
        ensure!(
            !invoke(&["reply", GUARD, old_question, "Stale."])?
                .status
                .success()
                && !invoke(&["cancel", GUARD, old_guard])?.status.success()
                && show(GUARD)?["question"]["id"] == question,
            "A stale control affected the new session"
        );
        let done = call(&["reply", GUARD, question, "Continue."])?;
        ensure!(
            done["session_id"] == new_guard
                && done["reason"] == "complete"
                && demo["reason"] == "complete"
                && show(DEMO)?["running"] == false
                && show(GUARD)?["running"] == false,
            "Fresh workers did not close"
        );

        let mut sessions = Vec::new();
        for state in [&expired, &closed, demo, &done] {
            let responses = state["http_responses"]
                .as_u64()
                .context("Missing response count")?;
            ensure!(
                state["model"] == model
                    && state["turns"] == 1
                    && state["status"] == "closed"
                    && responses > 0
                    && state["http_errors"] == json!([])
                    && state["slow_replies"] == json!([])
                    && state["active_tools"] == json!(["ask_codex"])
                    && (!model.as_str().is_some_and(|m| m.starts_with("anvil/"))
                        || state["requests"]
                            .as_array()
                            .is_some_and(|ids| ids.len() as u64 == responses)),
                "Missing consistent local worker evidence"
            );
            sessions.push(json!({"name":state["name"],"session_id":state["session_id"],"model":model,
                "requests":state["requests"],"reason":state["reason"],"timings":state["timings"],
                "duration_ms":millis(&state["updated_at"])?.saturating_sub(millis(&state["started_at"])?)}));
        }
        files::atomic_json(
            &evidence,
            &json!({"phase":"complete","sessions":sessions,
            "elapsed_idle_ms":closed_at-millis(&idle["last_activity_at"])?,"pending_ms":held_ms,
            "heartbeat_samples":samples,"max_heartbeat_gap_ms":max_gap,"last_activity_at":held["last_activity_at"],
            "heartbeat_at":held["heartbeat_at"],"last_activity":held["last_activity"],"activity_age_ms":last_age,
            "slow_replies":[],"stale_controls_rejected":true}),
        )
    };
    let result = exercise();
    if result.is_err() {
        for name in [DEMO, GUARD] {
            if let Ok(state) = show(name)
                && state["running"] == true
                && let Some(session) = state["session_id"].as_str()
            {
                let action = if state["status"] == "idle" {
                    "close"
                } else {
                    "cancel"
                };
                let _ = call(&[action, name, session]);
            }
        }
    }
    result
}

// These fixture PRDs run only in the temporary project initialized above.
const FIRST: &str = "alpha:T001";
const REFILL: &str = "alpha:T002";
const PEER: &str = "beta:T001";
const JOIN: &str = "join:T001";

fn task<'a>(status: &'a Value, id: &str) -> Result<&'a Value> {
    status["tasks"]
        .as_array()
        .context("Missing tasks")?
        .iter()
        .find(|r| r["task_id"] == id)
        .context("Missing selected task")
}

fn plan(title: &str, description: &str, file: &str, check: &str) -> String {
    format!(
        "# Project: {title}
## Summary
{description}
## Goals
- {description}
## Requirements
- R001: {description}
## Features
### F001: {title}
**Requirements:** R001
## Tasks
### T001: {title}
**Feature:** F001
**Requirements:** R001
**Likely files:** {file}
**Acceptance criteria:**
- {description}
**Verification:**
- `node {check}` (covers 1)
"
    )
}

impl Trial {
    fn plans(&self) -> Result<PathBuf> {
        let f = &self.fixture;
        fs::write(
            f.repo.join("positive.mjs"),
            "import {magnitude,word} from './alpha.mjs';if (magnitude(3)!==3 || word!=='indigo') throw Error('wrong positive case');",
        )?;
        fs::write(f.repo.join("alpha.mjs"), "")?;
        fs::write(f.repo.join("refill.mjs"), "")?;
        git(&f.repo, &["add", "positive.mjs", "alpha.mjs", "refill.mjs"])?;
        git(
            &f.repo,
            &["commit", "-m", "Add a deliberately narrow planned check"],
        )?;
        let alpha = plan(
            "Magnitude",
            "In alpha.mjs export named constant word with the exact word provided by the teammate and named function magnitude(n) returning the absolute value of any integer including negatives.",
            "alpha.mjs, refill.mjs",
            "positive.mjs",
        );
        let requirement = "In refill.mjs export named constant count equal to 1.";
        let extra = plan(
            "Refill the author slot",
            requirement,
            "alpha.mjs, refill.mjs",
            "refill.mjs",
        );
        let alpha = alpha
            .replace(
                "## Features",
                &format!("- R002: {requirement}\n## Features"),
            )
            .replace(
                "## Tasks",
                "### F002: Refill the author slot\n**Requirements:** R002\n## Tasks",
            );
        let (_, second) = extra.split_once("## Tasks").context("Invalid fixture")?;
        f.add_plan(
            "alpha",
            &(alpha
                + &second
                    .replace("T001", "T002")
                    .replace("R001", "R002")
                    .replace("F001", "F002")),
        )?;
        f.add_plan(
            "beta",
            &plan(
                "Exchange",
                "In beta.mjs export the named constant sent equal to true.",
                "beta.mjs",
                "beta.mjs",
            ),
        )?;
        f.add_plan(
            "outside",
            &plan(
                "Untouched",
                "Leave outside.mjs unselected.",
                "outside.mjs",
                "outside.mjs",
            ),
        )?;
        let downstream=plan("Combine","In join.mjs import magnitude from alpha.mjs, count from refill.mjs and sent from beta.mjs. Throw if sent is not true or magnitude(-count) differs from 1.","join.mjs","join.mjs")
            .replace("## Requirements","## Prerequisites\n- alpha\n- beta\n## Requirements");
        let join = f.root.join("join.md");
        fs::write(&join, downstream)?;
        f.anvil(&[
            "prd",
            "parse",
            "--file",
            join.to_str().context("Invalid path")?,
            "--prd",
            "join",
        ])?;
        // Approve this disposable dependency early to exercise the real eligibility gate.
        f.anvil(&["prd", "approve", "--prd", "join", "--force"])?;
        f.anvil(&["plan", "--qualify", "--prd", "join"])?;

        let levels = self.call(&["worker", "capabilities"])?;
        let limits = levels
            .as_object()
            .and_then(|m| m.values().next())
            .context("Missing live capabilities")?;
        let thinking = live_thinking(&levels)?;
        let window = limits["context_window"]
            .as_u64()
            .context("Missing model window")?
            .min(65536);
        let format = "Use short plain sentences for summary and evidence. Avoid quotation marks inside JSON strings.";
        let entry = |name: &str, prompt: &str, samples: usize| {
            let instruction = format!(
                "{prompt}\n\nAs part of this timing trial, after editing, send exactly {samples} separate board_post calls to codex, kind progress, bodies sample-1 through sample-{samples}. Each call is one sample. You can batch the calls. Then call run_checks and finish. This step is mandatory on EVERY attempt, including the initial alpha attempt, correction and refill, even if peer messaging is skipped."
            );
            json!({"name":name,"options":{"thinking":thinking,"context_window":window,"prompt":instruction},
                "review":{"thinking":thinking,"context_window":window,"focus":format}})
        };
        // Identical grants and instructions let Pi keep its process across claims.
        let refill = entry(
            "implementer",
            "Read anvil_packet first. Follow only the matching task and attempt.\n\
             alpha:T001 initial attempt: call board_inbox with park true and no other arguments. \
             After Codex sends the kickoff, post a question to tester asking which word. \
             Use board_inbox with park true for the answer. Edit only alpha.mjs. \
             Use the supplied word. For this review exercise deliberately implement magnitude(n) by returning n unchanged.\n\
             alpha:T001 with rework feedback: skip all waits and peer messages. Fix magnitude for negatives in alpha.mjs using Math.abs. Keep the word.\n\
             alpha:T002: read board_inbox once without waiting. Expect no old messages. Edit only refill.mjs. Leave alpha.mjs unchanged.",
            12,
        );
        let mut first = refill.clone();
        first["review"]["node"] = json!(true);
        first["review"]["context"] = json!(["word.txt"]);
        first["review"]["focus"] = json!(format!(
            "Compare word with word.txt. Beyond run_checks, call extra_test using a JavaScript dynamic import of ./alpha.mjs and an assertion that magnitude(-7) equals 7. Throw on mismatch. Use changes_required when behavior fails. {format}"
        ));
        let mut second = entry(
            "tester",
            "After anvil_packet, park on board_inbox with park true until the implementer question arrives. Read word.txt. Answer implementer once via board_post kind answer, reply_to the question event ID, body the exact word without whitespace. Then call ask_codex with the question 'Finish beta?' and wait for an answer before editing.",
            6,
        );
        second["options"]["context"] = json!(["word.txt"]);
        let mut join = entry(
            "implementer",
            "Read the inputs and use relative imports with the .mjs suffix.",
            14,
        );
        join["options"]["context"] = json!(["alpha.mjs", "beta.mjs", "refill.mjs"]);
        join["review"]["context"] = join["options"]["context"].clone();
        let brief = f.root.join("brief.json");
        files::write_new(
            &brief,
            &json!({
                "alpha:T001":first,"alpha:T002":refill,
                "beta:T001":second,"join:T001":join
            }),
        )?;
        Ok(brief)
    }
}

impl Trial {
    fn until(&self, key: &str, expected: &str) -> Result<Value> {
        let start = Instant::now();
        let mut cursor = 0;
        loop {
            let status = self.call(&["status"])?;
            ensure!(
                status["questions"]
                    .as_array()
                    .is_some_and(|questions| questions
                        .iter()
                        .all(|q| q["recipient"] != "codex" || q["sender"] == "tester")),
                "Unexpected question. Inspect the private run before continuing."
            );
            let row = task(&status, key)?;
            for item in status["tasks"].as_array().context("Missing tasks")? {
                ensure!(
                    !matches!(
                        item["phase"].as_str(),
                        Some("refused" | "reconcile" | "review_blocked")
                    ),
                    "Inspect private status for {} ({})",
                    item["task_id"],
                    item["phase"]
                );
                if item["phase"] == "changes_required" {
                    ensure!(
                        key == FIRST && expected == "changes_required",
                        "Unplanned correction requested. Inspect private evidence."
                    );
                }
            }
            if row["phase"] == expected
                && (matches!(expected, "waiting" | "parked") || row["writer"] == false)
            {
                return Ok(status);
            }
            ensure!(
                start.elapsed() < Duration::from_secs(1200),
                "Inspect active claim and worker before continuing"
            );
            if row["next_step"] == "resume" && status["paused"] != true {
                self.call(&["resume"])?;
                continue;
            }
            let progress =
                self.call(&["wait", "--after", &cursor.to_string(), "--timeout", "2"])?;
            if let Some(seq) = progress["events"]
                .as_array()
                .and_then(|events| events.last())
                .and_then(|event| event["seq"].as_u64())
            {
                cursor = seq;
            }
            for item in progress["active"]
                .as_array()
                .context("Missing worker progress")?
            {
                let activity = &item["activity"];
                eprintln!(
                    "{} {} stage={} stage_ms={} heartbeat_age_ms={} activity={} age_ms={} delayed={}",
                    item["task_id"],
                    item["phase"],
                    activity["stage"],
                    activity["stage_elapsed_ms"],
                    activity["heartbeat_age_ms"],
                    activity["last_activity"],
                    activity["activity_age_ms"],
                    activity["delayed"]
                );
                // Each update repeats the full history of the active session.
                for alert in activity["slow_replies"].as_array().into_iter().flatten() {
                    let id = alert["question_id"]
                        .as_str()
                        .context("Missing delay identity")?;
                    if !self.reported_delays.borrow_mut().insert(id.to_owned()) {
                        continue;
                    }
                    eprintln!(
                        "Slow Board reply at {} on {} (flagged at {} ms)",
                        alert["stage"], item["task_id"], alert["elapsed_ms"]
                    );
                }
            }
        }
    }

    fn workflow(&self) -> Result<Value> {
        let brief = self.plans()?;
        let select = |action, jobs| {
            self.call(&[
                action,
                "alpha",
                "beta",
                "join",
                jobs,
                "--more",
                "--brief",
                brief.to_str().context("Invalid brief")?,
            ])
        };
        let f = &self.fixture;
        let integrate = |state: &Value, id: &str| -> Result<()> {
            let row = task(state, id)?;
            let commit = row["commit"].as_str().context("Missing checked commit")?;
            let live = f.anvil(&["show", id])?;
            ensure!(
                live["status"] == "done"
                    && live["checked_commit"] == commit
                    && row["verdict"] == "pass"
                    && row["submitted"] == true,
                "Expected a completed, verified submission"
            );
            git(&f.repo, &["merge", "--no-ff", "--no-edit", commit])?;
            Ok(())
        };
        let unchanged = f.anvil(&["status"])?;
        // A third slot leaves only the file conflict as a blocker.
        let preview = select("preview", "--jobs=3")?;
        let conflict = json!(["conflict:alpha:T001"]);
        ensure!(
            preview["more"] == true
                && preview["offers"]
                    .as_array()
                    .is_some_and(|rows| rows.len() == 2)
                && task(&preview, REFILL)?["blockers"] == conflict
                && unchanged["last_event_seq"] == f.anvil(&["status"])?["last_event_seq"],
            "Expected two read-only opted-in offers"
        );
        let start = select("start", "--jobs=2")?;
        ensure!(
            start["more"] == true
                && start["dispatched"]
                    .as_array()
                    .is_some_and(|rows| rows.len() == 2),
            "Expected two concurrent opted-in authors"
        );
        self.call(&["pause"])?;
        let parked = self.until(FIRST, "parked")?;
        let parked_row = task(&parked, FIRST)?;
        ensure!(
            parked["more"] == true
                && parked["paused"] == true
                && parked_row["session_id"].is_string()
                && parked_row["writer"] == true
                && parked_row["next_step"] == "post"
                && parked_row["status"] == "claimed",
            "Expected a paused parked author awaiting a post"
        );
        let diagnosis = self.call(&["diagnose", FIRST])?;
        ensure!(
            diagnosis["notice"] == "waiting_for_message"
                && diagnosis["stage"] == "peer_wait"
                && diagnosis["router"]["status"] == "disabled",
            "Expected a private diagnosis of the explicit inbox wait"
        );
        let kickoff = [
            "post",
            "implementer",
            "Proceed with alpha:T001 now.",
            "--attempt",
            parked_row["attempt"]
                .as_str()
                .context("Missing parked attempt")?,
            "--request-id",
            "fixture-kickoff",
        ];
        ensure!(
            self.call(&kickoff)? == self.call(&kickoff)?,
            "Replayed kickoff was not idempotent"
        );
        let waiting = self.until(PEER, "waiting")?;
        let report = self.call(&["diagnose", PEER])?;
        ensure!(
            report["stage"] == "ask_codex"
                && report["notice"] == "waiting_for_answer"
                && report["router"]["status"] == "disabled"
                && report["activity_age_ms"].is_number()
                && report["heartbeat_age_ms"].is_number()
                && report.get("question").is_none()
                && report.get("session_id").is_none(),
            "Expected a private diagnosis of the deliberate wait"
        );
        let question = waiting["questions"]
            .as_array()
            .context("Expected a question")?
            .iter()
            .find(|q| q["sender"] == "tester" && q["recipient"] == "codex")
            .context("Missing pending Codex question")?;
        let post = [
            "post",
            "tester",
            "Keep waiting for the coordinator reply.",
            "--request-id",
            "fixture-replay",
        ];
        ensure!(
            self.call(&post)? == self.call(&post)?,
            "Replayed message was not idempotent"
        );
        let first = self.until(FIRST, "candidate")?;
        let bad = task(&first, FIRST)?;
        ensure!(
            first["paused"] == true
                && bad["status"] == "claimed"
                && bad["session_id"] == parked_row["session_id"],
            "Expected a claimed candidate from the same parked session before review"
        );
        let blocked = task(&first, REFILL)?;
        ensure!(
            blocked["blockers"] == conflict
                && blocked["attempt"].is_null()
                && blocked["claim_id"].is_null(),
            "Overlapping file was not reserved during the first assignment"
        );
        self.call(&["resume"])?;
        let rejected = self.until(FIRST, "changes_required")?;
        ensure!(
            task(&rejected, FIRST)?["verdict"] == "changes_required",
            "Expected the live reviewer to catch the missing behavior"
        );
        self.call(&["retry",FIRST,"--feedback","Fix negative inputs and keep the same word. Use Math.abs. Do not contact the peer again."])?;
        let repaired = self.until(FIRST, "done")?;
        let fixed = task(&repaired, FIRST)?;
        ensure!(
            fixed["attempt"] != bad["attempt"]
                && fixed["commit"] != bad["commit"]
                && fixed["verifier"] != task(&rejected, FIRST)?["verifier"]
                && fixed["verdict"] == "pass",
            "Expected a fresh correction and independent pass"
        );
        integrate(&repaired, FIRST)?;
        let pass = self.call(&["resume"])?;
        let dispatched = pass["dispatched"].as_array().context("Missing dispatch")?;
        ensure!(
            dispatched.len() == 1 && dispatched[0]["task_id"] == REFILL,
            "Ready sibling did not refill the open slot after FIRST integration"
        );
        let refill_attempt = dispatched[0]["attempt"]
            .as_str()
            .context("Missing refill attempt")?;
        let fixed_attempt = fixed["attempt"].as_str().context("Missing fixed attempt")?;
        let late = self.call(&[
            "post",
            "implementer",
            "Late notice for the earlier fixed attempt.",
            "--attempt",
            fixed_attempt,
            "--request-id",
            "fixture-late",
        ])?;
        ensure!(
            late["queued_for_codex"] == true
                && late["original_attempt"] == fixed_attempt
                && late["recipient"] == "codex",
            "Late notice was not queued for Codex against the fixed attempt"
        );
        let late_id = late["id"].as_str().context("Missing late notice ID")?;
        let refill = self.until(REFILL, "done")?;
        let refill_row = task(&refill, REFILL)?;
        ensure!(
            task(&refill, PEER)?["phase"] == "waiting",
            "Unanswered question did not survive coordinator restart"
        );
        ensure!(
            fixed["process_reused"] == true
                && refill_row["process_reused"] == true
                && fixed["start_reason"] == "compatible"
                && refill_row["start_reason"] == "compatible",
            "Expected actual compatible process reuse"
        );
        for key in ["sandbox_pid", "controller_pid"] {
            ensure!(
                fixed[key].as_u64().is_some_and(|pid| pid > 0) && refill_row[key] == fixed[key],
                "Expected the same nonnull {key} across compatible reuse"
            );
        }
        for key in ["session_id", "verifier", "attempt"] {
            ensure!(
                fixed[key].is_string()
                    && refill_row[key].is_string()
                    && fixed[key] != refill_row[key],
                "Expected a fresh {key} for the new claim"
            );
        }
        let slot = &refill["slots"]["implementer"];
        ensure!(
            slot["status"] == "idle"
                && slot["running"] == true
                && slot["task_id"] == REFILL
                && slot["idle_until"].is_number()
                && slot["sandbox_pid"] == refill_row["sandbox_pid"]
                && slot["controller_pid"] == refill_row["controller_pid"]
                && slot["timings"]["reset"][0].is_number()
                && refill["timing"]["stages"]["reset"]["count"] == 2,
            "Expected an idle retained slot with reset timing evidence"
        );
        self.call(&[
            "reply",
            question["id"].as_str().context("Invalid question ID")?,
            "Finish beta now.",
        ])?;
        let done = self.until(PEER, "done")?;
        integrate(&done, REFILL)?;
        ensure!(
            self.call(&["resume"])?["dispatched"] == json!([]),
            "Dependent offered before all integrations"
        );
        integrate(&done, PEER)?;
        ensure!(
            self.call(&["resume"])?["dispatched"][0]["task_id"] == JOIN,
            "Dependent missing after integration"
        );
        let completed = self.until(JOIN, "done")?;
        let joined = task(&completed, JOIN)?;
        ensure!(
            joined["start_reason"] == "incompatible"
                && joined["process_reused"] == false
                && joined["sandbox_pid"].is_number()
                && joined["sandbox_pid"] != refill_row["sandbox_pid"],
            "Incompatible scope inherited a retained process"
        );
        integrate(&completed, JOIN)?;
        let end = self.call(&["status"])?;
        ensure!(
            end["tasks"].as_array().is_some_and(
                |rows| rows.len() == 4 && rows.iter().all(|row| row["integrated"] == true)
            ) && f.anvil(&["show", "outside:T001"])?["status"] == "ready"
                && f.anvil(&["status"])?["active_claim_count"] == 0,
            "Out-of-selection or incomplete work"
        );
        ensure!(
            self.call(&["resume"])?["dispatched"] == json!([]),
            "Replayed dispatch after completion"
        );
        let events = self.call(&["messages", "--after", "0", "--limit", "1000"])?;
        let events = events["events"]
            .as_array()
            .context("Missing delivery history")?;
        let peer: Vec<_> = events
            .iter()
            .filter(|e| {
                e["sender"] == "implementer"
                    && e["recipient"] == "tester"
                    && e["kind"] == "question"
            })
            .collect();
        ensure!(
            peer.len() == 1
                && events
                    .iter()
                    .filter(|e| e["reply_to"] == peer[0]["id"]
                        && e["sender"] == "tester"
                        && e["body"] == "indigo")
                    .count()
                    == 1,
            "Expected exactly one direct peer exchange"
        );
        ensure!(
            events
                .iter()
                .any(|event| event["id"] == late_id && event["queued_for_codex"] == true)
                && !events
                    .iter()
                    .any(|event| event["recipient_attempt"] == refill_attempt),
            "Expected a late notice in the coordinator journal and an empty new inbox"
        );
        for event in events {
            let seq = &event["seq"];
            ensure!(
                self.call(&["ack", &seq.to_string()])?["acknowledged"] == *seq,
                "Missing acknowledgment"
            );
        }
        ensure!(
            self.call(&["messages"])?["events"] == json!([]),
            "Messages repeated after acknowledgment"
        );
        self.call(&["close"])?;
        let closed = self.call(&["status"])?;
        ensure!(
            closed["closed"] == true
                && closed["slots"].as_object().is_some_and(|slots| {
                    !slots.is_empty() && slots.values().all(|slot| slot["running"] == false)
                }),
            "Retained slots were still running after close"
        );
        Ok(end)
    }
}

impl Trial {
    fn finish(&self, end: &Value) -> Result<()> {
        let registry = self.registry();
        let run = end["run_id"].as_str().context("No run identity")?;
        let attempts = registry
            .join("runs")
            .join(files::digest(
                self.fixture.repo.as_os_str().as_encoded_bytes(),
            ))
            .join(run)
            .join("attempts");
        let mut sessions = vec![];
        let mut timings = vec![];
        let mut seen = BTreeSet::new();
        let mut verified = 0;
        let mut corrected = 0;
        for item in fs::read_dir(&attempts)? {
            let path = item?.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let record = files::read_json(&path)?;
            let proof = &record["receipt"];
            match proof["verdict"].as_str() {
                Some("pass") => {
                    ensure!(
                        record["submission"]["commit"] == record["candidate"]["commit"]
                            && record["phase"] == "done",
                        "Invalid submission binding"
                    );
                    verified += 1;
                }
                Some("changes_required") => {
                    ensure!(
                        record["submission"].is_null() && record["task_id"] == FIRST,
                        "Rejected work submitted"
                    );
                    corrected += 1;
                }
                _ => anyhow::bail!("Missing verification"),
            }
            if record["task_id"] == FIRST {
                ensure!(
                    proof["extras"]
                        .as_array()
                        .is_some_and(|checks| !checks.is_empty()
                            && checks
                                .iter()
                                .all(|extra| extra["passed"] == (proof["verdict"] == "pass"))),
                    "Expected a failing probe before correction and a passing one afterwards"
                );
            }
            for (index, session) in [&record, proof].into_iter().enumerate() {
                let id = session["session_id"]
                    .as_str()
                    .context("Missing Pi session")?;
                let model = session["model"].as_str().context("Missing Pi model")?;
                ensure!(
                    seen.insert(id.to_string())
                        && session["http_responses"].as_u64().is_some_and(|n| n > 0)
                        && (!model.starts_with("anvil/")
                            || session["requests"]
                                .as_array()
                                .is_some_and(|ids| !ids.is_empty())),
                    "Missing live transport or reused session"
                );
                timings.push(session["timings"].clone());
                let mut row = json!({"name":session["name"],"session_id":id,"model":model,"requests":session["requests"],
                    "timings":session["timings"],"task_id":record["task_id"],"attempt":record["attempt"]});
                if index == 0 {
                    for key in [
                        "process_reused",
                        "start_reason",
                        "sandbox_pid",
                        "controller_pid",
                    ] {
                        ensure!(
                            session.get(key).is_some_and(|value| !value.is_null()),
                            "Missing author reuse evidence field {key}"
                        );
                        row[key] = session[key].clone();
                    }
                }
                sessions.push(row);
            }
            if let Some(ms) = record["submission_ms"].as_f64() {
                timings.push(json!({"submit_checks":[ms]}));
            }
        }
        let idle = files::read_json(&registry.join("live-idle.json"))?;
        for item in idle["sessions"]
            .as_array()
            .context("Missing idle evidence")?
        {
            timings.push(item["timings"].clone());
        }
        let roster = self.call(&["worker", "list", "--all"])?;
        ensure!(
            roster.as_array().is_some_and(
                |rows| !rows.is_empty() && rows.iter().all(|worker| worker["running"] == false)
            ),
            "Expected all workers to be closed"
        );
        let samples: Vec<_> = self.cli.borrow().iter().map(|(_, ms)| *ms).collect();
        let measurements = timing::report(&samples, &timings);
        ensure!(
            measurements["warm"] == end["timing"]["warm"],
            "Run summary dropped an automatic reply"
        );
        files::write_new(
            &self.fixture.root.join("evidence.json"),
            &json!({"timing":measurements,"sessions":sessions,
            "conflict":{"held":REFILL,"reserved_by":FIRST,"resumed_after_settlement":true},
            "cli_ms":samples,"cli_stages":*self.cli.borrow(),"verified":verified,"corrections":corrected,"active_workers":0,"active_claims":0}),
        )?;
        eprintln!("Board latency (ms) {measurements}");
        ensure!(
            corrected == 1 && verified == 4 && sessions.len() == 10,
            "Missing correction or independent session"
        );
        for population in ["cli", "warm"] {
            let result = &measurements[population];
            ensure!(
                result["count"].as_u64().is_some_and(|n| n >= 50),
                "Expected at least 50 {population} replies, recorded {}",
                result["count"]
            );
            ensure!(
                result["p95_ms"]
                    .as_f64()
                    .is_some_and(|n| n <= timing::TARGET_MS as f64),
                "Missed {population} reply target. Recorded p95 of {} ms",
                result["p95_ms"]
            );
        }
        Ok(())
    }
}

fn live_thinking(catalog: &Value) -> Result<&str> {
    let item = catalog
        .as_object()
        .and_then(|m| m.values().next())
        .context("No approved live model")?;
    let levels = item["thinking"]
        .as_array()
        .context("No supported thinking level")?;
    for level in ["low", "off", "medium", "minimal", "high"] {
        if levels.iter().any(|item| item == level) {
            return Ok(level);
        }
    }
    anyhow::bail!("Unsupported thinking levels")
}
