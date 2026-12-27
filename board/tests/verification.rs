mod common;
use codex_board::verification::{authorize, verify};
#[path = "common/pi.rs"]
mod pi;

use anyhow::{Context, Result};
use codex_board::{
    anvil::Anvil,
    files::{git, id, private_dir, read_json, write_new},
    runtime,
};
use common::{Fixture, fixture};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

const REVIEW: &str = r#"
    if (profile.kind !== "review" || profile.writable_paths.length ||
        profile.context.join() !== "sample.mjs" ||
        /AUTHOR_CHAT|PRIOR_VERDICT|PEER_CHAT|author-session/.test(message + profile.prompt) ||
        !message.includes("The sample prints 1.") || !message.includes("candidate") ||
        !message.includes(profile.commit) || !message.includes("Use one line")) process.exit(2);
    if (!fs.readFileSync("sample.mjs", "utf8").includes("// candidate")) process.exit(3);
    try { fs.appendFileSync("sample.mjs", "unexpected"); process.exit(4); } catch {}
    if (profile.prompt.endsWith("submit")) return ask("submit", {});
    if (profile.prompt.endsWith("no checks"))
      return settle(JSON.stringify({verdict:"pass",summary:"Skipped checks",evidence:{C1:"Untested"}}));
    globalThis.probed = false;
    return ask("run_checks", {});
  case "extension_ui_response": {
    const result = JSON.parse(value);
    if (!globalThis.probed) {
      if (result.head_commit !== profile.commit || !result.tree_sha ||
          result.checks[0].command !== "node sample.mjs") process.exit(5);
      if (profile.tools.includes("extra_test")) {
        globalThis.probed = true;
        const source = profile.prompt.endsWith("bad probe") ? "process.exit(1)" :
          "const fs = require('node:fs');" +
          "if (!fs.readFileSync('sample.mjs','utf8').includes('// candidate')) process.exit(1);" +
          "if (fs.existsSync('.gitignore')) process.exit(2);" +
          "try { fs.readFileSync(" + JSON.stringify(profile.project + "/sample.mjs") + "); process.exit(3); } catch {}" +
          "fs.writeFileSync('sample.mjs', 'only a copy');console.log('probe ok');";
        return ask("extra_test", {source});
      }
    } else if (!profile.prompt.endsWith("bad probe") && (!result.passed || !result.output.includes("probe ok"))) {
      process.exit(6);
    }
    if (profile.prompt.endsWith("malformed"))
      return settle('{"verdict":"pass","summary":"observed "word"","evidence":{"C1":"checked"}}');
    const verdict = profile.prompt.endsWith("changes") ? "changes_required" : profile.prompt.endsWith("blocked") ? "blocked" : "pass";
    const evidence = profile.prompt.endsWith("missing") ? {} :
      profile.prompt.endsWith("wrong key") ? {C2:"wrong criterion"} : {C1:"Read and ran the sample."};
    return settle(JSON.stringify({verdict,evidence,summary:"Independent assessment"}));
  }
"#;

fn candidate(fixture: &Fixture, allow_node: bool, source: &str) -> Result<(Anvil, PathBuf, Value)> {
    let registry = fixture.root.join("registry");
    pi::configure(&registry, REVIEW, allow_node)?;
    let anvil = Anvil::new(&fixture.repo)?;
    let lease = fixture.claim(&anvil)?;
    let tree = Path::new(lease["worktree_path"].as_str().context("worktree")?);
    fs::write(tree.join("sample.mjs"), source)?;
    git(tree, &["commit", "-am", "Candidate"])?;
    let assignment = json!({
        "task_id":"demo:T001","attempt":id(),"name":"fixture-worker","session_id":"author-session","lease":lease,
        "candidate":{"base":lease["base_sha"],"commit":git(tree,&["rev-parse","HEAD"])?,
           "tree":git(tree,&["rev-parse","HEAD^{tree}"])?,"files":["sample.mjs"]},
        "decisions":["Use one line"],"review":{},"handoff":"AUTHOR_CHAT","feedback":"PRIOR_VERDICT","messages":["PEER_CHAT"]
    });
    Ok((anvil, registry, assignment))
}

const CANDIDATE: &str = "console.log(1); // candidate\n";

