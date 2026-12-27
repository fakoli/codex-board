//! Validate a local provider at configuration, dispatch and every RPC turn.
use crate::{
    files::{atomic_json, digest, private_dir, read_json, refuse_links, write_new},
    isolation, profiles,
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};
use url::Url;

const BILLED: &[(&str, &str)] = &[
    ("openai", "openai.com"),
    ("openrouter", "openrouter.ai"),
    ("anthropic", "anthropic.com"),
    ("google", "googleapis.com"),
    ("azure", "azure.com"),
    ("groq", "groq.com"),
    ("xai", "x.ai"),
    ("mistral", "mistral.ai"),
];

pub fn checked_tools(tools: &Value, kind: &str) -> Result<Vec<String>> {
    ensure!(
        matches!(
            kind,
            "implementation" | "validation" | "review" | "research"
        ),
        "Unknown worker kind"
    );
    let mut grants = BTreeSet::new();
    for tool in tools.as_array().context("Expected worker tools")? {
        let name = tool.as_str().context("Invalid worker tool")?;
        let allowed = match name {
            "read" | "ask_codex" => true,
            "edit" | "write" | "anvil_packet" | "board_post" | "board_inbox" => {
                matches!(kind, "implementation" | "validation")
            }
            "extra_test" => kind == "review",
            "run_checks" => kind != "research",
            _ => false,
        };
        ensure!(
            allowed && grants.insert(name.to_owned()),
            "Unknown, prohibited or duplicate worker tool"
        );
    }
    Ok(grants.into_iter().collect())
}

pub fn check_scope(profile: &Value) -> Result<()> {
    let tools = checked_tools(
        &profile["tools"],
        profile["kind"].as_str().context("Expected role kind")?,
    )?;
    ensure!(
        profile["tools"] == json!(tools),
        "Expected sorted worker tools"
    );
    let context = profiles::scope_files(&profile["context"])?;
    let writes = profiles::scope_files(&profile["writable_paths"])?;
    ensure!(
        context.is_empty() || tools.iter().any(|name| name == "read"),
        "Reading staged context requires read"
    );
    let can_write = tools
        .iter()
        .any(|name| matches!(name.as_str(), "edit" | "write"));
    ensure!(
        can_write != writes.is_empty(),
        "Editing requires write tools and exact writable paths"
    );
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    program: Vec<PathBuf>,
    models_file: PathBuf,
    allowed_models: Vec<String>,
    provider_digest: String,
    anvil_origin: Option<String>,
    allow_node_tests: bool,
}

struct Runtime {
    settings: Settings,
    provider: Value,
    key_file: Option<PathBuf>,
}

fn validate_endpoint(name: &str, base: &str, trusted: Option<&str>) -> Result<()> {
    let url = Url::parse(base).context("Invalid local endpoint")?;
    let (_, rest) = base.split_once("://").context("Expected explicit scheme")?;
    let authority = rest.split('/').next().context("Expected endpoint host")?;
    let host = url.host_str().context("Expected endpoint host")?;
    let local = matches!(host, "127.0.0.1" | "[::1]" | "localhost");
    ensure!(
        !authority.is_empty()
            && !authority.contains('@')
            && !authority.ends_with(':')
            && !base.contains(['\\', '?', '#'])
            && !base.chars().any(|c| c.is_control() || c.is_whitespace())
            && url.port() != Some(0)
            && (url.scheme() == "https" || local && url.scheme() == "http"),
        "Use loopback or a trusted HTTPS Anvil endpoint without embedded credentials"
    );
    if local {
        // Reject nonstandard numeric or percent-encoded spellings normalized by URL parsers.
        let raw_host = authority
            .rsplit_once(':')
            .filter(|(_, port)| port.bytes().all(|b| b.is_ascii_digit()))
            .map_or(authority, |(name, _)| name);
        ensure!(
            raw_host.eq_ignore_ascii_case(host),
            "Expected an explicit loopback host"
        );
    }
    if !local || trusted.is_some() {
        ensure!(
            name == "anvil"
                && trusted == Some(format!("{}://{}", url.scheme(), authority).as_str()),
            "Confirm the trusted Anvil HTTPS origin with --anvil-origin"
        );
        let host = host.trim_end_matches('.');
        ensure!(
            !BILLED
                .iter()
                .any(|(_, domain)| host == *domain || host.ends_with(&format!(".{domain}"))),
            "A hosted provider cannot serve as the Anvil origin"
        );
    }
    Ok(())
}

