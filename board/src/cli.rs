use crate::{
    anvil::{self, Anvil},
    board::Board,
    dispatch, files, install, isolation, runtime, scheduler, timing, viewer, workers,
};
use anyhow::{Context, Result, ensure};
use clap::{Args, Parser, Subcommand};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    env,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Parser)]
#[command(
    name = "codex-board",
    version,
    about = "Coordinate local Pi workers across approved Anvil State-RS plans"
)]
struct Cli {
    /// Owner-only registry outside the checkout
    #[arg(long, global = true)]
    root: Option<PathBuf>,
    /// Git checkout root (default: current project)
    #[arg(long, global = true)]
    project: Option<PathBuf>,
    /// Emit JSON (the default)
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Args, Serialize)]
struct Init {
    /// Confirm this provider routes only to approved local models
    #[arg(long)]
    trust_local: bool,
    #[arg(long)]
    anvil_origin: Option<String>,
    #[arg(long)]
    models_file: Option<PathBuf>,
    #[arg(long)]
    allow_model: Vec<String>,
    #[arg(long)]
    pi: Option<PathBuf>,
    /// Allow task-specific, offline Node probes in disposable copies
    #[arg(long)]
    allow_node_tests: bool,
    /// Validate the configuration without changing the registry
    #[arg(long)]
    dry_run: bool,
}

#[derive(Args)]
struct Selection {
    #[arg(required = true)]
    plans: Vec<String>,
    #[arg(long, default_value_t = 2)]
    jobs: usize,
    /// Owner-only JSON outside the project, keyed by qualified task ID
    #[arg(long)]
    brief: Option<PathBuf>,
    /// Keep compatible Pi authors idle between claims. Each claim starts a fresh chat.
    #[arg(long)]
    more: bool,
}

#[derive(Subcommand)]
enum Command {
    /// Install this version as one local Codex plugin
    Install,
    /// Remove only this installation and preserve run history
    Uninstall,
    /// Pin one local Pi provider and its approved model aliases
    Init(Init),
    /// Probe native isolation and check dependencies without inference
    Doctor,
    /// Define, bind, run or control a named Pi worker
    #[command(subcommand)]
    Worker(direct::WorkerCommand),
    /// Show qualified tasks, checks, conflicts and offers without claiming
    Preview(Selection),
    /// Dispatch one scheduling pass for the selected approved plans
    Start(Selection),
    /// Get the private local viewer link without dispatching work
    Web,
    /// Inspect live owners, questions, phases and timing
    Status,
    /// Explain a named worker or qualified task's current progress
    Diagnose {
        target: String,
        /// Query matching metadata through the operator's local anvil-serving CLI
        #[arg(long)]
        anvil: bool,
    },
    /// List unread events or resume from a sequence number
    Messages {
        #[arg(long)]
        after: Option<u64>,
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },
    /// Acknowledge events through this sequence number
    Ack { seq: u64 },
    /// Wait up to five seconds for events and report current activity
    Wait {
        #[arg(long)]
        after: Option<u64>,
        #[arg(long,default_value_t=5,value_parser=clap::value_parser!(u64).range(0..=5))]
        timeout: u64,
    },
    /// Answer one pending question addressed to Codex
    Reply { question_id: String, body: String },
    /// Send a message to an author. Late messages stay with Codex.
    Post {
        name: String,
        body: String,
        /// Recipient attempt from status. Required once a name has been reassigned.
        #[arg(long)]
        attempt: Option<String>,
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Prevent new phases while saving in-flight work
    Pause,
    /// Reconcile with Anvil and dispatch one pass
    Resume,
    /// Return a rejected candidate to its author under the same claim
    Retry {
        task: String,
        #[arg(long)]
        feedback: Option<String>,
    },
    /// Retry a blocked independent review
    Reverify { task: String },
    /// Close a settled run and retain its private records
    Close,
}

fn project(selected: Option<PathBuf>) -> Result<PathBuf> {
    let cwd = selected.unwrap_or(env::current_dir()?).canonicalize()?;
    ensure!(cwd.is_dir(), "Select a project directory");
    if cwd.join(".git").try_exists()? {
        return Ok(cwd);
    }
    match files::git(&cwd, &["rev-parse", "--show-toplevel"]) {
        Ok(top) => Ok(PathBuf::from(top).canonicalize()?),
        Err(_) => Ok(cwd),
    }
}
fn brief(repo: &Path, source: Option<&Path>) -> Result<Value> {
    let Some(path) = source else {
        return Ok(json!({}));
    };
    files::refuse_links(path)?;
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_file() && meta.mode() & 0o777 == 0o600 && meta.uid() == repo.metadata()?.uid(),
        "Use an owner-only private brief (mode 0600)"
    );
    ensure!(
        !path.canonicalize()?.starts_with(repo),
        "Keep the private brief outside this project"
    );
    files::read_json(path)
}

