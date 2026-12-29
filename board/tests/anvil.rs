mod common;

use anyhow::{Context, Result, ensure};
use codex_board::{
    anvil::{Anvil, require_cli},
    files::git,
};
use common::{PRD, fixture, repository_fixture, unplanned_fixture};
use serde_json::{Value, json};
use std::{env, fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn ledger(anvil: &Anvil) -> Result<Value> {
    let status = anvil.status()?;
    Ok(json!([
        status["last_event_seq"],
        status["active_claim_count"]
    ]))
}

#[test]
fn never_initializes_or_selects_an_unapproved_plan() -> Result<()> {
    repository_fixture(|f| {
        let state = env::var_os("ANVIL_RS_HOME").context("state")?;
        assert!(Anvil::new(&f.repo).is_err());
        assert_eq!(fs::read_dir(state)?.count(), 0);
        assert!(git(&f.repo, &["status", "--porcelain"])?.is_empty());

        f.anvil(&["init"])?;
        let anvil = Anvil::new(&f.repo)?;
        let plans = ["demo".to_string()];
        fs::write(&f.prd, PRD)?;
        for args in [
            vec![],
            vec![
                "prd",
                "parse",
                "--file",
                f.prd.to_str().unwrap(),
                "--prd",
                "demo",
            ],
            vec!["prd", "approve", "--prd", "demo"],
        ] {
            if !args.is_empty() {
                f.anvil(&args)?;
            }
            let before = ledger(&anvil)?;
            assert!(anvil.preview(&plans).is_err());
            assert_eq!(ledger(&anvil)?, before);
        }
        assert!(git(&f.repo, &["status", "--porcelain"])?.is_empty());
        Ok(())
    })
}

#[test]
fn rejects_home_aliases_into_the_state_directory() -> Result<()> {
    fixture(|f| {
        let state = Anvil::new(&f.repo)?.state;
        let alias = f.root.join("alias");
        std::os::unix::fs::symlink(&state, &alias)?;
        let preview = |home: &Path| {
            Command::new(env!("CARGO_BIN_EXE_codex-board"))
                .current_dir(&f.repo)
                .env("HOME", home)
                .arg("--root")
                .arg(f.root.join("registry"))
                .args(["preview", "demo"])
                .output()
        };
        assert!(preview(&f.root)?.status.success());
        let output = preview(&alias)?;
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("dedicated Anvil state"));
        Ok(())
    })
}

#[test]
fn read_only_qualified_preview_and_explicit_claims() -> Result<()> {
    fixture(|f| {
        f.add_plan("other", &PRD.replace("sample.mjs", "other.mjs"))?;
        let anvil = Anvil::new(&f.repo)?;
        let before = ledger(&anvil)?;
        let plans = ["demo".into(), "other".into()];
        let tasks = anvil.preview(&plans)?;
        assert_eq!(tasks.len(), 2);
        for (index, name) in plans.iter().enumerate() {
            assert_eq!(tasks[index]["task_id"], format!("{name}:T001"));
            assert_eq!(tasks[index]["prd_id"], *name);
            assert_eq!(tasks[index]["status"], "ready");
            assert_eq!(tasks[index]["next_step"], "offer");
            assert_eq!(tasks[index]["revision"], 1);
        }
        assert_eq!(tasks[0]["checks"], json!(["node sample.mjs"]));
        assert!(anvil.preview(&[]).is_err());
        assert!(anvil.preview(&["demo".into(), "demo".into()]).is_err());
        for plan in ["PRD-demo", "..", "-p", "demo.", "a/b"] {
            assert!(anvil.plan(plan).is_err());
        }
        let head = f.head()?;
        for (task, actor, session, base) in [
            ("T001", "worker", "session", &head[..]),
            ("demo:T001", "", "session", &head),
            ("demo:T001", "worker", "-unknown", &head),
            ("demo:T001", "worker", "session", "HEAD"),
            ("demo:T001", "worker", "session", &"a".repeat(40)),
        ] {
            assert!(anvil.claim(task, actor, session, 1, base).is_err());
        }
        assert_eq!(ledger(&anvil)?, before);
        assert!(git(&f.repo, &["status", "--porcelain"])?.is_empty());

        let lease = f.claim(&anvil)?;
        let held = ledger(&anvil)?;
        assert_eq!(held[1], 1);
        let tasks = anvil.preview(&plans)?;
        assert_eq!(tasks[0]["holder"], "fixture-worker");
        assert_eq!(tasks[0]["next_step"], "inspect");
        assert_eq!(tasks[1]["next_step"], "offer");
        assert_eq!(ledger(&anvil)?, held);
        anvil.release(&lease, "fixture")?;
        Ok(())
    })
}