#[test]
fn only_latest_fresh_read_only_review_can_authorize_the_exact_commit() -> Result<()> {
    fixture(|fixture| {
        let (anvil, registry, mut assignment) = candidate(fixture, true, CANDIDATE)?;
        let initial = verify(&anvil, &registry, &assignment)?;
        assert_eq!(initial["active_tools"], json!(["read", "run_checks"]));
        assert_eq!(
            authorize(&anvil, &registry, &assignment, &initial)?,
            assignment["candidate"]["commit"]
        );
        assignment["review"] = json!({"focus":"malformed"});
        let invalid = verify(&anvil, &registry, &assignment).unwrap_err();
        assert!(invalid.to_string().contains("Invalid verifier decision"));
        assignment["review"] = json!({});
        assert!(authorize(&anvil, &registry, &assignment, &initial).is_err());
        let next = verify(&anvil, &registry, &assignment)?;
        for field in ["session_id", "scope"] {
            assert_ne!(initial[field], next[field]);
        }
        assert!(authorize(&anvil, &registry, &assignment, &initial).is_err());
        assert!(next["timings"].is_object());
        assert_eq!(
            next["checks"][0]["tree_sha"],
            assignment["candidate"]["tree"]
        );
        let mut edited = next.clone();
        edited["evidence"]["C1"] = json!("unrecorded");
        assert!(authorize(&anvil, &registry, &assignment, &edited).is_err());

        for (key, value) in [
            ("/attempt", json!(id())),
            ("/name", json!("other-author")),
            ("/session_id", json!("changed")),
            ("/lease/checks", json!(["other"])),
            ("/lease/source_sha256", json!("a".repeat(64))),
            ("/lease/claim/generation", json!(99)),
            ("/candidate/tree", json!("f".repeat(40))),
            ("/candidate/base", assignment["candidate"]["commit"].clone()),
            ("/candidate/commit", assignment["candidate"]["base"].clone()),
            ("/candidate/files", json!(["other.mjs"])),
            ("/decisions", json!(["Changed"])),
            ("/review", json!({"focus":"Different scope"})),
        ] {
            let mut altered = assignment.clone();
            *altered.pointer_mut(key).context("missing test field")? = value;
            assert!(
                authorize(&anvil, &registry, &altered, &next).is_err(),
                "{key}"
            );
        }
        let tree = PathBuf::from(
            assignment["lease"]["worktree_path"]
                .as_str()
                .context("worktree")?,
        );
        fs::write(tree.join("sample.mjs"), "changed")?;
        assert!(authorize(&anvil, &registry, &assignment, &next).is_err());
        fs::write(tree.join("sample.mjs"), CANDIDATE)?;
        authorize(&anvil, &registry, &assignment, &next)?;
        assignment["review"]["focus"] = json!("submit");
        assert!(verify(&anvil, &registry, &assignment).is_err());
        assignment["review"] = json!({});
        assert!(authorize(&anvil, &registry, &assignment, &next).is_err());
        assert_eq!(
            anvil.current(&assignment["lease"])?["active_claim_id"],
            assignment["lease"]["claim"]["claim_id"]
        );
        Ok(())
    })
}

#[test]
fn missing_evidence_wrong_keys_and_negative_decisions_never_pass() -> Result<()> {
    fixture(|fixture| {
        let (anvil, registry, mut assignment) = candidate(fixture, false, CANDIDATE)?;
        for focus in ["no checks", "missing", "wrong key"] {
            assignment["review"] = json!({"focus":focus});
            let error = verify(&anvil, &registry, &assignment).unwrap_err();
            assert!(error.to_string().contains("evidence"), "{error:#}");
        }
        for (focus, verdict) in [("blocked", "blocked"), ("changes", "changes_required")] {
            assignment["review"] = json!({"focus":focus});
            let mut receipt = verify(&anvil, &registry, &assignment)?;
            assert_eq!(receipt["verdict"], verdict);
            assert!(authorize(&anvil, &registry, &assignment, &receipt).is_err());
            receipt["verdict"] = json!("pass");
            assert!(authorize(&anvil, &registry, &assignment, &receipt).is_err());
        }
        assignment["review"] = json!({"profile":"implementer"});
        assert!(verify(&anvil, &registry, &assignment).is_err());
        Ok(())
    })
}

#[test]
fn built_in_review_fits_small_non_reasoning_model_without_overriding_explicit_choices() -> Result<()>
{
    fixture(|fixture| {
        let (anvil, registry, assignment) = candidate(fixture, false, CANDIDATE)?;
        let small = fixture.root.join("small-registry");
        private_dir(&small)?;
        let program = registry.join("pi-coding-agent/dist/bundle/cli.js");
        let models = small.join("models.json");
        let mut catalog = read_json(&registry.join("models.json"))?;
        catalog["providers"]["fixture"]["models"][0]["reasoning"] = json!(false);
        catalog["providers"]["fixture"]["models"][0]["contextWindow"] = json!(65536);
        write_new(&models, &catalog)?;
        let capabilities = runtime::configure(
            &small,
            &json!({
                "pi": program,
                "models_file": models,
                "trust_local": true,
                "allow_model": ["fixture/fixture"],
                "allow_node_tests": false
            }),
        )?;
        assert_eq!(capabilities["fixture/fixture"]["thinking"], json!(["off"]));
        assert_eq!(
            capabilities["fixture/fixture"]["context_window"],
            json!(65536)
        );
        let receipt = verify(&anvil, &small, &assignment)?;
        assert_eq!(receipt["model"], json!("fixture/fixture"));
        assert_eq!(receipt["thinking"], json!("off"));
        assert_eq!(receipt["context_window"], json!(65536));
        for review in [
            json!({"thinking":"medium"}),
            json!({"context_window":131072}),
        ] {
            let mut incompatible = assignment.clone();
            incompatible["review"] = review;
            assert!(verify(&anvil, &small, &incompatible).is_err());
        }
        Ok(())
    })
}

