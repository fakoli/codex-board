use anyhow::{Context, Result, ensure};
use codex_board::files::{git, refuse_links, relative};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

const PLUGIN: &[&str] = &[
    "plugin/.codex-plugin/plugin.json",
    "plugin/LICENSE",
    "plugin/NOTICE",
    "plugin/extensions/coordination.js",
    "plugin/extensions/worker.mjs",
    "plugin/package.json",
    "plugin/skills/codex-board/SKILL.md",
    "plugin/skills/codex-board/agents/openai.yaml",
];
const WEB: &[&str] = &[
    "board/web/index.html",
    "board/web/viewer.css",
    "board/web/viewer.js",
];
const SITE: &[&str] = &["site/index.html", "site/board.css", "site/example.js"];
const IGNORED: &[&str] = &[
    ".env",
    ".env.local",
    "private.pem",
    "private.key",
    ".anvil/state.json",
    ".anvil-rs/state.json",
    ".pi/config",
    ".codex/config",
    ".codex-board/state",
    "data.sqlite",
    "data.sqlite-wal",
    "events.jsonl",
    "worker.log",
    "state.anvil.json",
    "node_modules/pkg/index.js",
    "dist/app.js",
    "build/out.o",
    "board/target/debug/bin",
];
const REQUIRED: &[&str] = &[
    ".gitignore",
    ".codex-plugin/plugin.json",
    ".agents/plugins/marketplace.json",
    ".agents/plugins/manifest.test.mjs",
    ".github/workflows/checks.yml",
    "README.md",
    "LICENSE",
    "board/Cargo.toml",
    "board/Cargo.lock",
    "docs/guide.test.mjs",
    "tests/worker.test.mjs",
    "tests/site.test.mjs",
];

fn public_path(path: &str) -> Result<()> {
    relative(path)?;
    if REQUIRED.contains(&path)
        || PLUGIN.contains(&path)
        || WEB.contains(&path)
        || SITE.contains(&path)
    {
        return Ok(());
    }
    ensure!(
        !path.split('/').any(|item| item.starts_with('.')),
        "hidden path in public sources"
    );
    ensure!(
        matches!(path, "AGENTS.md" | "CONTRIBUTING.md" | "SECURITY.md")
            || (path.starts_with("board/src/") || path.starts_with("board/tests/"))
                && path.ends_with(".rs")
            || path.starts_with("docs/") && path.ends_with(".md")
            || path.starts_with("tests/") && path.ends_with(".test.mjs"),
        "unexpected file in public sources"
    );
    Ok(())
}

fn check_text(path: &str, text: &str) -> Result<()> {
    ensure!(!text.contains('\0'), "binary file: {path}");
    let key_header = text
        .lines()
        .any(|line| line.starts_with("-----BEGIN ") && line.ends_with("PRIVATE KEY-----"));
    let key_assignment = text.lines().any(|line| {
        let line = line.trim().trim_start_matches("export ");
        line.split_once('=').is_some_and(|(key, value)| {
            let key = key.trim();
            key.bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                && (key == "API_KEY" || key.ends_with("_API_KEY"))
                && !value.trim().is_empty()
        })
    });
    ensure!(
        !key_header && !key_assignment,
        "private configuration in {path}"
    );
    if path.starts_with("board/src/")
        || path.starts_with("plugin/extensions/")
        || path == "plugin/package.json"
    {
        let lower = text.to_ascii_lowercase();
        ensure!(
            !lower.contains("python") && !lower.contains("pypy"),
            "unexpected runtime in {path}"
        );
    }
    Ok(())
}

fn archived_files(root: &Path) -> Result<BTreeSet<String>> {
    let mut files = BTreeSet::new();
    let mut pending = vec![root.to_owned()];
    while let Some(folder) = pending.pop() {
        for entry in fs::read_dir(folder)? {
            let entry = entry?;
            let path = entry.path();
            let name = path
                .strip_prefix(root)?
                .to_str()
                .context("non-UTF-8 path")?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                if !matches!(name, "board/target" | "target") {
                    pending.push(path);
                }
            } else {
                ensure!(kind.is_file(), "non-regular entry in source archive");
                files.insert(name.to_owned());
            }
        }
    }
    Ok(files)
}

fn check_payload(repo: &Path) -> Result<()> {
    let mut tracked = BTreeSet::new();
    if repo.join(".git").try_exists()? {
        let raw = git(repo, &["ls-files", "-z", "--stage"])?;
        for entry in raw.split_terminator('\0') {
            let (meta, path) = entry.split_once('\t').context("tracked entry separator")?;
            let mut fields = meta.split_whitespace();
            let mode = fields.next().context("tracked mode")?;
            let object = fields.next().context("tracked object")?;
            ensure!(
                matches!(mode, "100644" | "100755")
                    && fields.next() == Some("0")
                    && fields.next().is_none(),
                "non-regular or unmerged Git entry"
            );
            public_path(path)?;
            check_text(path, &git(repo, &["cat-file", "blob", object])?)?;
            tracked.insert(path.to_owned());
        }
    } else {
        // Anvil clean copies and unpacked source releases have no Git index.
        tracked = archived_files(repo)?;
    }
    for path in REQUIRED.iter().chain(PLUGIN).chain(WEB).chain(SITE) {
        ensure!(tracked.contains(*path), "missing public file: {path}");
    }
    for path in tracked {
        public_path(&path)?;
        let file = repo.join(&path);
        refuse_links(&file)?;
        ensure!(
            file.symlink_metadata()?.is_file(),
            "non-regular file: {path}"
        );
        check_text(&path, &fs::read_to_string(file)?)?;
    }
    Ok(())
}

#[test]
fn public_payload_and_plugin_are_clean() -> Result<()> {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .context("board parent")?
        .canonicalize()?;
    check_payload(&repo)?;

    // Use only the packaged ignore rules, including when the source is an archive.
    let sample = tempfile::tempdir()?;
    git(sample.path(), &["init", "-q"])?;
    fs::copy(repo.join(".gitignore"), sample.path().join(".gitignore"))?;
    let mut args = vec![
        "-c",
        "core.excludesFile=/dev/null",
        "check-ignore",
        "--no-index",
        "--",
    ];
    args.extend_from_slice(IGNORED);
    assert_eq!(git(sample.path(), &args)?, IGNORED.join("\n"));
    Ok(())
}

#[test]
fn rejects_private_state_and_extra_runtime_files() {
    for path in WEB.iter().chain(SITE) {
        assert!(
            public_path(path).is_ok(),
            "approved web asset rejected: {path}"
        );
    }
    for path in [
        "reference/module.rs",
        "board/target/debug/app",
        "board/src/helper.py",
        "plugin/config.json",
        "plugin/.env",
        "plugin/bin/worker",
        "docs/.pi/README.md",
        "board/web/other.js",
        "board/web/assets/viewer.js",
        "board/web/viewer.css.map",
        "board/web/index.htm",
        "site/other.js",
        "site/.env",
        "site/.hidden/index.html",
        "site/assets/board.css",
        "site/nested/example.js",
        "site/index.htm",
        "site/board.css.map",
        "site/example.mjs",
    ] {
        assert!(public_path(path).is_err());
    }
    assert!(check_text("board/src/main.rs", "Command::new(\"python3\")").is_err());
    assert!(check_text("README.md", concat!("EXAMPLE_API_KEY", "=placeholder")).is_err());
}
