//! Anvil owns all plan, claim and submission state. No implicit initialization.
use crate::files::{clean_command, git, run_bounded};
use crate::isolation::isolated;
use anyhow::{Context, Result, anyhow, bail, ensure};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

const CAPABILITIES: &[(&str, &[&str])] = &[
    ("status", &["--cwd"]),
    ("prd show", &["--prd"]),
    ("list", &["--prd", "--full"]),
    ("show", &["<TASK_ID>"]),
    (
        "claim",
        &[
            "--actor",
            "--worktree",
            "--session-id",
            "--harness",
            "--base-ref",
        ],
    ),
    ("packet", &["<TASK_ID>"]),
    ("release", &["<CLAIM_ID>", "--reason", "--session-id"]),
    (
        "submit",
        &[
            "<TASK_ID>",
            "--claim",
            "--session-id",
            "--check-only",
            "--wait",
            "--fresh",
            "--state-dir",
        ],
    ),
];

pub struct Anvil {
    pub repo: PathBuf,
    pub project: String,
    pub state: PathBuf,
    executable: PathBuf,
}

impl Anvil {
    pub fn new(repo: &Path) -> Result<Self> {
        let executable = require_cli()?;
        let repo = std::fs::canonicalize(repo).context("Select the Git checkout root")?;
        let top = git(&repo, &["rev-parse", "--show-toplevel"])?;
        ensure!(
            Path::new(&top).canonicalize()? == repo,
            "Select the Git checkout root"
        );

        let mut anvil = Self {
            repo,
            project: String::new(),
            state: PathBuf::new(),
            executable,
        };
        let status = anvil.status()?;
        anvil.project = text(&status["workspace_key"])?.to_owned();
        anvil.state = Path::new(text(&status["state_dir"])?).canonicalize()?;
        let home = std::env::var_os("HOME")
            .map(std::fs::canonicalize)
            .transpose()
            .context("Cannot resolve home directory")?;
        ensure!(
            anvil.state.is_dir()
                && !anvil.repo.starts_with(&anvil.state)
                && !home.is_some_and(|path| path.starts_with(&anvil.state)),
            "Expected a dedicated Anvil state directory"
        );
        Ok(anvil)
    }

    pub fn status(&self) -> Result<Value> {
        let status = self.call(&["status"], None, None)?;
        ensure!(
            status["schema_version"] == 2
                && !text(&status["project_id"])?.is_empty()
                && (self.project.is_empty()
                    || (status["workspace_key"] == self.project
                        && Path::new(text(&status["state_dir"])?).canonicalize()? == self.state)),
            "Unsupported Anvil workspace"
        );
        Ok(status)
    }

    pub fn plan(&self, name: &str) -> Result<Value> {
        let name = plan_id(name)?;
        let plan = self.call(&["prd", "show", "--prd", name], None, None)?;
        let digest = text(&plan["source_sha256"])?;
        ensure!(
            plan["workspace_key"] == self.project
                && plan["prd_id"] == format!("PRD-{name}")
                && plan["is_approval_current"] == true
                && plan["has_unapproved_draft"] == false
                && plan["editable_diverged"] == false
                && plan["editable_missing"] == false
                && plan["source_available"] == true
                && plan["revision"].is_u64()
                && plan["approved_revision"] == plan["revision"]
                && digest.len() == 64
                && valid_commit(digest),
            "Review and approve the current {name} revision in Anvil"
        );
        Ok(plan)
    }

    pub fn show(&self, task: &str) -> Result<Value> {
        let name = task_plan(task)?;
        let record = self.call(&["show", task], None, None)?;
        ensure!(
            record["task_id"] == task && record["prd_id"] == format!("PRD-{name}"),
            "Anvil returned another task"
        );
        Ok(record)
    }