fn execute(cli: Cli, start: Instant, stage: Option<&str>) -> Result<Value> {
    use Command::*;
    let root = match cli.root {
        Some(path) => path,
        None => PathBuf::from(env::var_os("HOME").context("Set HOME or --root")?)
            .join(".local/state/codex-board"),
    };
    files::refuse_links(&root)?;
    let repo = project(cli.project)?;
    if repo.join(".git").try_exists()? {
        ensure!(
            !root.starts_with(&repo),
            "Keep the private registry outside the project"
        );
    }
    match cli.command {
        Install => install::install(&root),
        Uninstall => install::uninstall(&root),
        Init(options) => {
            let args = serde_json::to_value(&options)?;
            let catalog = if options.dry_run {
                let temp = tempfile::tempdir()?;
                runtime::configure(&temp.path().canonicalize()?, &args)?
            } else {
                runtime::configure(&root, &args)?
            };
            Ok(json!({"configured":!options.dry_run,"dry_run":options.dry_run,"models":catalog}))
        }
        Doctor => {
            let (_, anvil_version) = anvil::probe_cli()?;
            let models = runtime::capabilities(&files::private_dir(&root)?)?;
            isolation::probe()?;
            Ok(
                json!({"version":env!("CARGO_PKG_VERSION"),"anvil_rs":anvil_version,"isolation":env::consts::OS,"models":models}),
            )
        }
        Worker(command) => direct::worker(&files::private_dir(&root)?, &repo, command),
        Diagnose { target, anvil } => {
            let (phase, state) = if target.contains(':') {
                Board::current(&root, &repo)?
                    .context("No current run")?
                    .observation(&target)?
            } else {
                let directory = crate::profiles::directory(&root, &repo, &target)?;
                let state = workers::snapshot(&directory)?;
                (
                    state["status"].as_str().unwrap_or("unknown").to_owned(),
                    state,
                )
            };
            Ok(diagnostics::report(&root, &phase, &state, anvil))
        }
        Preview(selection) => {
            let anvil = Anvil::new(&repo)?;
            let mut view =
                scheduler::schedule(&anvil, &selection.plans, selection.jobs, &[], &[], None)?;
            if selection.brief.is_some() || root.join("runtime.json").try_exists()? {
                let assignments = dispatch::prepare(
                    &root,
                    &repo,
                    &view,
                    &brief(&repo, selection.brief.as_deref())?,
                )?;
                view["workers"] = dispatch::grants(&root, &assignments)?;
            }
            view["more"] = json!(selection.more);
            Ok(view)
        }
        Start(selection) => {
            let settings = brief(&repo, selection.brief.as_deref())?;
            let mut result = Board::start(
                &root,
                &repo,
                selection.plans,
                selection.jobs,
                settings,
                selection.more,
            )?;
            viewer::attach(&root, &repo, &mut result, true);
            Ok(result)
        }
        Web => viewer::link(&root, &repo),
        command => {
            let Some(board) = Board::current(&root, &repo)? else {
                ensure!(
                    matches!(command, Status),
                    "No run for this checkout. Preview approved plans before start."
                );
                return Ok(json!({"run_id":null,"tasks":[],"next_step":"preview"}));
            };
            let response = match command {
                Status => board.status(),
                Messages { after, limit } => board.messages(after, limit),
                Ack { seq } => board.ack(seq),
                Wait { after, timeout } => board.wait(after, Duration::from_secs(timeout)),
                Post {
                    name,
                    body,
                    attempt,
                    request_id,
                } => board.post(&name, attempt.as_deref(), &body, request_id),
                Reply { question_id, body } => board.reply(&question_id, &body),
                Pause => board.pause(),
                Resume => {
                    let mut result = board.advance(None)?;
                    viewer::attach(&root, &repo, &mut result, false);
                    Ok(result)
                }
                Retry { task, feedback } => board.advance(Some((task, false, feedback))),
                Reverify { task } => board.advance(Some((task, true, None))),
                Close => board.close(),
                _ => unreachable!(),
            };
            if response.is_ok()
                && let Some(stage) = stage
                && stage != "messages"
                && board.record_reply(stage, start.elapsed()).is_err()
            {
                let _ = std::io::Write::write_fmt(
                    &mut std::io::stderr(),
                    format_args!("Saved {stage} but could not save reply timing\n"),
                );
            }
            response
        }
    }
}