fn validate_provider(
    provider: &Value,
    name: &str,
    trusted: Option<&str>,
    owner: u32,
) -> Result<Option<PathBuf>> {
    ensure!(
        (1..=64).contains(&name.len())
            && name.as_bytes()[0].is_ascii_lowercase()
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b))
            && !BILLED.iter().any(|(billed, _)| name == *billed),
        "Select an explicitly named local provider"
    );
    ensure!(
        provider["api"] == "openai-completions"
            && provider
                .as_object()
                .is_some_and(|p| p.keys().all(|key| matches!(
                    key.as_str(),
                    "api" | "baseUrl" | "apiKey" | "models" | "authHeader" | "compat"
                )))
            && provider["models"]
                .as_array()
                .is_some_and(|models| models.iter().all(Value::is_object)),
        "Expected an OpenAI-compatible Pi provider with explicit models"
    );
    validate_endpoint(
        name,
        provider["baseUrl"].as_str().context("Missing endpoint")?,
        trusted,
    )?;
    if name != "anvil" && provider.get("apiKey").is_none() {
        return Ok(None);
    }
    let reference = provider["apiKey"]
        .as_str()
        .and_then(|key| key.strip_prefix("!/bin/cat "))
        .context("Expected an owner-only key file reference via !/bin/cat")?;
    ensure!(
        reference.starts_with('/')
            && reference
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_./-".contains(&b)),
        "Invalid key file reference"
    );
    let key = PathBuf::from(reference);
    refuse_links(&key)?;
    let info = fs::symlink_metadata(&key).context("Missing provider key file")?;
    ensure!(
        info.is_file() && info.uid() == owner && info.mode() & 0o077 == 0 && info.nlink() == 1,
        "The provider key must be an owner-only regular file"
    );
    Ok(Some(key))
}

fn selected(provider: &Value, id: &str) -> Result<Value> {
    ensure!(
        (1..=128).contains(&id.len())
            && id.as_bytes()[0].is_ascii_alphanumeric()
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.:/-".contains(&b)),
        "Expected a local provider/model"
    );
    let mut matches = provider["models"]
        .as_array()
        .context("Missing provider models")?
        .iter()
        .filter(|m| m["id"] == id);
    let model = matches.next().context("Missing configured model")?;
    ensure!(matches.next().is_none(), "Ambiguous model");
    ensure!(
        model
            .as_object()
            .is_some_and(|m| m.keys().all(|field| matches!(
                field.as_str(),
                "id" | "name"
                    | "api"
                    | "reasoning"
                    | "thinkingLevelMap"
                    | "input"
                    | "inputLimits"
                    | "cost"
                    | "contextWindow"
                    | "maxTokens"
                    | "compat"
            )))
            && model
                .get("api")
                .is_none_or(|api| api == "openai-completions"),
        "Unsupported model metadata or API override"
    );
    ensure!(
        model["reasoning"].is_boolean()
            && model.get("thinkingLevelMap").is_none_or(Value::is_object),
        "Invalid model reasoning metadata"
    );
    for field in ["contextWindow", "maxTokens"] {
        ensure!(
            model[field]
                .as_u64()
                .is_some_and(|n| (1..1 << 53).contains(&n)),
            "Expected a positive {field}"
        );
    }
    Ok(model.clone())
}

fn thinking(model: &Value) -> Vec<&'static str> {
    if model["reasoning"] == false {
        return vec!["off"];
    }
    ["high", "low", "max", "medium", "minimal", "off", "xhigh"]
        .into_iter()
        .filter(|level| {
            model
                .get("thinkingLevelMap")
                .is_none_or(|map| map[*level] == *level)
        })
        .collect()
}

fn pin(root: &Path, mut settings: Settings, initial: bool) -> Result<Runtime> {
    let owner = fs::metadata(private_dir(root)?)?.uid();
    ensure!(
        settings.models_file.is_absolute()
            && (1..=2).contains(&settings.program.len())
            && settings.program.iter().all(|p| p.is_absolute()
                && p.is_file()
                && p.metadata().is_ok_and(|m| m.mode() & 0o111 != 0)),
        "Invalid or missing pinned Pi installation"
    );
    refuse_links(&settings.models_file)?;
    let catalog = read_json(&settings.models_file)?;
    let name = settings
        .allowed_models
        .first()
        .and_then(|alias| alias.split_once('/'))
        .context("Expected an approved provider/model")?
        .0;
    let mut provider = catalog["providers"][name].clone();
    let key_file = validate_provider(&provider, name, settings.anvil_origin.as_deref(), owner)?;
    let mut models = BTreeMap::new();
    for alias in &settings.allowed_models {
        let (provider_name, id) = alias.split_once('/').context("Expected a provider/model")?;
        ensure!(
            provider_name == name && !models.contains_key(alias),
            "Choose distinct local models on one provider"
        );
        models.insert(alias, selected(&provider, id)?);
    }
    provider["models"] = serde_json::to_value(models)?;
    let fingerprint = digest(&serde_json::to_vec(&provider)?);
    if initial {
        settings.provider_digest = fingerprint;
    } else {
        ensure!(
            fingerprint == settings.provider_digest,
            "Local provider or model configuration changed"
        );
    }
    Ok(Runtime {
        settings,
        provider,
        key_file,
    })
}