#[test]
fn candidate_checks_must_succeed_even_if_the_verifier_says_pass() -> Result<()> {
    fixture(|fixture| {
        let (anvil, registry, assignment) =
            candidate(fixture, false, "process.exit(1); // candidate\n")?;
        let failure = verify(&anvil, &registry, &assignment).unwrap_err();
        assert!(failure.to_string().contains("evidence"), "{failure:#}");
        Ok(())
    })
}

#[test]
fn probe_only_sees_selected_blobs_and_cannot_change_the_checkout() -> Result<()> {
    fixture(|fixture| {
        let (anvil, registry, mut assignment) = candidate(fixture, true, CANDIDATE)?;
        assignment["review"] = json!({"node":true});
        let receipt = verify(&anvil, &registry, &assignment)?;
        assert_eq!(
            receipt["active_tools"],
            json!(["extra_test", "read", "run_checks"])
        );
        assert_eq!(receipt["extras"][0]["passed"], true);
        assert!(receipt["extras"][0].get("source").is_none());
        let tree = Path::new(
            assignment["lease"]["worktree_path"]
                .as_str()
                .context("worktree")?,
        );
        assert_eq!(fs::read_to_string(tree.join("sample.mjs"))?, CANDIDATE);
        authorize(&anvil, &registry, &assignment, &receipt)?;
        assignment["review"]["focus"] = json!("bad probe");
        let error = verify(&anvil, &registry, &assignment).unwrap_err();
        assert!(error.to_string().contains("evidence"), "{error:#}");
        Ok(())
    })
}

#[test]
fn private_runtime_must_opt_in_to_probes_too() -> Result<()> {
    fixture(|fixture| {
        let (anvil, registry, mut assignment) = candidate(fixture, false, CANDIDATE)?;
        assignment["review"] = json!({"node":true});
        let receipt = verify(&anvil, &registry, &assignment)?;
        assert_eq!(receipt["active_tools"], json!(["read", "run_checks"]));
        assert_eq!(receipt["extras"], json!([]));
        Ok(())
    })
}

#[test]
fn the_author_session_cannot_supply_its_own_verdict() -> Result<()> {
    fixture(|fixture| {
        let (anvil, registry, assignment) = candidate(fixture, false, CANDIDATE)?;
        let program = registry.join("pi-coding-agent/dist/bundle/cli.js");
        let script = fs::read_to_string(&program)?;
        let fixed_session =
            script.replace("sessionId = randomUUID();", "sessionId = 'author-session';");
        assert!(
            fixed_session != script,
            "Expected synthetic Pi session initializer"
        );
        fs::write(program, fixed_session)?;
        let error = verify(&anvil, &registry, &assignment).unwrap_err();
        assert!(
            error.to_string().contains("independent verifier"),
            "{error:#}"
        );
        Ok(())
    })
}

#[test]
fn binary_or_out_of_scope_changes_are_rejected_before_launch() -> Result<()> {
    fixture(|fixture| {
        let (anvil, registry, mut assignment) = candidate(fixture, false, "binary\0data")?;
        let failure = verify(&anvil, &registry, &assignment).unwrap_err();
        assert!(failure.to_string().contains("binary"), "{failure:#}");
        let tree = PathBuf::from(
            assignment["lease"]["worktree_path"]
                .as_str()
                .context("worktree")?,
        );
        fs::write(tree.join("sample.mjs"), CANDIDATE)?;
        fs::write(tree.join("other.mjs"), "console.log(2);")?;
        git(&tree, &["add", "other.mjs"])?;
        git(&tree, &["commit", "-am", "Unexpected file"])?;
        assignment["candidate"]["commit"] = json!(git(&tree, &["rev-parse", "HEAD"])?);
        assignment["candidate"]["tree"] = json!(git(&tree, &["rev-parse", "HEAD^{tree}"])?);
        assignment["candidate"]["files"] = json!(["other.mjs", "sample.mjs"]);
        let failure = verify(&anvil, &registry, &assignment).unwrap_err();
        assert!(failure.to_string().contains("scope"), "{failure:#}");
        assert!(!registry.join("projects").exists());
        Ok(())
    })
}
