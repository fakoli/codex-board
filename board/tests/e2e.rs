//! Installed CLI, real Anvil, isolated JSONL workers, and no model calls.
mod common;
#[path = "common/pi.rs"]
mod pi;

use anyhow::{Context, Result, ensure};
use codex_board::{
    anvil::Anvil,
    files::{clean_command, git, run_bounded, write_new},
};
use common::{Fixture, PRD, unplanned_fixture};
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

// Both candidates exit successfully. Independent review must also check what they print.
const EXCHANGE: &str = r#"
    if (profile.kind === "review") {
      if (profile.writable_paths.length || profile.tools.join() !== "read,run_checks" ||
          /AUTHOR_PRIVATE|PEER_PRIVATE|Print one instead/.test(message + profile.prompt)) process.exit(2);
      const {candidate} = JSON.parse(message.split("\nRequired JSON shape:")[0]);
      if (!profile.commit || candidate.commit !== profile.commit || candidate.files.length !== 1 ||
          candidate.files[0] !== profile.context.join()) process.exit(3);
      return ask("run_checks", {});
    }
    globalThis.rework = message.includes("Print one instead");
    globalThis.stage = "packet";
    return ask("anvil_packet", {});
  case "extension_ui_response": {
    if (profile.kind === "review") {
      const check = JSON.parse(value);
      if (!check.passed || check.head_commit !== profile.commit) process.exit(4);
      const source = fs.readFileSync(profile.context[0], "utf8").trim();
      const ok = source === "console.log(1);";
      return settle(JSON.stringify({
        verdict:ok ? "pass" : "changes_required",
        summary:ok ? "Verified candidate prints one." : "Print one instead",
        evidence:{C1:"Ran checks on " + profile.commit + " and read " + source}
      }));
    }
    const next = (stage, tool, args) => { globalThis.stage = stage; return ask(tool, args); };
    const inbox = () => next("inbox", "board_inbox", {timeout:30});
    const file = profile.writable_paths.includes("refill.mjs") ? "refill.mjs" : profile.writable_paths[0];
    switch (globalThis.stage) {
      case "packet": {
        const {task_id} = JSON.parse(value);
        if (task_id === "beta:T001") return next("begin", "ask_codex", {question:"Begin exchange?"});
        if (task_id === "alpha:T001" && !globalThis.rework) return inbox();
        if (task_id === "join:T001") {
          for (const input of ["alpha.mjs", "refill.mjs", "beta.mjs"])
            if (fs.readFileSync(input, "utf8").trim() !== "console.log(1);") process.exit(5);
        }
        break;
      }
      case "begin":
        if (value !== "Yes") process.exit(6);
        return next("sent","board_post",{kind:"question",to:"implementer",body:"PEER_PRIVATE Which value?"});
      case "sent":
        if (!value.startsWith("Posted question")) process.exit(9);
        return inbox();
      case "inbox": {
        const incoming = JSON.parse(value);
        if (!incoming.length) process.exit(10);
        const peer = incoming.find(row => row.sender !== "codex");
        if (!peer) return inbox();
        if (peer.kind === "question")
          return next("answered","board_post",{kind:"answer",to:"tester",reply_to:peer.id,body:"Print one."});
        if (peer.kind !== "answer" || peer.body !== "Print one.") process.exit(7);
        return next("released","ask_codex",{question:"Finish beta?"});
      }
      case "checked":
        if (!JSON.parse(value).passed) process.exit(8);
        return settle("AUTHOR_PRIVATE checked " + file);
    }
    fs.writeFileSync(file, globalThis.stage === "answered" ? "console.log(2);\n" : "console.log(1);\n");
    return next("checked","run_checks",{});
  }
"#;

struct Client<'a> {
    fixture: &'a Fixture,
    binary: PathBuf,
}

