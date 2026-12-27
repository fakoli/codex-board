//! Install a local marketplace from the running executable and its embedded assets.
use crate::files::{
    clean_command, private_dir, private_lock, read_json, refuse_links, run_bounded, write_new,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

const NAME: &str = "codex-board";
const SELECTOR: &str = "codex-board@codex-board";
const BINARY: &str = "bin/codex-board";
const MARKETPLACE: &str = ".agents/plugins/marketplace.json";
const OWNER: &str = ".owner.json";

macro_rules! assets {
    ($($name:literal),+ $(,)?) => {
        &[$(($name, include_bytes!(concat!("../../plugin/", $name)) as &[u8])),+]
    };
}

const PLUGIN: &[(&str, &[u8])] = assets![
    ".codex-plugin/plugin.json",
    "skills/codex-board/SKILL.md",
    "skills/codex-board/agents/openai.yaml",
    "extensions/coordination.js",
    "extensions/worker.mjs",
    "package.json",
    "LICENSE",
    "NOTICE",
];

fn stage(directory: &Path, owner: &Value) -> Result<()> {
    private_dir(directory)?;
    write_new(&directory.join(OWNER), owner)?;
    let write = |path: PathBuf, contents: &[u8]| -> Result<()> {
        private_dir(path.parent().context("Missing package directory")?)?;
        fs::write(path, contents)?;
        Ok(())
    };
    write(
        directory.join(MARKETPLACE),
        include_bytes!("../../.agents/plugins/marketplace.json"),
    )?;
    let plugin = directory.join("plugin");
    for (name, bytes) in PLUGIN {
        write(plugin.join(name), bytes)?;
    }
    let binary = plugin.join(BINARY);
    private_dir(&plugin.join("bin"))?;
    fs::copy(env::current_exe()?, &binary)?;
    fs::set_permissions(binary, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

// Only replace or remove an owned package. Never follow symlinks or sweep in user files.
fn check_contents(directory: &Path, allowed: &[PathBuf]) -> Result<()> {
    for item in fs::read_dir(directory)? {
        let item = item?;
        let path = item.path();
        let kind = item.file_type()?;
        if kind.is_dir()
            && allowed
                .iter()
                .any(|file| file != &path && file.starts_with(&path))
        {
            check_contents(&path, allowed)?;
        } else {
            ensure!(
                kind.is_file() && allowed.contains(&path),
                "Unexpected file in Codex Board package"
            );
        }
    }
    Ok(())
}

fn package_files(plugin: &Path) -> Vec<PathBuf> {
    PLUGIN
        .iter()
        .map(|(name, _)| plugin.join(name))
        .chain([plugin.join(BINARY)])
        .collect()
}

fn manage(root: &Path, installing: bool) -> Result<Value> {
    let root = private_dir(root)?;
    let lock = private_lock(&root.join("install.lock"))?;
    lock.try_lock().context("Another installation is active")?;
    let source = root.join("distribution");
    refuse_links(&source)?;
    let source_name = source
        .to_str()
        .context("Expected UTF-8 installation path")?;
    let home = env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|path| PathBuf::from(path).join(".codex")))
        .context("Set HOME or CODEX_HOME")?;
    ensure!(home.is_absolute(), "Use an absolute Codex home");
    let home_name = home.to_str().context("Expected UTF-8 Codex home")?;
    let cache = home.join("plugins/cache/codex-board/codex-board");
    refuse_links(&cache)?;
    if installing && !home.try_exists()? {
        private_dir(&home)?;
    }
    let codex = |args: &[&str]| -> Result<Value> {
        let mut cmd = clean_command("codex");
        if let Some(value) = env::var_os("CODEX_HOME") {
            cmd.env("CODEX_HOME", value);
        }
        let output = run_bounded(
            cmd.current_dir(&root)
                .arg("plugin")
                .args(args)
                .arg("--json"),
            None,
            Duration::from_secs(30),
            4 * 1024 * 1024,
        )
        .context("Cannot run Codex CLI")?;
        ensure!(output.status.success(), "Codex plugin {} failed", args[0]);
        serde_json::from_slice(&output.stdout).context("Invalid Codex plugin response")
    };
    let listing = codex(&["marketplace", "list"])?;
    let mut registered = false;
    for entry in listing["marketplaces"]
        .as_array()
        .context("Missing Codex marketplace list")?
    {
        if entry["name"] == NAME {
            ensure!(
                !registered
                    && entry["root"] == source_name
                    && entry["marketplaceSource"]["sourceType"] == "local"
                    && entry["marketplaceSource"]["source"] == source_name,
                "A different Codex Board marketplace is registered"
            );
            registered = true;
        }
    }
    let owner = json!({"codex_home":home_name,"distribution":source_name});
    let managed = source.try_exists()?;
    if managed {
        private_dir(&source)?;
        ensure!(
            read_json(&source.join(OWNER))? == owner,
            "Distribution belongs to another installation"
        );
        let mut allowed = package_files(&source.join("plugin"));
        allowed.extend([source.join(OWNER), source.join(MARKETPLACE)]);
        check_contents(&source, &allowed)?;
    }
    let plugin = cache.join(env!("CARGO_PKG_VERSION"));
    if cache.try_exists()? {
        ensure!(managed && registered, "Unmanaged Codex Board cache");
        // Validate the registered distribution's version, which can differ
        // from this binary during an upgrade or rollback.
        let manifest = ".codex-plugin/plugin.json";
        let installed = read_json(&source.join("plugin").join(manifest))?;
        let version = installed["version"]
            .as_str()
            .context("Missing plugin version")?;
        ensure!(
            installed["name"] == NAME && Path::new(version).file_name() == Some(version.as_ref()),
            "Unexpected plugin identity"
        );
        let previous = cache.join(version);
        check_contents(&cache, &package_files(&previous))?;
        ensure!(
            read_json(&previous.join(manifest))? == installed,
            "Installed and registered plugin versions differ"
        );
    }
    ensure!(managed || !registered, "Unmanaged Codex Board marketplace");
    if !installing {
        if registered {
            codex(&["remove", SELECTOR])?;
            codex(&["marketplace", "remove", NAME])?;
        }
        if managed {
            fs::remove_dir_all(&source)?;
        }
        return Ok(json!({"installed":false, "distribution":source}));
    }

    let staging = tempfile::tempdir_in(&root)?;
    let new = staging.path().join("new");
    let previous = staging.path().join("previous");
    stage(&new, &owner)?;
    if managed {
        fs::rename(&source, &previous)?;
    }
    if let Err(error) = fs::rename(new, &source) {
        if managed {
            fs::rename(previous, &source)?;
        }
        return Err(error.into());
    }
    if !registered {
        let added = codex(&["marketplace", "add", source_name])?;
        ensure!(
            added["installedRoot"] == source_name && added["marketplaceName"] == NAME,
            "Codex registered another marketplace"
        );
    }
    let result = codex(&["add", SELECTOR])?;
    let binary = plugin.join(BINARY);
    ensure!(
        result["pluginId"] == SELECTOR
            && result["installedPath"] == json!(plugin)
            && binary.is_file()
            && binary.metadata()?.permissions().mode() & 0o100 != 0,
        "Codex did not install the expected executable"
    );
    Ok(json!({"installed":true, "distribution":source, "plugin":plugin, "binary":binary}))
}

pub fn install(root: &Path) -> Result<Value> {
    manage(root, true)
}

pub fn uninstall(root: &Path) -> Result<Value> {
    manage(root, false)
}