#[test]
fn rejects_a_superseded_revision_before_claiming() -> Result<()> {
    fixture(|f| {
        let anvil = Anvil::new(&f.repo)?;
        let old = anvil.plan("demo")?;
        fs::write(&f.prd, PRD.replace("prints 1", "prints exactly 1"))?;
        f.anvil(&[
            "prd",
            "parse",
            "--prd",
            "demo",
            "--file",
            f.prd.to_str().unwrap(),
            "--base-revision",
            "1",
            "--base-digest",
            old["source_sha256"].as_str().unwrap(),
        ])?;
        f.anvil(&["prd", "approve", "--prd", "demo"])?;
        f.anvil(&["plan", "--qualify", "--prd", "demo"])?;
        assert_eq!(anvil.plan("demo")?["revision"], 2);
        let before = ledger(&anvil)?;
        assert!(f.claim(&anvil).is_err());
        assert_eq!(ledger(&anvil)?, before);
        Ok(())
    })
}

#[test]
fn revalidates_worktree_claim_identity_packet_and_release() -> Result<()> {
    fixture(|f| {
        let anvil = Anvil::new(&f.repo)?;
        let lease = f.claim(&anvil)?;
        let tree = Path::new(lease["worktree_path"].as_str().unwrap());
        assert!(tree.is_absolute() && tree != f.repo && tree.join("sample.mjs").is_file());
        assert_eq!(lease["base_sha"], f.head()?);
        assert_eq!(anvil.progress(&lease)?["head_commit"], f.head()?);
        assert_eq!(anvil.packet(&lease)?["task_id"], "demo:T001");
        let before = ledger(&anvil)?;
        assert!(anvil.release(&lease, "").is_err());
        assert!(anvil.release(&lease, &"a".repeat(401)).is_err());
        for (key, value) in [
            ("holder", json!("another")),
            ("generation", json!(42)),
            ("session_id", json!("another")),
            ("claim_id", json!("CLM-other")),
        ] {
            let mut wrong = lease.clone();
            wrong["claim"][key] = value;
            assert!(anvil.release(&wrong, "not authorized").is_err());
        }
        for (key, value) in [
            ("worktree_path", json!(f.repo)),
            ("project", json!("displaced")),
            ("task_revision", json!(42)),
            ("revision", json!(42)),
            ("source_sha256", json!("0".repeat(64))),
            ("checks", json!([])),
            ("start_sha", json!("a".repeat(40))),
        ] {
            let mut wrong = lease.clone();
            wrong[key] = value;
            assert!(anvil.current(&wrong).is_err());
        }
        git(tree, &["switch", "--detach"])?;
        assert!(anvil.packet(&lease).is_err());
        git(
            tree,
            &["switch", lease["claim"]["branch"].as_str().unwrap()],
        )?;
        assert_eq!(ledger(&anvil)?, before);
        anvil.release(&lease, "fixture")?;
        assert_eq!(ledger(&anvil)?[1], 0);
        assert!(anvil.packet(&lease).is_err());
        Ok(())
    })
}