fn load(root: &Path) -> Result<Runtime> {
    let file = root.join("runtime.json");
    ensure!(
        file.is_file(),
        "No local runtime configured. Run init first."
    );
    let saved = read_json(&file)?;
    ensure!(
        saved.get("anvil_origin").is_some(),
        "Invalid pinned runtime"
    );
    let settings = serde_json::from_value(saved)
        .ok()
        .context("Invalid pinned runtime. Check private settings.")?;
    pin(root, settings, false)
}

pub fn settings(root: &Path) -> Result<Value> {
    Ok(serde_json::to_value(load(root)?.settings)?)
}

pub fn capabilities(root: &Path) -> Result<Value> {
    let runtime = load(root)?;
    let mut catalog = json!({});
    for alias in &runtime.settings.allowed_models {
        let model = &runtime.provider["models"][alias];
        catalog[alias] =
            json!({"context_window":model["contextWindow"],"thinking":thinking(model)});
    }
    Ok(catalog)
}

pub fn endpoint(root: &Path, model: &str) -> Result<(String, String)> {
    let runtime = load(root)?;
    ensure!(
        runtime.provider["models"].get(model).is_some(),
        "Worker model is no longer approved"
    );
    let url = runtime.provider["baseUrl"]
        .as_str()
        .context("Missing endpoint")?;
    Ok((url.to_owned(), runtime.settings.provider_digest))
}

fn expanded(path: &str) -> Result<PathBuf> {
    let path = Path::new(path);
    Ok(if let Ok(relative) = path.strip_prefix("~") {
        std::env::home_dir()
            .context("Missing home directory")?
            .join(relative)
    } else {
        std::path::absolute(path)?
    })
}

fn program(candidate: PathBuf) -> Result<Vec<PathBuf>> {
    let pi = candidate.canonicalize().context("Cannot locate Pi")?;
    ensure!(
        pi.is_file() && pi.metadata()?.mode() & 0o111 != 0,
        "The configured Pi is not executable"
    );
    let mut header = Vec::new();
    File::open(&pi)?.take(128).read_to_end(&mut header)?;
    if !header.starts_with(b"#!") {
        return Ok(vec![pi]);
    }
    let first_line = header
        .split(|&byte| byte == b'\n')
        .next()
        .context("Missing Pi launcher")?;
    ensure!(
        first_line.windows(4).any(|word| word == b"node")
            && pi.file_name().is_some_and(|file| file == "cli.js")
            && pi.ancestors().any(|path| path
                .file_name()
                .is_some_and(|file| file == "pi-coding-agent")),
        "Use standalone Pi or the installed Pi Node package"
    );
    let node = which::which("node")
        .context("The Pi package needs Node on PATH")?
        .canonicalize()?;
    Ok(vec![node, pi])
}

pub fn configure(root: &Path, args: &Value) -> Result<Value> {
    ensure!(
        args["trust_local"] == true,
        "Confirm local-only routing with --trust-local before configuring Pi"
    );
    which::which("git").context("Install Git on PATH")?;
    let pi = match &args["pi"] {
        Value::Null => which::which("pi").context("Install Pi on PATH")?,
        Value::String(path) => expanded(path)?,
        _ => bail!("Expected a Pi executable path"),
    };
    let models_file = expanded(match &args["models_file"] {
        Value::Null => "~/.pi/agent/models.json",
        Value::String(path) => path,
        _ => bail!("Expected a models file path"),
    })?;
    let allowed_models = match &args["allow_model"] {
        Value::Null => vec!["anvil/llm.primary".to_string()],
        Value::Array(values) if values.is_empty() => vec!["anvil/llm.primary".to_string()],
        aliases => serde_json::from_value(aliases.clone())
            .ok()
            .context("Expected approved model aliases")?,
    };
    let settings = Settings {
        program: program(pi)?,
        models_file,
        allowed_models,
        provider_digest: String::new(),
        anvil_origin: serde_json::from_value(args["anvil_origin"].clone())
            .ok()
            .context("Invalid origin")?,
        allow_node_tests: match &args["allow_node_tests"] {
            Value::Null => false,
            flag => flag
                .as_bool()
                .context("Expected a boolean for allow_node_tests")?,
        },
    };
    let saved = serde_json::to_value(pin(root, settings, true)?.settings)?;
    isolation::probe()?;
    let path = root.join("runtime.json");
    if path.try_exists()? {
        ensure!(
            read_json(&path)? == saved,
            "Runtime already configured. Use a separate private registry for new settings."
        );
    } else {
        write_new(&path, &saved)?;
    }
    capabilities(root)
}

