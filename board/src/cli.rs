use crate::{
    anvil::{self, Anvil},
    board::Board,
    dispatch, files, install, isolation, runtime, scheduler, timing, workers,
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
    /// Inspect live owners, questions, phases and timing
    Status,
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
    /// Send a message to a current participant
    Post {
        name: String,
        body: String,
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
            anvil::require_cli()?;
            let models = runtime::capabilities(&files::private_dir(&root)?)?;
            isolation::probe()?;
            Ok(
                json!({"version":env!("CARGO_PKG_VERSION"),"anvil_rs":"0.1.0","isolation":env::consts::OS,"models":models}),
            )
        }
        Worker(command) => direct::worker(&files::private_dir(&root)?, &repo, command),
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
            Ok(view)
        }
        Start(selection) => {
            let settings = brief(&repo, selection.brief.as_deref())?;
            Board::start(&root, &repo, selection.plans, selection.jobs, settings)
        }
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
                    request_id,
                } => board.post(&name, &body, request_id),
                Reply { question_id, body } => board.reply(&question_id, &body),
                Pause => board.pause(),
                Resume => board.advance(None),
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
                let remaining =
                    Duration::from_millis(timing::TARGET_MS).saturating_sub(start.elapsed());
                let elapsed = pending
                    .recv_timeout(remaining)
                    .unwrap_or_else(|_| start.elapsed());
                timing::flag_slow(stage, elapsed);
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
