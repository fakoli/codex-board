mod common;

use anyhow::Result;
use codex_board::{
    anvil::Anvil,
    files::git,
    scheduler::{contains, require_base, schedule},
};
use common::{PRD, fixture, unplanned_fixture};
use serde_json::{Value, json};
use std::{fs, path::Path, sync::Barrier, thread};

fn plan(files: &[&str], prerequisites: &[&str]) -> String {
    let (intro, task) = PRD.split_once("## Tasks").unwrap();
    let mut text = intro.to_owned();
    if !prerequisites.is_empty() {
        let deps = format!("## Prerequisites\n- {}\n", prerequisites.join("\n- "));
        text = text.replace("## Requirements", &format!("{deps}## Requirements"));
    }
    text.push_str("## Tasks");
    for (index, file) in files.iter().enumerate() {
        let task = task.replace("T001", &format!("T{:03}", index + 1)).replace(
            "**Likely files:** sample.mjs",
            &format!("**Likely files:** {file}"),
        );
        text.push_str(&task);
    }
    text
}

fn offers(snapshot: &Value) -> Vec<&str> {
    snapshot["offers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["task_id"].as_str().unwrap())
        .collect()
}

#[test]
fn rotation_skips_overlaps_and_refills_without_mutating_anvil() -> Result<()> {
    unplanned_fixture(|f| {
        f.add_plan("first", &plan(&["src", "shared.mjs", "alone.mjs"], &[]))?;
        f.add_plan(
            "second",
            &plan(&["SRC/module.mjs", "other.mjs", "shared.mjs"], &[]),
        )?;
        let anvil = Anvil::new(&f.repo)?;
        let plans = ["first".into(), "second".into()];
        let before = anvil.status()?;
        let pass = |limit, after| schedule(&anvil, &plans, limit, &[], &[], after);
        let initial = pass(4, None)?;
        assert_eq!(
            offers(&initial),
            ["first:T001", "second:T002", "first:T002", "first:T003"]
        );
        assert_eq!(offers(&pass(1, Some("first"))?), ["second:T001"]);
        assert_eq!(offers(&pass(1, Some("second"))?), ["first:T001"]);
        assert!(pass(0, None).is_err());
        assert!(pass(1, Some("unselected")).is_err());
        let occupied = ["first:T001".into()];
        let refill = schedule(
            &anvil,
            &plans,
            2,
            &occupied,
            &["second:T002".into()],
            Some("first"),
        )?;
        assert_eq!(offers(&refill), ["second:T003"]);
        let blocker = |id| {
            let row = refill["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["task_id"] == id)
                .unwrap();
            row["blockers"].clone()
        };
        assert_eq!(blocker("first:T001"), json!(["occupied"]));
        assert_eq!(blocker("first:T002"), json!(["conflict:second:T003"]));
        assert_eq!(blocker("second:T001"), json!(["conflict:first:T001"]));
        assert_eq!(blocker("second:T002"), json!(["refused"]));
        assert_eq!(
            offers(&schedule(&anvil, &plans, 2, &occupied, &[], Some("first"))?),
            ["second:T002"]
        );
        assert_eq!(before["last_event_seq"], anvil.status()?["last_event_seq"]);
        assert_eq!(anvil.status()?["active_claim_count"], 0);
        Ok(())
    })
}

#[test]
fn one_claim_wins_the_race_and_consumes_one_slot() -> Result<()> {
    fixture(|f| {
        f.add_plan("other", &plan(&["sample.mjs", "independent.mjs"], &[]))?;
        f.add_plan("unselected", &plan(&["unrelated.mjs"], &[]))?;
        let anvil = Anvil::new(&f.repo)?;
        let plans = ["demo".into(), "other".into()];
        let initial = schedule(&anvil, &plans, 2, &[], &[], None)?;
        assert_eq!(offers(&initial), ["demo:T001", "other:T002"]);
        assert_eq!(initial["tasks"].as_array().unwrap().len(), 3);
        assert!(schedule(&anvil, &plans, 2, &["unselected:T001".into()], &[], None).is_err());
        assert!(schedule(&anvil, &plans, 2, &[], &["T001".into()], None).is_err());
        let barrier = Barrier::new(2);
        let base = initial["base"].as_str().unwrap();
        let race = |actor| {
            barrier.wait();
            anvil.claim("demo:T001", actor, actor, 1, base)
        };
        let (left, right) = thread::scope(|scope| {
            let left = scope.spawn(|| race("left"));
            (race("right"), left.join().unwrap())
        });
        assert_ne!(
            left.is_ok(),
            right.is_ok(),
            "left={left:?}, right={right:?}"
        );
        let lease = left.or(right)?;
        assert_eq!(anvil.status()?["active_claim_count"], 1);
        assert!(offers(&schedule(&anvil, &plans, 1, &[], &[], None)?).is_empty());
        for occupied in [vec![], vec!["demo:T001".into()]] {
            assert_eq!(
                offers(&schedule(&anvil, &plans, 2, &occupied, &[], None)?),
                ["other:T002"]
            );
        }
        assert_eq!(
            offers(&schedule(&anvil, &["other".into()], 1, &[], &[], None)?),
            ["other:T002"]
        );
        anvil.release(&lease, "fixture")?;
        assert_eq!(
            offers(&schedule(
                &anvil,
                &plans,
                1,
                &[],
                &["demo:T001".into()],
                None
            )?),
            ["other:T001"]
        );
        assert_eq!(anvil.show("unselected:T001")?["status"], "ready");
        Ok(())
    })
}

fn finish(anvil: &Anvil, task: &str, file: &str) -> Result<String> {
    let base = git(&anvil.repo, &["rev-parse", "HEAD"])?;
    let lease = anvil.claim(task, "author", "session", 1, &base)?;
    let tree = Path::new(lease["worktree_path"].as_str().unwrap());
    fs::write(tree.join(file), "console.log(2);\n")?;
    git(tree, &["add", file])?;
    git(tree, &["commit", "-m", task])?;
    let checked = anvil.check(&lease)?;
    assert_eq!(checked["passed"], true);
    let result = anvil.submit(&lease, checked["head_commit"].as_str().unwrap())?;
    assert_eq!(result["status"], "done");
    Ok(result["commit_sha"].as_str().unwrap().to_owned())
}

#[test]
fn both_prerequisites_must_be_checked_and_integrated_into_the_claim_base() -> Result<()> {
    fixture(|f| {
        f.add_plan("other", &plan(&["other.mjs"], &[]))?;
        let anvil = Anvil::new(&f.repo)?;
        let demo = finish(&anvil, "demo:T001", "sample.mjs")?;
        let other = finish(&anvil, "other:T001", "other.mjs")?;
        f.add_plan("third", &plan(&["third.mjs"], &["demo", "other"]))?;
        let next = || schedule(&anvil, &["third".into()], 1, &[], &[], None);
        let initial = next()?;
        assert!(offers(&initial).is_empty());
        assert_eq!(
            initial["tasks"][0]["blockers"],
            json!(["missing-base:demo:T001", "missing-base:other:T001"])
        );
        git(&f.repo, &["merge", "--ff-only", &demo])?;
        let blocked = next()?;
        assert!(offers(&blocked).is_empty());
        assert_eq!(
            blocked["tasks"][0]["blockers"],
            json!(["missing-base:other:T001"])
        );
        assert!(!contains(&f.repo, &f.head()?, &other));
        git(&f.repo, &["merge", "--no-edit", &other])?;
        let ready = next()?;
        assert_eq!(offers(&ready), ["third:T001"]);
        let offer = &ready["offers"][0];
        assert_eq!(
            offer["prerequisite_commits"],
            json!({"demo:T001":demo,"other:T001":other})
        );
        let lease = anvil.claim("third:T001", "coordinator", "session", 1, &f.head()?)?;
        require_base(offer, &lease)?;
        for field in [
            "base_sha",
            "start_sha",
            "revision",
            "task_revision",
            "source_sha256",
        ] {
            let mut wrong = lease.clone();
            wrong[field] = initial["base"].clone();
            assert!(require_base(offer, &wrong).is_err());
        }
        let mut wrong = offer.clone();
        wrong["prerequisite_commits"]["demo:T001"] = json!("f".repeat(40));
        assert!(require_base(&wrong, &lease).is_err());
        anvil.release(&lease, "base verified")?;
        Ok(())
    })
}

#[test]
fn a_moved_default_branch_invalidates_the_offer() -> Result<()> {
    fixture(|f| {
        let anvil = Anvil::new(&f.repo)?;
        let next = || schedule(&anvil, &["demo".into()], 1, &[], &[], None);
        let stale = next()?;
        git(&f.repo, &["commit", "--allow-empty", "-m", "move base"])?;
        assert!(
            anvil
                .claim(
                    "demo:T001",
                    "author",
                    "one",
                    1,
                    stale["base"].as_str().unwrap()
                )
                .is_err()
        );
        assert_eq!(anvil.status()?["active_claim_count"], 0);
        let fresh = next()?;
        let lease = f.claim(&anvil)?;
        assert!(require_base(&stale["offers"][0], &lease).is_err());
        require_base(&fresh["offers"][0], &lease)?;
        anvil.release(&lease, "base verified")?;
        Ok(())
    })
}

#[test]
fn a_single_checked_dependency_starts_at_its_tip_before_a_safe_fast_forward() -> Result<()> {
    unplanned_fixture(|f| {
        let text = plan(&["sample.mjs", "result.mjs"], &[]).replace(
            "**Likely files:** result.mjs",
            "**Likely files:** result.mjs\n**Dependencies:** T001",
        );
        f.add_plan("direct", &text)?;
        git(&f.repo, &["switch", "-c", "feat/example"])?;
        git(
            &f.repo,
            &["remote", "add", "origin", f.repo.to_str().unwrap()],
        )?;
        git(&f.repo, &["fetch", "origin"])?;
        git(&f.repo, &["remote", "set-head", "origin", "feat/example"])?;
        let anvil = Anvil::new(&f.repo)?;
        let next = || schedule(&anvil, &["direct".into()], 1, &[], &[], None);
        assert_eq!(offers(&next()?), ["direct:T001"]);
        let tip = finish(&anvil, "direct:T001", "sample.mjs")?;
        assert!(offers(&next()?).is_empty());
        fs::write(f.repo.join("main-only"), "main change")?;
        git(&f.repo, &["add", "main-only"])?;
        git(&f.repo, &["commit", "-m", "concurrent integration"])?;
        git(&f.repo, &["merge", "--no-ff", "--no-edit", &tip])?;
        git(&f.repo, &["fetch", "origin"])?;
        let base = f.head()?;
        let ready = next()?;
        assert_eq!(offers(&ready), ["direct:T002"]);
        let offer = &ready["offers"][0];
        assert_eq!(offer["prerequisite_commits"], json!({"direct:T001":tip}));
        let lease = anvil.claim("direct:T002", "coordinator", "session", 1, &base)?;
        let tree = Path::new(lease["worktree_path"].as_str().unwrap());
        assert_eq!(lease["base_sha"], base);
        assert_eq!(lease["start_sha"], tip);
        assert_eq!(git(tree, &["rev-parse", "HEAD"])?, tip);
        let mut wrong = offer.clone();
        wrong["prerequisite_commits"] = json!({});
        assert!(require_base(&wrong, &lease).is_err());
        for name in ["pending", "ignored"] {
            fs::write(tree.join(name), "preserve")?;
            assert!(require_base(offer, &lease).is_err());
            assert_eq!(git(tree, &["rev-parse", "HEAD"])?, tip);
            assert_eq!(fs::read_to_string(tree.join(name))?, "preserve");
            fs::remove_file(tree.join(name))?;
        }
        let mut wrong_holder = lease.clone();
        wrong_holder["claim"]["holder"] = json!("other");
        assert!(require_base(offer, &wrong_holder).is_err());
        assert_eq!(git(tree, &["rev-parse", "HEAD"])?, tip);
        require_base(offer, &lease)?;
        assert_eq!(git(tree, &["rev-parse", "HEAD"])?, base);
        assert_eq!(fs::read_to_string(tree.join("main-only"))?, "main change");
        assert_eq!(anvil.current(&lease)?["head_commit"], base);
        assert!(anvil.submit(&lease, &base).is_err());
        fs::write(tree.join("result.mjs"), "console.log(3);\n")?;
        git(tree, &["add", "result.mjs"])?;
        git(tree, &["commit", "-m", "candidate on advertised base"])?;
        let checked = anvil.check(&lease)?;
        assert_eq!(checked["passed"], true);
        let receipt = anvil.submit(&lease, checked["head_commit"].as_str().unwrap())?;
        assert_eq!(receipt["status"], "done");
        assert_eq!(f.head()?, base);
        Ok(())
    })
}
