//! Validation at the private Pi JSONL boundary. Errors never include event payloads.
use crate::{files, profiles};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

const THINKING_LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

fn route_matches(model: &Value, provider: &Value, id: &Value) -> bool {
    model
        .as_str()
        .and_then(|alias| alias.split_once('/'))
        .is_some_and(|(name, model_id)| provider == name && id == model_id)
}

pub(crate) fn validate_state(
    data: &Value,
    profile: &Value,
    expected_url: &str,
    session: Option<&str>,
) -> Result<String> {
    let model = &data["model"];
    ensure!(
        route_matches(&profile["model"], &model["provider"], &model["id"])
            && profile["thinking"].is_string()
            && data["thinkingLevel"] == profile["thinking"]
            && profile["context_window"].is_u64()
            && model["contextWindow"] == profile["context_window"]
            && model["baseUrl"] == expected_url,
        "Unexpected Pi endpoint, model, thinking level or context window"
    );
    ensure!(
        data["isStreaming"] == false
            && data["isCompacting"] == false
            && data["pendingMessageCount"] == 0,
        "Pi did not reach idle with an empty queue"
    );
    ensure!(
        profile["name"].is_string() && data["sessionName"] == profile["name"],
        "Unexpected Pi worker name"
    );
    ensure!(data["sessionFile"].is_null(), "Unexpected Pi session file");
    let id = data["sessionId"]
        .as_str()
        .context("Missing Pi session identifier")?;
    ensure!(
        (1..=128).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-')),
        "Invalid Pi session identifier"
    );
    if let Some(expected) = session {
        ensure!(id == expected, "Pi changed sessions during this assignment");
    } else {
        ensure!(
            data["messageCount"] == 0,
            "New Pi session already contains messages"
        );
    }
    Ok(id.to_owned())
}

pub(crate) fn validate_levels(data: &Value, profile: &Value) -> Result<()> {
    let levels = data["levels"]
        .as_array()
        .context("Invalid Pi thinking levels")?;
    let mut seen = BTreeSet::new();
    for level in levels {
        let level = level.as_str().context("Invalid Pi thinking level")?;
        ensure!(
            THINKING_LEVELS.contains(&level) && seen.insert(level),
            "Unsupported or duplicate Pi thinking level"
        );
    }
    ensure!(
        levels.contains(&profile["thinking"]),
        "Pi does not support the selected thinking level"
    );
    Ok(())
}

pub(crate) fn validate_stats(data: &Value, state: &Value) -> Result<Value> {
    let usage = &data["contextUsage"];
    ensure!(
        state["session_id"].is_string()
            && data["sessionId"] == state["session_id"]
            && usage["contextWindow"].is_u64()
            && usage["contextWindow"] == state["context_window"],
        "Pi session usage differs from configured context"
    );
    let tokens = &usage["tokens"];
    ensure!(
        tokens.is_null() || tokens.is_u64(),
        "Invalid Pi context token count"
    );
    Ok(tokens.clone())
}

pub(crate) fn workspace_hashes(
    directory: &Path,
    profile: &Value,
) -> Result<BTreeMap<String, String>> {
    let scope = profile["scope"]
        .as_str()
        .context("Invalid worker profile")?;
    let context = profiles::scope_files(&profile["context"])?;
    let writable = profiles::scope_files(&profile["writable_paths"])?;
    let mut hashes = BTreeMap::new();
    // snapshot rejects links, non-regular files and oversized workspaces.
    for (name, bytes) in files::snapshot(&directory.join(scope))? {
        ensure!(
            context.contains(&name) || writable.contains(&name),
            "Undeclared file in worker workspace"
        );
        hashes.insert(name, files::digest(&bytes));
    }
    for name in &context {
        if !writable.contains(name) {
            let expected = profile["source_hashes"][name]
                .as_str()
                .context("Missing staged file hash")?;
            ensure!(
                hashes.get(name).map(String::as_str) == Some(expected),
                "Staged read-only context changed"
            );
        }
    }
    Ok(hashes)
}

pub(crate) fn matching_inputs(
    directory: &Path,
    profile: &Value,
    expected: &Value,
) -> Result<Option<BTreeMap<String, String>>> {
    use std::os::unix::fs::MetadataExt;
    let hashes = workspace_hashes(directory, profile)?;
    if json!(hashes) != *expected {
        return Ok(None);
    }
    let workspace = directory.join(profile["scope"].as_str().context("Missing worker scope")?);
    let executables = profiles::scope_files(&profile["executables"])?;
    for path in hashes.keys() {
        let expected_mode = if executables.contains(path) {
            0o700
        } else {
            0o600
        };
        if workspace.join(path).symlink_metadata()?.mode() & 0o7777 != expected_mode {
            return Ok(None);
        }
    }
    Ok(Some(hashes))
}

pub(crate) fn changes(
    profile: &Value,
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
) -> Vec<String> {
    let mut changed = Vec::new();
    if let Some(names) = profile["writable_paths"].as_array() {
        for name in names.iter().filter_map(Value::as_str) {
            if before.get(name) != after.get(name) {
                changed.push(name.to_owned());
            }
        }
    }
    changed.sort();
    changed
}

