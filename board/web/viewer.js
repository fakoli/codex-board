export function matchesParticipant(event, selected) {
  if (!selected) return true;
  const [name, attempt] = selected.split(":");
  return [
    [event.sender, event.sender_attempt],
    [event.recipient, event.recipient_attempt],
    [event.original_recipient, event.original_attempt],
  ].some(([participant, id]) => participant === name && (!attempt || attempt === id));
}

export function journalCursor(events) {
  return events.rows.at(-1)?.seq ?? (events.sampled_at ? 0 : null);
}

export function pendingKey(events) {
  // Retiring a sender changes the pending list without appending a message.
  const sequences = (events.pending ?? []).map(event => event.seq);
  return JSON.stringify([events.pending_count ?? 0, sequences]);
}

export function freshEvents(rows, seenThrough) {
  if (seenThrough == null) return [];
  const newer = new Map();
  for (const event of rows) if (event.seq > seenThrough) newer.set(event.seq, event);
  return [...newer.values()].sort((a, b) => a.seq - b.seq);
}

export function taskSummary(tasks) {
  const done = tasks.filter(task => task.status === "done").length;
  const blocked = tasks.filter(task => task.status !== "done" &&
    (task.status === "blocked" || task.blockers.some(reason => reason !== task.status))).length;
  return {total: tasks.length, done, blocked};
}

const STALE_AFTER_MS = 5000;

export function feedFresh(feed, now = Date.now()) {
  return Boolean(feed.available && feed.sampled_at && now - feed.sampled_at < STALE_AFTER_MS);
}

export function projectTelemetry(feed, now = Date.now()) {
  const fresh = feedFresh(feed, now);
  const rows = fresh ? feed.rows : feed.rows.map(row => ({
    ...row,
    stale: true,
    status: null,
    slot: null,
    delayed: false,
    elapsed_ms: null,
    stage_elapsed_ms: null,
    heartbeat_age_ms: null,
    activity_age_ms: null,
  }));
  return {...feed, fresh, rows};
}

const byId = id => document.getElementById(id);
const clock = date => new Date(date).toLocaleTimeString([], {hour12: false});
function displayName(name, code) {
  if (name !== "codex") return name;
  return code ? "Codex · " + code : "Codex";
}
const words = value => value ? value.replaceAll("_", " ") : "Unavailable";
const title = value => words(value).replace(/^./, letter => letter.toUpperCase());
const colors = new Map([["codex", 0]]);
function color(name) {
  if (!colors.has(name)) colors.set(name, (colors.size - 1) % 5 + 1);
  return colors.get(name);
}

function duration(ms) {
  if (ms == null) return "Unknown";
  if (ms < 1000) return "<1s";
  const seconds = Math.floor(ms / 1000);
  if (seconds < 60) return seconds + "s";
  const minutes = Math.floor(seconds / 60);
  return minutes < 60 ? `${minutes}m ${seconds % 60}s` : `${Math.floor(minutes / 60)}h ${minutes % 60}m`;
}

// Journal text and task titles are user data. Only append text nodes.
function element(tag, className, ...children) {
  const node = document.createElement(tag);
  node.className = className;
  node.append(...children);
  return node;
}

function vector(tag, attributes) {
  const node = document.createElementNS("http://www.w3.org/2000/svg", tag);
  for (const [key, value] of Object.entries(attributes)) node.setAttribute(key, value);
  return node;
}

function avatar(name) {
  const icon = vector("svg", {viewBox: "0 0 24 24", class: "avatar", "aria-hidden": "true"});
  icon.dataset.color = color(name);
  const shape = name === "codex" ? "M4 7l5 5-5 5m8 0h8" :
    "M12 6V3m-1 0h2M5 7h14q2 0 2 2v9q0 2-2 2H5q-2 0-2-2V9q0-2 2-2ZM9 12v3m6-3v3";
  icon.append(vector("path", {d: shape, stroke: "currentColor", fill: "none",
    "stroke-width": 2, "stroke-linecap": "round", "stroke-linejoin": "round"}));
  return icon;
}

export function documentTitle(code, plans) {
  return [code, plans.join(", "), "Codex Board"].join(" · ");
}