pub fn run() -> Result<()> {
    let start = Instant::now();
    let args: Vec<_> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("__serve") => return workers::serve(&args[1..]),
        Some("__viewer") => return viewer::serve(&args[1..]),
        Some("__phase") => return dispatch::phase(&args[1..]),
        _ => (),
    }
    let cli = Cli::parse();
    let stage = match cli.command {
        Command::Post { .. } => Some("post"),
        Command::Reply { .. } => Some("reply"),
        Command::Ack { .. } => Some("ack"),
        Command::Messages { .. } => Some("messages"),
        _ => None,
    };
    let worker = matches!(
        cli.command,
        Command::Worker(direct::WorkerCommand::Run { .. } | direct::WorkerCommand::Reply { .. })
    );
    let result = if let Some(stage) = stage {
        // Warn while a durable write is still pending, without retrying it.
        std::thread::scope(|scope| {
            let (done, pending) = std::sync::mpsc::channel();
            scope.spawn(move || {
                let limit = Duration::from_millis(timing::TARGET_MS);
                loop {
                    match pending.recv_timeout(limit.saturating_sub(start.elapsed())) {
                        Ok(elapsed) => {
                            timing::flag_slow(stage, elapsed);
                            break;
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                            if !timing::flag_slow(stage, start.elapsed()) =>
                        {
                            continue;
                        }
                        Err(_) => break,
                    }
                }
            });
            let result = execute(cli, start, Some(stage));
            let _ = done.send(start.elapsed());
            result
        })
    } else {
        execute(cli, start, None)
    }?;
    println!("{}", serde_json::to_string(&result)?);
    if worker {
        let failed = |entry: &Value| {
            entry["status"] == "failed" || entry.get("error").is_some_and(Value::is_string)
        };
        ensure!(
            !failed(&result)
                && !result
                    .as_array()
                    .is_some_and(|rows| rows.iter().any(failed)),
            "A worker reported an error. Inspect its private result."
        );
    }
    Ok(())
}
mod direct {
    use crate::{files, profiles, runtime, workers};
    use anyhow::{Context, Result, ensure};
    use serde::Serialize;
    use serde_json::{Value, json};
    use std::{
        collections::HashSet,
        fs,
        io::{BufRead, BufReader},
        path::{Path, PathBuf},
        thread,
    };

