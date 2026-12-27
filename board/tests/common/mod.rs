//! Disposable CLI fixtures. Keep HOME, Git and Anvil settings process-local even under parallel tests.
#![allow(dead_code)]

use anyhow::{Context, Result, ensure};
use codex_board::{anvil::Anvil, files::git};
use serde_json::Value;
use std::{env, fs, path::PathBuf, process::Command, thread};

pub const PRD: &str = "# Project: Fixture
## Summary
Test sample.mjs
## Goals
- Print 1.
## Requirements
- R001: The sample prints 1.
## Features
### F001: Example
**Requirements:** R001
## Tasks
### T001: Print a number
**Feature:** F001
**Requirements:** R001
**Likely files:** sample.mjs
**Acceptance criteria:**
- The sample prints 1.
**Verification:**
- `node sample.mjs` (covers 1)
";

pub struct Fixture {
    pub root: PathBuf,
    pub repo: PathBuf,
    pub prd: PathBuf,
}

impl Fixture {
    pub fn anvil(&self, args: &[&str]) -> Result<Value> {
        let output = Command::new("anvil-rs")
            .current_dir(&self.repo)
            .args(["--json", "--full"])
            .args(args)
            .output()?;
        let response: Value = serde_json::from_slice(&output.stdout)?;
        ensure!(
            output.status.success() && response["ok"] == true,
            "fixture anvil-rs {args:?} failed: {}",
            response["error"]
        );
        Ok(response["data"].clone())
    }

    pub fn add_plan(&self, name: &str, text: &str) -> Result<()> {
        let path = self.root.join(format!("{name}.md"));
        fs::write(&path, text)?;
        self.anvil(&[
            "prd",
            "parse",
            "--file",
            path.to_str().context("plan path")?,
            "--prd",
            name,
        ])?;
        self.anvil(&["prd", "approve", "--prd", name])?;
        self.anvil(&["plan", "--qualify", "--prd", name])?;
        Ok(())
    }

    pub fn head(&self) -> Result<String> {
        git(&self.repo, &["rev-parse", "HEAD"])
    }

    pub fn claim(&self, anvil: &Anvil) -> Result<Value> {
        anvil.claim("demo:T001", "fixture-worker", "session-1", 1, &self.head()?)
    }
}

pub fn fixture(test: impl FnOnce(&Fixture) -> Result<()>) -> Result<()> {
    unplanned_fixture(|fixture| {
        fixture.add_plan("demo", PRD)?;
        test(fixture)
    })
}

pub fn unplanned_fixture(test: impl FnOnce(&Fixture) -> Result<()>) -> Result<()> {
    repository_fixture(|fixture| {
        fixture.anvil(&["init"])?;
        test(fixture)
    })
}

pub fn repository_fixture(test: impl FnOnce(&Fixture) -> Result<()>) -> Result<()> {
    let thread = thread::current();
    let name = thread.name().context("fixture requires a named test")?;
    if env::var("CODEX_BOARD_FIXTURE_TEST").as_deref() != Ok(name) {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        for dir in ["home", "state", "tmp"] {
            fs::create_dir(root.join(dir))?;
        }
        let output = Command::new(env::current_exe()?)
            .env_clear()
            .env("CODEX_BOARD_FIXTURE_TEST", name)
            .env("PATH", env::var_os("PATH").context("PATH")?)
            .env("HOME", root.join("home"))
            .env("TMPDIR", root.join("tmp"))
            .env("ANVIL_RS_HOME", root.join("state"))
            .env("ANVIL_WEB_AUTO_ENROLL", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LANG", "en_US.UTF-8")
            .args(["--exact", name, "--include-ignored", "--nocapture"])
            .output()?;
        let out = String::from_utf8_lossy(&output.stdout);
        ensure!(
            output.status.success() && out.contains("1 passed"),
            "fixture test {name} failed\n{out}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return Ok(());
    }
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let repo = root.join("project");
    fs::create_dir(&repo)?;
    git(&repo, &["init", "-b", "main"])?;
    git(&repo, &["config", "user.name", "Fixture"])?;
    git(&repo, &["config", "user.email", "fixture@example.invalid"])?;
    fs::write(repo.join("sample.mjs"), "console.log(1);\n")?;
    fs::write(repo.join(".gitignore"), "ignored\n")?;
    git(&repo, &["add", "sample.mjs", ".gitignore"])?;
    git(&repo, &["commit", "-m", "fixture"])?;
    test(&Fixture {
        prd: root.join("demo.md"),
        root,
        repo,
    })
}