export function routeDestination(event, code) {
  if (!event.queued_for_codex) return displayName(event.recipient, code);
  return "Codex queue" + (code ? " · " + code : "") +
    (event.original_recipient ? " · for " + displayName(event.original_recipient) : "");
}

function route(event, code) {
  const label = (name, text) => {
    const node = element("b", "", text);
    node.dataset.color = color(name);
    return node;
  };
  const sender = displayName(event.sender, event.queued_for_codex ? null : code);
  return element("span", "route", label(event.sender, sender), element("span", "arrow", "→"),
    label(event.recipient, routeDestination(event, code)));
}

export function queuedNote(event) {
  const detail = ["Queued for Codex", "originally for " + event.original_recipient];
  if (event.original_attempt) detail.push("attempt " + event.original_attempt);
  return detail.join(" · ");
}

function message(event, code) {
  const time = element("time", "", clock(event.at));
  time.dateTime = time.title = event.at;
  const kind = element("span", "kind " + event.kind, title(event.kind));
  const meta = element("div", "meta", kind, element("span", "", `#${event.seq}`), element("span", "", event.task));
  if (event.reply_seq) meta.append(element("span", "", "Reply to #" + event.reply_seq));
  const attempts = [event.sender_attempt, event.recipient_attempt].filter(id => id && id !== "codex");
  if (attempts.length) meta.append(element("span", "", "Attempt " + attempts.join(" → ")));
  if (event.queued_for_codex) meta.append(element("span", "warning", queuedNote(event)));
  return element("article", "", element("div", "byline", route(event, code), time), element("p", "", event.body), meta);
}

function workerState({phase, status, stale, heartbeat_age_ms, delayed}) {
  if (stale) return "Stale";
  // A recorded task phase can outlive its worker.
  if (!["working", "waiting", "parked", "verifying"].includes(phase)) return title(phase);
  if (!status) return "Unobserved";
  if (!["busy", "starting", "waiting", "settling", "closing"].includes(status)) return title(status);
  if (heartbeat_age_ms >= STALE_AFTER_MS) return "Stale";
  if (delayed) return "Delayed";
  if (["settling", "closing"].includes(status) && ["waiting", "parked"].includes(phase)) return title(status);
  return title(phase);
}

function roster(rows) {
  const metric = (label, ms, warning = false) =>
    element("div", warning ? "metric warning" : "metric", duration(ms), element("small", "", label));
  const workers = rows.map(row => {
    const name = element("span", "", row.name, element("small", "", row.task_id), element("small", "code", row.attempt));
    const identity = element("div", "identity", avatar(row.name), name);
    const headline = workerState(row);
    const state = element("div", row.delayed || headline === "Stale" ? "warning" : "", headline);
    const detail = [row.stage, row.phase, row.status].filter(value => value && title(value) !== headline).map(words);
    if (row.stage_elapsed_ms != null) detail.push(duration(row.stage_elapsed_ms));
    if (detail.length) state.append(element("small", "", [...new Set(detail)].join(" · ")));
    if (row.slot) state.append(element("small", "", "Slot " + words(row.slot)));
    if (row.submitted) state.append(element("small", "", "Submitted"));
    const stale = headline === "Stale";
    return element("div", "worker", identity, state, metric("Elapsed", row.elapsed_ms),
      metric("Last activity", row.activity_age_ms, row.delayed), metric(stale ? "Stale heartbeat" : "Heartbeat", row.heartbeat_age_ms, stale));
  });
  byId("worker-count").textContent = rows.length;
  byId("roster").replaceChildren(...workers.length ? workers : [element("p", "empty", "No assigned workers yet")]);
}