    #[derive(clap::Args, Serialize)]
    pub struct SharedOptions {
        /// Exact approved provider/model.
        #[arg(long)]
        model: Option<String>,
        /// Thinking level supported by this model.
        #[arg(long)]
        thinking: Option<String>,
        /// Pi context window in tokens.
        #[arg(long)]
        context_window: Option<u64>,
        /// Extra instructions for this role or project.
        #[arg(long)]
        prompt: Option<String>,
        /// Comma-separated tool names, or none.
        #[arg(long)]
        tools: Option<String>,
        /// Idle limit after --more (default 300 seconds).
        #[arg(long)]
        idle_seconds: Option<u64>,
    }

    #[derive(clap::Subcommand, Serialize)]
    #[serde(tag = "action", rename_all = "snake_case")]
    pub enum WorkerCommand {
        /// Show reusable presets and custom roles.
        Roles,
        /// Show approved models and limits without inference.
        Capabilities,
        /// Save a reusable role without project files.
        Define {
            name: String,
            /// Describe the worker's responsibilities.
            role: String,
            #[arg(long, default_value="implementation",value_parser=["implementation","validation","review","research"])]
            kind: String,
            #[command(flatten)]
            #[serde(flatten)]
            options: SharedOptions,
        },
        /// Create a private workspace with exactly these file permissions.
        Bind {
            name: String,
            /// Git revision for staged inputs (default HEAD).
            #[arg(long)]
            revision: Option<String>,
            /// Start a new binding and preserve previous files.
            #[arg(long)]
            fresh: bool,
            /// Stage a committed input file. Repeat for each file.
            #[arg(long, value_name = "FILE")]
            context: Vec<String>,
            /// Allow an output file. Also use --context for an existing file.
            #[arg(long, value_name = "FILE")]
            write: Vec<String>,
            #[command(flatten)]
            #[serde(flatten)]
            options: SharedOptions,
        },
        /// List workers without prompts, questions or answers.
        List {
            /// Include other projects in this registry.
            #[arg(long)]
            all: bool,
        },
        /// Run distinct NAME MESSAGE pairs concurrently.
        Run {
            /// Keep each session for follow-up until idle expiry.
            #[arg(long)]
            more: bool,
            #[arg(value_names = ["NAME","MESSAGE"], num_args = 2.., required = true)]
            assignments: Vec<String>,
        },
        /// Show a worker's current state and pending question.
        Show { name: String },
        /// List past sessions and closure reasons.
        History { name: String },
        /// Read the most recent successful handoff.
        Last { name: String },
        /// Answer a pending question.
        Reply {
            name: String,
            #[arg(value_name = "QUESTION_ID")]
            id: String,
            message: String,
        },
        /// Cancel an active assignment.
        Cancel {
            name: String,
            #[arg(value_name = "SESSION_ID")]
            id: String,
        },
        /// Close a retained idle session.
        Close {
            name: String,
            #[arg(value_name = "SESSION_ID")]
            id: String,
        },
        /// Send a correction to an active assignment.
        Steer {
            name: String,
            #[arg(value_name = "SESSION_ID")]
            id: String,
            message: String,
        },
        /// Queue another step during an active assignment.
        #[serde(rename = "follow_up")]
        Follow {
            name: String,
            #[arg(value_name = "SESSION_ID")]
            id: String,
            message: String,
        },
    }

    pub fn worker(root: &Path, project: &Path, command: WorkerCommand) -> Result<Value> {
        use WorkerCommand::*;
        let directory = |name: &str| profiles::directory(root, project, name);
        match &command {
            Roles => profiles::roles(root),
            Capabilities => runtime::capabilities(root),
            Define { .. } => profiles::define(root, &serde_json::to_value(&command)?),
            Bind { name, .. } => {
                profiles::bind(root, project, &serde_json::to_value(&command)?)?;
                workers::snapshot(&directory(name)?)
            }
            List { all } => list(root, project, *all),
            Show { name } => workers::snapshot(&directory(name)?),
            Last { name } => {
                let path = directory(name)?.join("last.json");
                ensure!(path.try_exists()?, "No completed handoff for this role");
                files::read_json(&path)
            }
            History { name } => {
                let folder = directory(name)?;
                files::read_json(&folder.join("profile.json")).context("Unknown worker")?;
                let log = folder.join("history.jsonl");
                if !log.try_exists()? {
                    return Ok(json!([]));
                }
                let mut records = Vec::new();
                for line in BufReader::new(files::private_lock(&log)?).lines() {
                    let record: Value =
                        serde_json::from_str(&line?).context("Invalid worker history")?;
                    ensure!(record.is_object(), "Invalid worker history");
                    records.push(record);
                }
                Ok(Value::Array(records))
            }
            Run { more, assignments } => run(root, project, *more, assignments),
            Reply { name, .. }
            | Cancel { name, .. }
            | Close { name, .. }
            | Steer { name, .. }
            | Follow { name, .. } => {
                workers::request(root, project, name, &serde_json::to_value(&command)?)
            }
        }
    }