impl<'a> Client<'a> {
    fn install(fixture: &'a Fixture) -> Result<Self> {
        fs::create_dir(fixture.root.join("client"))?;
        let mut cli = Self {
            fixture,
            binary: env!("CARGO_BIN_EXE_codex-board").into(),
        };
        let installed = cli.run(&["install"])?;
        cli.binary = installed["binary"]
            .as_str()
            .context("Installed executable")?
            .into();
        assert_eq!(
            cli.binary,
            PathBuf::from(installed["plugin"].as_str().unwrap()).join("bin/codex-board")
        );
        Ok(cli)
    }

    // A new coordinator process for every command. Nothing can rely on a warm session.
    fn run(&self, args: &[&str]) -> Result<Value> {
        let root = &self.fixture.root;
        let mut cmd = clean_command(&self.binary);
        cmd.current_dir(&self.fixture.repo)
            .env("CODEX_HOME", root.join("client"))
            .env("ALL_PROXY", "http://127.0.0.1:1")
            .arg("--root")
            .arg(root.join("registry"))
            .args(args);
        let output = run_bounded(&mut cmd, None, Duration::from_secs(45), 1 << 20)?;
        ensure!(
            output.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    }

    fn wait_for(&self, task_id: &str, phase: &str) -> Result<Value> {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let status = self.run(&["status"])?;
            let row = task(&status, task_id);
            for entry in status["tasks"].as_array().unwrap() {
                let failed = matches!(
                    entry["phase"].as_str(),
                    Some("refused" | "review_blocked" | "reconcile")
                );
                ensure!(!failed || entry["writer"] == true, "Phase error: {entry}");
            }
            if row["phase"] == phase
                && (matches!(phase, "waiting" | "working") || row["writer"] == false)
            {
                return Ok(status);
            }
            ensure!(
                Instant::now() < deadline,
                "Timeout waiting for {task_id} {phase}: {}",
                status["tasks"]
            );
            if row["next_step"] == "resume" {
                self.run(&["resume"])?;
            } else {
                thread::sleep(Duration::from_millis(40));
            }
        }
    }

    fn reply(&self, status: &Value, body: &str) -> Result<Value> {
        let question = status["questions"][0]["id"]
            .as_str()
            .context("Pending question")?;
        self.run(&["reply", question, body])
    }
}

fn task<'a>(status: &'a Value, id: &str) -> &'a Value {
    status["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["task_id"] == id)
        .unwrap()
}

fn prepare(cli: &Client<'_>) -> Result<PathBuf> {
    let fixture = cli.fixture;
    let plan = |name: &str| PRD.replace("sample.mjs", &format!("{name}.mjs"));
    let refill = plan("refill")
        .split_once("## Tasks")
        .unwrap()
        .1
        .replace("T001", "T002")
        .replace(
            "**Likely files:** refill.mjs",
            "**Likely files:** refill.mjs, alpha.mjs",
        );
    fixture.add_plan("alpha", &(plan("alpha") + &refill))?;
    fixture.add_plan("beta", &plan("beta"))?;
    // Approve this synthetic downstream plan early so the board must still
    // withhold it until each prerequisite is checked and integrated.
    let join = fixture.root.join("join.md");
    fs::write(
        &join,
        plan("join").replace(
            "## Requirements",
            "## Prerequisites\n- alpha\n- beta\n## Requirements",
        ),
    )?;
    let path = join.to_str().unwrap();
    fixture.anvil(&["prd", "parse", "--file", path, "--prd", "join"])?;
    fixture.anvil(&["prd", "approve", "--prd", "join", "--force"])?;
    fixture.anvil(&["plan", "--qualify", "--prd", "join"])?;
    fixture.add_plan("other", &plan("other"))?;

    let standin = fixture.root.join("standin");
    let models = pi::configure(&standin, EXCHANGE, false)?;
    let program = standin.join("pi-coding-agent/dist/bundle/cli.js");
    cli.run(&[
        "init",
        "--trust-local",
        "--pi",
        program.to_str().unwrap(),
        "--models-file",
        models.to_str().unwrap(),
        "--allow-model",
        "fixture/fixture",
    ])?;
    cli.run(&["worker", "define", "refill", "Implement the next sample."])?;
    let brief = fixture.root.join("brief.json");
    write_new(
        &brief,
        &json!({
            "alpha:T001":{"name":"implementer","options":{"prompt":"AUTHOR_PRIVATE"}},
            "alpha:T002":{"name":"refill"},
            "beta:T001":{"name":"tester"},
            "join:T001":{"options":{"context":["alpha.mjs","refill.mjs","beta.mjs"]}}
        }),
    )?;
    Ok(brief)
}

