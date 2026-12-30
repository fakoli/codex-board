import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync, realpathSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const guides = [
  "README.md", "docs/changelog.md", "docs/contributing.md",
  "docs/getting-started.md", "docs/licensing.md",
  "docs/security.md", "docs/testing.md", "docs/operations.md",
];
const docs = Object.fromEntries(guides.map(file => [
  file, readFileSync(path.join(root, file), "utf8"),
]));

function requireText(text, phrases) {
  const normalized = text.replace(/\\\r?\n/g, " ").replace(/\s+/g, " ");
  for (const phrase of phrases) {
    assert.ok(normalized.includes(phrase), `Missing guidance for ${phrase}`);
  }
}

function example(file) {
  const block = docs[file].match(/^```json\n([\s\S]+?)\n```/m);
  assert.ok(block, `Missing JSON example in ${file}`);
  return JSON.parse(block[1]);
}

test("all guides use local links and portable commands", () => {
  for (const [name, text] of Object.entries(docs)) {
    assert.match(text, /^# \S/);
    assert.doesNotMatch(text, /\.py\b|--allow-python-tests|\b[A-Z_]*API_KEY\s*=/);
    for (const [, link] of text.matchAll(/\[[^\]]+\]\(([^)]+)\)/g)) {
      if (link.startsWith("https://")) continue;
      const [file, anchor] = link.split("#");
      const target = realpathSync(file ? path.resolve(root, path.dirname(name), file) : path.join(root, name));
      assert.ok(target.startsWith(root + path.sep), `${name} links outside the repository`);
      if (anchor) {
        const markdown = readFileSync(target, "utf8").replace(/```.*?```/gs, "");
        const headings = [...markdown.matchAll(/^#{1,6} (.+)$/gm)].map(([, title]) =>
          title.toLowerCase().replace(/[^a-z0-9 -]/g, "").replaceAll(" ", "-"));
        assert.ok(headings.includes(anchor), name + " has a broken link to " + link);
      }
    }
  }
});

test("the installer, private controls and recovery commands are documented", () => {
  requireText(docs["README.md"], [
    "cargo run --locked --release --manifest-path board/Cargo.toml -- install",
    "Linux", "macOS", "--trust-local", "--dry-run", "doctor",
  ]);
  requireText(docs["docs/operations.md"], [
    "status", "pause", "resume", "retry", "reverify", "close", "uninstall", "rollback",
    "worker bind", "worker run --more", "worker history", "--idle-seconds",
    "timing.warm", "timing.handler_ms", "diagnose api:T001 --anvil",
    "diagnose implementer", "activity_age_ms", "heartbeat_age_ms", "admission_wait_ms",
  ]);
  const manifest = JSON.parse(readFileSync(path.join(root, "plugin/.codex-plugin/plugin.json"), "utf8"));
  assert.ok(docs["README.md"].includes(`/plugins/cache/codex-board/codex-board/${manifest.version}/bin/codex-board`));
  const { local } = example("docs/security.md").providers;
  assert.equal(local.api, "openai-completions");
  assert.equal(new URL(local.baseUrl).hostname, "127.0.0.1");
  assert.ok(docs["docs/security.md"].includes(`--allow-model local/${local.models[0].id}`));
  assert.ok(!("apiKey" in local));
  const task = example("docs/operations.md")["api:T001"];
  assert.equal(task.name, "implementer");
  assert.equal(task.review.profile, "reviewer");
  requireText(docs["docs/security.md"], [
    "network access", "owner-only", "Anvil state", "Git objects", "--allow-node-tests",
    "review.node", "metadata", "retain evidence", "synthetic", "--anvil", "private session ID",
  ]);
});

test("operators and the installed skill can recover a retained author", () => {
  const skill = readFileSync(path.join(root, "plugin/skills/codex-board/SKILL.md"), "utf8");
  for (const guide of [docs["docs/operations.md"], skill]) {
    requireText(guide, ["--more", "--attempt", "queued_for_codex", "parked", "process_reused"]);
    for (const action of ["preview", "start"]) {
      assert.match(guide, new RegExp(`\\b${action}\\b[^\n]*--more\\b`));
    }
  }
  requireText(docs["docs/operations.md"], ["waiting_for_message", "idle_until", "original_attempt"]);
});

test("the marketplace skill and guide build the same local executable", () => {
  const skill = readFileSync(path.join(root, "plugin/skills/codex-board/SKILL.md"), "utf8");
  for (const text of [skill, docs["README.md"], docs["docs/getting-started.md"]]) {
    requireText(text, [
      "installedPath",
      '(cd "$root" && cargo build --locked --release --manifest-path board/Cargo.toml --target-dir board/target)',
      "$root/board/target/release/codex-board",
    ]);
  }
  requireText(docs["README.md"], ["codex plugin add codex-board@fakoli-agent-plugins --json"]);
  requireText(docs["docs/operations.md"], ["codex plugin remove codex-board@fakoli-agent-plugins"]);
});