    fn run(root: &Path, project: &Path, more: bool, assignments: &[String]) -> Result<Value> {
        let (pairs, remainder) = assignments.as_chunks::<2>();
        ensure!(
            !pairs.is_empty() && remainder.is_empty(),
            "Supply distinct NAME MESSAGE pairs"
        );
        let mut seen = HashSet::new();
        let mut tasks = Vec::new();
        // Resolve the entire batch before sending even the first prompt.
        for [name, message] in pairs {
            ensure!(seen.insert(name), "Supply distinct NAME MESSAGE pairs");
            ensure!(
                !message.trim().is_empty() && message.chars().count() <= 65536,
                "Expected a nonempty assignment up to 65536 characters"
            );
            let folder = profiles::directory(root, project, name)?;
            let profile = files::read_json(&folder.join("profile.json"))
                .with_context(|| format!("Unknown worker {name}"))?;
            let scope = profile["scope"].as_str().context("Missing worker scope")?;
            tasks.push((
                name,
                json!({"action":"run","message":message,"scope":scope,"more":more}),
            ));
        }
        if let [(name, command)] = tasks.as_slice() {
            return workers::request(root, project, name, command);
        }
        Ok(thread::scope(|scope| {
            let mut handles = Vec::new();
            for (name, command) in tasks {
                let job = thread::Builder::new().spawn_scoped(scope, move || {
                    workers::request(root, project, name, &command)
                });
                handles.push((name, job));
            }
            // One refusal must not hide another worker's result or question.
            let mut results = Vec::new();
            for (name, job) in handles {
                let result = job.ok().and_then(|handle| handle.join().ok());
                results.push(match result {
                    Some(Ok(row)) => row,
                    Some(Err(error)) => json!({"name":name,"error":error.to_string()}),
                    None => json!({"name":name,"error":"Worker dispatch failed"}),
                });
            }
            Value::Array(results)
        }))
    }

    fn subdirectories(parent: &Path) -> Result<Vec<PathBuf>> {
        files::refuse_links(parent)?;
        let mut paths = Vec::new();
        if parent.try_exists()? {
            for entry in fs::read_dir(files::private_dir(parent)?)? {
                let entry = entry?;
                let kind = entry.file_type()?;
                ensure!(!kind.is_symlink(), "Unexpected link in worker registry");
                if kind.is_dir() {
                    paths.push(entry.path());
                }
            }
            paths.sort();
        }
        Ok(paths)
    }