function plans(names, rows) {
  const {done, total, blocked} = taskSummary(rows);
  byId("summary").textContent = `${done} / ${total} done · ${blocked} blocked`;
  const items = [];
  for (const name of names) {
    const tasks = rows.filter(row => row.prd_id === name);
    const counts = taskSummary(tasks);
    const bar = element("progress", "");
    bar.setAttribute("aria-label", name + " tasks completed");
    bar.max = counts.total || 1;
    bar.value = counts.done;
    items.push(element("div", "plan", element("h3", "", name), bar,
      element("span", "code", `${counts.done}/${counts.total}`)));
    for (const task of tasks) {
      const info = element("div", "", element("span", "code", task.task_id), task.title || "");
      const detail = [];
      if (task.blockers.length) detail.push("Blocked by " + task.blockers.join(", "));
      else if (task.dependencies.length) detail.push("Depends on " + task.dependencies.join(", "));
      if (task.status === "done") detail.push(task.integrated == null ? "Integration unknown" :
        task.integrated ? "Integrated" : "Awaiting integration");
      detail.push("Next · " + words(task.next_step));
      info.append(element("small", "", detail.join("  /  ")));
      items.push(element("div", "task", info, element("span", "state " + task.status, title(task.status))));
    }
  }
  byId("tasks").replaceChildren(...items);
}

// Nodes belong to attempts. A worker name may have several historical sessions.
export function actorMap(workers, events) {
  const actors = new Map([["codex", {name: "codex", detail: "Coordinator"}]]);
  for (const worker of workers) actors.set(worker.attempt, {
    name: worker.name, detail: workerState(worker), task: worker.task_id
  });
  for (const event of events) {
    for (const [attempt, name] of [
      [event.sender_attempt, event.sender],
      [event.recipient_attempt, event.recipient],
      [event.original_attempt, event.original_recipient],
    ]) {
      if (attempt && !actors.has(attempt)) actors.set(attempt, {name, detail: "Attempt " + attempt});
    }
  }
  const attemptsByName = new Map();
  for (const actor of actors.values()) {
    attemptsByName.set(actor.name, (attemptsByName.get(actor.name) || 0) + 1);
  }
  for (const [id, actor] of actors) {
    actor.selection = attemptsByName.get(actor.name) > 1 ? actor.name + ":" + id : actor.name;
  }
  return actors;
}

function graph(actors, events, selected, fresh, select, code) {
  const map = byId("map");
  const routes = byId("routes");
  const width = map.clientWidth;
  const height = Math.max(246, (actors.size - 1) * 104 + 26);
  const box = Math.min(172, Math.floor(width * .36));
  const gap = Math.max(14, Math.min(74, width * .09));
  const focused = document.activeElement?.dataset.attempt;
  map.style.height = height + "px";
  map.replaceChildren(routes);
  routes.replaceChildren();
  let index = 0;
  for (const [id, actor] of actors) {
    const coordinator = id === "codex";
    actor.x = actors.size === 1 ? width / 2 : coordinator ? gap + box / 2 : width - gap - box / 2;
    actor.y = coordinator ? height / 2 : (index - .5) * height / (actors.size - 1);
    index++;
    const label = element("span", "", element("strong", "", displayName(actor.name)), element("small", "", actor.detail));
    if (coordinator && code) label.append(element("small", "session-code", code));
    if (actor.task) label.append(element("small", "code", actor.task));
    const button = element("button", "actor", avatar(actor.name), label);
    button.dataset.attempt = id;
    button.dataset.color = color(actor.name);
    button.title = [displayName(actor.name, code), actor.task, coordinator ? "" : id].filter(Boolean).join(" · ");
    const pressed = selected === actor.selection || selected === actor.name + ":" + id;
    button.setAttribute("aria-pressed", String(pressed));
    button.onclick = () => select(pressed ? "" : actor.selection);
    Object.assign(button.style, {left: actor.x + "px", top: actor.y + "px", width: box + "px"});
    map.append(button);
    if (focused === id) button.focus({preventScroll: true});
  }

  const latest = events.at(-1);
  const moving = new Set(fresh.map(event => event.seq));
  const directions = new Map();
  for (const event of events) directions.set(event.sender_attempt + ":" + event.recipient_attempt, event);
  for (const event of directions.values()) {
    const from = actors.get(event.sender_attempt);
    const to = actors.get(event.recipient_attempt);
    const forward = event.sender === "codex";
    const self = from === to;
    const peer = !forward && event.recipient !== "codex";
    const side = peer || forward ? 1 : -1;
    const endSide = self ? side : peer ? 1 : -side;
    // Opposite directions use different ports on each participant.
    const x = from.x + side * box / 2;
    const y = from.y + (forward || (peer && from.y < to.y) ? -9 : 9);
    const endX = to.x + endSide * (box / 2 + 2);
    const endY = self ? to.y + 9 : to.y + (forward || (peer && from.y < to.y) ? -9 : 9);
    const bend = self ? gap : peer ? gap * (from.y < to.y ? 1.12 : .63) : Math.abs(endX - x) * .48;
    const path = `M${x} ${y} C${x + side * bend} ${y} ${endX + endSide * bend} ${endY} ${endX} ${endY}`;
    const group = vector("g", {fill: "var(--tone)", opacity: event === latest || moving.has(event.seq) ? 1 : .5});
    group.dataset.color = color(event.sender);
    const stroke = {d: path, fill: "none", stroke: "var(--tone)", "stroke-width": 1.6};
    if (event.queued_for_codex) stroke["stroke-dasharray"] = "6 4";
    group.append(vector("path", stroke));
    group.append(vector("path", {d: `M${endX} ${endY}l${endSide * 8} -4v8Z`}));
    routes.append(group);
    if (moving.has(event.seq) && !matchMedia("(prefers-reduced-motion: reduce)").matches) {
      const dot = vector("circle", {r: 4});
      const motion = vector("animateMotion", {path, dur: "1s", begin: "indefinite"});
      motion.onend = () => dot.remove();
      dot.append(motion);
      group.append(dot);
      motion.beginElement();
    }
  }
  byId("latest").replaceChildren(...latest ? [
    "Latest", route(latest, code), element("span", "code", "#" + latest.seq),
    title(latest.kind)
  ] : [selected ? "No messages for this participant" : "Waiting for the first message"]);
}

