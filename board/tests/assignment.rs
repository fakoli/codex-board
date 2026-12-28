mod common;
#[path = "common/pi.rs"]
mod pi;

use anyhow::{Context, Result};
use codex_board::{
    anvil::Anvil,
    assignment::{author, author_tools},
    files::{digest, git, id},
    journal::Journal,
    scheduler::schedule,
};
use common::fixture;
use serde_json::{Value, json};
use std::{cell::RefCell, fs, path::Path};

// The stand-in goes through the real isolated Pi RPC and the real Anvil check-only path.
const AUTHOR: &str = r#"
    if (profile.writable_paths.join() !== "sample.mjs" ||
        fs.readFileSync("sample.mjs","utf8") !== "console.log(1);\n") process.exit(2);
    globalThis.stage = 0;
    return ask("anvil_packet", {});
  case "extension_ui_response":
    switch (++globalThis.stage) {
      case 1:
        if (JSON.parse(value).task_id !== "demo:T001" || value.includes("active_claim")) process.exit(3);
        return ask("board_inbox", {});
      case 2: {
        const [question] = JSON.parse(value);
        if (question.sender !== "tester" || question.body !== "What should it print?") process.exit(4);
        return ask("board_post", {kind:"answer",to:"tester",body:"Print 1.",reply_to:question.id}, "peer-answer");
      }
      case 3:
        if (!value.includes("Posted answer")) process.exit(5);
        return ask("ask_codex", {question:"Proceed?"});
      case 4:
        if (value !== "Yes") process.exit(6);
        fs.writeFileSync("sample.mjs", profile.prompt === "fail" ? "process.exit(1);\n" : "console.log(1); // candidate\n");
        return ask("run_checks", {}, "check-1");
      case 5:
        if (JSON.parse(value).passed !== (profile.prompt !== "fail")) process.exit(7);
        if (profile.prompt === "late edit") fs.writeFileSync("sample.mjs", "console.log(2);\n");
        return settle("Edited sample.mjs");
    }
"#;

fn exercise_author(prompt: &str) -> Result<()> {
    fixture(|fixture| {
        let registry = fixture.root.join("registry");
        pi::configure(&registry, AUTHOR, false)?;
        let anvil = Anvil::new(&fixture.repo)?;
        let journal = Journal::open(&fixture.root.join("journal"), &anvil.project, "author")?;
        let _coordinator = journal.coordinator()?;
        let offer = schedule(&anvil, &["demo".into()], 1, &[], &[], None)?["offers"][0].clone();
        let (attempt, peer) = (id(), id());
        journal.set_binding("implementer", "demo:T001", &attempt, 1)?;
        journal.set_binding("tester", "peer:T001", &peer, 1)?;
        let question = journal.post(
            "tester",
            &peer,
            "implementer",
            "question",
            "What should it print?",
            "peer-request",
            None,
        )?;
        let mut assignment = json!({"task_id":"demo:T001","name":"implementer","attempt":attempt,
            "offer":offer,"phase":"offered","options":{"prompt":prompt}});
        let phases = RefCell::new(Vec::new());
        let result = author(
            &anvil,
            &journal,
            &registry,
            None,
            &mut assignment,
            |state| {
                phases.borrow_mut().push(state["phase"].clone());
                if state["phase"] == "waiting" {
                    journal.post(
                        "codex",
                        "codex",
                        "implementer",
                        "answer",
                        "Yes",
                        "reply",
                        state["question"]["id"].as_str(),
                    )?;
                }
                if prompt == "external edit"
                    && state["last_checks"]["passed"] == true
                    && state.get("timings").is_none()
                {
                    let tree = Path::new(
                        state["lease"]["worktree_path"]
                            .as_str()
                            .context("worktree")?,
                    );
                    fs::write(tree.join("sample.mjs"), "concurrent work\n")?;
                }
                Ok(())
            },
        );
        if prompt == "success" {
            result?;
        } else {
            let failure = result.unwrap_err();
            let expected = if prompt == "external edit" {
                "outside this assignment"
            } else {
                "final changes"
            };
            assert!(failure.to_string().contains(expected), "{failure:#}");
            assert!(assignment.get("candidate").is_none());
        }
        let lease = &assignment["lease"];
        assert_eq!(lease["claim"]["holder"], "implementer");
        assert_eq!(
            anvil.current(lease)?["active_claim_id"],
            lease["claim"]["claim_id"]
        );
        assert_eq!(lease["checks"], json!(["node sample.mjs"]));
        assert!(phases.borrow().contains(&json!("claimed")));
        assert!(phases.borrow().contains(&json!("waiting")));
        assert!(journal.questions()?.is_empty());
        let messages = journal.events("tester", &peer, Some(0), 100)?;
        let answer = messages
            .iter()
            .find(|event| event["kind"] == "answer")
            .context("peer reply")?;
        assert_eq!(answer["reply_to"], question["id"]);
        assert_eq!(
            answer["request_id"],
            digest(format!("{attempt}:peer-answer").as_bytes())
        );
        assert_eq!(assignment["last_checks"]["passed"], prompt != "fail");
        assert_eq!(assignment["last_checks"]["head_commit"], offer["base"]);
        assert_eq!(
            fs::read_to_string(fixture.repo.join("sample.mjs"))?,
            "console.log(1);\n"
        );
        let tree = Path::new(lease["worktree_path"].as_str().context("worktree")?);
        let head = git(tree, &["rev-parse", "HEAD"])?;
        if prompt == "success" {
            let candidate = &assignment["candidate"];
            assert_eq!(assignment["phase"], "candidate");
            assert!(assignment["timings"].is_object());
            assert_eq!(candidate["base"], offer["base"]);
            assert_eq!(candidate["commit"], head);
            assert_ne!(candidate["base"], head);
            assert_eq!(candidate["tree"], git(tree, &["rev-parse", "HEAD^{tree}"])?);
            assert_eq!(candidate["tree"], assignment["last_checks"]["tree_sha"]);
            assert_eq!(candidate["files"], json!(["sample.mjs"]));
            assert!(git(tree, &["status", "--porcelain"])?.is_empty());
        } else {
            assert_eq!(head, offer["base"]);
            let expected = match prompt {
                "fail" => "process.exit(1);\n",
                "external edit" => "concurrent work\n",
                _ => "console.log(2);\n",
            };
            assert_eq!(fs::read_to_string(tree.join("sample.mjs"))?, expected);
            let events = journal.events("codex", "codex", Some(0), 100)?;
            assert!(events.iter().any(|event| event["kind"] == "progress"
                && event["request_id"] == digest(format!("{attempt}:check-1").as_bytes())));
        }
        Ok(())
    })
}

