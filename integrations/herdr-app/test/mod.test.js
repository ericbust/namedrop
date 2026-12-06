import assert from "node:assert/strict";
import { readFileSync, mkdtempSync, writeFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { execFile } from "node:child_process";
import { promisify } from "node:util";
import test from "node:test";
import { actions, addressRows, statusDisplay, roster } from "../mods/namedrop/model.js";
import { harness, response, terminal, textOf, find, deferred } from "./harness.js";

test("every key command reaches a real stub executable with the focused opaque terminal address", async () => {
  const directory = mkdtempSync(join(tmpdir(), "namedrop-mod-"));
  const binary = join(directory, "namedrop stub");
  const log = join(directory, "argv.jsonl");
  writeFileSync(binary, `#!/usr/bin/env node\nconst fs = require('node:fs'); fs.appendFileSync(process.env.ND_MOD_LOG, JSON.stringify(process.argv.slice(2)) + '\\n'); console.log(JSON.stringify({status:'ok',operation:'address.list',data:[]}));\n`, { mode: 0o755 });
  const tasks = [];
  try {
    const h = harness({ config: JSON.stringify({ namedrop: binary }), exec: (command, args) => {
      const task = promisify(execFile)(command, args, { env: { ...process.env, ND_MOD_LOG: log } }).then((result) => ({ ...result, code: 0 }));
      tasks.push(task); return task;
    } });
    await h.settle();
    for (const name of actions) await h.command(name);
    await Promise.all(tasks);
    await h.settle();
    const logged = readFileSync(log, "utf8").trim().split("\n").map(JSON.parse);
    assert.ok(logged.some((args) => JSON.stringify(args) === JSON.stringify(["hc", "roster", "--terminal", "t1b"])));
    for (const name of actions) assert.ok(logged.some((args) => JSON.stringify(args) === JSON.stringify(["hc", "action", name, "--terminal", "t1b"])));
    assert.deepEqual(h.notifications, []);
    h.view.close();
  } finally { rmSync(directory, { recursive: true, force: true }); }
});

test("ping receives commands without exec, toast, redraw, or UI bindings", async () => {
  const h = harness(); await h.settle();
  const before = { calls: h.calls.length, redraws: h.redraws, spawned: h.spawned, timers: h.timers.length };
  h.focus = null;
  await h.command("ping");
  await h.command("ping");
  assert.equal(h.calls.length, before.calls);
  assert.equal(h.redraws, before.redraws);
  assert.equal(h.spawned, before.spawned);
  assert.equal(h.timers.length, before.timers);
  assert.deepEqual(h.notifications, []);
  assert.deepEqual(h.runs, []);
  assert.ok(!actions.includes("ping"));
  const manifest = JSON.parse(readFileSync(new URL("../mods/namedrop/mod.json", import.meta.url), "utf8"));
  const keys = JSON.parse(readFileSync(new URL("../mods/namedrop/keys.json", import.meta.url), "utf8"));
  assert.ok(!manifest.palette.some((entry) => entry.command === "namedrop.ping"));
  assert.ok(!Object.values(keys.global).includes("namedrop.ping"));
  h.focus = { terminal: "t1b", space: "sp1" };
  await h.command("status");
  assert.deepEqual(h.calls.at(-1).args, ["hc", "action", "status", "--terminal", "t1b"]);
  h.view.close();
});

test("PATH fallback reads hc roster and accepts the address list envelope", async () => {
  const h = harness(); await h.settle();
  assert.deepEqual(h.calls[0], { binary: "namedrop", at: 0, args: ["hc", "roster", "--terminal", "t1b"] });
  await h.command("doctor");
  assert.equal(h.calls[1].binary, "namedrop");
  assert.deepEqual(addressRows(response([{ alias: "a", pane_id: "t1", retired: false }]).stdout), [{ alias: "a", pane_id: "t1", retired: false }]);
  assert.throws(() => addressRows('{"rows":[]}'), /Invalid/);
  assert.throws(() => addressRows('{"status":"error","error":{"message":"not activated"}}'), /not activated/);
});

test("nonzero actions toast stderr and rejected execs toast their error", async () => {
  const h = harness({ exec: async (_binary, args) => args[1] === "roster" ? response() : { code: 65, stderr: "raw refusal\nwith detail", stdout: "" } });
  await h.settle(); await h.command("name");
  assert.equal(h.notifications.length, 1);
  assert.equal(h.notifications[0].title, "raw refusal\nwith detail");
  assert.equal(h.notifications[0].level, "error");
  const missing = harness({ exec: async () => { throw new Error("binary missing"); } });
  await missing.settle(); await missing.command("status");
  assert.equal(missing.notifications[0].title, "binary missing");
});

test("commands capture focus before config or exec awaits and reject remote or absent targets", async () => {
  const h = harness(); await h.settle();
  h.view.command("name", h.cx); h.focus = { terminal: "t2", space: "sp1" }; await h.settle();
  assert.deepEqual(h.calls[1].args, ["hc", "action", "name", "--terminal", "t1b"]);
  const count = h.calls.length;
  h.focus.terminal = "machine/t1"; await h.command("name");
  h.focus.terminal = null; await h.command("status");
  await h.command("unknown");
  assert.equal(h.calls.length, count);
  assert.equal(h.notifications[0].title, "Focus a local terminal first.");
});

const expectedStatuses = [
  ["working", "●", "working", "working"], ["busy", "●", "working", "working"], ["running", "●", "working", "working"],
  ["blocked", "▲", "needs you", "blocked"], ["attention", "▲", "needs you", "blocked"],
  ["done", "○", "Done", "done"], ["idle", "●", "idle", "idle"], ["ready", "●", "idle", "idle"],
  ["empty", "○", "No agent", "muted"], ["none", "○", "No agent", "muted"],
  ["error", "○", "Error", "blocked"], ["unknown", "○", "unknown", "unknown"],
  ["auth_required-now", "○", "Auth required now", "unknown"],
  ["failed", "✕", "failed", "blocked"], ["held", "▲", "held", "blocked"], ["cancelled", "▲", "cancelled", "blocked"],
  ["sent", "●", "sent", "ansi4"], ["received", "●", "received", "ansi4"], ["settled", "●", "settled", "ansi4"],
  ["delivery_off", "✕", "delivery off", "blocked"], ["needs_you", "▲", "needs you", "blocked"],
  ["needs you", "▲", "needs you", "blocked"], ["off", "○", "Off", "unknown"],
];

test("status glyphs and words match Rust status_word followed by popup pills, with pinned theme tokens", () => {
  for (const [input, glyph, word, color] of expectedStatuses) {
    assert.deepEqual(statusDisplay(input), { glyph, word, color }, input);
    assert.deepEqual(statusDisplay(`  ${input.toUpperCase()}  `), { glyph, word, color }, input);
  }
  for (const value of [undefined, null, "", "  "]) {
    assert.deepEqual(statusDisplay(value), { glyph: "○", word: "unknown", color: "unknown" });
  }
});

test("roster renders literal Rust statuses, sorts aliases, and focuses row terminals", async () => {
  const h = harness(); await h.settle();
  h.terminals = expectedStatuses.map(([status], i) => terminal(`t${i}`, `a${String(i).padStart(2, "0")}`, status)).reverse();
  h.terminals.push(terminal("absent", "shell", null), terminal("other", "outside", "blocked", "sp2"), { ...terminal("dead", "finished"), state: "finished" }, terminal("remote/t1", "remote"));
  const tree = h.render(); const text = textOf(tree);
  for (const [i, [, glyph, word, color]] of expectedStatuses.entries()) {
    const row = find(tree, `namedrop-t${i}`);
    assert.ok(textOf(row).includes(`${glyph} ${word}`));
    assert.equal(row.items[0].items[1].color, color);
  }
  assert.ok(textOf(find(tree, "namedrop-absent")).includes("○ No agent"));
  assert.equal(find(tree, "namedrop-absent").items[0].items[1].color, "muted");
  assert.deepEqual(find(tree, "namedrop-roster").items.map((row) => row.nodeId), [
    ...expectedStatuses.map((_, i) => `namedrop-t${i}`), "namedrop-absent",
  ]);
  assert.ok(!text.includes("outside") && !text.includes("finished") && !text.includes("remote"));
  find(tree, "namedrop-t2").handlers.click();
  assert.deepEqual(h.runs, [{ name: "pane.focus", args: { terminal: "t2" } }]);
  h.terminals.find((item) => item.address === "t0").labels["namedrop.status"] = "blocked";
  assert.ok(textOf(find(h.render(), "namedrop-t0")).includes("▲ needs you"));
});

test("title redraws and idle failures never turn into repeated roster reads", async () => {
  const rejected = JSON.stringify({ protocol_version: "collab/v1", status: "rejected", operation: "address.list", error: { code: "operation_failed", message: "not activated" } });
  const h = harness({ exec: async () => ({ code: 65, stdout: rejected, stderr: "" }) }); await h.settle();
  for (let i = 0; i < 100; i++) { h.terminals[0].title = `spinner ${i}`; h.render(); }
  await h.advance(60000);
  assert.equal(h.calls.length, 1); assert.equal(h.timers.length, 0);
  assert.ok(textOf(h.render()).includes("not activated"));
});

test("roster needs no endpoint and ignores config and labels that claim a different core", async () => {
  const h = harness(); await h.settle();
  assert.deepEqual(h.calls[0].args, ["hc", "roster", "--terminal", "t1b"]);
  const configured = harness({ config: '{"endpoint":"hc:untrusted"}' });
  configured.terminals[0].labels["namedrop.endpoint"] = "hc:another-core";
  await configured.settle();
  assert.deepEqual(configured.calls[0].args, ["hc", "roster", "--terminal", "t1b"]);
  assert.ok(textOf(h.render()).includes("@writer"));
  await h.command("status");
  assert.deepEqual(h.calls[1].args, ["hc", "action", "status", "--terminal", "t1b"]);
});

test("unknown status labels cannot index inherited object properties", async () => {
  const h = harness(); await h.settle();
  for (const [status, word] of [["constructor", "Constructor"], ["__proto__", "Proto"], ["toString", "Tostring"]]) {
    h.terminals[0].labels["namedrop.status"] = status;
    assert.ok(textOf(h.render()).includes(`○ ${word}`));
  }
});

test("a missing active space never includes named headless terminals", () => {
  const headless = terminal("t1", "headless");
  delete headless.labels["herdr.space"];
  assert.deepEqual(roster([headless], [], undefined), []);
});

test("label changes read at most twice per second with one trailing read and no idle polling", async () => {
  const h = harness(); await h.settle();
  for (let i = 1; i <= 100; i++) { h.now = i; h.terminals[0].labels["namedrop.name"] = `writer${i}`; h.render(); }
  assert.equal(h.calls.length, 1);
  assert.equal(h.timers.filter((timer) => !timer.cancelled).length, 1);
  await h.advance(499); assert.equal(h.calls.length, 1);
  await h.advance(500); assert.deepEqual(h.calls.map((call) => call.at), [0, 500]);
  await h.advance(60000); h.render(); await h.settle();
  assert.equal(h.calls.length, 2);
  assert.equal(h.redraws, 3);
});

test("slow reads stay single flight and old scope results cannot populate a new space", async () => {
  const pending = deferred();
  const h = harness({ exec: async (_binary, args) => args.at(-1) === "t1b" ? pending.promise : response([{ alias: "fresh", pane_id: "t2" }]) });
  await h.settle();
  h.now = 1000; h.terminals[0].labels["namedrop.name"] = "changed"; h.render();
  assert.equal(h.calls.length, 1);
  h.focus = { terminal: "t2", space: "sp2" }; h.terminals = [terminal("t2", "fresh", "idle", "sp2")]; h.render();
  pending.resolve(response([{ alias: "stale", pane_id: "t1b" }])); await h.settle();
  assert.deepEqual(h.view.records, [{ alias: "fresh", pane_id: "t2" }]);
  assert.equal(h.calls.length, 2);
});

test("moving into an empty space cancels a pending refresh without reading an invalid scope", async () => {
  const h = harness(); await h.settle();
  h.now = 100; h.terminals[0].labels["namedrop.name"] = "renamed"; h.render();
  h.focus = { space: "empty", terminal: null }; h.render();
  await h.advance(1000);
  assert.equal(h.calls.length, 1);
  assert.ok(!textOf(h.render()).includes("renamed"));
});

test("first observations seed history and newly blocked agents toast only once", async () => {
  const h = harness(); await h.settle();
  h.terminals[0].status = "blocked"; h.render(); h.render(); await h.advance(h.now);
  assert.equal(h.notifications.length, 1);
  assert.equal(h.notifications[0].title, "@writer needs you");
  assert.deepEqual(h.notifications[0].action, { name: "agent.focus", args: { terminal: "t1b" } });
  h.terminals.push(terminal("t2", "new", "blocked")); h.render();
  assert.equal(h.notifications.length, 1);
});

test("saved aliases seed notice history when the address list arrives", async () => {
  const h = harness({ exec: async () => response([{ alias: "saved", pane_id: "t1b" }]) });
  delete h.terminals[0].labels["namedrop.name"];
  await h.settle(); h.render();
  assert.deepEqual(h.notifications, []);
  h.terminals[0].status = "blocked"; h.render(); await h.advance(h.now);
  assert.equal(h.notifications[0].title, "@saved needs you");
});

test("notifications are limited to one per second and queued bursts above three collapse", async () => {
  const h = harness(); await h.settle();
  h.view.toast({ title: "first" }, h.cx); await h.advance(h.now);
  for (let i = 1; i <= 5; i++) h.view.toast({ title: `next ${i}`, ...(i === 3 ? { level: "error" } : {}) }, h.cx);
  assert.equal(h.notifications.length, 1);
  await h.advance(999); assert.equal(h.notifications.length, 1);
  await h.advance(1000);
  assert.deepEqual(h.notifications.map((notice) => [notice.title, notice.at]), [["first", 0], ["5 more updates", 1000]]);
  assert.equal(h.notifications[1].action, undefined);
  assert.equal(h.notifications[1].level, "error");
  await h.advance(60000); assert.equal(h.notifications.length, 2);
});

test("close cancels command receiver and timers, and suppresses late effects", async () => {
  const pending = deferred();
  const h = harness({ exec: async () => pending.promise }); await h.settle();
  h.view.toast({ title: "first" }, h.cx); await h.advance(h.now); h.view.toast({ title: "pending" }, h.cx);
  h.view.close(h.cx); const redraws = h.redraws;
  pending.resolve(response()); await h.settle(); await h.advance(60000);
  assert.equal(h.redraws, redraws); assert.equal(h.notifications.length, 1);
  assert.equal(h.cancelled.length, 1);
  assert.ok(h.timers.every((timer) => timer.cancelled || timer.fired));
});

test("app check performs no process calls and invalid config cannot execute", async () => {
  const h = harness({ checking: true }); h.render(); await h.settle();
  assert.deepEqual(h.calls, []); assert.deepEqual(h.timers, []); h.view.close(h.cx);
  const bad = harness({ config: '{"namedrop":"relative/path"}' }); await bad.settle(); await bad.command("doctor");
  assert.equal(bad.calls.length, 0); assert.match(bad.notifications[0].title, /absolute binary path/);
});

test("all actions have palette entries and default keys avoid shipped app 0.1.20 collisions", () => {
  const mod = JSON.parse(readFileSync(new URL("../mods/namedrop/mod.json", import.meta.url)));
  assert.equal(mod.place, "none");
  assert.equal(mod.size, 240);
  assert.deepEqual(mod.palette.filter((entry) => entry.command !== "mod.open").map((entry) => entry.command).sort(), actions.map((name) => `namedrop.${name}`).sort());
  const keys = JSON.parse(readFileSync(new URL("../mods/namedrop/keys.json", import.meta.url)));
  const defaults = JSON.parse(readFileSync(new URL("./fixtures/herdr-app-0.1.20-keys.json", import.meta.url)));
  const occupied = new Set(Object.values(defaults).flatMap((section) => Object.keys(section)));
  for (const [key, command] of Object.entries(keys.global)) { assert.ok(!occupied.has(key), `${key} collides`); assert.ok(mod.palette.some((entry) => entry.command === command)); }
  assert.equal(keys.global["alt-shift-s"], "namedrop.status");
  assert.equal(keys.global["alt-shift-i"], "namedrop.name");
});


test("error toasts never open another mod copy", async () => {
  const h = harness({ exec: async (_binary, args) => args[1] === "roster" ? response() : { code: 1, stderr: "refused" } });
  await h.settle(); await h.command("doctor");
  assert.equal(h.notifications[0].action, undefined);
});

test("action error titles trim stderr, cap at 160 characters, and name the failed action for blank stderr", async () => {
  for (const [stderr, title] of [["  refusal\n  ", "refusal"], ["x".repeat(200), "x".repeat(159) + "…"], [" \n\t", "Namedrop doctor failed"], ["", "Namedrop doctor failed"]]) {
    const h = harness({ exec: async (_binary, args) => args[1] === "roster" ? response() : { code: 65, stderr } });
    await h.settle(); await h.command("doctor");
    assert.equal(h.notifications[0].title, title);
  }
});

test("needs-you notification waits for a timer outside render", async () => {
  const h = harness(); await h.settle();
  h.terminals[0].labels["namedrop.status"] = "blocked";
  assert.doesNotThrow(() => h.render());
  assert.equal(h.notifications.length, 0);
  await h.advance(0);
  assert.equal(h.notifications[0].title, "@writer needs you");
});

test("render schedules work with its own context, never the init context", async () => {
  const h = harness(); await h.settle();
  h.now = 100;
  h.contextUses.length = 0;
  h.terminals[0].labels["namedrop.name"] = "renamed";
  h.render();
  assert.deepEqual(h.contextUses, ["render"]);
});

test("pane focus alone never triggers a roster refresh", async () => {
  const h = harness(); h.terminals.push(terminal("t2", "second")); await h.settle();
  h.now = 1000; h.focus.terminal = "t2"; h.render(); await h.settle();
  assert.equal(h.calls.length, 1);
  h.terminals[0].labels["namedrop.name"] = "renamed"; h.render(); await h.settle();
  assert.equal(h.calls.length, 2);
  assert.equal(h.calls[1].args.at(-1), "t2");
});

test("needs-you toasts only observe the shown space and discard queued notices on a space change", async () => {
  const h = harness();
  h.terminals.push(terminal("t2", "other", "idle", "sp2")); await h.settle();
  h.terminals[1].status = "blocked"; h.render(); await h.advance(0);
  assert.deepEqual(h.notifications, []);
  h.view.toast({ title: "first" }, h.cx); await h.advance(0);
  h.terminals[0].status = "blocked"; h.render();
  h.focus = { space: "sp2", terminal: "t2" }; h.render();
  await h.advance(1000);
  assert.deepEqual(h.notifications.map((notice) => notice.title), ["first"]);
  h.terminals[1].status = "idle"; h.render();
  h.terminals[1].status = "blocked"; h.render(); await h.advance(2000);
  assert.equal(h.notifications.at(-1).title, "@other needs you");
});

test("closing before config resolves prevents an action exec", async () => {
  const config = deferred(); const h = harness({ config: config.promise });
  h.view.command("doctor", h.cx); await h.settle(); h.view.close(h.cx);
  config.resolve(null); await h.settle();
  assert.deepEqual(h.calls, []);
});

test("closing during an action exec prevents late success from changing refresh state", async () => {
  const pending = deferred();
  const h = harness({ exec: async (_binary, args) => args[1] === "roster" ? response() : pending.promise });
  await h.settle(); h.view.command("doctor", h.cx); await h.settle();
  const signature = h.view.signature; const redraws = h.redraws;
  h.view.close(h.cx); pending.resolve({ code: 0 }); await h.settle();
  assert.equal(h.view.signature, signature);
  assert.equal(h.redraws, redraws); assert.deepEqual(h.notifications, []);
});

test("closing while waiting for a command prevents dispatch of a late command", async () => {
  const h = harness(); await h.settle(); h.view.close(h.cx);
  const spawned = h.spawned; await h.command("doctor");
  assert.equal(h.spawned, spawned);
});

test("close cancels the pending roster read timer itself", async () => {
  const h = harness(); await h.settle();
  h.now = 100; h.terminals[0].labels["namedrop.name"] = "renamed"; h.render();
  const timer = h.timers.find((timer) => !timer.cancelled && !timer.fired && timer.at === 500);
  assert.ok(timer); h.view.close(h.cx);
  assert.equal(timer.cancelled, true);
});

test("changing scopes cancels the old roster timer immediately", async () => {
  const h = harness(); await h.settle();
  h.now = 100; h.terminals[0].labels["namedrop.name"] = "renamed"; h.render();
  const timer = h.timers.find((timer) => !timer.cancelled && !timer.fired && timer.at === 500);
  assert.ok(timer); h.focus = { space: "empty", terminal: null }; h.render();
  assert.equal(timer.cancelled, true);
});


test("blank statuses render the Rust unknown pill and named shell panes display no agent", () => {
  for (const status of [undefined, null, "", "   "]) {
    assert.deepEqual(statusDisplay(status), { glyph: "○", word: "unknown", color: "unknown" });
    const shell = terminal("shell", "shell"); shell.status = status;
    assert.deepEqual(roster([shell], [], "sp1")[0].status, { glyph: "○", word: "No agent", color: "muted" });
  }
});

test("unknown Rust status words capitalize and replace underscores and hyphens with spaces", () => {
  assert.deepEqual(statusDisplay(" WAITING_FOR-auth "), { glyph: "○", word: "Waiting for auth", color: "unknown" });
});

test("CI watches both Rust status sources on pull requests and pushes", () => {
  const workflow = readFileSync(new URL("../../../.github/workflows/herdr-app.yml", import.meta.url), "utf8");
  for (const source of ["src/agent_status_ui.rs", "src/popup_chrome.rs"]) {
    assert.equal(workflow.split(`- '${source}'`).length - 1, 2, source);
  }
});

test("a roster failure without JSON falls back to stderr, then the exit status", async () => {
  const withStderr = harness({ exec: async () => ({ code: 70, stdout: "", stderr: "  core crashed\n" }) }); await withStderr.settle();
  assert.ok(textOf(withStderr.render()).includes("core crashed"));
  const bare = harness({ exec: async () => ({ code: 69, stdout: "not json", stderr: "" }) }); await bare.settle();
  assert.ok(textOf(bare.render()).includes("Roster exited with status 69."));
});