    fn list(root: &Path, project: &Path, all: bool) -> Result<Value> {
        let projects = root.join("projects");
        let folders = if all {
            subdirectories(&projects)?
        } else {
            vec![projects.join(files::digest(
                project.canonicalize()?.as_os_str().as_encoded_bytes(),
            ))]
        };
        let mut rows = Vec::new();
        for folder in folders {
            for worker in subdirectories(&folder)? {
                let path = worker.join("profile.json");
                files::refuse_links(&path)?;
                if !path.try_exists()? {
                    continue;
                }
                let mut row = workers::snapshot(&worker)?;
                row["slow_reply_count"] = json!(row["slow_replies"].as_array().map_or(0, Vec::len));
                row.as_object_mut()
                    .context("Invalid worker state")?
                    .retain(|key, _| {
                        matches!(
                            key.as_str(),
                            "name"
                                | "kind"
                                | "project"
                                | "workspace"
                                | "status"
                                | "running"
                                | "session_id"
                                | "model"
                                | "thinking"
                                | "context_window"
                                | "tools"
                                | "idle_until"
                                | "updated_at"
                                | "last_activity"
                                | "last_activity_at"
                                | "heartbeat_at"
                                | "stage"
                                | "stage_elapsed_ms"
                                | "elapsed_ms"
                                | "heartbeat_age_ms"
                                | "delayed"
                                | "activity_age_ms"
                                | "slow_reply_count"
                        )
                    });
                rows.push(row);
            }
        }
        Ok(Value::Array(rows))
    }
}

// Only the coordinator can opt into an operator diagnostic read. Never forward
// the CLI's raw output, prompts, tool arguments, request IDs or connection data.
mod diagnostics {
    use super::*;

    fn matching(data: &Value, state: &Value, active: bool) -> Option<Value> {
        let session = state["session_id"].as_str()?;
        if data["schema"] != "anvil-router-diagnosis/v1"
            || data["session_id"] != session
            || data["active"] != active
        {
            return None;
        }
        let mut rows = data["requests"]
            .as_array()?
            .iter()
            .filter(|row| row["session_id"] == session);
        if active {
            let Some(row) = rows.next() else {
                return Some(json!({"status":"no_active_match"}));
            };
            if rows.next().is_some() {
                return Some(json!({"status":"ambiguous"}));
            }
            let live = &row["active"];
            let phase = live["phase"].as_str().filter(|p| {
                matches!(
                    *p,
                    "checking" | "queued" | "admitted" | "dispatched" | "streaming"
                )
            });
            return Some(json!({
                "status":"active","phase":phase,
                "elapsed_ms":live["elapsed_ms"].as_u64(),
                "last_activity_ms":live["last_activity_ms"].as_u64(),
                "admission_wait_ms":row["admission_wait_ms"].as_u64(),
                "estimated_input_tokens":live["estimated_input_tokens"].as_u64(),
                "input_tokens":live["input_tokens"].as_u64(),
                "output_tokens":live["output_tokens"].as_u64()
            }));
        }
        let ids = state["requests"].as_array()?;
        let row = rows
            .filter(|r| {
                r["gateway_request_id"].is_string() && ids.contains(&r["gateway_request_id"])
            })
            .max_by_key(|r| r["timing"]["latency_ms"].as_u64())?;
        Some(json!({
            "status":"slowest_matched","truncated":data["truncated"].as_bool(),
            "elapsed_ms":row["timing"]["latency_ms"].as_u64(),
            "first_content_ms":row["timing"]["time_to_first_content_ms"].as_u64(),
            "admission_wait_ms":row["admission_wait_ms"].as_u64(),
            "input_tokens":(row["usage"]["prompt_source"]=="upstream").then(||row["usage"]["prompt_tokens"].as_u64()),
            "estimated_input_tokens":(row["usage"]["prompt_source"]=="estimated").then(||row["usage"]["prompt_tokens"].as_u64()),
            "output_tokens":(row["usage"]["completion_source"]=="upstream").then(||row["usage"]["completion_tokens"].as_u64()),
            "estimated_output_tokens":(row["usage"]["completion_source"]=="estimated").then(||row["usage"]["completion_tokens"].as_u64()),
            "limit_reached":row["finish_reason"].as_str().map(|s| s=="length")
        }))
    }

