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
    for (const name of actions) assert.ok(logged.some((args) => JSON.stringify(args) === JSON.stringify(["hc", "action", name, "--terminal", "t1b"])));
    assert.deepEqual(h.notifications, []);
    h.view.close();
  } finally { rmSync(directory, { recursive: true, force: true }); }
});

test("PATH fallback and explicit roster scope use the current address list envelope", async () => {
  const h = harness(); await h.settle();
  assert.deepEqual(h.calls[0], { binary: "namedrop", at: 0, args: ["address", "list", "--json", "--endpoint", "hc:core1", "--space", "sp1", "--pane", "t1b"] });
  await h.command("doctor");
  assert.equal(h.calls[1].binary, "namedrop");
  assert.deepEqual(addressRows(response([{ alias: "a", pane_id: "t1", retired: false }]).stdout), [{ alias: "a", pane_id: "t1", retired: false }]);
  assert.throws(() => addressRows('{"rows":[]}'), /Invalid/);
  assert.throws(() => addressRows('{"status":"error","error":{"message":"not activated"}}'), /not activated/);
});

test("nonzero actions toast stderr and rejected execs toast their error", async () => {
  const h = harness({ exec: async (_binary, args) => args[0] === "address" ? response() : { code: 65, stderr: "raw refusal\nwith detail", stdout: "" } });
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

test("roster renders every status with theme colors and focuses row terminals", async () => {
  const h = harness(); await h.settle();
  const statuses = ["working", "blocked", "done", "idle", "empty", "error", null, "busy", "running", "ready", "attention", "none", "auth"];
  h.terminals = statuses.map((status, i) => terminal(`t${i}`, `a${i}`, status));
  h.terminals.push(terminal("other", "outside", "blocked", "sp2"), { ...terminal("dead", "finished"), state: "finished" }, terminal("remote/t1", "remote"));
  h.terminals[0].labels["namedrop.status"] = "done";
  const tree = h.render(); const text = textOf(tree);
  for (const status of statuses.slice(1)) { const display = statusDisplay(status); assert.ok(text.includes(`${display.glyph} ${display.word}`), String(status)); }
  assert.ok(!text.includes("outside") && !text.includes("finished") && !text.includes("remote"));
  for (const [id, expectedColor] of [["t1", "blocked"], ["t2", "done"], ["t3", "idle"], ["t4", "muted"], ["t6", "unknown"]]) {
    const statusText = find(tree, `namedrop-${id}`).items[0].items[1];
    assert.equal(statusText.color, expectedColor);
  }
  find(tree, "namedrop-t2").handlers.click();
  assert.deepEqual(h.runs, [{ name: "pane.focus", args: { terminal: "t2" } }]);
});

test("title redraws and idle failures never turn into repeated roster reads", async () => {
  const h = harness({ exec: async () => ({ code: 65, stderr: "not activated" }) }); await h.settle();
  for (let i = 0; i < 100; i++) { h.terminals[0].title = `spinner ${i}`; h.render(); }
  await h.advance(60000);
  assert.equal(h.calls.length, 1); assert.equal(h.timers.length, 0);
  assert.ok(textOf(h.render()).includes("not activated"));
});

test("missing endpoint keeps label rows and commands usable while config can supply the roster endpoint", async () => {
  const h = harness(); delete h.terminals[0].labels["namedrop.endpoint"]; await h.settle();
  assert.equal(h.calls.length, 0); assert.ok(textOf(h.render()).includes("@writer"));
  await h.command("status"); assert.deepEqual(h.calls[0].args, ["hc", "action", "status", "--terminal", "t1b"]);
  const configured = harness({ config: '{"endpoint":"hc:configured"}' });
  delete configured.terminals[0].labels["namedrop.endpoint"]; await configured.settle();
  assert.equal(configured.calls[0].args[4], "hc:configured");
});

test("unknown status labels cannot index inherited object properties", async () => {
  const h = harness(); await h.settle();
  for (const status of ["constructor", "__proto__", "toString"]) {
    h.terminals[0].labels["namedrop.status"] = status;
    assert.ok(textOf(h.render()).includes(`? ${status.toLowerCase()}`));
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
  const h = harness({ exec: async (_binary, args) => args.includes("sp1") ? pending.promise : response([{ alias: "fresh", pane_id: "t2" }]) });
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
  h.terminals[0].status = "blocked"; h.render(); h.render();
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
  h.terminals[0].status = "blocked"; h.render();
  assert.equal(h.notifications[0].title, "@saved needs you");
});

test("notifications are limited to one per second and queued bursts above three collapse", async () => {
  const h = harness(); await h.settle();
  h.view.toast({ title: "first" }, h.cx);
  for (let i = 1; i <= 5; i++) h.view.toast({ title: `next ${i}`, ...(i === 3 ? { level: "error" } : {}) }, h.cx);
  assert.equal(h.notifications.length, 1);
  await h.advance(999); assert.equal(h.notifications.length, 1);
  await h.advance(1000);
  assert.deepEqual(h.notifications.map((notice) => [notice.title, notice.at]), [["first", 0], ["5 more updates", 1000]]);
  assert.deepEqual(h.notifications[1].action, { name: "mod.open", args: { name: "namedrop" } });
  assert.equal(h.notifications[1].level, "error");
  await h.advance(60000); assert.equal(h.notifications.length, 2);
});

test("close cancels command receiver and timers, and suppresses late effects", async () => {
  const pending = deferred();
  const h = harness({ exec: async () => pending.promise }); await h.settle();
  h.view.toast({ title: "first" }, h.cx); h.view.toast({ title: "pending" }, h.cx);
  h.view.close(h.cx); const redraws = h.redraws;
  pending.resolve(response()); await h.settle(); await h.advance(60000);
  assert.equal(h.redraws, redraws); assert.equal(h.notifications.length, 1);
  assert.equal(h.cancelled.length, 1);
  assert.ok(h.timers.every((timer) => timer.cancelled));
});

test("app check performs no process calls and invalid config cannot execute", async () => {
  const h = harness({ checking: true }); h.render(); await h.settle();
  assert.deepEqual(h.calls, []); assert.deepEqual(h.timers, []); h.view.close(h.cx);
  const bad = harness({ config: '{"namedrop":"relative/path"}' }); await bad.settle(); await bad.command("doctor");
  assert.equal(bad.calls.length, 0); assert.match(bad.notifications[0].title, /absolute binary path/);
});

test("all actions have palette entries and default keys avoid shipped app 0.1.20 collisions", () => {
  const mod = JSON.parse(readFileSync(new URL("../mods/namedrop/mod.json", import.meta.url)));
  assert.equal(mod.place, "right");
  assert.equal(mod.size, 240);
  assert.deepEqual(mod.palette.map((entry) => entry.command).sort(), actions.map((name) => `namedrop.${name}`).sort());
  const keys = JSON.parse(readFileSync(new URL("../mods/namedrop/keys.json", import.meta.url)));
  const defaults = JSON.parse(readFileSync(new URL("./fixtures/herdr-app-0.1.20-keys.json", import.meta.url)));
  const occupied = new Set(Object.values(defaults).flatMap((section) => Object.keys(section)));
  for (const [key, command] of Object.entries(keys.global)) { assert.ok(!occupied.has(key), `${key} collides`); assert.ok(mod.palette.some((entry) => entry.command === command)); }
  assert.equal(keys.global["alt-shift-s"], "namedrop.status");
  assert.equal(keys.global["alt-shift-i"], "namedrop.name");
});