#[test]
fn packet_peer_answer_and_checked_index_freeze() -> Result<()> {
    exercise_author("success")
}

#[test]
fn preserves_failed_check_and_claim_without_committing() -> Result<()> {
    exercise_author("fail")
}

#[test]
fn later_edits_invalidate_the_last_successful_check() -> Result<()> {
    exercise_author("late edit")
}

#[test]
fn preserves_concurrent_changes_in_the_claimed_worktree() -> Result<()> {
    exercise_author("external edit")
}

#[test]
fn a_stale_offer_never_acquires_a_lease() -> Result<()> {
    fixture(|fixture| {
        let anvil = Anvil::new(&fixture.repo)?;
        let journal = Journal::open(&fixture.root.join("journal"), &anvil.project, "stale")?;
        let _coordinator = journal.coordinator()?;
        let offer = schedule(&anvil, &["demo".into()], 1, &[], &[], None)?["offers"][0].clone();
        for (field, value) in [
            ("task_revision", json!(999)),
            ("revision", json!(999)),
            ("base", json!("a".repeat(40))),
            ("conflict_files", json!(["unrelated.mjs"])),
            ("prerequisite_commits", json!({"other:T001":"a".repeat(40)})),
        ] {
            let attempt = id();
            journal.set_binding("implementer", "demo:T001", &attempt, 1)?;
            let mut request =
                json!({"task_id":"demo:T001","name":"implementer","offer":offer,"attempt":attempt});
            request["offer"][field] = value;
            let error = author(&anvil, &journal, &fixture.root, None, &mut request, |_| {
                panic!("unexpected claim")
            })
            .unwrap_err();
            assert!(error.to_string().contains("Stale offer"), "{error:#}");
            assert!(request.get("lease").is_none());
            journal.retire("implementer", &attempt)?;
        }
        assert!(anvil.show("demo:T001")?["active_claim_id"].is_null());
        Ok(())
    })
}

#[test]
fn role_grants_are_exact() -> Result<()> {
    for role in [
        Value::Null,
        json!({"kind":"review"}),
        json!({"kind":"implementation","tools":["read","run_checks","anvil_packet"]}),
        json!({"kind":"validation","tools":["read","write","run_checks"]}),
    ] {
        assert!(author_tools(&role).is_err());
    }
    let tools = author_tools(
        &json!({"kind":"implementation","tools":["write","read","anvil_packet","run_checks","board_inbox"]}),
    )?;
    assert_eq!(
        tools,
        ["anvil_packet", "board_inbox", "read", "run_checks", "write"]
    );
    Ok(())
}