#[test]
fn private_snapshots_omit_ignored_files_on_check_and_final_submission() -> Result<()> {
    fixture(|f| {
        let anvil = Anvil::new(&f.repo)?;
        let lease = f.claim(&anvil)?;
        let tree = Path::new(lease["worktree_path"].as_str().unwrap());
        let outside = f.root.join("private");
        fs::write(&outside, "private")?;
        fs::write(tree.join("ignored"), "ignored")?;
        let forbidden = json!([outside, f.repo.join("sample.mjs")]);
        fs::write(
            tree.join("sample.mjs"),
            format!(
                r#"
import fs from "node:fs";
import assert from "node:assert/strict";
assert.equal(fs.existsSync("ignored"), false);
for (const name of {forbidden}) {{
    // Metadata visibility varies by OS. Test actual access without modifying either fixture.
    assert.throws(() => fs.readFileSync(name), /EPERM|EACCES|ENOENT/);
    assert.throws(() => fs.openSync(name, "r+"), /EPERM|EACCES|EROFS|ENOENT/);
}}
if (process.env.CODEX_BOARD_FIXTURE_TEST) throw Error("outside environment");
fs.writeFileSync("local-only", "output");
console.log("snapshot ok");
"#
            ),
        )?;
        let checked = anvil.check(&lease)?;
        assert_eq!(checked["check_only"], true);
        assert_eq!(checked["passed"], true, "{checked}");
        assert_eq!(checked["has_uncommitted_changes"], true);
        assert_eq!(ledger(&anvil)?[1], 1);
        git(tree, &["commit", "-am", "candidate"])?;
        let head = git(tree, &["rev-parse", "HEAD"])?;
        let result = anvil.submit(&lease, &head)?;
        for receipt in [&checked, &result] {
            assert_eq!(receipt["checks"][0]["reused"], false);
            assert_eq!(receipt["checks"][0]["output_extract"], "snapshot ok");
        }
        assert_eq!(result["tree_sha"], checked["tree_sha"]);
        assert_eq!(result["commit_sha"], head);
        assert_eq!(result["status"], "done");
        assert_eq!(anvil.show("demo:T001")?["checked_commit"], head);
        assert_eq!(ledger(&anvil)?[1], 0);
        assert_ne!(f.head()?, head);
        assert!(!tree.join("local-only").exists());
        assert!(!f.repo.join("local-only").exists());
        assert_eq!(fs::read_to_string(tree.join("ignored"))?, "ignored");
        assert!(anvil.submit(&lease, &head).is_err());
        Ok(())
    })
}

#[test]
fn failed_checks_dirty_or_changed_commits_do_not_complete() -> Result<()> {
    fixture(|f| {
        let anvil = Anvil::new(&f.repo)?;
        let lease = f.claim(&anvil)?;
        let tree = Path::new(lease["worktree_path"].as_str().unwrap());
        let before = ledger(&anvil)?;
        fs::write(tree.join("sample.mjs"), "process.exit(1);\n")?;
        assert_eq!(anvil.check(&lease)?["passed"], false);
        assert!(anvil.submit(&lease, &f.head()?).is_err());
        fs::write(tree.join("sample.mjs"), "console.log(2);\n")?;
        git(tree, &["commit", "-am", "candidate"])?;
        assert!(anvil.submit(&lease, &f.head()?).is_err());
        let checked = anvil.check(&lease)?;
        assert_eq!(checked["passed"], true);
        fs::write(tree.join("new-file"), "late edit")?;
        assert!(
            anvil
                .submit(&lease, checked["head_commit"].as_str().unwrap())
                .is_err()
        );
        assert_eq!(ledger(&anvil)?, before);
        anvil.release(&lease, "fixture")?;
        Ok(())
    })
}