    fn inspect(root: &Path, state: &Value) -> Option<Value> {
        let session = state["session_id"].as_str()?;
        if !state["model"].as_str()?.starts_with("anvil/")
            || !(1..=128).contains(&session.len())
            || !session
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        {
            return None;
        }
        // A question or local check can finish while a diagnostic query runs.
        // Do not attribute the following model turn to that earlier wait.
        if state["status"] == "waiting" {
            return Some(json!({"status":"not_applicable"}));
        }
        let active = state["running"] == true && state["status"] != "idle";
        let mut command = files::clean_command("anvil-serving");
        command.current_dir(root).args([
            "router",
            "diagnose",
            "--session-id",
            session,
            "--timeout",
            "1",
            "--json",
        ]);
        if active {
            command.arg("--active");
        }
        let output =
            files::run_bounded(&mut command, None, Duration::from_millis(1500), 1024 * 1024)
                .ok()?;
        if !output.status.success() {
            return None;
        }
        let response: Value = serde_json::from_slice(&output.stdout).ok()?;
        if response["ok"] != true {
            return None;
        }
        matching(&response["data"], state, active)
    }

    fn guidance(stage: &str, router: &Value, quiet: bool) -> &'static str {
        match stage {
            "ask_codex" => "Waiting for the coordinator. Answer the current question.",
            "peer_wait" => "Waiting for a peer. Check messages and the recipient's activity.",
            "run_checks" | "extra_test" | "submit_checks" => {
                "Checks are running. Inspect check progress before intervening."
            }
            "board_post" | "board_inbox" | "anvil_packet" => {
                "Keep the request. Check journal contention and the worker heartbeat."
            }
            "interrupted" | "reconcile" => "Reconcile live writers and the claim before resuming.",
            _ if router["phase"] == "queued" => {
                "Admission queue. Hold new assignments and keep the current request."
            }
            _ if router["last_activity_ms"]
                .as_u64()
                .is_some_and(|age| age >= timing::PROGRESS_MS) =>
            {
                "Upstream is quiet. Inspect the matching local request before changing course."
            }
            _ if router["phase"] == "streaming" => {
                "Streaming. Keep the worker running. Narrow the next brief if output is long."
            }
            _ if router["limit_reached"] == true => {
                "Output limit reached. Split the next assignment and preserve this attempt."
            }
            _ if router["status"] == "slowest_matched" => {
                "Compare admission, first content and output size before adjusting the next brief."
            }
            _ if quiet => {
                "No recent Pi activity. Check the heartbeat and local request. Missing data alone does not prove a stall."
            }
            _ => "Follow worker progress. Preserve the current assignment.",
        }
    }

    pub(super) fn report(root: &Path, phase: &str, state: &Value, anvil: bool) -> Value {
        let stage = state["stage"].as_str().unwrap_or(phase);
        let router = if anvil {
            inspect(root, state).unwrap_or_else(|| json!({"status":"unavailable"}))
        } else {
            json!({"status":"disabled"})
        };
        let late = state["running"] == true
            && state["heartbeat_age_ms"]
                .as_u64()
                .is_some_and(|age| age > timing::PROGRESS_MS);
        let quiet = state["delayed"] == true || late;
        let action = if late {
            "Heartbeat overdue. Check the controller and preserve the assignment."
        } else if phase == "parked" {
            "Waiting for a message. Use post with the name and --attempt from status."
        } else {
            guidance(stage, &router, quiet)
        };
        let mut report = json!({"phase":phase,"stage":stage,"router":router,"guidance":action,"heartbeat_overdue":late});
        let elapsed = state["stage_elapsed_ms"].as_u64().unwrap_or(0);
        report["notice"] = json!(if late {
            Some("heartbeat_overdue")
        } else if phase == "parked" {
            Some("waiting_for_message")
        } else if timing::automatic(stage) && elapsed > timing::TARGET_MS {
            Some("slow_board_reply")
        } else if matches!(stage, "ask_codex" | "peer_wait") {
            Some("waiting_for_answer")
        } else if matches!(stage, "run_checks" | "extra_test" | "submit_checks") {
            Some("running_checks")
        } else if router["phase"] == "queued" {
            Some("admission_queue")
        } else if router["last_activity_ms"]
            .as_u64()
            .is_some_and(|n| n >= timing::PROGRESS_MS)
        {
            Some("upstream_quiet")
        } else if stage == "model" && elapsed >= timing::PROGRESS_MS {
            Some("long_model_request")
        } else if quiet {
            Some("no_recent_activity")
        } else {
            None
        });
        if let Some(stages) = state["timings"].as_object() {
            for (key, values) in stages {
                if let Some(numbers) = values.as_array() {
                    report["timings_ms"][key] =
                        json!(numbers.iter().filter_map(Value::as_f64).sum::<f64>());
                }
            }
        }
        for key in [
            "running",
            "elapsed_ms",
            "stage_elapsed_ms",
            "heartbeat_age_ms",
            "last_activity",
            "activity_age_ms",
            "delayed",
            "model_turns",
            "http_responses",
            "context_window",
            "context_tokens",
        ] {
            report[key] = state[key].clone();
        }
        let misses = state["slow_replies"].as_array();
        report["slow_reply_count"] = json!(misses.map(Vec::len));
        if let Some(last) = misses.and_then(|list| list.last()) {
            report["last_slow_reply"] =
                json!({"stage":last["stage"], "flagged_ms":last["elapsed_ms"]});
        }
        report
    }

    #[test]
    fn match_only_expected_session_and_receipts() {
        let mut state = json!({"session_id":"trial","requests":["selected"],"stage":"model",
            "running":true,"stage_elapsed_ms":7400,"question":{"text":"PRIVATE"}});
        let mut data = json!({"schema":"anvil-router-diagnosis/v1","active":true,"session_id":"trial",
            "requests":[{"session_id":"foreign"},{"session_id":"trial","admission_wait_ms":0,
                "active":{"phase":"streaming","last_activity_ms":10,"estimated_input_tokens":3100},
                "route":"PRIVATE"}]});
        let active = matching(&data, &state, true).unwrap();
        assert_eq!(active["estimated_input_tokens"], 3100);
        assert_eq!(active["admission_wait_ms"], 0);
        assert!(active["output_tokens"].is_null() && !active.to_string().contains("PRIVATE"));
        assert!(guidance("model", &active, true).contains("Streaming"));
        data["requests"][0]["session_id"] = json!("trial");
        assert_eq!(
            matching(&data, &state, true).unwrap()["status"],
            "ambiguous"
        );
        data["active"] = json!(false);
        data["requests"] = json!([
            {"session_id":"trial","gateway_request_id":"unrelated","timing":{"latency_ms":999}},
            {"session_id":"trial","gateway_request_id":"selected","timing":{"latency_ms":25},
                "usage":{"prompt_source":"estimated","prompt_tokens":70,"completion_source":"upstream","completion_tokens":9}}
        ]);
        let done = matching(&data, &state, false).unwrap();
        assert_eq!(done["elapsed_ms"], 25);
        assert_eq!(done["output_tokens"], 9);
        assert_eq!(done["estimated_input_tokens"], 70);
        assert!(done["input_tokens"].is_null());
        data["session_id"] = json!("other");
        assert!(matching(&data, &state, false).is_none());
        let off = report(Path::new("/"), "working", &state, false);
        assert_eq!(off["router"]["status"], "disabled");
        assert_eq!(off["notice"], "long_model_request");
        assert!(!off.to_string().contains("PRIVATE"));
        state["model"] = json!("anvil/llm.primary");
        state["stage"] = json!("ask_codex");
        state["status"] = json!("waiting");
        let waiting = report(Path::new("/"), "waiting", &state, true);
        assert_eq!(waiting["notice"], "waiting_for_answer");
        assert_eq!(waiting["router"]["status"], "not_applicable");
        state["model"] = json!("fixture/local");
        state["stage"] = json!("extra_test");
        let test = report(Path::new("/"), "verifying", &state, true);
        assert_eq!(test["router"]["status"], "unavailable");
        assert_eq!(test["notice"], "running_checks");
    }
}
