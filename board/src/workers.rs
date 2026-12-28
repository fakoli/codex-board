//! One controller per live Pi process. The registry outlives its clients.
use crate::{
    files::{self, atomic_json, private_lock, read_json},
    profiles, rpc, runtime,
    timing::{PROGRESS_MS, TARGET_MS},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    env,
    fs::{self, Permissions},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Stdio},
    sync::{
        OnceLock,
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

const CONTROL_LIMIT: u64 = 1024 * 1024;
const RPC_LIMIT: u64 = 16 * CONTROL_LIMIT;
const IO_TIMEOUT: Duration = Duration::from_secs(5);

// Integration test executables have their own main(). Pin the actual Cargo binary once,
// explicitly in that process; never consult an environment override in the CLI.
static TEST_EXECUTABLE: OnceLock<&'static str> = OnceLock::new();
#[doc(hidden)]
pub fn set_test_executable(path: &'static str) -> Result<()> {
    ensure!(
        Path::new(path).is_absolute() && *TEST_EXECUTABLE.get_or_init(|| path) == path,
        "Conflicting test executable"
    );
    Ok(())
}

fn seconds() -> f64 {
    files::now_ms() as f64 / 1000.0
}

fn send(mut writer: impl Write, data: &Value) -> Result<()> {
    let mut line = serde_json::to_vec(data)?;
    line.push(b'\n');
    writer.write_all(&line)?;
    writer.flush()?;
    Ok(())
}

fn receive(reader: &mut impl BufRead, limit: u64) -> Result<Value> {
    let mut line = Vec::new();
    reader.take(limit).read_until(b'\n', &mut line)?;
    ensure!(
        line.last() == Some(&b'\n'),
        "Missing or oversized JSONL response"
    );
    let value: Value = serde_json::from_slice(&line).context("Invalid JSONL response")?;
    ensure!(value.is_object(), "Expected a JSON object");
    Ok(value)
}

fn respond(client: UnixStream, data: &Value) {
    // Status is already durable. A disconnected caller must not interrupt Pi.
    let _ = send(client, data);
}

fn refuse(client: UnixStream, error: &str) {
    respond(client, &json!({"error":error}));
}

fn acquired(lock: std::result::Result<(), fs::TryLockError>) -> Result<bool> {
    match lock {
        Ok(()) => Ok(true),
        Err(fs::TryLockError::WouldBlock) => Ok(false),
        Err(fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

fn binding(directory: &Path) -> Result<Value> {
    let profile = read_json(&directory.join("profile.json"))?;
    let scope = profile["scope"].as_str().context("Missing worker scope")?;
    files::relative(scope)?;
    ensure!(
        scope.starts_with("work-")
            && !scope.contains('/')
            && profile["workspace"] == json!(directory.join(scope)),
        "Invalid worker workspace"
    );
    Ok(profile)
}

pub fn snapshot(directory: &Path) -> Result<Value> {
    files::refuse_links(directory)?;
    let admission = private_lock(&directory.join("admission"))?;
    admission.lock_shared()?;
    snapshot_under_admission(directory)
}

pub(crate) fn snapshot_under_admission(directory: &Path) -> Result<Value> {
    let mut profile = binding(directory)?;
    let owner = private_lock(&directory.join("owner"))?;
    let running = !acquired(owner.try_lock_shared())?;
    let status = directory.join("status.json");
    let mut state = if status.try_exists()? {
        read_json(&status)?
    } else {
        Value::Null
    };
    if state["scope"] != profile["scope"] {
        state = json!({"status":"new"});
    }
    let terminal = matches!(state["status"].as_str(), Some("new" | "closed" | "failed"));
    if running && terminal {
        state = json!({"status":"starting"});
    } else if !running && !terminal {
        state["status"] = json!("interrupted");
        state["stage"] = json!("interrupted");
        state["stage_started_at"] = Value::Null;
        state["error"] = json!("Controller exited without closing the session");
    }
    // A heartbeat may be old. Age live observations at read time and freeze
    // completed sessions at their final update. Unknown timestamps stay null.
    let observed = if running {
        Some(seconds())
    } else {
        state["updated_at"].as_f64()
    };
    for (field, stamp) in [
        ("elapsed_ms", "started_at"),
        ("stage_elapsed_ms", "stage_started_at"),
        ("heartbeat_age_ms", "heartbeat_at"),
        ("activity_age_ms", "last_activity_at"),
    ] {
        state[field] = json!(
            observed
                .zip(state[stamp].as_f64())
                .map(|(end, start)| ((end - start) * 1000.0).round() as u64)
        );
    }
    profile
        .as_object_mut()
        .context("Invalid worker profile")?
        .extend(state.as_object().context("Invalid worker state")?.clone());
    profile["running"] = json!(running);
    Ok(profile)
}

fn connect(directory: &Path, command: &mut Value, executable: &Path) -> Result<UnixStream> {
    // Admission is held through the child's owner lock acquisition AND first dispatch.
    let admission = private_lock(&directory.join("admission"))?;
    admission.lock()?;
    let profile = binding(directory)?;
    ensure!(
        (command["slot"] == true) == (profile["slot"] == true),
        "Manage this author through its Board run"
    );
    ensure!(
        command["scope"].is_null() || command["scope"] == profile["scope"],
        "Worker scope changed before dispatch"
    );
    command["scope"] = profile["scope"].clone();
    let start = command["action"] == "run";
    let owner = private_lock(&directory.join("owner"))?;
    let mut free = acquired(owner.try_lock())?;
    let status = directory.join("status.json");
    if !free
        && start
        && status.try_exists()?
        && matches!(
            read_json(&status)?["status"].as_str(),
            Some("closing" | "closed" | "failed")
        )
    {
        owner.lock()?;
        free = true;
    }
    if free {
        ensure!(start, "Worker has no live session");
        // Each slot binding can start one controller. After close or expiry only
        // a new claim binding may start another, even with identical files.
        if profile["slot"] == true {
            ensure!(
                command["previous_session"].is_null()
                    && (!status.try_exists()? || read_json(&status)?["scope"] != profile["scope"]),
                "Author slot ended. Bind the current claim again before dispatch"
            );
        }
        drop(owner);
        let mut controller = files::clean_command(executable)
            .arg("__serve")
            .arg(directory)
            .arg(profile["scope"].as_str().context("Missing worker scope")?)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .context("Could not start worker controller")?;
        let mut ready = controller
            .stdout
            .take()
            .context("Missing control handshake")?;
        thread::spawn(move || {
            let _ = controller.wait();
        });
        let mut signal = [0];
        ready
            .read_exact(&mut signal)
            .context("Worker controller failed to start")?;
        ensure!(signal == [1], "Invalid controller handshake");
    }
    let control = read_json(&directory.join("control.json"))?;
    let name = control["socket"]
        .as_str()
        .context("Missing worker socket")?;
    ensure!(
        control["scope"] == profile["scope"] && name.starts_with("board-") && !name.contains('/'),
        "Invalid control socket"
    );
    let socket_dir = Path::new("/tmp").canonicalize()?.join(name);
    ensure!(socket_dir.is_dir(), "Missing worker control socket");
    files::private_dir(&socket_dir)?;
    let client = UnixStream::connect(socket_dir.join("control"))?;
    client.set_write_timeout(Some(IO_TIMEOUT))?;
    send(&client, command)?;
    Ok(client)
}

pub fn request(root: &Path, project: &Path, name: &str, command: &Value) -> Result<Value> {
    ensure!(command["slot"].is_null(), "Reserved Board control");
    exchange(root, project, name, command)
}

pub fn close_slot(root: &Path, run: &Path, name: &str) -> Result<()> {
    let directory = profiles::directory(root, run, name)?;
    if directory.join("profile.json").try_exists()? {
        let state = snapshot(&directory)?;
        ensure!(state["slot"] == true, "Not a managed author slot");
        if state["running"] == true {
            close_idle(root, run, name, &state)?;
        }
    }
    Ok(())
}

pub(crate) fn close_idle(root: &Path, run: &Path, name: &str, state: &Value) -> Result<()> {
    ensure!(
        state["slot"] == true && state["status"] == "idle" && state["session_id"].is_string(),
        "Cannot release an active author"
    );
    let close =
        json!({"action":"close","slot":true,"scope":state["scope"],"id":state["session_id"]});
    match exchange(root, run, name, &close) {
        Ok(result) => ensure!(result["status"] == "closed", "Author did not close cleanly"),
        Err(error) => {
            let current = snapshot(&profiles::directory(root, run, name)?)?;
            if current["running"] == true || current["reason"] != "idle_timeout" {
                return Err(error);
            }
        }
    }
    Ok(())
}

fn exchange(root: &Path, project: &Path, name: &str, command: &Value) -> Result<Value> {
    let executable = match TEST_EXECUTABLE.get() {
        Some(path) => PathBuf::from(path),
        None => env::current_exe()?,
    };
    let directory = profiles::directory(root, project, name)?;
    ensure!(directory.join("profile.json").is_file(), "Unknown worker");
    ensure!(command.is_object(), "Invalid worker command");
    let mut command = command.clone();
    if command["action"] == "follow" {
        command["action"] = json!("follow_up");
    }
    validate(&command)?;
    for attempt in 0..2 {
        let client = match connect(&directory, &mut command, &executable) {
            Err(error)
                if attempt == 0
                    && command["action"] == "run"
                    && error.downcast_ref::<io::Error>().is_some_and(|e| {
                        matches!(
                            e.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                        )
                    }) =>
            {
                continue;
            }
            result => result?,
        };
        let result = receive(&mut BufReader::new(client), CONTROL_LIMIT)
            .context("No acknowledgment. Inspect worker status before resubmitting")?;
        // Never replay a prompt on an ambiguous disconnect.
        if attempt == 0 && command["action"] == "run" && result["not_dispatched"] == true {
            continue;
        }
        if result["status"] != "failed"
            && let Some(error) = result["error"].as_str()
        {
            bail!("{error}");
        }
        return Ok(result);
    }
    bail!("Worker closed before dispatch")
}

fn validate(command: &Value) -> Result<()> {
    match command["action"].as_str() {
        Some("close" | "cancel") => (),
        Some("run" | "reply" | "steer" | "follow_up") => ensure!(
            command["message"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= 65536),
            "Expected a nonempty message up to 65536 characters"
        ),
        _ => bail!("Unknown worker action"),
    }
    Ok(())
}

pub fn converse(
    root: &Path,
    profile: &Value,
    message: &str,
    mut handle: impl FnMut(&Value, &Value) -> Result<String>,
) -> Result<Value> {
    let name = profile["name"].as_str().context("Missing worker name")?;
    let project = Path::new(profile["project"].as_str().context("Missing project")?);
    let saved = binding(&profiles::directory(root, project, name)?)?;
    ensure!(
        profiles::matches_binding(&saved, profile),
        "Worker binding changed before assignment"
    );
    let slot = profile["slot"] == true;
    let call = |mut command: Value| {
        command["scope"] = profile["scope"].clone();
        command["slot"] = json!(slot);
        exchange(root, project, name, &command)
    };
    let mut assignment = json!({"action":"run","message":message,"fresh":true,"more":slot});
    if slot {
        assignment["previous_session"] = profile["previous_session"].clone();
        assignment["expected"] = profile["source_hashes"].clone();
    }
    let mut result = call(assignment)?;
    let session = result["session_id"].clone();
    let outcome = (|| {
        loop {
            if result["status"] == "failed" {
                bail!(
                    "{}",
                    result["error"].as_str().unwrap_or("Pi assignment failed")
                );
            }
            ensure!(
                session.is_string()
                    && result["session_id"] == session
                    && result["scope"] == profile["scope"]
                    && result["turns"] == 1
                    && result["model"] == profile["model"]
                    && result["thinking"] == profile["thinking"]
                    && result["context_window"] == profile["context_window"]
                    && result["active_tools"] == profile["tools"],
                "Worker session or scope changed during assignment"
            );
            if result["status"] != "waiting" {
                ensure!(
                    if slot {
                        result["status"] == "idle" && result["keep_for_followup"] == true
                    } else {
                        result["status"] == "closed" && result["reason"] == "complete"
                    },
                    "Expected a complete Pi handoff"
                );
                return Ok(result);
            }
            let question = &result["question"];
            let answer = handle(question, &result)?;
            result = call(json!({"action":"reply","id":question["id"],"message":answer}))?;
        }
    })();
    if outcome.is_err() && session.is_string() {
        let _ = call(json!({"action":"cancel","id":session}));
    }
    outcome
}

enum Input {
    Control(Value, UnixStream),
    Event(Value, Instant),
    Eof,
}

fn listen(listener: UnixListener, channel: SyncSender<Input>) {
    for client in listener.incoming() {
        let Ok(client) = client else { break };
        let _ = client.set_read_timeout(Some(IO_TIMEOUT));
        let _ = client.set_write_timeout(Some(IO_TIMEOUT));
        match receive(&mut BufReader::new(&client), CONTROL_LIMIT) {
            Ok(command) if validate(&command).is_ok() => {
                if channel.send(Input::Control(command, client)).is_err() {
                    break;
                }
            }
            _ => refuse(client, "Invalid worker request"),
        }
    }
}

struct Question {
    ui_id: Value,
    stage: String,
    started: Instant,
    alert: Option<Instant>,
}

struct Controller<'a> {
    directory: &'a Path,
    root: &'a Path,
    profile: Value,
    state: Value,
    child: Option<Child>,
    client: Option<UnixStream>,
    pending: HashMap<String, (&'static str, Option<UnixStream>)>,
    endpoint: Option<(String, String)>,
    before: Option<BTreeMap<String, String>>,
    partial: String,
    deadline: Option<Instant>,
    last_activity: Instant,
    heartbeat: Instant,
    first_output: Option<Instant>,
    model: Option<Instant>,
    handoff: Option<Instant>,
    question: Option<Question>,
}

impl<'a> Controller<'a> {
    fn initial_state(profile: &Value) -> Value {
        json!({
            "name":profile["name"], "scope":profile["scope"], "workspace":profile["workspace"],
            "model":profile["model"], "thinking":profile["thinking"], "context_window":profile["context_window"],
            "active_tools":profile["tools"], "started_at":seconds(), "turns":0, "controller_pid":std::process::id(),
            "status":"starting", "last_activity":"starting","last_activity_at":seconds(), "timings":{},
            "slow_replies":[], "process_reused":false
        })
    }

    fn new(directory: &'a Path, profile: Value) -> Result<Self> {
        let root = directory
            .ancestors()
            .nth(3)
            .context("Invalid worker directory")?;
        let project = Path::new(profile["project"].as_str().context("Missing project")?);
        let name = profile["name"].as_str().context("Missing worker name")?;
        ensure!(
            directory == profiles::directory(root, project, name)?,
            "Worker project mismatch"
        );
        let state = Self::initial_state(&profile);
        Ok(Self {
            directory,
            root,
            profile,
            state,
            child: None,
            client: None,
            pending: HashMap::new(),
            endpoint: None,
            before: None,
            partial: String::new(),
            deadline: Some(Instant::now() + Duration::from_secs(15)),
            last_activity: Instant::now(),
            heartbeat: Instant::now(),
            first_output: None,
            model: None,
            handoff: None,
            question: None,
        })
    }

    fn endpoint(&mut self) -> Result<&str> {
        let model = self.profile["model"]
            .as_str()
            .context("Invalid worker model")?;
        let fresh = runtime::endpoint(self.root, model)
            .context("Local provider or model configuration changed")?;
        ensure!(
            self.endpoint.as_ref().is_none_or(|old| *old == fresh),
            "Provider changed during this session"
        );
        Ok(&self.endpoint.insert(fresh).0)
    }

    fn activity(&mut self, stage: &str) {
        self.state["last_activity"] = json!(stage);
        self.state["last_activity_at"] = json!(seconds());
        self.last_activity = Instant::now();
    }

    fn sample(&mut self, stage: &str, started: Instant) -> Result<()> {
        self.measure(stage, started.elapsed())
    }

    fn measure(&mut self, stage: &str, elapsed: Duration) -> Result<()> {
        let samples = &mut self.state["timings"][stage];
        if samples.is_null() {
            *samples = json!([]);
        }
        samples
            .as_array_mut()
            .context("Invalid worker timings")?
            .push(json!(elapsed.as_secs_f64() * 1000.0));
        Ok(())
    }

    fn publish(&mut self) -> Result<()> {
        let age = self.last_activity.elapsed().as_millis();
        self.state["activity_age_ms"] = json!(age);
        self.state["delayed"] = json!(
            age >= u128::from(PROGRESS_MS)
                && matches!(
                    self.state["status"].as_str(),
                    Some("starting" | "busy" | "waiting" | "settling")
                )
        );
        let stage = match self.state["status"]
            .as_str()
            .context("Missing worker phase")?
        {
            "busy" if self.model.is_some() => "model",
            "busy" => "pi",
            "waiting" => {
                &self
                    .question
                    .as_ref()
                    .context("Missing worker request")?
                    .stage
            }
            "settling" => "handoff",
            status => status,
        };
        let now = seconds();
        if self.state["stage"] != stage {
            self.state["stage"] = json!(stage);
            self.state["stage_started_at"] = json!(now);
        }
        self.state["updated_at"] = json!(now);
        self.state["heartbeat_at"] = self.state["updated_at"].clone();
        atomic_json(&self.directory.join("status.json"), &self.state)?;
        self.heartbeat = Instant::now() + Duration::from_millis(PROGRESS_MS * 4 / 5);
        Ok(())
    }

    fn record(&mut self, status: &str) -> Result<()> {
        self.state["status"] = json!(status);
        self.activity(status);
        self.publish()
    }

    fn flag_slow_reply(&mut self, observed: Instant) -> Result<()> {
        if let Some(waiting) = &mut self.question
            && waiting.alert.is_some_and(|at| observed > at)
        {
            waiting.alert = None;
            let miss = json!({"stage":waiting.stage,"question_id":self.state["question"]["id"],
                "elapsed_ms":observed.duration_since(waiting.started).as_secs_f64()*1000.0,"target_ms":TARGET_MS,"at":seconds()});
            self.state["slow_replies"]
                .as_array_mut()
                .context("Invalid slow reply records")?
                .push(miss);
            self.publish()?;
        }
        Ok(())
    }

    fn next(&mut self, queue: &Receiver<Input>) -> Result<Option<Input>> {
        loop {
            let now = Instant::now();
            self.flag_slow_reply(now)?;
            if self.deadline.is_some_and(|deadline| now >= deadline) {
                return Ok(None);
            }
            let delayed = self.last_activity + Duration::from_millis(PROGRESS_MS);
            if now >= self.heartbeat
                || (now >= delayed
                    && self.state["delayed"] != true
                    && self.state["status"] != "idle")
            {
                self.publish()?;
            }
            let mut wake = self.heartbeat;
            if now < delayed {
                wake = wake.min(delayed);
            }
            if let Some(at) = self.deadline {
                wake = wake.min(at);
            }
            if let Some(alert) = self.question.as_ref().and_then(|q| q.alert) {
                wake = wake.min(alert);
            }
            match queue.recv_timeout(wake.saturating_duration_since(Instant::now())) {
                Ok(input) => return Ok(Some(input)),
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                Err(mpsc::RecvTimeoutError::Disconnected) => bail!("Controller inbox disconnected"),
            }
        }
    }

    fn finish(&mut self) {
        if let Some(client) = self.client.take() {
            respond(client, &self.state);
        }
    }

    fn write(&mut self, data: &Value) -> Result<()> {
        let stdin = self
            .child
            .as_mut()
            .and_then(|child| child.stdin.as_mut())
            .context("Missing Pi input")?;
        send(stdin, data)
    }

    fn rpc(
        &mut self,
        action: &'static str,
        message: Option<&Value>,
        client: Option<UnixStream>,
    ) -> Result<()> {
        let id = files::id();
        let mut command = json!({"id":id,"type":action});
        if let Some(text) = message {
            command[if action == "set_session_name" {
                "name"
            } else {
                "message"
            }] = text.clone();
        }
        self.pending.insert(id, (action, client));
        self.write(&command)
    }

    fn request_state(&mut self) -> Result<()> {
        self.rpc("get_available_thinking_levels", None, None)?;
        self.rpc("get_state", None, None)
    }

    fn response(&mut self, event: &Value) -> Result<(&'static str, Option<UnixStream>)> {
        let id = event["id"].as_str().context("Missing Pi command ID")?;
        let (command, client) = self
            .pending
            .remove(id)
            .context("Unknown Pi command response")?;
        ensure!(
            event["command"] == command && event["success"].is_boolean(),
            "Mismatched Pi command response"
        );
        Ok((command, client))
    }

    fn start(&mut self, queue: &Receiver<Input>, sender: SyncSender<Input>) -> Result<()> {
        let cold = Instant::now();
        self.before = Some(rpc::workspace_hashes(self.directory, &self.profile)?);
        self.endpoint()?;
        self.child = Some(runtime::launch(self.directory, &self.profile)?);
        let child = self.child.as_mut().context("Missing Pi process")?;
        self.state["sandbox_pid"] = json!(child.id());
        let mut stdout = BufReader::new(child.stdout.take().context("Missing Pi output")?);
        thread::spawn(move || {
            while let Ok(event) = receive(&mut stdout, RPC_LIMIT) {
                if sender.send(Input::Event(event, Instant::now())).is_err() {
                    return;
                }
            }
            let _ = sender.send(Input::Eof);
        });
        self.handshake(queue, None)?;
        self.sample("cold", cold)
    }

    fn handshake(&mut self, queue: &Receiver<Input>, previous: Option<&str>) -> Result<()> {
        let url = self.endpoint()?.to_owned();
        let tools: Vec<String> = serde_json::from_value(self.profile["tools"].clone())
            .context("Invalid worker tool grants")?;
        let expected = format!("Active tools {}", tools.join(","));
        let mut ready = false;
        self.deadline = Some(Instant::now() + Duration::from_secs(20));
        if previous.is_some() {
            self.rpc("new_session", None, None)?;
        } else {
            self.request_state()?;
        }
        while !self.pending.is_empty() {
            let event = match self.next(queue)?.context("Pi startup timed out")? {
                Input::Control(_, client) => {
                    refuse(client, "Worker is starting");
                    continue;
                }
                Input::Event(event, _) => event,
                Input::Eof => bail!("Pi exited during startup"),
            };
            match event["type"].as_str() {
                Some("extension_ui_request") if event["method"] == "notify" => {
                    if event["message"] == expected {
                        ready = true;
                    }
                }
                Some("response") => {
                    let (command, _) = self.response(&event)?;
                    ensure!(
                        event["success"] == true,
                        "Pi startup command failed verification"
                    );
                    match command {
                        "new_session" => {
                            ensure!(
                                event["data"]["cancelled"] == false,
                                "Pi cancelled the session reset"
                            );
                            let name = self.profile["name"].clone();
                            self.rpc("set_session_name", Some(&name), None)?;
                        }
                        "set_session_name" => {
                            self.request_state()?;
                        }
                        "get_state" => {
                            let session =
                                rpc::validate_state(&event["data"], &self.profile, &url, None)?;
                            ensure!(
                                previous != Some(session.as_str()),
                                "Pi repeated the previous session"
                            );
                            self.state["session_id"] = json!(session);
                        }
                        "get_available_thinking_levels" => {
                            rpc::validate_levels(&event["data"], &self.profile)?;
                        }
                        _ => bail!("Unexpected Pi startup response"),
                    }
                }
                Some("extension_error" | "extension_ui_request") | None => {
                    bail!("Pi extension failed during startup")
                }
                _ => (),
            }
        }
        ensure!(ready, "Pi tools failed verification");
        Ok(())
    }

    fn prompt(&mut self, command: &Value) -> Result<()> {
        self.endpoint()?;
        self.deadline = None;
        if self.profile["slot"] == true {
            ensure!(
                command["fresh"] == true && command["more"] == true,
                "Expected a managed author assignment"
            );
            self.before = Some(
                rpc::matching_inputs(self.directory, &self.profile, &command["expected"])?
                    .context("Author inputs changed before dispatch")?,
            );
        }
        self.partial.clear();
        let turns = self.state["turns"].as_u64().context("Invalid turn count")? + 1;
        let reset = json!({
            "idle_until":null, "result":null, "stop_reason":null, "previous_results":[],
            "question":null, "requests":[], "tool_calls":[], "changed_files":[],
            "context_tokens":null, "model_turns":0, "http_errors":[], "http_responses":0,
            "turns":turns,"keep_for_followup":command["more"] == true
        });
        self.state
            .as_object_mut()
            .context("Invalid worker state")?
            .extend(
                reset
                    .as_object()
                    .context("Invalid assignment state")?
                    .clone(),
            );
        self.record("busy")?;
        self.first_output = Some(Instant::now());
        self.model = self.first_output;
        self.rpc("prompt", Some(&command["message"]), None)
    }

    fn control(
        &mut self,
        command: Value,
        client: UnixStream,
        queue: &Receiver<Input>,
    ) -> Result<Option<&'static str>> {
        let action = command["action"]
            .as_str()
            .context("Missing worker action")?;
        let status = self.state["status"]
            .as_str()
            .context("Missing worker status")?;
        let slot = self.profile["slot"] == true;
        if command["scope"] != self.profile["scope"] || (command["slot"] == true) != slot {
            refuse(client, "Worker scope changed before dispatch");
        } else if matches!(action, "close" | "cancel" | "steer" | "follow_up")
            && command["id"] != self.state["session_id"]
        {
            refuse(client, "This control belongs to a different session");
        } else if action == "close" && status == "idle" {
            self.client = Some(client);
            return Ok(Some("explicit_close"));
        } else if action == "cancel" && matches!(status, "busy" | "waiting") {
            if let Some(previous) = self.client.replace(client) {
                refuse(previous, "Assignment cancelled by coordinator");
            }
            self.state["result"] = Value::Null;
            self.state["question"] = Value::Null;
            self.rpc("abort", None, None)?;
            return Ok(Some("cancelled"));
        } else if action == "run"
            && status == "idle"
            && slot
            && command["previous_session"] == self.state["session_id"]
            && let Some(previous) = command["previous_session"].as_str()
            && command["fresh"] == true
        {
            self.client = Some(client);
            self.deadline = None;
            let reset = Instant::now();
            self.state["reason"] = json!("new_claim");
            self.state["status"] = json!("closed");
            self.archive_session()?;
            self.partial.clear();
            let mut state = Self::initial_state(&self.profile);
            state["sandbox_pid"] = self.state["sandbox_pid"].clone();
            state["process_reused"] = json!(true);
            self.state = state;
            self.record("starting")?;
            self.handshake(queue, Some(previous))?;
            self.sample("reset", reset)?;
            self.prompt(&command)?;
        } else if action == "run" && status == "idle" && !slot && command["fresh"] != true {
            self.client = Some(client);
            self.prompt(&command)?;
        } else if action == "reply"
            && status == "waiting"
            && command["id"] == self.state["question"]["id"]
        {
            self.client = Some(client);
            self.endpoint()?;
            let ui_id = &self.question.as_ref().context("Missing Pi question")?.ui_id;
            self.write(
                &json!({"type":"extension_ui_response","id":ui_id,"value":command["message"]}),
            )?;
            let sent = Instant::now();
            self.flag_slow_reply(sent)?;
            let waiting = self.question.take().context("Missing Pi question")?;
            self.measure(&waiting.stage, sent.duration_since(waiting.started))?;
            self.state["question"] = Value::Null;
            self.record("busy")?;
        } else if matches!(action, "steer" | "follow_up") && matches!(status, "busy" | "waiting") {
            if let Err(error) = self.endpoint() {
                refuse(client, "Local provider or model configuration changed");
                return Err(error);
            }
            self.rpc(
                if action == "steer" {
                    "steer"
                } else {
                    "follow_up"
                },
                Some(&command["message"]),
                Some(client),
            )?;
        } else {
            refuse(
                client,
                "Cannot apply this control. Check the worker state and supplied ID.",
            );
        }
        Ok(None)
    }

    fn stats(&mut self, data: &Value) -> Result<Option<&'static str>> {
        self.state["context_tokens"] = rpc::validate_stats(data, &self.state)?;
        let after = rpc::workspace_hashes(self.directory, &self.profile)?;
        self.state["changed_files"] = json!(rpc::changes(
            &self.profile,
            self.before.as_ref().context("Missing worker baseline")?,
            &after
        ));
        ensure!(
            self.state["stop_reason"] != "length",
            "Pi reached its output limit before a complete handoff"
        );
        self.endpoint()?;
        ensure!(
            self.pending.is_empty()
                && self.state["result"].as_str().is_some_and(|s| !s.is_empty())
                && self.state["http_responses"]
                    .as_u64()
                    .is_some_and(|count| count > 0),
            "Incomplete Pi handoff"
        );
        let handoff = self.handoff.take().context("Missing Pi settlement")?;
        self.sample("handoff", handoff)?;
        if self.state["keep_for_followup"] != true {
            return Ok(Some("complete"));
        }
        self.before = Some(after);
        let idle = self.profile["idle_seconds"]
            .as_u64()
            .filter(|s| (1..=86400).contains(s))
            .context("Invalid idle timeout")?;
        self.deadline = Some(Instant::now() + Duration::from_secs(idle));
        self.state["idle_until"] = json!(seconds() + idle as f64);
        self.record("idle")?;
        atomic_json(&self.directory.join("last.json"), &self.state)?;
        self.finish();
        Ok(None)
    }

    fn answered(&mut self, event: Value) -> Result<Option<&'static str>> {
        let (command, client) = self.response(&event)?;
        let mut data = event.get("data").cloned().unwrap_or_else(|| json!({}));
        if let Some(client) = client {
            if event["success"] != true {
                refuse(client, "Pi refused the control");
            } else if data.is_object() && data.get("error").is_none() {
                data["name"] = self.profile["name"].clone();
                data["session_id"] = self.state["session_id"].clone();
                respond(client, &data);
            } else {
                refuse(client, "Invalid Pi response data");
                bail!("Invalid Pi response data");
            }
            return Ok(None);
        }
        ensure!(
            event["success"] == true && data.is_object(),
            "Pi refused a command or sent invalid response data"
        );
        match command {
            "prompt" => ensure!(
                data["disposition"] == "started",
                "Pi did not start the requested prompt"
            ),
            "get_state" => {
                let url = self.endpoint()?.to_owned();
                let session = self.state["session_id"]
                    .as_str()
                    .context("Missing Pi session")?;
                rpc::validate_state(&data, &self.profile, &url, Some(session))?;
                self.rpc("get_session_stats", None, None)?;
            }
            "get_session_stats" => return self.stats(&data),
            _ => bail!("Unexpected Pi acknowledgment"),
        }
        Ok(None)
    }

    fn question(&mut self, event: &Value, started: Instant) -> Result<()> {
        ensure!(self.state["status"] == "busy", "Unexpected Pi question");
        let question = rpc::question(event, &self.profile)?;
        let mut stage = question["tool"].as_str().context("Missing worker tool")?;
        if stage == "board_inbox"
            && (question["arguments"]["park"] == true
                || question["arguments"]["timeout"]
                    .as_u64()
                    .is_some_and(|n| n > 0))
        {
            stage = "peer_wait";
        }
        let automatic = crate::timing::automatic(stage);
        self.question = Some(Question {
            ui_id: event["id"].clone(),
            stage: stage.to_owned(),
            started,
            alert: automatic.then(|| started + Duration::from_millis(TARGET_MS)),
        });
        if let Some(model) = self.model.take() {
            self.sample("model", model)?;
        }
        self.state["question"] = question;
        self.record("waiting")?;
        self.finish();
        Ok(())
    }

    fn event(&mut self, event: Value, received: Instant) -> Result<Option<&'static str>> {
        let kind = event["type"].as_str().context("Invalid Pi event")?;
        match kind {
            "response" => return self.answered(event),
            "extension_ui_request" => match event["method"].as_str() {
                Some("input") => self.question(&event, received)?,
                Some("notify") => {
                    let message = event["message"]
                        .as_str()
                        .context("Invalid Pi notification")?;
                    if message.starts_with("HTTP ") {
                        rpc::notification(message, &mut self.state)?;
                        self.activity("http_response");
                        self.publish()?;
                    }
                }
                _ => bail!("Unexpected Pi UI request"),
            },
            "agent_settled" => {
                ensure!(self.state["status"] == "busy", "Unexpected Pi settlement");
                self.handoff = Some(received);
                self.record("settling")?;
                self.rpc("get_state", None, None)?;
            }
            "extension_error" => bail!("Pi extension failed"),
            "turn_start"
            | "tool_execution_start"
            | "tool_execution_end"
            | "message_end"
            | "message_update" => {
                rpc::model_event(&event, &mut self.state, &mut self.partial)?;
                if kind == "turn_start" {
                    self.model.get_or_insert(received);
                }
                let response = kind == "message_end" && event["message"]["role"] == "assistant";
                if response && let Some(model) = self.model.take() {
                    self.sample("model", model)?;
                }
                let text = kind == "message_update"
                    && event["assistantMessageEvent"]["type"] == "text_delta";
                if (text || (response && self.state["result"].is_string()))
                    && let Some(first) = self.first_output.take()
                {
                    self.sample("first_output", first)?;
                }
                self.activity(kind);
                // Tool notifications can arrive in bursts. Their counters are
                // included in the next request, phase change or heartbeat.
                if response || kind == "turn_start" {
                    self.publish()?;
                }
            }
            _ => (),
        }
        Ok(None)
    }

    fn run(&mut self, queue: &Receiver<Input>, sender: SyncSender<Input>) -> Result<&'static str> {
        loop {
            match self.next(queue)? {
                None => {
                    return Ok(if self.state["status"] == "idle" {
                        "idle_timeout"
                    } else {
                        "unclaimed"
                    });
                }
                Some(Input::Eof) => bail!("Pi exited early or returned invalid JSONL"),
                Some(Input::Control(command, client)) if self.child.is_none() => {
                    if command["action"] != "run"
                        || command["scope"] != self.profile["scope"]
                        || (command["slot"] == true) != (self.profile["slot"] == true)
                    {
                        refuse(client, "Expected a scoped worker assignment");
                        continue;
                    }
                    self.client = Some(client);
                    self.start(queue, sender.clone())?;
                    self.prompt(&command)?;
                }
                Some(Input::Control(command, client)) => {
                    if let Some(reason) = self.control(command, client, queue)? {
                        return Ok(reason);
                    }
                }
                Some(Input::Event(event, received)) => {
                    if let Some(reason) = self.event(event, received)? {
                        return Ok(reason);
                    }
                }
            }
        }
    }

    fn stop(&mut self) -> Result<()> {
        self.state["idle_until"] = Value::Null;
        self.state["keep_for_followup"] = json!(false);
        let mut closing = self.record("closing");
        if let Some(mut child) = self.child.take() {
            drop(child.stdin.take());
            let deadline = Instant::now() + Duration::from_secs(8);
            let status = loop {
                if let Some(status) = child.try_wait()? {
                    break status;
                }
                if Instant::now() >= self.heartbeat && closing.is_ok() {
                    closing = self.publish();
                }
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    break child.wait()?;
                }
                thread::sleep(Duration::from_millis(5));
            };
            ensure!(status.success(), "Pi exited unsuccessfully during shutdown");
        }
        closing
    }

    fn finalize(&mut self, outcome: Result<&str>) -> Result<()> {
        match outcome {
            Ok(reason) => {
                self.state["reason"] = json!(reason);
                self.record("closed")?;
                if reason == "complete" {
                    atomic_json(&self.directory.join("last.json"), &self.state)?;
                }
            }
            Err(error) => {
                self.state["reason"] = json!(error.to_string());
                self.state["error"] = self.state["reason"].clone();
                self.state["result"] = Value::Null;
                self.state["previous_results"] = json!([]);
                self.state["question"] = Value::Null;
                self.state["partial_result"] =
                    json!((!self.partial.is_empty()).then_some(&self.partial));
                self.state["partial_files"] = json!(self.before.as_ref().and_then(|before| {
                    rpc::workspace_hashes(self.directory, &self.profile)
                        .ok()
                        .map(|after| rpc::changes(&self.profile, before, &after))
                }));
                self.record("failed")?;
            }
        }
        self.archive_session()
    }

    fn archive_session(&self) -> Result<()> {
        if self.state["session_id"].is_string() {
            let mut entry = json!({});
            for field in [
                "session_id",
                "workspace",
                "started_at",
                "updated_at",
                "turns",
                "status",
                "reason",
                "model",
                "thinking",
                "context_window",
                "active_tools",
            ] {
                entry[field] = self.state[field].clone();
            }
            let mut history = private_lock(&self.directory.join("history.jsonl"))?;
            history.seek(SeekFrom::End(0))?;
            send(&mut history, &entry)?;
            history.sync_data()?;
        }
        Ok(())
    }
}