#[test]
fn refuses_missing_or_incompatible_cli_and_read_only_session() -> Result<()> {
    if let Ok(repo) = env::var("ANVIL_FIXTURE_REPO") {
        if env::var("ANVIL_RS_CLOSING").as_deref() == Ok("1") {
            let anvil = Anvil::new(Path::new(&repo))?;
            assert_eq!(anvil.preview(&["demo".into()])?[0]["status"], "ready");
            let head = git(&anvil.repo, &["rev-parse", "HEAD"])?;
            let error = anvil
                .claim("demo:T001", "author", "session", 1, &head)
                .unwrap_err();
            assert!(error.to_string().contains("read-only"));
        } else {
            let error = require_cli().unwrap_err();
            let expected = if which::which("git").is_ok() {
                "Incompatible anvil-rs submit capabilities"
            } else {
                "Install Git"
            };
            assert!(error.to_string().contains(expected), "{error}");
        }
        return Ok(());
    }
    fixture(|f| {
        let anvil = Anvil::new(&f.repo)?;
        let before = ledger(&anvil)?;
        let bin = f.root.join("bin");
        fs::create_dir(&bin)?;
        let run = |path: &std::ffi::OsStr, closing: bool| -> Result<()> {
            let mut command = Command::new(env::current_exe()?);
            command.env("ANVIL_FIXTURE_REPO", &f.repo).env("PATH", path);
            if closing {
                command.env("ANVIL_RS_CLOSING", "1");
            }
            let output = command
                .args(["--exact", std::thread::current().name().unwrap()])
                .output()?;
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
            Ok(())
        };
        run(bin.as_os_str(), false)?;
        let cli = bin.join("anvil-rs");
        let real = require_cli()?;
        fs::write(
            &cli,
            format!(
                r#"#!/usr/bin/env node
const {{execFileSync}} = require("node:child_process");
const args = process.argv.slice(2);
let help = execFileSync({}, args, {{encoding: "utf8"}});
if (args[0] === "--version") help = "anvil-rs 0.2.0";
if (args[0] === "submit") help = help.replaceAll("--check-only", "");
process.stdout.write(help);
"#,
                json!(real)
            ),
        )?;
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o700))?;
        let path = env::var_os("PATH").unwrap();
        let patched = env::join_paths(std::iter::once(bin).chain(env::split_paths(&path)))?;
        run(&patched, false)?;
        run(&path, true)?;
        assert_eq!(ledger(&anvil)?, before);
        Ok(())
    })
}

#[test]
fn replan_only_offers_the_current_approved_tasks() -> Result<()> {
    unplanned_fixture(|f| {
        let (_, task) = PRD.split_once("## Tasks").unwrap();
        f.add_plan(
            "demo",
            &format!(
                "{PRD}{}",
                task.replace("T001", "T002")
                    .replace("sample.mjs", "other.mjs")
            ),
        )?;
        let anvil = Anvil::new(&f.repo)?;
        let plans = ["demo".into()];
        let old = anvil.plan("demo")?;
        let lease = f.claim(&anvil)?;
        let tree = Path::new(lease["worktree_path"].as_str().unwrap());
        assert!(anvil.submit(&lease, &f.head()?).is_err());
        fs::write(tree.join("sample.mjs"), "console.log(2);\n")?;
        git(tree, &["commit", "-am", "candidate"])?;
        let checked = anvil.check(&lease)?;
        let submitted = anvil.submit(&lease, checked["head_commit"].as_str().unwrap())?;
        assert_eq!(submitted["status"], "done");
        git(
            &f.repo,
            &[
                "merge",
                "--ff-only",
                submitted["commit_sha"].as_str().unwrap(),
            ],
        )?;

        fs::write(&f.prd, PRD.replace("T001", "T003"))?;
        f.anvil(&[
            "prd",
            "parse",
            "--prd",
            "demo",
            "--file",
            f.prd.to_str().unwrap(),
            "--base-revision",
            "1",
            "--base-digest",
            old["source_sha256"].as_str().unwrap(),
        ])?;
        f.anvil(&["prd", "approve", "--prd", "demo"])?;
        assert!(anvil.preview(&plans).is_err());
        f.anvil(&["plan", "--qualify", "--prd", "demo"])?;
        let listing = f.anvil(&["list", "--prd", "demo"])?;
        let rows = listing["tasks"].as_array().unwrap();
        assert!(
            rows.iter()
                .any(|row| row["task_id"] == "demo:T001" && row["status"] == "done")
        );
        assert!(
            rows.iter()
                .any(|row| row["task_id"] == "demo:T002" && row["status"] == "withdrawn")
        );
        let before = ledger(&anvil)?;
        let current = anvil.preview(&plans)?;
        assert_eq!(current.len(), 1);
        assert_eq!(current[0]["task_id"], "demo:T003");
        assert_eq!(current[0]["revision"], 2);
        assert!(
            anvil
                .claim("demo:T002", "actor", "session", 2, &f.head()?)
                .is_err()
        );
        assert_eq!(ledger(&anvil)?, before);
        Ok(())
    })
}

