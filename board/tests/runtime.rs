use anyhow::Result;
use codex_board::{files, isolation, profiles, runtime};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::Command,
};

#[test]
fn native_boundaries_and_clean_environment() -> Result<()> {
    isolation::probe()?;
    let temporary = tempfile::tempdir()?;
    let root = temporary.path().canonicalize()?;
    let work = files::private_dir(&root.join("work"))?;
    let scratch = files::private_dir(&root.join("scratch"))?;
    let state = files::private_dir(&root.join("state"))?;
    let mut fixture = Command::new("/usr/bin/env");
    fixture.env("AMBIENT_TEST_SETTING", "blocked");
    let result = isolation::isolated(&fixture, &work, false, &[], None, false, &[])?.output()?;
    assert!(result.status.success());
    let values = String::from_utf8(result.stdout)?;
    assert!(!values.contains("AMBIENT_TEST_SETTING"));
    assert!(values.lines().any(|entry| entry == "HOME=/tmp"));
    for (write, network, temp) in [
        (true, false, Some(scratch.as_path())),
        (false, true, Some(scratch.as_path())),
        (false, false, None),
    ] {
        assert!(
            isolation::isolated(
                &fixture,
                &work,
                write,
                &[],
                temp,
                network,
                std::slice::from_ref(&state)
            )
            .is_err()
        );
    }
    let mut check = Command::new("/usr/bin/env");
    check
        .args([
            "node",
            "-e",
            r#"const fs = require('node:fs');
        fs.writeFileSync(process.argv[1],"output");
        try { fs.writeFileSync("denied","no"); process.exit(1); } catch {}"#,
        ])
        .arg(state.join("proof"));
    let output = isolation::isolated(
        &check,
        &work,
        false,
        &[],
        Some(&scratch),
        false,
        std::slice::from_ref(&state),
    )?
    .output()?;
    assert!(output.status.success(), "{:?}", output.status);
    assert_eq!(fs::read(state.join("proof"))?, b"output");
    assert!(!work.join("denied").exists());
    Ok(())
}

// This stand-in imports the packaged extension and reports only synthetic launch metadata.
const FIXTURE: &str = r#"#!/usr/bin/env node
const fs = require("node:fs");
const get = flag => process.argv[process.argv.indexOf(flag) + 1];
const profile = JSON.parse(fs.readFileSync(process.env.CODEX_BOARD_PROFILE));
const catalog = JSON.parse(fs.readFileSync(get("--agent-dir") + "/models.json"));
import(require("node:url").pathToFileURL(get("--extension"))).then(module => {
  if (typeof module.default !== "function" || !process.argv.includes("--offline")) process.exit(1);
  console.log(JSON.stringify({ name:profile.name, work:process.cwd(), model:get("--model"),
      tools:get("--tools"), models:catalog.providers.local.models }));
});
"#;

fn fixture(root: &Path) -> Result<(Value, Value)> {
    let cli = root.join("pi-coding-agent/dist/bundle/cli.js");
    fs::create_dir_all(cli.parent().unwrap())?;
    fs::write(&cli, FIXTURE)?;
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o700))?;
    let file = root.join("models.json");
    let provider = json!({"api":"openai-completions","baseUrl":"http://127.0.0.1:8888/v1","models":[
        {"id":"z","reasoning":true,"contextWindow":262144,"maxTokens":65536,
         "thinkingLevelMap":{"medium":"medium","low":"low","high":"medium"}},
        {"id":"a/other","reasoning":false,"contextWindow":65536,"maxTokens":4096}
    ]});
    files::write_new(&file, &json!({"providers":{"local":provider}}))?;
    Ok((
        json!({"pi":cli,"models_file":file,"trust_local":true,"allow_model":["local/z","local/a/other"]}),
        provider,
    ))
}