fn check_exchange(cli: &Client<'_>) -> Result<()> {
    let messages = cli.run(&["messages", "--after", "0"])?;
    let events = messages["events"].as_array().unwrap();
    let question = events
        .iter()
        .find(|row| row["body"] == "PEER_PRIVATE Which value?")
        .context("Peer question")?;
    assert_eq!(question["sender"], "tester");
    assert_eq!(question["recipient"], "implementer");
    assert!(
        events
            .iter()
            .any(|row| row["reply_to"] == question["id"] && row["body"] == "Print one.")
    );
    let seq = &events.last().unwrap()["seq"];
    assert_eq!(cli.run(&["ack", &seq.to_string()])?["acknowledged"], *seq);
    // A quiet long poll should still identify the blocked worker within five seconds.
    let heartbeat = cli.run(&["wait", "--timeout", "5"])?;
    assert_eq!(heartbeat["events"], json!([]));
    assert_eq!(heartbeat["active"][0]["task_id"], "beta:T001");
    assert_eq!(heartbeat["active"][0]["phase"], "waiting");
    assert!(heartbeat["wait_ms"].as_u64().unwrap() <= 5000);
    Ok(())
}

#[test]
fn installed_board_runs_two_plans_then_their_dependent() -> Result<()> {
    unplanned_fixture(|fixture| {
        let cli = Client::install(fixture)?;
        let brief = format!("--brief={}", prepare(&cli)?.display());
        let anvil = Anvil::new(&fixture.repo)?;
        let base = fixture.head()?;
        let select = |command, jobs| cli.run(&[command, "alpha", "beta", "join", jobs, &brief]);
        // Even a spare slot cannot admit a second writer to alpha.mjs.
        let preview = select("preview", "--jobs=3")?;
        assert_eq!(preview["offers"].as_array().unwrap().len(), 2);
        assert_eq!(
            task(&preview, "alpha:T002")["blockers"],
            json!(["conflict:alpha:T001"])
        );
        assert_eq!(anvil.status()?["active_claim_count"], 0);
        let start = select("start", "--jobs=2")?;
        cli.wait_for("alpha:T001", "working")?;
        let waiting = cli.wait_for("beta:T001", "waiting")?;
        assert_eq!(task(&waiting, "alpha:T001")["owner"], "implementer");
        assert_eq!(task(&waiting, "beta:T001")["owner"], "tester");
        let blocked = task(&waiting, "alpha:T002");
        assert!(blocked["attempt"].is_null() && blocked["claim_id"].is_null());
        assert_eq!(blocked["blockers"], json!(["conflict:alpha:T001"]));
        assert_eq!(anvil.status()?["active_claim_count"], 2);
        cli.run(&["pause"])?;
        let reconnect = cli.run(&["status"])?;
        assert_eq!(reconnect["paused"], true);
        assert_eq!(reconnect["run_id"], start["run_id"]);
        assert_eq!(reconnect["questions"], waiting["questions"]);
        let refusal = cli.run(&["retry", "alpha:T001"]).unwrap_err();
        assert!(refusal.to_string().contains("paused"));
        cli.run(&["post", "tester", "Coordinate.", "--request-id", "note-1"])?;
        cli.run(&["resume"])?;
        cli.reply(&reconnect, "Yes")?;

        let rejected = cli.wait_for("alpha:T001", "changes_required")?;
        let bad = task(&rejected, "alpha:T001");
        assert_eq!(bad["verdict"], "changes_required");
        assert_eq!(bad["summary"], "Print one instead");
        assert_eq!(bad["submitted"], false);
        assert!(bad["claim_id"].is_string());
        let rejected_file = format!("{}:alpha.mjs", bad["commit"].as_str().unwrap());
        assert_eq!(
            git(&fixture.repo, &["show", &rejected_file])?,
            "console.log(2);"
        );
        assert_eq!(cli.run(&["resume"])?["dispatched"], json!([]));
        assert_eq!(
            anvil.show("alpha:T001")?["active_claim_id"],
            bad["claim_id"]
        );
        cli.run(&["retry", "alpha:T001"])?;
        let passed = cli.wait_for("alpha:T001", "verified")?;
        let good = task(&passed, "alpha:T001");
        assert_eq!(good["claim_id"], bad["claim_id"]);
        for key in ["attempt", "session_id", "commit", "verifier"] {
            assert!(good[key].is_string() && bad[key].is_string());
            assert_ne!(good[key], bad[key], "Retry reused {key}");
        }
        assert_eq!(good["verdict"], "pass");
        cli.wait_for("alpha:T001", "done")?;

        cli.run(&["resume"])?;
        let refilled = cli.wait_for("alpha:T002", "done")?;
        assert_eq!(task(&refilled, "beta:T001")["phase"], "waiting");
        assert_eq!(refilled["questions"][0]["body"], "Finish beta?");
        check_exchange(&cli)?;
        cli.reply(&refilled, "Finish")?;
        let done = cli.wait_for("beta:T001", "done")?;
        assert_eq!(fixture.head()?, base);

        // Only this disposable test driver merges checked commits into main.
        let merge = |status: &Value, id: &str| -> Result<()> {
            let row = task(status, id);
            let checked = anvil.show(id)?["checked_commit"].clone();
            assert_eq!(row["commit"], checked);
            assert_eq!(row["submitted"], true);
            assert_eq!(row["integrated"], false);
            assert_ne!(row["verifier"], row["session_id"]);
            git(
                &fixture.repo,
                &["merge", "--no-ff", "--no-edit", checked.as_str().unwrap()],
            )?;
            Ok(())
        };
        merge(&done, "alpha:T001")?;
        merge(&done, "alpha:T002")?;
        assert_eq!(cli.run(&["resume"])?["dispatched"], json!([]));
        let blocked = cli.run(&["status"])?;
        assert_eq!(
            task(&blocked, "join:T001")["blockers"],
            json!(["missing-base:beta:T001"])
        );
        merge(&done, "beta:T001")?;
        cli.run(&["resume"])?;
        let joined = cli.wait_for("join:T001", "done")?;
        merge(&joined, "join:T001")?;
        assert_eq!(cli.run(&["resume"])?["dispatched"], json!([]));
        let finished = cli.run(&["status"])?;
        let tasks = finished["tasks"].as_array().unwrap();
        assert_eq!(tasks.len(), 4);
        assert!(
            tasks
                .iter()
                .all(|row| row["integrated"] == true && row["verdict"] == "pass")
        );
        assert_eq!(finished["timing"]["stages"]["submit_checks"]["count"], 4);
        // Include the rejected attempt as well as its replacement.
        assert_eq!(finished["timing"]["stages"]["anvil_packet"]["count"], 5);
        assert_eq!(finished["timing"]["stages"]["board_post"]["count"], 2);
        assert_eq!(finished["timing"]["warm"]["count"], 7);
        assert_eq!(anvil.status()?["active_claim_count"], 0);
        assert_eq!(anvil.show("other:T001")?["status"], "ready");
        assert_eq!(cli.run(&["close"])?["closed"], true);
        let listing = cli.run(&["worker", "list", "--all"])?;
        let workers = listing.as_array().unwrap();
        assert!(!workers.is_empty() && workers.iter().all(|row| row["running"] == false));
        assert_eq!(cli.run(&["uninstall"])?["installed"], false);
        Ok(())
    })
}