function viewer() {
  const key = location.hash.slice(1);
  history.replaceState(null, "", "/");
  const stream = byId("stream");
  const follow = byId("follow");
  const filter = byId("filter");
  const connection = byId("connection");
  const notice = byId("notice");
  let snapshot, seenThrough, renderedThrough, signature, shown, timer, planRead;
  let following = true;
  let loading = false;

  function disconnected(label, detail) {
    connection.className = "";
    connection.textContent = label;
    notice.hidden = false;
    notice.textContent = detail + " Use codex-board web for a private link to an active run.";
    if (snapshot?.telemetry.fresh) {
      const telemetry = projectTelemetry({...snapshot.telemetry, available: false});
      snapshot = {...snapshot, telemetry};
      const signal = byId("telemetry-state");
      signal.hidden = false;
      signal.textContent = "Telemetry stale · disconnected";
      if (telemetry.sampled_at) roster(telemetry.rows);
      render();
    }
  }

  function select(name) {
    filter.value = name;
    following = true;
    shown = null;
    render();
  }

  function render(resized = false) {
    if (!snapshot) return;
    const {telemetry, events} = snapshot;
    const selected = filter.value;
    const actors = actorMap(telemetry.rows, events.rows);
    const participants = new Set();
    for (const actor of actors.values()) {
      participants.add(actor.name);
      participants.add(actor.selection);
    }
    for (const event of events.rows) if (event.original_recipient) participants.add(event.original_recipient);
    // Keep an attempt filter even after its last event leaves the journal window.
    if (selected) participants.add(selected);
    if ([...participants].join() !== filter.dataset.names) {
      filter.dataset.names = [...participants].join();
      filter.replaceChildren(new Option("All participants", ""));
      for (const value of participants) filter.add(new Option(displayName(value).replace(":", " · "), value));
      filter.value = selected;
    }
    const rows = events.rows.filter(event => matchesParticipant(event, selected));
    const fresh = freshEvents(rows, seenThrough);
    const last = journalCursor(events);
    if (last != null) seenThrough = Math.max(seenThrough ?? 0, last);
    const current = JSON.stringify([last, Boolean(events.sampled_at), selected, telemetry.rows.map(row => [row.attempt, workerState(row)])]);
    if (resized || signature !== current) {
      graph(actors, rows, selected, fresh, select, snapshot.session_code);
      if (!events.sampled_at) byId("latest").textContent = "Journal unavailable";
      signature = current;
    }
    const total = (events.omitted || 0) + events.rows.length;
    byId("total").textContent = events.sampled_at ? total : "—";
    const pending = byId("pending");
    pending.hidden = !events.pending_count;
    const pendingRows = events.pending ?? [];
    const pendingSignature = pendingKey(events);
    if (!pending.hidden && pending.dataset.signature !== pendingSignature) {
      pending.dataset.signature = pendingSignature;
      const excess = events.pending_count - pendingRows.length;
      pending.querySelector("summary").textContent = `${events.pending_count} awaiting an answer` +
        (excess ? ` · ${excess} older questions hidden` : "");
      pending.querySelector("div").replaceChildren(...pendingRows.map(event => message(event, snapshot.session_code)));
    }

    const unseen = freshEvents(rows, renderedThrough).length;
    follow.textContent = following ? "Following" : unseen ? `${unseen} new · Follow` : "Follow";
    follow.setAttribute("aria-pressed", String(following));
    const windowKey = [selected, last, Boolean(events.sampled_at)].join();
    if (!following || (shown === windowKey && !resized)) return;
    const entries = rows.map(event => message(event, snapshot.session_code));
    if (!entries.length) entries.push(element("p", "empty", events.sampled_at ?
      selected ? "No matching messages" : "No messages yet" : "Waiting for the journal"));
    if (events.omitted) entries.unshift(element("p", "empty", `${events.omitted} older messages omitted`));
    stream.replaceChildren(...entries);
    stream.scrollTop = stream.scrollHeight;
    renderedThrough = last ?? 0;
    shown = windowKey;
  }

  filter.onchange = () => select(filter.value);
  follow.onclick = () => {
    following = !following;
    shown = null;
    render();
  };
  stream.onscroll = () => {
    if (following && stream.scrollHeight - stream.clientHeight - stream.scrollTop > 12) {
      following = false;
      render();
    }
  };
  new ResizeObserver(() => render(true)).observe(byId("map").parentElement);

  function update(data) {
    const now = Date.now();
    const telemetry = projectTelemetry(data.telemetry, now);
    if (!snapshot && data.session_code) {
      const session = byId("session");
      session.replaceChildren(element("span", "session-code", data.session_code), " · ", data.plans.join(", "));
      session.hidden = false;
      document.title = documentTitle(data.session_code, data.plans);
    }
    snapshot = {...data, telemetry};
    document.querySelector("main").hidden = false;
    notice.hidden = true;
    let healthy = true;
    for (const [id, label] of [["events","Journal"], ["telemetry","Telemetry"], ["anvil","Anvil State"]]) {
      const feed = data[id];
      const signal = byId(id + "-state");
      const age = feed.sampled_at && now - feed.sampled_at;
      signal.hidden = id === "telemetry" ? telemetry.fresh : feedFresh(feed, now);
      if (!signal.hidden) {
        healthy = false;
        signal.textContent = label + (feed.sampled_at ? " stale · last read " + duration(age) + " ago" :
          " unavailable · never observed");
      }
    }
    connection.textContent = data.paused ? "Run paused" : healthy ? "Live" : "Partial data";
    connection.className = !data.paused && healthy ? "live" : "";
    byId("updated").textContent = clock(now);
    if (telemetry.sampled_at) roster(telemetry.rows);
    else byId("worker-count").textContent = "—";
    if (!data.anvil.sampled_at) byId("summary").textContent = "—";
    else if (planRead !== data.anvil.sampled_at) {
      plans(data.plans, data.anvil.rows);
      planRead = data.anvil.sampled_at;
    }
    render();
  }

  async function refresh() {
    if (loading) return;
    clearTimeout(timer);
    if (!key) return disconnected("Link required", "Open the complete link from Board.");
    loading = true;
    try {
      const response = await fetch("/api/view", {
        headers: {Authorization: "Bearer " + key}, credentials: "omit", cache: "no-store",
        mode: "same-origin", redirect: "error", signal: AbortSignal.timeout(3000)
      });
      if (response.status === 403) return disconnected("Access ended", "The link is no longer valid.");
      if (!response.ok) throw new Error();
      update(await response.json());
    } catch {
      disconnected("Reconnecting", "The run may have closed. Any visible data is stale.");
    } finally {
      loading = false;
    }
    timer = setTimeout(refresh, 1000);
  }
  document.addEventListener("visibilitychange", () => { if (!document.hidden) refresh(); });
  refresh();
}

if (typeof document !== "undefined") viewer();
