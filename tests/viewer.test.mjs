import test from "node:test";
import assert from "node:assert/strict";
import { documentTitle, matchesParticipant, journalCursor, pendingKey, freshEvents, taskSummary, actorMap, queuedNote, routeDestination, feedFresh, projectTelemetry } from "../board/web/viewer.js";

const sample = {
  plans: ["api", "ui"],
  paused: false,
  anvil: {
    available: true,
    sampled_at: 1700000000000,
    rows: [
      {
        task_id: "api:T001",
        prd_id: "api",
        title: "Return project totals",
        status: "claimed",
        dependencies: [],
        blockers: [],
        next_step: "wait",
        integrated: false,
      },
      {
        task_id: "ui:T001",
        prd_id: "ui",
        title: "Draw progress indicators",
        status: "ready",
        dependencies: ["api:T001"],
        blockers: ["api:T001"],
        next_step: "inspect",
        integrated: null,
      },
    ],
  },
  telemetry: {
    available: true,
    sampled_at: 1700000000000,
    rows: [
      {
        task_id: "api:T001",
        name: "atlas",
        attempt: "A1",
        phase: "working",
        stage: "model",
        status: "busy",
        slot: "busy",
        elapsed_ms: 21000,
        stage_elapsed_ms: 12500,
        heartbeat_age_ms: 50,
        activity_age_ms: 1200,
        delayed: false,
      },
    ],
  },
  events: {
    available: true,
    sampled_at: 1700000000000,
    omitted: 1,
    pending_count: 1,
    pending: [
      {
        seq: 1,
        at: "2023-11-14T22:13:15.000Z",
        sender: "atlas",
        recipient: "codex",
        sender_attempt: "A1",
        recipient_attempt: "codex",
        kind: "question",
        task: "api:T001",
        body: "Should an empty project show zero?",
        queued_for_codex: false,
        original_recipient: null,
        reply_seq: null,
      },
    ],
    rows: [
      {
        seq: 2,
        at: "2023-11-14T22:13:18.000Z",
        sender: "codex",
        recipient: "atlas",
        sender_attempt: "codex",
        recipient_attempt: "A1",
        kind: "message",
        task: "api:T001",
        body: "Keep the response format stable.",
        queued_for_codex: false,
        original_recipient: null,
        reply_seq: null,
      },
    ],
  },
};

test("matchesParticipant matches falsy selections and peer or late-to-codex participants", () => {
  const question = sample.events.pending[0];
  const reply = sample.events.rows[0];

  assert.equal(matchesParticipant(question, ""), true);
  assert.equal(matchesParticipant(question, null), true);
  assert.equal(matchesParticipant(question, undefined), true);

  assert.equal(matchesParticipant(question, "atlas"), true);
  assert.equal(matchesParticipant(question, "codex"), true);
  assert.equal(matchesParticipant(reply, "codex"), true);
  assert.equal(matchesParticipant(reply, "atlas"), true);
  assert.equal(matchesParticipant(question, "ui"), false);

  const lateToCodex = {
    ...question,
    seq: 3,
    queued_for_codex: true,
    original_recipient: "ui",
  };
  assert.equal(matchesParticipant(lateToCodex, "atlas"), true);
  assert.equal(matchesParticipant(lateToCodex, "ui"), true);
  assert.equal(matchesParticipant(lateToCodex, "codex"), true);
  assert.equal(matchesParticipant(lateToCodex, "other"), false);

  const events = [question, reply, lateToCodex];
  assert.deepEqual(
    events.filter((event) => matchesParticipant(event, "codex")).map((event) => event.seq),
    [1, 2, 3],
  );
  assert.deepEqual(
    events.filter((event) => matchesParticipant(event, "atlas")).map((event) => event.seq),
    [1, 2, 3],
  );
  assert.deepEqual(
    events.filter((event) => matchesParticipant(event, "ui")).map((event) => event.seq),
    [3],
  );
  assert.deepEqual(
    events.filter((event) => matchesParticipant(event, "")).map((event) => event.seq),
    [1, 2, 3],
  );
});