test("the viewer checklist covers offline commands and opt-in browser checks", () => {
  requireText(docs["docs/testing.md"], [
    "cargo test --offline --locked --manifest-path board/Cargo.toml --test e2e",
    "node --test tests/viewer.test.mjs",
    "viewer_url", "\"$board\" web", "same active run", "read-only",
    "operator opt-in", "two real local Pi workers", "browser walk-through",
    "events, telemetry and Anvil", "messages --after 0", "no acknowledgement",
    "five seconds", "Scroll up", "stale", "Pause the run",
    "successful close",
  ]);
  const skill = readFileSync(path.join(root, "plugin/skills/codex-board/SKILL.md"), "utf8");
  for (const guide of [docs["docs/operations.md"], skill]) {
    requireText(guide, ["viewer_url", "\"$board\" web", "read-only", "close"]);
  }
});

test("start announcements identify the dashboard and document viewer recovery", () => {
  const skill = readFileSync(path.join(root, "plugin/skills/codex-board/SKILL.md"), "utf8");
  requireText(skill, [
    "after `start` succeeds", "including with `--more`", "original private Codex thread",
    "`session_code`", "`plans`", "length of `dispatched`", "including zero",
    "[Open live dashboard](viewer_url)", "viewer_error", '"$board" web',
    "Dashboard unavailable",
  ]);
  requireText(docs["docs/operations.md"], ["Open live dashboard", "dispatched"]);
  requireText(docs["docs/testing.md"], [
    "`--jobs 2` and no `--more`", "zero workers", "`start --more`",
    "Click the rendered **Open live dashboard** link", "number of entries in `dispatched`",
  ]);
});

test("different threads can use the same checkout without sharing control", () => {
  const skill = readFileSync(path.join(root, "plugin/skills/codex-board/SKILL.md"), "utf8");
  for (const guide of [docs["docs/operations.md"], skill]) {
    requireText(guide, [
      "CODEX_THREAD_ID", "session_code", "original thread", "local",
      '"$board" start api', '"$board" start client', '"$board" status', '"$board" web',
    ]);
    assert.doesNotMatch(guide, /one\s+(?:active\s+)?coordinator\s+per\s+project/i);
  }
  requireText(docs["docs/security.md"], ["CODEX_THREAD_ID", "local account", "private registry"]);
  requireText(docs["docs/testing.md"], ["same checkout", "same worker name", "50", "p95", "100 ms", "five seconds"]);
});

test("offline checks and opt-in release trials stay distinct", () => {
  requireText(docs["docs/testing.md"], [
    "cargo test --offline --locked --manifest-path board/Cargo.toml",
    "node --test .agents/plugins/manifest.test.mjs",
    "CODEX_BOARD_LIVE=1 CODEX_BOARD_LIVE_CONFIG=/absolute/private/trial.json " +
      "cargo test --release --locked --manifest-path board/Cargo.toml --test live -- --ignored --nocapture",
    "Linux", "macOS", "unqualified", "five-minute idle", "five seconds",
    "installed.json", "evidence.json", "registry/live-idle.json", "Never upload", "conflict",
    "start --more", "process_reused", "sandbox_pid", "session_id", "queued_for_codex", "reset",
    "50 replies per population", "nearest-rank", "p50", "100 ms p95", "maximum", "misses", "stage",
  ]);
  const trial = example("docs/testing.md");
  assert.equal(trial.trust_local, true);
  assert.equal(trial.allow_node_tests, true);
  assert.deepEqual(trial.allow_model, ["anvil/llm.primary"]);
  assert.equal(trial.anvil_origin, "https://router.example.invalid");
});

test("the first task starts with a claim-free preview", () => {
  const guide = docs["docs/getting-started.md"];
  requireText(guide, [
    "codex plugin marketplace add fakoli/agent-plugins --json",
    "codex plugin add codex-board@fakoli-agent-plugins --json",
    "cargo run --locked --release --manifest-path board/Cargo.toml -- install",
    "codex-board@codex-board", 'git -C "$root" rev-parse HEAD',
    "--dry-run", '"$board" doctor', "anvil-rs prd list", "labels:T001",
    '"$board" preview labels --jobs 1', "Stop before taking a claim",
    "Workers dispatched", "Open live dashboard", "original Codex thread",
    "independent reviewer", "integrate the checked commit", "`close`",
  ]);
  assert.ok(guide.indexOf("Stop before taking a claim") < guide.indexOf("Start labels"));
  requireText(docs["docs/operations.md"], [
    "codex plugin marketplace upgrade fakoli-agent-plugins --json",
    'codex plugin remove codex-board@fakoli-agent-plugins', '"$board" uninstall',
  ]);
});

test("the Board distribution keeps the MIT license and worker credit", () => {
  const read = file => readFileSync(path.join(root, file), "utf8");
  const license = read("LICENSE");
  assert.equal(read("plugin/LICENSE"), license);
  requireText(license, ["MIT License", "Copyright (c) 2026 Fakoli", "permission notice shall be included"]);
  assert.equal(JSON.parse(read("plugin/package.json")).license, "MIT");
  assert.match(read("board/Cargo.toml"), /^license = "MIT"$/m);
  const notice = read("plugin/NOTICE");
  requireText(notice, ["Codex Pi Coordination 0.5.0", "copyright (c) 2026 Fakoli", "MIT license"]);
  const source = notice.match(/^Source: (https:\/\/github\.com\/fakoli\/agent-plugins\/tree\/[a-f0-9]{40}\/plugins\/codex-pi-coordination)$/m);
  assert.ok(source);
  requireText(docs["docs/licensing.md"], [source[1], "../LICENSE", "../plugin/LICENSE", "../plugin/NOTICE", "../board/Cargo.lock"]);
});