#[test]
fn pinned_local_catalog_and_drift() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = files::private_dir(&temp.path().canonicalize()?.join("registry"))?;
    let (mut args, mut provider) = fixture(&root)?;
    args["trust_local"] = json!(false);
    assert!(runtime::configure(&root, &args).is_err());
    assert!(!root.join("runtime.json").exists());
    args["trust_local"] = json!(true);
    let catalog = runtime::configure(&root, &args)?;
    assert_eq!(catalog, runtime::configure(&root, &args)?);
    assert_eq!(catalog["local/z"]["thinking"], json!(["low", "medium"]));
    assert_eq!(catalog["local/a/other"]["thinking"], json!(["off"]));
    assert_eq!(runtime::endpoint(&root, "local/z")?.0, provider["baseUrl"]);
    assert!(runtime::endpoint(&root, "local/other").is_err());
    let valid = runtime::settings(&root)?;
    assert_eq!(valid["allow_node_tests"], false);
    assert_eq!(valid["provider_digest"].as_str().unwrap().len(), 64);
    assert!(!valid.to_string().contains("apiKey"));
    args["allow_node_tests"] = json!(true);
    assert!(runtime::configure(&root, &args).is_err());
    for (field, value) in [
        ("program", json!([])),
        ("allow_node_tests", json!("yes")),
        ("allowed_models", json!([])),
        ("other", json!(true)),
    ] {
        let mut invalid = valid.clone();
        invalid[field] = value;
        files::atomic_json(&root.join("runtime.json"), &invalid)?;
        assert!(runtime::capabilities(&root).is_err(), "{field}");
    }
    files::atomic_json(&root.join("runtime.json"), &valid)?;
    let file = root.join("models.json");
    provider["models"][0]["contextWindow"] = json!(300000);
    files::atomic_json(&file, &json!({"providers":{"local":provider}}))?;
    assert!(runtime::capabilities(&root).is_err());
    provider["models"][0]["contextWindow"] = json!(262144);
    provider["baseUrl"] = json!("http://localhost:8889/v1");
    files::atomic_json(&file, &json!({"providers":{"local":provider}}))?;
    assert!(runtime::endpoint(&root, "local/z").is_err());
    Ok(())
}

#[test]
fn consent_endpoint_policy_and_key_reference() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = files::private_dir(&temp.path().canonicalize()?.join("registry"))?;
    let (mut args, mut provider) = fixture(&root)?;
    let file = root.join("models.json");
    let configure = |args: &Value, name: &str, provider: &Value| -> Result<Value> {
        files::atomic_json(&file, &json!({"providers":{(name):provider}}))?;
        runtime::configure(&root, args)
    };
    for url in [
        "https://example.org/v1",
        "http://localhost:99999",
        "http://localhost:0",
        "http://127.1",
        "file:///tmp/x",
        "http://@localhost",
        "https://user@localhost",
        "http://localhost?foo",
        "http://localhost/#frag",
    ] {
        provider["baseUrl"] = json!(url);
        assert!(configure(&args, "local", &provider).is_err(), "{url}");
    }
    provider["baseUrl"] = json!("http://[::1]:8888/v1");
    for name in ["anthropic", "openrouter", "openai", "anvil"] {
        let mut forbidden = args.clone();
        forbidden["allow_model"] = json!([format!("{name}/z")]);
        assert!(configure(&forbidden, name, &provider).is_err());
    }
    for entry in ["ambient", "!echo ignored"] {
        provider["apiKey"] = json!(entry);
        assert!(configure(&args, "local", &provider).is_err());
    }
    let reference = root.join("private");
    fs::write(&reference, b"fixture")?;
    fs::set_permissions(&reference, fs::Permissions::from_mode(0o600))?;
    provider["apiKey"] = json!(format!("!/bin/cat {}", reference.display()));
    args["allow_model"] = json!(["anvil/z"]);
    for origin in [
        "https://api.openai.com",
        "https://openrouter.ai",
        "https://X.AI.",
        "http://router.example.invalid",
    ] {
        provider["baseUrl"] = json!(format!("{origin}/v1"));
        args["anvil_origin"] = json!(origin);
        assert!(configure(&args, "anvil", &provider).is_err());
    }
    provider["baseUrl"] = json!("https://router.example.invalid/v1");
    args["anvil_origin"] = json!("https://router.example.invalid:443");
    assert!(configure(&args, "anvil", &provider).is_err());
    args["anvil_origin"] = json!("https://router.example.invalid");
    args["allow_node_tests"] = json!(true);
    configure(&args, "anvil", &provider)?;
    assert_eq!(runtime::settings(&root)?["allow_node_tests"], true);
    fs::set_permissions(&reference, fs::Permissions::from_mode(0o644))?;
    assert!(runtime::capabilities(&root).is_err());
    Ok(())
}