test("matchesParticipant selects one attempt while a name matches same-name attempts", () => {
  const fromB2 = {...sample.events.pending[0], seq: 10, sender: "mira", sender_attempt: "B2"};
  const toB2 = {...sample.events.rows[0], seq: 11, recipient: "mira", recipient_attempt: "B2"};
  const lateB2 = {
    ...sample.events.pending[0], seq: 12, sender: "codex", sender_attempt: "codex",
    recipient: "codex", recipient_attempt: "codex", queued_for_codex: true,
    original_recipient: "mira", original_attempt: "B2",
  };
  const fromB1 = {...fromB2, seq: 20, sender_attempt: "B1"};
  const toB1 = {...toB2, seq: 21, recipient_attempt: "B1"};
  const lateB1 = {...lateB2, seq: 22, original_attempt: "B1"};

  const events = [fromB2, toB2, lateB2, fromB1, toB1, lateB1];
  assert.deepEqual(
    events.filter((event) => matchesParticipant(event, "mira:B2")).map((event) => event.seq),
    [10, 11, 12],
  );
  assert.deepEqual(
    events.filter((event) => matchesParticipant(event, "mira")).map((event) => event.seq),
    [10, 11, 12, 20, 21, 22],
  );
});

test("the tab starts with the session code and only coordinator routes gain it", () => {
  const code = "012345abcd";
  assert.equal(documentTitle(code, ["ui", "api"]), "012345abcd · ui, api · Codex Board");
  assert.equal(documentTitle("local", ["api"]), "local · api · Codex Board");
  const question = sample.events.pending[0];
  assert.equal(routeDestination(question, code), "Codex · 012345abcd");
  assert.equal(routeDestination({...question, queued_for_codex: true, original_recipient: "mira"}, code),
    "Codex queue · 012345abcd · for mira");
  assert.equal(routeDestination({...question, recipient: "atlas"}, code), "atlas");
});

test("queued posts show the original attempt and keep historical recipients as distinct actor nodes", () => {
  const late = {
    ...sample.events.pending[0],
    seq: 3,
    kind: "message",
    queued_for_codex: true,
    original_recipient: "mira",
    original_attempt: "cb786501",
  };
  assert.equal(queuedNote(late), "Queued for Codex · originally for mira · attempt cb786501");
  assert.equal(queuedNote({...late, original_attempt: null}), "Queued for Codex · originally for mira");
  const queuedFromCodex = {...late, sender: "codex", sender_attempt: "codex"};
  assert.equal(routeDestination(late), "Codex queue · for mira");
  assert.equal(routeDestination(queuedFromCodex), "Codex queue · for mira");
  assert.equal(routeDestination({...late, original_recipient: null}), "Codex queue");
  assert.equal(routeDestination({...late, queued_for_codex: false}), "Codex");
  assert.equal(routeDestination(sample.events.rows[0]), "atlas");

  const workers = [
    ...sample.telemetry.rows,
    {...sample.telemetry.rows[0], name: "mira", attempt: "B2", task_id: "ui:T001"},
  ];
  const actors = actorMap(workers, [sample.events.rows[0], queuedFromCodex, late]);
  assert.deepEqual([...actors.keys()], ["codex", "A1", "B2", "cb786501"]);
  assert.equal(actors.get("cb786501").name, "mira");
  assert.equal(actors.get("cb786501").detail, "Attempt cb786501");
  assert.equal(actors.get("B2").name, "mira");
  assert.equal(actors.get("B2").selection, "mira:B2");
  assert.equal(actors.get("cb786501").selection, "mira:cb786501");
  assert.equal(actors.get("A1").selection, "atlas");
});

test("a recorded task phase can outlive its worker", () => {
  for (const [phase, status, label] of [
    ["working", "interrupted", "Interrupted"],
    ["verifying", null, "Unobserved"],
    ["parked", "closed", "Closed"],
    ["waiting", "failed", "Failed"],
    ["working", "new", "New"],
    ["working", "busy", "Working"],
    ["verifying", "starting", "Verifying"],
    ["parked", "waiting", "Parked"],
    ["done", null, "Done"],
    ["working", "settling", "Working"],
    ["verifying", "settling", "Verifying"],
    ["working", "closing", "Working"],
    ["verifying", "closing", "Verifying"],
    ["working", "done", "Done"],
    ["verifying", "interrupted", "Interrupted"],
    ["working", "failed", "Failed"],
  ]) {
    const worker = {...sample.telemetry.rows[0], phase, status};
    assert.equal(actorMap([worker], []).get(worker.attempt).detail, label);
  }
});

test("fresh workers show stale heartbeats, delayed activity, and real done or interrupted states", () => {
  const row = sample.telemetry.rows[0];
  const feed = {
    ...sample.telemetry,
    rows: [
      {...row, attempt: "A1", heartbeat_age_ms: 5000},
      {...row, attempt: "A2", phase: "verifying", status: "busy", heartbeat_age_ms: 7000},
      {...row, attempt: "A3", delayed: true, heartbeat_age_ms: 50},
      {...row, attempt: "A4", phase: "working", status: "done", heartbeat_age_ms: 6900},
      {...row, attempt: "A5", phase: "working", status: "interrupted", delayed: true},
    ],
  };
  const projected = projectTelemetry(feed, sample.telemetry.sampled_at + 4999);
  assert.equal(projected.fresh, true);
  const actors = actorMap(projected.rows, []);
  assert.equal(actors.get("A1").detail, "Stale");
  assert.equal(actors.get("A2").detail, "Stale");
  assert.equal(actors.get("A3").detail, "Delayed");
  assert.equal(actors.get("A4").detail, "Done");
  assert.equal(actors.get("A5").detail, "Interrupted");
});

