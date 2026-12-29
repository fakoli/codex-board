import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");

function read(relative) {
  const target = path.join(root, relative);
  assert.equal(fs.realpathSync(target), target, "package paths cannot cross symlinks");
  assert.ok(fs.lstatSync(target).isFile());
  return fs.readFileSync(target, "utf8");
}

test("marketplace defines one local codex-board plugin", () => {
  const marketplace = JSON.parse(read(".agents/plugins/marketplace.json"));
  assert.equal(marketplace.name, "codex-board");
  assert.deepEqual(marketplace.interface, { displayName: "Codex Board" });
  assert.deepEqual(marketplace.plugins, [{
    name: "codex-board",
    source: { source: "local", path: "./plugin" },
    category: "Productivity",
    policy: { installation: "AVAILABLE", authentication: "ON_INSTALL" },
  }]);
});

test("plugin manifest identifies the packaged version and skills directory", () => {
  const manifest = JSON.parse(read("plugin/.codex-plugin/plugin.json"));
  assert.equal(manifest.name, "codex-board");
  assert.equal(manifest.version, JSON.parse(read("plugin/package.json")).version);
  assert.equal(manifest.skills, "./skills/");
  assert.match(manifest.description, /Anvil/);
});

test("root plugin manifest matches packaged metadata for Git installs", () => {
  const packaged = JSON.parse(read("plugin/.codex-plugin/plugin.json"));
  const rootManifest = JSON.parse(read(".codex-plugin/plugin.json"));
  assert.equal(rootManifest.skills, "./plugin/skills/");
  assert.deepEqual(rootManifest, { ...packaged, skills: "./plugin/skills/" });
});

test("exactly one skill points to the installed binary", () => {
  const skills = "plugin/skills";
  assert.deepEqual(fs.readdirSync(path.join(root, skills)), ["codex-board"]);
  const content = read(`${skills}/codex-board/SKILL.md`);
  const frontMatter = content.match(/^---\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)/);
  assert.ok(frontMatter);
  assert.match(frontMatter[1], /^name:\s*codex-board\s*$/m);
  assert.match(frontMatter[1], /^description:\s*\S/m);
  assert.ok(content.includes("../../bin/codex-board"));
  for (const command of ["diagnose api:T001", "diagnose NAME", "--anvil", "wait --timeout 2"]) {
    assert.ok(content.includes(command), `missing operator guidance for ${command}`);
  }
  const yaml = read(`${skills}/codex-board/agents/openai.yaml`);
  assert.match(yaml, /display_name:\s*["']?Codex Board/);
  assert.match(yaml, /default_prompt:.*\$codex-board/);
});

test("release versions and installation routes stay aligned", () => {
  const version = "0.1.1";
  const rustPackage = `name = "codex-board"\nversion = "${version}"`;
  for (const file of ["board/Cargo.toml", "board/Cargo.lock"]) {
    assert.ok(read(file).includes(rustPackage), `unexpected Board version in ${file}`);
  }
  // The manifest tests above check that both entry points match the package.
  assert.equal(JSON.parse(read("plugin/package.json")).version, version);
  const readme = read("README.md");
  assert.ok(readme.includes(`/plugins/cache/codex-board/codex-board/${version}/bin/codex-board`));
  for (const guidance of [
    "0.1.0 or 0.2.0", "anvil-rs --version", '"$board" doctor', "Rebuild after a Board upgrade",
    "codex plugin add codex-board@fakoli-agent-plugins --json",
    "cargo run --locked --release --manifest-path board/Cargo.toml -- install",
  ]) assert.ok(readme.includes(guidance), `missing guidance for ${guidance}`);
});