    pub fn preview(&self, plans: &[String]) -> Result<Vec<Value>> {
        ensure!(
            !plans.is_empty() && plans.iter().collect::<HashSet<_>>().len() == plans.len(),
            "Select one or more distinct plans"
        );

        let mut tasks = Vec::new();
        for name in plans {
            let plan = self.plan(name)?;
            let listing = self.call(&["list", "--prd", name], None, None)?;
            let rows = array(&listing["tasks"])?;
            ensure!(
                listing["truncated"] == false && !rows.is_empty(),
                "Plan {name} in Anvil with --qualify before dispatch"
            );

            // State-RS keeps retired ledger rows after a replan. Approved coverage
            // is the authoritative set of tasks for this revision.
            let coverage = array(&plan["coverage"]["tasks"])?;
            let mut remaining = HashSet::new();
            for item in coverage {
                let id = text(&item["task_id"])?;
                ensure!(
                    valid_task_suffix(id) && remaining.insert(format!("{name}:{id}")),
                    "Invalid approved task coverage in {name}"
                );
            }
            ensure!(
                !remaining.is_empty(),
                "Missing approved task coverage in {name}"
            );
            let mut seen = HashSet::new();
            let mut prerequisites = Vec::new();
            for item in array(&plan["prerequisites"])? {
                let slug = text(item)?
                    .strip_prefix("PRD-")
                    .context("Expected a qualified plan")?;
                prerequisites.push(plan_id(slug)?);
            }
            let mut unmet = Vec::new();
            for item in array(&plan["unmet_prerequisites"])? {
                unmet.push(text(&item["prd_id"])?);
            }

            for task in rows {
                let id = text(&task["task_id"])?;
                ensure!(
                    task_plan(id)? == name
                        && task["prd_id"] == plan["prd_id"]
                        && seen.insert(id)
                        && task.get("unplanned").is_none_or(|value| value == false),
                    "Expected uniquely qualified, planned tasks in {name}"
                );
                let status = text(&task["status"])?;
                if !remaining.remove(id) {
                    ensure!(
                        matches!(status, "done" | "withdrawn")
                            && task["active_claim_id"].is_null()
                            && task["holder"].is_null(),
                        "Reconcile retired work in {name} before dispatch"
                    );
                    continue;
                }
                let checks = &task["verification_contract"]["required_commands"];
                ensure!(
                    task["approved_prd_revision"] == plan["revision"]
                        && task["revision"].is_u64()
                        && array(checks)?.iter().all(|command| text(command).is_ok()),
                    "Expected current planned tasks in {name}"
                );
                let mut blockers = unmet.clone();
                for item in array(&task["depends_on"])? {
                    let dependency = text(item)?;
                    if self.show(dependency)?["status"] != "done" {
                        blockers.push(dependency);
                    }
                }
                if status != "ready" {
                    blockers.push(status);
                }

                let mut row = task.clone();
                row["prd_id"] = json!(name);
                row["task_revision"] = task["revision"].clone();
                row["revision"] = plan["revision"].clone();
                row["source_sha256"] = plan["source_sha256"].clone();
                row["prerequisites"] = json!(prerequisites);
                row["checks"] = checks.clone();
                row["next_step"] = json!(if blockers.is_empty() {
                    "offer"
                } else {
                    "inspect"
                });
                row["blockers"] = json!(blockers);
                tasks.push(row);
            }
            ensure!(remaining.is_empty(), "Missing planned tasks in {name}");
        }
        Ok(tasks)
    }

    pub fn claim(
        &self,
        task: &str,
        actor: &str,
        session: &str,
        revision: u64,
        base: &str,
    ) -> Result<Value> {
        if !valid_ident(actor) || !valid_ident(session) {
            bail!("Expected an explicit worker and session");
        }
        ensure!(valid_commit(base), "Select the full commit from preview");
        let row = self
            .preview(&[task_plan(task)?.to_owned()])?
            .into_iter()
            .find(|item| item["task_id"] == task)
            .context("Refresh the task and approved plan before claiming")?;
        ensure!(
            row["revision"] == revision
                && array(&row["blockers"])?.is_empty()
                && row["active_claim_id"].is_null()
                && row["holder"].is_null(),
            "Refresh the task and approved plan before claiming"
        );

        let mut lease = self.call(
            &[
                "claim",
                task,
                "--harness",
                "pi",
                "--session-id",
                session,
                "--worktree",
                "--base-ref",
                base,
            ],
            None,
            Some(actor),
        )?;
        let claim = &lease["claim"];
        ensure!(
            claim["holder"] == actor
                && claim["session_id"] == session
                && claim["task_id"] == task
                && lease["base_sha"] == base
                && lease["unplanned"] == false,
            "Unexpected claim. Reconcile in Anvil."
        );
        lease["project"] = json!(self.project);
        for key in ["revision", "source_sha256", "task_revision", "checks"] {
            lease[key] = row[key].clone();
        }
        self.current(&lease)?;
        Ok(lease)
    }