#[test]
fn invalid_models_and_executable_fail_before_install() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = files::private_dir(&temp.path().canonicalize()?.join("registry"))?;
    let (mut args, provider) = fixture(&root)?;
    for aliases in [
        json!(["local/z", "local/z"]),
        json!(["local/missing"]),
        json!(["local/z", "other/a"]),
    ] {
        let mut invalid = args.clone();
        invalid["allow_model"] = aliases;
        assert!(runtime::configure(&root, &invalid).is_err());
    }
    let file = root.join("models.json");
    for (field, value) in [
        ("baseUrl", json!("https://example.org")),
        ("maxTokens", json!(-1)),
        ("api", json!("unsupported")),
        ("reasoning", json!(1)),
        ("id", json!("a/other")),
    ] {
        let mut invalid = provider.clone();
        invalid["models"][0][field] = value;
        files::atomic_json(&file, &json!({"providers":{"local":invalid}}))?;
        assert!(runtime::configure(&root, &args).is_err());
    }
    files::atomic_json(&file, &json!({"providers":{"local":provider}}))?;
    args["pi"] = json!(root.join("missing"));
    assert!(runtime::configure(&root, &args).is_err());
    assert!(!root.join("runtime.json").exists());
    Ok(())
}

#[test]
fn roles_and_scoped_launch() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let project = temp.path().canonicalize()?;
    let root = files::private_dir(&project.join("registry"))?;
    let (args, _) = fixture(&root)?;
    runtime::configure(&root, &args)?;
    let role = json!({"name":"writer","role":"Write the assigned files","context_window":65536});
    assert_eq!(profiles::define(&root, &role)?["model"], "local/z");
    assert!(profiles::define(&root, &role).is_err());
    for (key, value) in [
        ("idle_seconds", json!(0)),
        ("context_window", json!(32767)),
        ("context_window", json!(262145)),
        ("model", json!("other/z")),
        ("thinking", json!("high")),
        ("tools", json!("bash")),
        ("tools", json!(["read", "read"])),
        ("prompt", json!("p".repeat(16001))),
    ] {
        let mut invalid = json!({"name":"writer"});
        invalid[key] = value;
        assert!(profiles::bind(&root, &project, &invalid).is_err(), "{key}");
    }
    for (name, tools) in [
        ("reviewer", "write"),
        ("reviewer", "board_post"),
        ("researcher", "run_checks"),
        ("implementer", "extra_test"),
    ] {
        assert!(profiles::bind(&root, &project, &json!({"name":name,"tools":tools})).is_err());
    }
    let profile = profiles::bind(
        &root,
        &project,
        &json!({"name":"writer","write":["new.txt"]}),
    )?;
    assert_eq!(
        profile["tools"],
        json!(["ask_codex", "edit", "read", "write"])
    );
    let directory = profiles::directory(&root, &project, "writer")?;
    let output = runtime::launch(&directory, &profile)?.wait_with_output()?;
    assert!(output.status.success(), "{:?}", output.status);
    let observed: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(observed["tools"], "ask_codex,edit,read,write");
    assert_eq!(observed["work"], profile["workspace"]);
    assert_eq!(observed["models"].as_array().unwrap().len(), 1);
    assert_eq!(observed["models"][0]["id"], "z");
    assert_eq!(observed["models"][0]["contextWindow"], 65536);
    assert_eq!(observed["models"][0]["maxTokens"], 32768);
    let mut changed = profile.clone();
    changed["tools"] = json!(["bash"]);
    assert!(runtime::launch(&directory, &changed).is_err());
    files::atomic_json(&directory.join("profile.json"), &changed)?;
    assert!(runtime::launch(&directory, &profile).is_err());
    Ok(())
}