#[test]
fn expired_live_lease_cannot_write_or_release_a_preserved_worktree() -> Result<()> {
    fixture(|f| {
        let anvil = Anvil::new(&f.repo)?;
        let task = &anvil.preview(&["demo".into()])?[0];
        let mut lease = f.anvil(&[
            "claim",
            "demo:T001",
            "--actor",
            "short",
            "--harness",
            "pi",
            "--session-id",
            "short",
            "--worktree",
            "--base-ref",
            &f.head()?,
            "--ttl-secs",
            "1",
        ])?;
        lease["project"] = json!(anvil.project);
        for key in ["revision", "task_revision", "source_sha256", "checks"] {
            lease[key] = task[key].clone();
        }
        let tree = Path::new(lease["worktree_path"].as_str().unwrap());
        fs::write(tree.join("uncommitted"), "preserve me")?;
        let expires = chrono::DateTime::parse_from_rfc3339(
            lease["claim"]["lease_expires_at"].as_str().unwrap(),
        )?;
        let remaining = expires.signed_duration_since(chrono::Utc::now()).to_std()?;
        assert!(remaining.as_secs() <= 1);
        std::thread::sleep(remaining);
        assert!(anvil.check(&lease).is_err());
        assert!(anvil.release(&lease, "expired").is_err());
        assert_eq!(fs::read_to_string(tree.join("uncommitted"))?, "preserve me");
        Ok(())
    })
}

#[test]
fn final_submission_holds_a_verified_head_lock() -> Result<()> {
    fixture(|f| {
        let anvil = Anvil::new(&f.repo)?;
        let lease = f.claim(&anvil)?;
        let tree = Path::new(lease["worktree_path"].as_str().unwrap());
        fs::write(tree.join("sample.mjs"), "console.log(2);\n")?;
        git(tree, &["commit", "-am", "candidate"])?;
        let head = git(tree, &["rev-parse", "HEAD"])?;
        let hook = f.repo.join(".git/hooks/reference-transaction");
        let result = f.root.join("competing-update");
        fs::create_dir_all(hook.parent().unwrap())?;
        fs::write(
            &hook,
            format!(
                r#"#!/usr/bin/env node
if (process.argv[2] === "prepared") {{
  const update = require("node:child_process").spawnSync("git", [
    "-c", "core.filesRefLockTimeout=0", "-c", "core.hooksPath=/dev/null", "update-ref", "HEAD", {}
  ], {{cwd: {}, env: {{PATH: process.env.PATH}}, encoding: "utf8"}});
  require("node:fs").writeFileSync({}, update.stderr);
}}
"#,
                lease["base_sha"],
                json!(tree),
                json!(result)
            ),
        )?;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o700))?;
        let receipt = anvil.submit(&lease, &head)?;
        assert_eq!(receipt["commit_sha"], head);
        assert!(fs::read_to_string(result)?.contains("cannot lock ref"));
        assert_eq!(git(tree, &["rev-parse", "HEAD"])?, head);
        Ok(())
    })
}