/// Internal subprocess entry point. The caller holds admission until the first command.
pub fn serve(args: &[String]) -> Result<()> {
    let [path, scope] = args else {
        bail!("Missing private worker arguments")
    };
    let directory = Path::new(path);
    ensure!(directory.is_dir(), "Missing worker directory");
    files::private_dir(directory)?;
    let owner = private_lock(&directory.join("owner"))?;
    ensure!(
        acquired(owner.try_lock())?,
        "Worker already has a live owner"
    );
    let profile = binding(directory)?;
    ensure!(
        profile["scope"] == scope.as_str(),
        "Worker scope changed before startup"
    );
    let mut worker = Controller::new(directory, profile)?;

    // Keep AF_UNIX addresses below macOS and Linux limits, even with a long registry path.
    let socket_dir = tempfile::Builder::new()
        .prefix("board-")
        .rand_bytes(16)
        .tempdir_in(Path::new("/tmp").canonicalize()?)?;
    fs::set_permissions(socket_dir.path(), Permissions::from_mode(0o700))?;
    let listener = UnixListener::bind(socket_dir.path().join("control"))?;
    let socket = socket_dir
        .path()
        .file_name()
        .and_then(|s| s.to_str())
        .context("Invalid socket path")?;
    atomic_json(
        &directory.join("control.json"),
        &json!({"scope":scope,"socket":socket}),
    )?;
    worker.publish()?;
    let (sender, queue) = mpsc::sync_channel(64);
    let inputs = sender.clone();
    thread::spawn(move || listen(listener, inputs));
    let mut ready = io::stdout();
    ready.write_all(&[1])?;
    ready.flush()?;
    let outcome = worker.run(&queue, sender);
    let stopped = worker.stop();
    let catalog = directory.join("agent/models.json");
    let cleanup = (|| -> Result<()> {
        files::refuse_links(&catalog)?;
        if catalog.try_exists()? {
            fs::remove_file(catalog)?;
        }
        fs::remove_file(directory.join("control.json"))?;
        Ok(())
    })();
    let outcome = outcome.and_then(|reason| {
        stopped?;
        cleanup?;
        Ok(reason)
    });
    worker.finalize(outcome)?;
    drop(owner);
    worker.finish();
    for (_, client) in worker.pending.into_values() {
        if let Some(client) = client {
            refuse(client, "Worker closed before acknowledgment");
        }
    }
    for item in queue.try_iter() {
        if let Input::Control(_, client) = item {
            respond(
                client,
                &json!({"error":"Worker closed before dispatch","not_dispatched":worker.state["status"] == "closed"}),
            );
        }
    }
    Ok(())
}
