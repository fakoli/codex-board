import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";

const read = file => readFileSync(new URL(`../${file}`, import.meta.url), "utf8");
const site = read("site/index.html");
const guide = read("docs/getting-started.md");
const text = html => html.replace(/<[^>]*>/g, " ").replace(/\s+/g, " ").trim();

test("Board identity and links to the installation guide and project", () => {
  const logo = read("board/web/index.html").match(/<svg class="logo"[^>]*>\s*<path d="([^"]+)"/)[1];
  assert.ok(site.includes(`<path id="mark" d="${logo}"`));
  assert.match(site, /<title>Codex Board .*local Pi.*Codex/i);
  assert.match(site, /local Pi workers in Codex.*Anvil plan/);
  const repo = "https://github.com/fakoli/codex-board";
  assert.ok(site.includes(`href="${repo}"`));
  for (const file of [
    "docs/getting-started.md", "docs/getting-started.md#first-preview",
    "docs/getting-started.md#trusted-sources", "docs/operations.md",
    "docs/security.md", "docs/licensing.md", "LICENSE",
  ]) {
    assert.ok(site.includes(`href="${repo}/blob/main/${file}"`), file);
    const [path, anchor] = file.split("#");
    const document = read(path);
    if (anchor) assert.ok(document.toLowerCase().includes(`## ${anchor.replaceAll("-", " ")}\n`), file);
  }
});

test("requirements match the guide, including both sandbox launchers", () => {
  const table = guide.match(/## Trusted sources[\s\S]*?(?=\n## )/)[0];
  const names = [...table.matchAll(/^\| ([^|]+?) \|/gm)].slice(2).map(row => row[1]);
  const launchers = [...table.matchAll(/`(\/usr\/bin\/[^`]+)`/g)].map(match => match[1]);
  assert.equal(names.length, 8);
  assert.equal(launchers.length, 2);
  const setup = text(site.match(/<section id="setup"[\s\S]*?<\/section>/)[0]);
  for (const prerequisite of [...names, ...launchers]) assert.ok(setup.includes(prerequisite), prerequisite);
});

test("the static transcript and diagram agree from assignment to independent verification", () => {
  assert.match(text(site), /Simulated run Session [0-9a-f]{10} Plan labels/);
  const messages = [...site.matchAll(/<li>\s*<h3>([^<]+?)\s*<span>([^<]+)<\/span><\/h3>\s*<p>([^<]+)<\/p>/g)];
  const routes = ["Codex → Mira", "Mira → Sol", "Sol → Mira", "Mira → Codex", "Codex → Iris", "Iris → Codex"];
  assert.deepEqual(messages.map(row => row[1]), routes);
  assert.deepEqual([...site.matchAll(/data-route="([^"]+)"/g)].map(row => row[1]), routes.map(route => route.replace("→", "to")));
  assert.deepEqual(messages.map(row => row[2]), ["Assigned", "Question", "Reply", "Ready for review", "Verifying", "Verified"]);
  assert.match(messages[1][3], /0 tasks.*\?/);
  assert.match(messages[2][3], /0 tasks.*1 task/);
  assert.match(messages[4][3], /independently/);
  assert.match(messages[5][3], /owner still decides whether to merge/);
});

test("native controls enhance the readable list using only local assets", () => {
  const css = read("site/board.css");
  const js = read("site/example.js");
  assert.match(site, /<ol id="messages" aria-live="polite"/);
  assert.match(site, /<div id="controls"[^>]* hidden>/);
  for (const id of ["previous", "next"]) assert.ok(site.includes(`<button id="${id}" type="button"`));
  assert.match(js, /aria-pressed/);
  assert.match(css, /:focus-visible/);
  assert.match(css, /@media \(prefers-reduced-motion: no-preference\)/);
  assert.deepEqual([...site.matchAll(/<(?:link|script) [^>]*?(?:src|href)="([^"]+)"/g)].map(row => row[1]), ["board.css", "example.js"]);
  assert.doesNotMatch(site, /<(?:iframe|object|img|embed|video|audio)\b/i);
  assert.doesNotMatch(js, /\b(?:fetch|XMLHttpRequest|WebSocket|EventSource|sendBeacon)\b|https?:\/\/|\bimport\s*\(/);
  assert.doesNotMatch(css, /@import|url\(\s*["']?(?!#)/i);
});

test("steps keep the message, path and selection in sync on wrap and repeat", () => {
  const messages = Array.from({ length: 6 }, () => ({}));
  const routes = messages.map(() => ({
    classList: { toggle(name, active) { this[name] = active; } },
  }));
  const buttons = [];
  const button = () => ({
    addEventListener(type, handler) { this[type] = handler; },
    setAttribute(name, value) { this[name] = value; },
  });
  const elements = {
    controls: { hidden: true }, position: {}, previous: button(), next: button(),
    steps: { append: child => buttons.push(child) },
  };
  const lists = { "#messages li": messages, "#diagram g[data-route]": routes };
  const document = {
    getElementById: id => elements[id],
    querySelectorAll: selector => lists[selector],
    createElement: button,
  };
  runInNewContext(read("site/example.js"), { document });
  assert.equal(elements.controls.hidden, false);
  assert.equal(buttons.length, 6);
  function expectStep(index) {
    assert.equal(elements.position.textContent, `${index + 1} / 6`);
    messages.forEach((message, i) => {
      assert.equal(message.hidden, i !== index);
      assert.equal(routes[i].classList.active, i === index);
      assert.equal(buttons[i]["aria-pressed"], String(i === index));
    });
  }
  expectStep(0);
  elements.previous.click();
  expectStep(5);
  elements.next.click();
  expectStep(0);
  for (const i of [2, 2, 0, 1, 3, 4, 5]) {
    buttons[i].click();
    expectStep(i);
  }
});