test("only animate the first post after observing an empty journal", () => {
  const empty = {sampled_at: sample.events.sampled_at, rows: []};
  const unavailable = {sampled_at: null, rows: []};
  const first = sample.events.pending[0];
  assert.deepEqual(freshEvents([first], journalCursor(empty)), [first]);
  assert.deepEqual(freshEvents(sample.events.rows, journalCursor(unavailable)), []);
  assert.deepEqual(freshEvents(sample.events.rows, journalCursor(sample.events)), []);
});

test("pendingKey tracks pending changes without new journal events", () => {
  const before = sample.events;
  const retired = {...before, pending_count: 0, pending: []};
  assert.equal(journalCursor(before), journalCursor(retired));
  assert.notEqual(pendingKey(before), pendingKey(retired));

  const changed = {...before, pending: [{...before.pending[0], seq: 7}]};
  assert.notEqual(pendingKey(before), pendingKey(changed));
  assert.equal(pendingKey({sampled_at: null}), pendingKey({pending_count: 0, pending: []}));
});

test("freshEvents returns strictly newer seqs ascending without duplicates", () => {
  const reply = sample.events.rows[0];
  const rows = [
    { ...reply, seq: 4 },
    { ...reply, seq: 2 },
    { ...reply, seq: 2 },
    { ...reply, seq: 1 },
    { ...reply, seq: 3 },
  ];

  assert.deepEqual(freshEvents(sample.events.rows, null), []);
  assert.deepEqual(freshEvents(rows, null), []);
  assert.deepEqual(freshEvents(rows, 1).map((event) => event.seq), [2, 3, 4]);
  assert.deepEqual(freshEvents(rows, 2).map((event) => event.seq), [3, 4]);
  assert.deepEqual(freshEvents(rows, 4).map((event) => event.seq), []);
});

test("unavailable or stale telemetry projects stale rows without live ages or slot state", () => {
  const row = sample.telemetry.rows[0];
  const sampled = sample.telemetry.sampled_at;
  assert.equal(feedFresh(sample.telemetry, sampled + 4999), true);
  assert.equal(feedFresh(sample.telemetry, sampled + 5000), false);
  for (const feed of [
    {...sample.telemetry, available: false, sampled_at: sampled + 4999},
    {...sample.telemetry, sampled_at: sampled},
  ]) {
    const projected = projectTelemetry(feed, sampled + 5000);
    assert.equal(projected.fresh, false);
    const stale = projected.rows[0];
    assert.deepEqual(
      {name: stale.name, task_id: stale.task_id, attempt: stale.attempt, phase: stale.phase},
      {name: row.name, task_id: row.task_id, attempt: row.attempt, phase: row.phase},
    );
    assert.deepEqual(
      [stale.status, stale.slot, stale.delayed, stale.elapsed_ms, stale.stage_elapsed_ms,
        stale.heartbeat_age_ms, stale.activity_age_ms],
      [null, null, false, null, null, null, null],
    );
    assert.equal(actorMap(projected.rows, []).get(row.attempt).detail, "Stale");
  }
  const fresh = projectTelemetry(sample.telemetry, sampled + 4999);
  assert.equal(fresh.fresh, true);
  assert.equal(fresh.rows[0], row);
});

test("taskSummary counts totals, done statuses, and blocked non-done tasks", () => {
  assert.deepEqual(taskSummary(sample.anvil.rows), {
    total: 2,
    done: 0,
    blocked: 1,
  });
  assert.deepEqual(taskSummary([]), { total: 0, done: 0, blocked: 0 });
  assert.equal(taskSummary([{status: "blocked", blockers: []}]).blocked, 1);

  const tasks = [
    { task_id: "api:T001", status: "claimed", blockers: [] },
    { task_id: "ui:T001", status: "ready", blockers: ["api:T001"] },
    { task_id: "ui:T002", status: "claimed", blockers: ["api:T001"] },
    { task_id: "api:T002", status: "done", blockers: ["ui:T001"] },
    { task_id: "api:T003", status: "claimed", blockers: ["claimed"] },
  ];
  assert.deepEqual(taskSummary(tasks), {
    total: 5,
    done: 1,
    blocked: 2,
  });
});