#[test]
fn private_scopes_and_exact_committed_bytes() -> Result<()> {
    for path in [
        "../x",
        "x/.env",
        ".git/config",
        ".pi/x",
        ".env.local",
        "private.KEY",
        "private.PEM",
        "/etc/hosts",
        "a\\b",
        "a\nb",
        ".anvil-rs/x",
        "x//y",
        "x/.ssh/file",
    ] {
        assert!(profiles::scope_files(&json!([path])).is_err());
    }
    assert!(profiles::scope_files(&json!(["x", "x"])).is_err());
    for name in ["", "..", "/worker", "_invalid", "a/b"] {
        assert!(profiles::worker_name(name).is_err());
    }
    let temp = tempfile::tempdir()?;
    let base = temp.path().canonicalize()?;
    let root = files::private_dir(&base.join("registry"))?;
    let project = files::private_dir(&base.join("one/repo"))?;
    let other = files::private_dir(&base.join("two/repo"))?;
    let (args, _) = fixture(&root)?;
    runtime::configure(&root, &args)?;
    let git = |args: &[&str]| -> Result<()> {
        let output = files::clean_command("git")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .current_dir(&project)
            .args(args)
            .output()?;
        assert!(output.status.success(), "git {:?} failed", args.first());
        Ok(())
    };
    git(&["init", "--quiet"])?;
    let bytes = b"\0\xffexact\n\n";
    let source = project.join("file.bin");
    fs::write(&source, bytes)?;
    fs::set_permissions(&source, fs::Permissions::from_mode(0o700))?;
    symlink("file.bin", project.join("link"))?;
    git(&["add", "file.bin", "link"])?;
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=check@example.invalid",
        "commit",
        "-qm",
        "Initial",
    ])?;
    fs::write(&source, b"dirty")?;
    let mut options =
        json!({"name":"implementer","context":["file.bin"],"write":["file.bin","new.txt"]});
    let first = profiles::bind(&root, &project, &options)?;
    let workspace = Path::new(first["workspace"].as_str().unwrap());
    assert_eq!(fs::read(workspace.join("file.bin"))?, bytes);
    assert_eq!(
        workspace.join("file.bin").metadata()?.permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(first["source_hashes"]["file.bin"], files::digest(bytes));
    assert_eq!(
        first["commit"],
        files::git(&project, &["rev-parse", "HEAD"])?
    );
    let denied = json!({"name":"implementer","fresh":true,"write":["file.bin"]});
    assert!(profiles::bind(&root, &project, &denied).is_err());
    fs::remove_file(&source)?;
    assert!(profiles::bind(&root, &project, &denied).is_err());
    for file in ["link", "missing"] {
        assert!(
            profiles::bind(
                &root,
                &project,
                &json!({"name":"reviewer","context":[file]})
            )
            .is_err()
        );
    }
    fs::write(workspace.join("new.txt"), "kept")?;
    assert_eq!(profiles::bind(&root, &project, &options)?, first);
    let owner = files::private_lock(&workspace.parent().unwrap().join("owner"))?;
    owner.lock()?;
    options["fresh"] = json!(true);
    assert!(profiles::bind(&root, &project, &options).is_err());
    drop(owner);
    let fresh = profiles::bind(&root, &project, &options)?;
    assert_ne!(fresh["workspace"], first["workspace"]);
    assert_eq!(fs::read(workspace.join("new.txt"))?, b"kept");
    let other_binding =
        profiles::bind(&root, &other, &json!({"name":"implementer","tools":"none"}))?;
    assert_eq!(other_binding["tools"], json!([]));
    let other_work = Path::new(other_binding["workspace"].as_str().unwrap());
    assert_ne!(workspace.parent(), other_work.parent());
    assert!(!other_work.join("file.bin").exists());
    Ok(())
}

#[test]
fn explicit_grants_and_model_limits_are_binding() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let project = temp.path().canonicalize()?;
    let root = files::private_dir(&project.join("registry"))?;
    let (args, _) = fixture(&root)?;
    runtime::configure(&root, &args)?;
    let role = profiles::define(
        &root,
        &json!({
            "name":"reader", "role":"Read staged context", "tools":"read,ask_codex",
            "model":"local/a/other"
        }),
    )?;
    assert_eq!(role["thinking"], "off");
    assert_eq!(role["context_window"], 65536);
    assert!(
        profiles::bind(
            &root,
            &project,
            &json!({"name":"reader","tools":"write","write":["draft"]})
        )
        .is_err()
    );
    let profile = profiles::bind(&root, &project, &json!({"name":"reader","tools":"read"}))?;
    assert_eq!(profile["tools"], json!(["read"]));
    for (key, invalid) in [
        ("thinking", json!("low")),
        ("context_window", json!(131072)),
    ] {
        let mut args = json!({"name":"reviewer","model":"local/a/other"});
        args[key] = invalid;
        assert!(profiles::bind(&root, &project, &args).is_err());
    }
    Ok(())
}