// Keep the controller and Pi extension at the same build revision, including after installation.
fn extension(directory: &Path) -> Result<PathBuf> {
    let path = private_dir(&directory.join("extension"))?;
    for (name, contents) in [
        (
            "worker.mjs",
            include_str!("../../plugin/extensions/worker.mjs"),
        ),
        (
            "coordination.js",
            include_str!("../../plugin/extensions/coordination.js"),
        ),
        ("package.json", r#"{"type":"module"}"#),
    ] {
        let mut file = tempfile::NamedTempFile::new_in(&path)?;
        file.write_all(contents.as_bytes())?;
        file.persist(path.join(name))?;
    }
    Ok(path.join("worker.mjs"))
}

pub fn launch(directory: &Path, profile: &Value) -> Result<Child> {
    check_scope(profile)?;
    let name = profile["name"].as_str().context("Missing worker name")?;
    profiles::worker_name(name)?;
    let root = directory
        .ancestors()
        .nth(3)
        .context("Expected a worker directory")?;
    let project = Path::new(
        profile["project"]
            .as_str()
            .context("Missing worker project")?,
    );
    ensure!(
        directory == profiles::directory(root, project, name)?,
        "Worker project mismatch"
    );
    let scope = profile["scope"]
        .as_str()
        .context("Missing workspace scope")?;
    let workspace = directory.join(scope);
    ensure!(
        scope.starts_with("work-")
            && !scope.contains('/')
            && workspace.is_dir()
            && profile["workspace"]
                .as_str()
                .is_some_and(|p| Path::new(p) == workspace),
        "Expected a private worker workspace"
    );
    private_dir(&workspace)?;
    let profile_path = directory.join("profile.json");
    ensure!(
        read_json(&profile_path)? == *profile,
        "Worker profile changed before dispatch"
    );

    let Runtime {
        settings,
        mut provider,
        key_file,
    } = load(root)?;
    let alias = profile["model"].as_str().context("Missing worker model")?;
    let provider_name = alias.split_once('/').context("Missing provider name")?.0;
    let mut model = provider["models"]
        .get(alias)
        .context("Worker model is outside the pinned runtime")?
        .clone();
    let level = profile["thinking"]
        .as_str()
        .context("Missing worker thinking level")?;
    let window = profile["context_window"]
        .as_u64()
        .context("Invalid worker context window")?;
    ensure!(
        thinking(&model).contains(&level),
        "Unsupported or remapped thinking level for this model"
    );
    ensure!(
        (32768
            ..=model["contextWindow"]
                .as_u64()
                .context("Missing context limit")?)
            .contains(&window),
        "Invalid worker context window"
    );
    model["contextWindow"] = json!(window);
    model["maxTokens"] = json!(
        model["maxTokens"]
            .as_u64()
            .context("Missing token limit")?
            .min(window / 2)
    );
    let model_id = model["id"].as_str().context("Missing model ID")?;
    provider["models"] = json!([model]);
    if provider.get("apiKey").is_none() {
        provider["apiKey"] = json!("local-only");
    }
    let agent = private_dir(&directory.join("agent"))?;
    atomic_json(
        &agent.join("models.json"),
        &json!({"providers":{(provider_name):provider}}),
    )?;
    let extension = extension(directory)?;
    let mut reads = vec![
        settings.program[0].clone(),
        directory.join("extension"),
        profile_path.clone(),
    ];
    if let Some(cli) = settings.program.get(1) {
        let package = cli
            .ancestors()
            .find(|path| {
                path.file_name()
                    .is_some_and(|name| name == "pi-coding-agent")
            })
            .context("Missing Pi package")?;
        reads.push(package.to_path_buf());
    }
    reads.extend(key_file);
    let mut pi = Command::new(&settings.program[0]);
    pi.args(&settings.program[1..])
        .arg("--agent-dir")
        .arg(&agent)
        .args([
            "--offline",
            "--mode",
            "rpc",
            "--no-session",
            "--name",
            name,
            "--provider",
            provider_name,
            "--model",
            model_id,
            "--models",
            alias,
            "--thinking",
            level,
            "--no-extensions",
            "--no-skills",
            "--no-mcp",
            "--no-themes",
            "--no-context-files",
            "--no-prompt-templates",
            "--no-approve",
            "--extension",
        ])
        .arg(&extension);
    let tools: Vec<String> = serde_json::from_value(profile["tools"].clone())?;
    if tools.is_empty() {
        pi.arg("--no-tools");
    } else {
        pi.arg("--tools").arg(tools.join(","));
    }
    let writable = profile["writable_paths"]
        .as_array()
        .is_some_and(|files| !files.is_empty());
    isolation::isolated(&pi, &workspace, writable, &reads, Some(&agent), true, &[])?
        .env("CODEX_BOARD_PROFILE", profile_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("Failed to start isolated Pi")
}