    pub fn current(&self, lease: &Value) -> Result<Value> {
        let claim = &lease["claim"];
        let task = text(&claim["task_id"])?;
        let name = task_plan(task)?;
        let (plan, record, repo_common) = std::thread::scope(|scope| -> Result<_> {
            let worker = scope.spawn(|| self.plan(name));
            let record = self.show(task);
            let repo_common = common_dir(&self.repo);
            let plan = worker.join().map_err(|_| anyhow!("Plan lookup panicked"))?;
            Ok((plan?, record?, repo_common?))
        })?;
        let live = &record["active_claim"];
        let fields = [
            "holder",
            "session_id",
            "claim_id",
            "task_id",
            "generation",
            "git_context",
            "branch",
        ];
        let expires = DateTime::parse_from_rfc3339(text(&live["lease_expires_at"])?)?;
        ensure!(
            lease["project"] == self.project
                && plan["revision"] == lease["revision"]
                && plan["source_sha256"] == lease["source_sha256"]
                && record["approved_prd_revision"] == lease["revision"]
                && record["revision"].is_u64()
                && record["revision"] == lease["task_revision"]
                && lease["checks"].is_array()
                && record["verification_contract"]["required_commands"] == lease["checks"]
                && live["status"] == "active"
                && live["generation"].is_u64()
                && record["active_claim_id"] == claim["claim_id"]
                && fields
                    .iter()
                    .all(|key| !live[*key].is_null() && live[*key] == claim[*key])
                && expires > Utc::now(),
            "Stale assignment. Reconcile before continuing."
        );

        let tree = worktree(lease)?;
        let context = &live["git_context"];
        ensure!(
            tree != self.repo
                && tree.canonicalize()? == tree
                && context["worktree_root"] == lease["worktree_path"]
                && valid_commit(text(&lease["base_sha"])?)
                && valid_commit(text(&lease["start_sha"])?)
                && context["base_sha"] == lease["base_sha"]
                && context["start_sha"] == lease["start_sha"]
                && git(tree, &["branch", "--show-current"])? == text(&live["branch"])?
                && common_dir(tree)? == repo_common,
            "Worktree custody changed"
        );
        Ok(record)
    }

    pub fn progress(&self, lease: &Value) -> Result<Value> {
        let record = self.current(lease)?;
        let mut progress = serde_json::Map::new();
        for key in [
            "status",
            "head_commit",
            "checked_commit",
            "dirty_paths",
            "pending_check",
        ] {
            let value = record.get(key).cloned().unwrap_or(Value::Null);
            progress.insert(key.to_string(), value);
        }
        Ok(Value::Object(progress))
    }

    pub fn packet(&self, lease: &Value) -> Result<Value> {
        let record = self.current(lease)?;
        let mut data = self.call(
            &["packet", text(&record["task_id"])?],
            Some(worktree(lease)?),
            Some(text(&record["holder"])?),
        )?;
        let packet = data["packet"].take();
        ensure!(
            packet["task_id"] == record["task_id"]
                && packet["unplanned"] == false
                && packet["active_claim"]["claim_id"] == record["active_claim_id"]
                && packet["verification"]["required_commands"] == lease["checks"],
            "Packet does not match the current assignment"
        );
        Ok(packet)
    }

    pub fn release(&self, lease: &Value, reason: &str) -> Result<Value> {
        ensure!(
            !reason.trim().is_empty() && reason.chars().count() <= 400,
            "Provide a short release reason"
        );
        let record = self.current(lease)?;
        let claim = &record["active_claim"];
        self.call(
            &[
                "release",
                text(&claim["claim_id"])?,
                "--session-id",
                text(&claim["session_id"])?,
                "--reason",
                reason,
            ],
            Some(worktree(lease)?),
            Some(text(&claim["holder"])?),
        )
    }

    pub fn check(&self, lease: &Value) -> Result<Value> {
        let record = self.current(lease)?;
        let checked = self.run_submit(lease, &record["active_claim"], "--check-only")?;
        ensure!(
            checked["check_only"] == true && checked["passed"].is_boolean(),
            "Invalid check-only receipt"
        );
        Ok(checked)
    }

    pub fn submit(&self, lease: &Value, verified_head: &str) -> Result<Value> {
        let record = self.current(lease)?;
        ensure!(
            valid_commit(verified_head)
                && record["head_commit"] == verified_head
                && lease["base_sha"] != verified_head,
            "Candidate changed after verification"
        );
        let tree = worktree(lease)?;
        let _lock = UpdateRefGuard::prepare(tree, verified_head)?;
        git(
            tree,
            &[
                "merge-base",
                "--is-ancestor",
                text(&lease["base_sha"])?,
                verified_head,
            ],
        )?;
        let tree_sha = git(tree, &["rev-parse", "HEAD^{tree}"])?;
        ensure!(
            git(tree, &["status", "--porcelain", "--untracked-files=all"])?.is_empty(),
            "Candidate changed after verification"
        );
        let result = self.run_submit(lease, &record["active_claim"], "--wait")?;
        ensure!(
            result["commit_sha"] == verified_head
                && result["tree_sha"] == tree_sha
                && result["claim_id"] == record["active_claim_id"],
            "Unexpected submission receipt. Reconcile in Anvil."
        );
        Ok(result)
    }