#[test]
fn restricted_retry_uses_the_same_claim_and_corrects_the_checked_parent() -> Result<()> {
    const REWORK: &str = r#"
      if (profile.tools.join() !== "anvil_packet,read,run_checks,write") process.exit(1);
      globalThis.rework = message.includes("Print one instead");
      if (rework !== fs.readFileSync("sample.mjs", "utf8").includes("console.log(2)")) process.exit(2);
      globalThis.stage = 0;
      return ask("run_checks", {});
    case "extension_ui_response":
      switch (++globalThis.stage) {
        case 1:
          if (!value.includes("anvil_packet first")) process.exit(3);
          return ask("anvil_packet", {});
        case 2:
          fs.writeFileSync("sample.mjs", rework ? "console.log(1); // corrected\n" : "console.log(2);\n");
          return ask("run_checks", {});
        case 3:
          if (!JSON.parse(value).passed) process.exit(4);
          return settle("Ran planned checks");
      }
    "#;
    fixture(|fixture| {
        let registry = fixture.root.join("registry");
        pi::configure(&registry, REWORK, false)?;
        codex_board::profiles::define(
            &registry,
            &json!({
                "name":"fixer","role":"Correct an implementation","kind":"implementation",
                "tools":["read","write","anvil_packet","run_checks"]
            }),
        )?;
        let anvil = Anvil::new(&fixture.repo)?;
        let journal = Journal::open(&fixture.root.join("journal"), &anvil.project, "retry")?;
        let _coordinator = journal.coordinator()?;
        let offer = schedule(&anvil, &["demo".into()], 1, &[], &[], None)?["offers"][0].clone();
        let (attempt, retry) = (id(), id());
        let mut first =
            json!({"task_id":"demo:T001","name":"fixer","attempt":attempt,"offer":offer});
        journal.set_binding("fixer", "demo:T001", &attempt, 1)?;
        author(&anvil, &journal, &registry, None, &mut first, |_| Ok(()))?;
        journal.retire("fixer", &attempt)?;
        journal.set_binding("fixer", "demo:T001", &retry, 1)?;
        let mut corrected = json!({"task_id":"demo:T001","name":"fixer","attempt":retry,"offer":offer,
            "lease":first["lease"],"previous_head":first["candidate"]["commit"]});
        let error = author(&anvil, &journal, &registry, None, &mut corrected, |_| {
            panic!("missing feedback")
        })
        .unwrap_err();
        assert!(error.to_string().contains("feedback"), "{error:#}");
        corrected["feedback"] = json!("Print one instead");
        for (field, value) in [
            ("conflict_files", json!(["unrelated.mjs"])),
            ("base", json!("a".repeat(40))),
        ] {
            let mut tampered = corrected.clone();
            tampered["offer"][field] = value;
            let error = author(&anvil, &journal, &registry, None, &mut tampered, |_| {
                panic!("launched retry author")
            })
            .unwrap_err();
            assert!(error.to_string().contains("Retry requires"), "{error:#}");
            assert_eq!(tampered["lease"], first["lease"]);
        }
        // Reuse the same files on an unrelated root commit. A matching HEAD
        // alone must never be enough to authorize the retry.
        let checkout = Path::new(first["lease"]["worktree_path"].as_str().context("tree")?);
        let original = git(checkout, &["rev-parse", "HEAD"])?;
        let orphan = git(checkout, &["commit-tree", "HEAD^{tree}", "-m", "Unrelated"])?;
        git(checkout, &["update-ref", "HEAD", &orphan, &original])?;
        let mut detached = corrected.clone();
        detached["previous_head"] = json!(orphan);
        let error = author(&anvil, &journal, &registry, None, &mut detached, |_| {
            panic!("invalid base")
        })
        .unwrap_err();
        assert!(
            error.to_string().contains("clean assignment branch"),
            "{error:#}"
        );
        git(checkout, &["update-ref", "HEAD", &original, &orphan])?;
        author(
            &anvil,
            &journal,
            &registry,
            None,
            &mut corrected,
            |_| Ok(()),
        )?;
        assert_eq!(corrected["lease"], first["lease"]);
        assert_ne!(corrected["session_id"], first["session_id"]);
        assert_ne!(corrected["scope"], first["scope"]);
        assert_eq!(corrected["candidate"]["base"], offer["base"]);
        let tree = Path::new(
            corrected["lease"]["worktree_path"]
                .as_str()
                .context("worktree")?,
        );
        assert_eq!(
            git(tree, &["rev-parse", "HEAD^"])?,
            first["candidate"]["commit"]
        );
        assert_eq!(
            fs::read_to_string(tree.join("sample.mjs"))?,
            "console.log(1); // corrected\n"
        );
        Ok(())
    })
}
