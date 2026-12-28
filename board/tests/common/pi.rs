//! Offline JSONL stand-in. Runs under the real configured isolation policy.
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use anyhow::Result;
use codex_board::{files, runtime, workers};
use serde_json::json;

pub fn configure(root: &Path, prompt_handlers: &str, allow_node: bool) -> Result<PathBuf> {
    workers::set_test_executable(env!("CARGO_BIN_EXE_codex-board"))?;
    files::private_dir(root)?;
    let bundle = root.join("pi-coding-agent/dist/bundle");
    fs::create_dir_all(&bundle)?;
    let program = bundle.join("cli.js");
    fs::write(
        &program,
        FAKE_PI.replace("/* prompt handlers */", prompt_handlers),
    )?;
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700))?;
    let models = root.join("models.json");
    files::write_new(
        &models,
        &json!({"providers":{"fixture":{
            "api":"openai-completions", "baseUrl":"http://127.0.0.1:8888/v1",
            "models":[{"id":"fixture","reasoning":true,"contextWindow":262144,"maxTokens":8192}]
        }}}),
    )?;
    runtime::configure(
        root,
        &json!({
            "pi":program, "models_file":models, "trust_local":true, "allow_model":["fixture/fixture"],
            "allow_node_tests":allow_node
        }),
    )?;
    Ok(models)
}

const FAKE_PI: &str = r#"#!/usr/bin/env node
const fs = require("node:fs");
const { randomUUID } = require("node:crypto");
const { createInterface } = require("node:readline");
const profile = JSON.parse(fs.readFileSync(process.env.CODEX_BOARD_PROFILE));
const [provider, ...parts] = profile.model.split("/");
const model = {provider, id:parts.join("/"), contextWindow:profile.context_window, baseUrl:"http://127.0.0.1:8888/v1"};
let sessionId = randomUUID();
let sessionName = profile.name;
if (profile.prompt === "simulate-bad-model") model.id = "wrong-startup-model";
const emit = event => console.log(JSON.stringify(event));
const notify = message => emit({type:"extension_ui_request", method:"notify", message});
let count = 0;
let badStats = false;
function settle(content) {
  emit({type:"message_end", message:{role:"assistant", provider, model:model.id,
        stopReason:"stop", content:[{type:"text", text:content}]}});
  emit({type:"agent_settled"});
}
function ask(tool, args, id = randomUUID()) {
  emit({type:"extension_ui_request", method:"input", id:"ui-" + id,
        title:"BOARD " + JSON.stringify({id, tool, args})});
}
notify("Active tools " + profile.tools.join(","));
createInterface({input:process.stdin}).on("line", line => {
  const {id, type, message, value, name} = JSON.parse(line);
  const reply = data => emit({type:"response", id, command:type, success:true, data});
  switch (type) {
    case "get_state":
      return reply({model, sessionId, sessionName, messageCount:count,
                    isStreaming:false, isCompacting:false, thinkingLevel:profile.thinking,
                    pendingMessageCount:0});
    case "get_available_thinking_levels": return reply({levels:[profile.thinking]});
    case "get_session_stats":
      if (badStats) return reply(null);
      return reply({sessionId, contextUsage:{contextWindow:profile.context_window, tokens:100}});
    case "new_session":
      if (profile.prompt === "cancel-reset") return reply({cancelled:true});
      if (profile.prompt !== "repeat-session") sessionId = randomUUID();
      sessionName = undefined;
      count = profile.prompt === "uncleared-reset" ? 1 : 0;
      badStats = false;
      notify("Active tools " + profile.tools.join(","));
      return reply({cancelled:false});
    case "set_session_name":
      sessionName = name;
      return reply({});
    case "prompt":
      reply({disposition:"started"});
      count++;
      emit({type:"turn_start"});
      notify("HTTP 200 no-request-id");
      /* prompt handlers */
      if (message === "interrupt") process.exit(1);
      if (message === "bad-message") return emit({type:"message_end",message:null});
      if (message === "bad-stats") badStats = true;
      if (message === "partial") {
        if (profile.writable_paths.length) fs.writeFileSync(profile.writable_paths[0], "in progress");
        emit({type:"message_update", assistantMessageEvent:{type:"thinking_delta", delta:"synthetic thought"}});
        emit({type:"message_update", assistantMessageEvent:{type:"text_delta",delta:"unfinished"}});
        process.exit(1);
      }
      if (message === "ask") return ask("ask_codex", {question:"Continue?"}, "call-1");
      if (message === "drift") model.baseUrl = "http://127.0.0.1:8889/v1";
      if (message === "slow") return setTimeout(() => settle(message), 1500);
      return settle(message);
    case "extension_ui_response": return settle(value);
    case "steer": return reply({accepted:true});
    case "follow_up": return reply({queued:true});
    case "abort": return process.exit(0);
    default: return reply({});
  }
});
"#;