    fn run_submit(&self, lease: &Value, claim: &Value, mode: &str) -> Result<Value> {
        let result = self.call(
            &[
                "submit",
                text(&claim["task_id"])?,
                "--session-id",
                text(&claim["session_id"])?,
                "--claim",
                text(&claim["claim_id"])?,
                mode,
                "--fresh",
            ],
            Some(worktree(lease)?),
            Some(text(&claim["holder"])?),
        )?;
        ensure!(
            result["task_id"] == claim["task_id"] && result["unplanned"] == false,
            "Unexpected submission receipt. Reconcile in Anvil."
        );
        Ok(result)
    }

    fn call(&self, args: &[&str], cwd: Option<&Path>, actor: Option<&str>) -> Result<Value> {
        let name = args[0];
        let mutate = matches!(name, "claim" | "submit" | "release");
        ensure!(
            !mutate || !closing_is_active(),
            "Anvil closing review is read-only. Resume in the coordinator session."
        );
        let directory = cwd.unwrap_or(&self.repo);
        let mut command = clean_command(&self.executable);
        if name == "submit" {
            command.arg("--state-dir").arg(&self.state);
        }
        command
            .current_dir(directory)
            .arg("--cwd")
            .arg(directory)
            .args(["--json", "--full"]);
        if let Some(actor) = actor {
            command.args(["--actor", actor]);
        }
        if !mutate {
            // A normal status query can recover checks and flush pending PR reports.
            command.env("ANVIL_RS_CLOSING", "1");
        }
        command.args(args);
        let output = if name == "submit" {
            self.run_checks(&command, directory)?
        } else {
            let timeout = if mutate { 3600 } else { 30 };
            run_bounded(
                &mut command,
                None,
                Duration::from_secs(timeout),
                32 * 1024 * 1024,
            )?
        };
        parse_envelope(name, &output)
    }

    fn run_checks(&self, command: &Command, tree: &Path) -> Result<Output> {
        let common = common_dir(tree)?;
        let scratch = tempfile::Builder::new().prefix("board-check-").tempdir()?;
        let mut command = isolated(
            command,
            tree,
            false,
            &[self.executable.clone(), common.clone()],
            Some(scratch.path()),
            false,
            &[self.state.clone(), common.join("objects")],
        )?;
        command
            .env("ANVIL_WEB_AUTO_ENROLL", "0")
            .env("GIT_TERMINAL_PROMPT", "0");
        run_bounded(
            &mut command,
            None,
            Duration::from_secs(3600),
            32 * 1024 * 1024,
        )
    }
}

fn common_dir(tree: &Path) -> Result<PathBuf> {
    Ok(git(
        tree,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?
    .into())
}

fn worktree(lease: &Value) -> Result<&Path> {
    Ok(Path::new(text(&lease["worktree_path"])?))
}

fn text(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| !s.is_empty())
        .context("Expected a non-empty Anvil string")
}

fn array(value: &Value) -> Result<&[Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .context("Expected an Anvil list")
}

pub fn require_cli() -> Result<PathBuf> {
    Ok(probe_cli()?.0)
}

pub(crate) fn probe_cli() -> Result<(PathBuf, &'static str)> {
    const INSTALL: &str = "Install Git and Anvil State-RS 0.1.0 or 0.2.0";
    let executable = which::which("anvil-rs").context(INSTALL)?.canonicalize()?;
    which::which("git").context(INSTALL)?;
    let version = match help_text(&executable, &["--version"])?.as_str() {
        "anvil-rs 0.1.0" => "0.1.0",
        "anvil-rs 0.2.0" => "0.2.0",
        _ => bail!("Expected Anvil State-RS 0.1.0 or 0.2.0"),
    };
    for (command, flags) in CAPABILITIES {
        let mut arguments: Vec<&str> = command.split(' ').collect();
        arguments.push("--help");
        let help = help_text(&executable, &arguments)?;
        let tokens: Vec<&str> = help.split_whitespace().collect();
        if !tokens.contains(&"--json") || flags.iter().any(|flag| !tokens.contains(flag)) {
            bail!("Incompatible anvil-rs {} capabilities", command);
        }
    }
    Ok((executable, version))
}

pub(crate) fn task_plan(task: &str) -> Result<&str> {
    let (prefix, suffix) = task.split_once(':').unwrap_or((task, ""));
    if !valid_task_suffix(suffix) {
        bail!("Select a qualified task such as demo:T001");
    }
    plan_id(prefix)
}