pub(crate) fn question(event: &Value, profile: &Value) -> Result<Value> {
    ensure!(
        event["id"].as_str().is_some_and(|s| !s.is_empty()),
        "Missing UI request ID"
    );
    let title = event["title"]
        .as_str()
        .filter(|s| s.chars().count() <= 65536)
        .and_then(|s| s.strip_prefix("BOARD "))
        .context("Unexpected Pi question")?;
    let request: Value = serde_json::from_str(title).context("Invalid Pi question")?;
    let tool = request["tool"].as_str().context("Missing Pi tool")?;
    ensure!(
        request.as_object().is_some_and(|r| r.len() == 3)
            && request["id"]
                .as_str()
                .is_some_and(|id| (1..=256).contains(&id.chars().count()))
            && request["args"].is_object()
            && matches!(
                tool,
                "board_post"
                    | "board_inbox"
                    | "anvil_packet"
                    | "run_checks"
                    | "extra_test"
                    | "ask_codex"
            )
            && profile["tools"]
                .as_array()
                .is_some_and(|tools| tools.contains(&request["tool"])),
        "Invalid or ungranted Pi request"
    );
    let text = if tool == "ask_codex" {
        request["args"]["question"]
            .as_str()
            .context("Invalid worker question")?
    } else {
        tool
    };
    ensure!(
        !text.trim().is_empty() && text.chars().count() <= 600,
        "Invalid worker question"
    );
    Ok(
        json!({"id":files::id(),"tool":tool,"text":text,"request_id":request["id"],"arguments":request["args"]}),
    )
}

pub(crate) fn notification(message: &str, state: &mut Value) -> Result<()> {
    let (code, request) = message
        .strip_prefix("HTTP ")
        .and_then(|s| s.split_once(' '))
        .context("Invalid router notification")?;
    ensure!(
        code.len() == 3
            && code.bytes().all(|b| b.is_ascii_digit())
            && (request == "no-request-id"
                || request
                    .strip_prefix("req_")
                    .is_some_and(|hex| hex.len() == 32
                        && hex
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))),
        "Invalid router notification"
    );
    if code != "200" {
        state["http_errors"]
            .as_array_mut()
            .context("Invalid worker state")?
            .push(json!(code.parse::<u16>()?));
        return Ok(());
    }
    if state["model"]
        .as_str()
        .is_some_and(|alias| alias.starts_with("anvil/"))
    {
        ensure!(
            request != "no-request-id",
            "Missing successful local router response ID"
        );
        state["requests"]
            .as_array_mut()
            .context("Invalid worker state")?
            .push(json!(request));
    }
    let responses = state["http_responses"]
        .as_u64()
        .context("Invalid worker state")?;
    state["http_responses"] = json!(responses + 1);
    Ok(())
}

pub(crate) fn model_event(event: &Value, state: &mut Value, partial: &mut String) -> Result<()> {
    match event["type"].as_str() {
        Some("turn_start") => {
            let turns = state["model_turns"]
                .as_u64()
                .context("Invalid worker state")?;
            ensure!(turns < 32, "Pi exceeded 32 model turns");
            state["model_turns"] = json!(turns + 1);
        }
        Some("tool_execution_start" | "tool_execution_end") => {
            let tool = &event["toolName"];
            ensure!(
                state["active_tools"]
                    .as_array()
                    .is_some_and(|tools| tools.contains(tool)),
                "Pi selected an ungranted tool"
            );
            let calls = state["tool_calls"]
                .as_array_mut()
                .context("Invalid worker state")?;
            ensure!(calls.len() < 64, "Pi tool budget exceeded");
            if event["type"] == "tool_execution_end" {
                let failed = event
                    .get("isError")
                    .unwrap_or(&Value::Bool(false))
                    .as_bool()
                    .context("Invalid Pi tool event")?;
                calls.push(json!({"name":tool, "failed":failed}));
            }
        }
        Some("message_update") => {
            let update = &event["assistantMessageEvent"];
            ensure!(update["type"].is_string(), "Invalid Pi message update");
            if update["type"] == "text_delta" {
                partial.push_str(
                    update["delta"]
                        .as_str()
                        .context("Invalid Pi message update")?,
                );
                if partial.len() > 65536
                    && let Some((start, _)) = partial.char_indices().rev().nth(65535)
                {
                    partial.drain(..start);
                }
            }
        }
        Some("message_end") => {
            let message = &event["message"];
            if message["role"].as_str().context("Invalid Pi message")? != "assistant" {
                return Ok(());
            }
            ensure!(
                route_matches(&state["model"], &message["provider"], &message["model"]),
                "Assistant response used an unexpected route"
            );
            let previous = state["result"].take();
            if previous.as_str().is_some_and(|s| !s.is_empty()) {
                state["previous_results"]
                    .as_array_mut()
                    .context("Invalid worker state")?
                    .push(previous);
            }
            let reason = message["stopReason"]
                .as_str()
                .context("Invalid Pi message stop reason")?;
            state["stop_reason"] = json!(reason);
            if reason == "stop" {
                let mut texts = Vec::new();
                for item in message["content"]
                    .as_array()
                    .context("Invalid Pi message content")?
                {
                    if item["type"].as_str().context("Invalid Pi content type")? == "text" {
                        texts.push(
                            item["text"]
                                .as_str()
                                .context("Invalid Pi message content")?,
                        );
                    }
                }
                state["result"] = json!(texts.join("\n").trim());
            }
        }
        _ => (),
    }
    Ok(())
}