pub(crate) fn valid_commit(commit: &str) -> bool {
    let bytes = commit.as_bytes();
    (bytes.len() == 40 || bytes.len() == 64)
        && bytes
            .iter()
            .all(|byte| matches!(*byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn help_text(executable: &Path, args: &[&str]) -> Result<String> {
    let mut command = crate::files::clean_command(executable.as_os_str());
    command.args(args);
    let output = run_bounded(&mut command, None, Duration::from_secs(10), 1024 * 1024)?;
    if !output.status.success() {
        bail!("Cannot inspect Anvil State-RS capabilities");
    }
    let text = String::from_utf8(output.stdout)
        .map_err(|_| anyhow!("Cannot inspect Anvil State-RS capabilities"))?;
    Ok(text.trim().to_string())
}

fn closing_is_active() -> bool {
    match std::env::var_os("ANVIL_RS_CLOSING") {
        Some(value) => {
            let normalized = value.to_string_lossy().trim().to_ascii_lowercase();
            !matches!(normalized.as_str(), "" | "0" | "false" | "no" | "off")
        }
        None => false,
    }
}

fn parse_envelope(command_name: &str, output: &Output) -> Result<Value> {
    let raw = if output.stdout.is_empty() {
        output.stderr.as_slice()
    } else {
        output.stdout.as_slice()
    };
    let mut envelope: Value = serde_json::from_slice(raw)
        .map_err(|_| anyhow!("Invalid response from anvil-rs {}", command_name))?;
    if !envelope.is_object() {
        bail!("Invalid Anvil response envelope");
    }
    if !output.status.success() || envelope.get("ok") != Some(&Value::Bool(true)) {
        let code = envelope
            .get("error")
            .and_then(Value::as_object)
            .and_then(|error| error.get("code"))
            .and_then(Value::as_str)
            .filter(|code| valid_error_code(code))
            .unwrap_or("refused");
        bail!(
            "anvil-rs {} failed ({}). Inspect the project in Anvil.",
            command_name,
            code
        );
    }
    if envelope.get("command").and_then(Value::as_str) != Some(command_name)
        || !envelope.get("data").is_some_and(Value::is_object)
    {
        bail!("Incompatible Anvil response");
    }
    Ok(envelope["data"].take())
}

// State-RS 0.1.0 has no expected-head option. A prepared verify-only transaction
// prevents other Git writers from moving HEAD until the final receipt arrives.
struct UpdateRefGuard(Child);

impl UpdateRefGuard {
    fn prepare(tree: &Path, head: &str) -> Result<Self> {
        let child = clean_command("git")
            .args(["update-ref", "--stdin"])
            .current_dir(tree)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut guard = Self(child);
        let input = guard.0.stdin.as_mut().context("Missing Git input")?;
        writeln!(input, "start\nverify HEAD {head}\nprepare")?;
        let output = guard.0.stdout.as_mut().context("Missing Git output")?;
        let mut responses = BufReader::new(output).lines();
        for expected in ["start: ok", "prepare: ok"] {
            ensure!(
                responses.next().transpose()?.as_deref() == Some(expected),
                "Cannot lock the verified commit. Reconcile this assignment."
            );
        }
        Ok(guard)
    }
}

impl Drop for UpdateRefGuard {
    fn drop(&mut self) {
        if let Some(mut stdin) = self.0.stdin.take() {
            let _ = stdin.write_all(b"abort\n");
        }
        let _ = self.0.wait();
    }
}

fn plan_id(value: &str) -> Result<&str> {
    if !is_plan_slug(value) {
        bail!("Expected a plan slug");
    }
    if value.starts_with("PRD-") || value.ends_with('.') || value.contains("..") {
        bail!("Use the short Anvil plan slug without PRD-");
    }
    Ok(value)
}

fn is_plan_slug(value: &str) -> bool {
    value.len() <= 60 && valid_ident(value)
}

fn valid_task_suffix(suffix: &str) -> bool {
    let Some(tail) = suffix.strip_prefix('T') else {
        return false;
    };
    tail.split('.').enumerate().all(|(index, segment)| {
        let length = if index == 0 { 3..=9 } else { 1..=4 };
        index <= 4 && length.contains(&segment.len()) && segment.bytes().all(|b| b.is_ascii_digit())
    })
}

fn valid_ident(value: &str) -> bool {
    value.len() <= 96
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
}

fn valid_error_code(code: &str) -> bool {
    let bytes = code.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 80
        && bytes.iter().all(|byte| matches!(*byte, b'a'..=b'z' | b'_'))
}
