import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

const template = readFileSync(new URL("../launcher/main.js", import.meta.url), "utf8");
const baseManifest = JSON.parse(readFileSync(new URL("../launcher/mod.json", import.meta.url), "utf8"));
const actions = { activate: "Activate", name: "Name this pane", manage: "Manage", doctor: "Doctor", status: "Agent status", tour: "Tour", channels: "Channels", pause: "Pause", resume: "Resume", deactivate: "Deactivate" };

async function launch(action, options = {}) {
  const calls = [], notices = [], closed = [], reads = [];
  let focus = options.terminal === undefined ? "t1" : options.terminal;
  let view;
  const api = {
    View: class {}, div: () => ({}), appHome: () => "/app", checking: () => options.checking ?? false,
    closeOverlay: (overlay) => { closed.push(overlay); view.close?.(); }, focused: () => ({ terminal: focus }),
    props: () => ({ overlay: "tiny" }), notify: (notice) => notices.push(notice),
    readTextFile: async (path) => { reads.push(path); focus = "t2"; return options.config ?? '{"namedrop":"/runtime/namedrop"}'; },
    exec: async (binary, args) => { calls.push({ binary, args }); return options.execute ? options.execute() : options.result ?? { code: 0 }; },
  };
  const source = template.replaceAll("__ACTION__", action).replaceAll("__TITLE__", actions[action])
    .replace(/^import .*;\n/gm, "").replace("export default class", "return class");
  const Mod = new Function(...Object.keys(api), source)(...Object.values(api));
  const tasks = [];
  view = new Mod(); view.init({}, { spawn(body) { tasks.push(body()); } });
  if (options.pending) {
    await new Promise(setImmediate);
    await options.pending({ calls, notices, closed, view });
  }
  await Promise.all(tasks);
  return { calls, notices, closed, reads, view };
}

test("all actions capture local focus, execute the configured launcher once, and close", async () => {
  assert.deepEqual(baseManifest, { place: "none", overlay: { width: 1, height: 1 } });
  for (const action of Object.keys(actions)) {
    const h = await launch(action);
    assert.deepEqual(h.calls, [{ binary: "/runtime/namedrop", args: ["hc", "action", action, "--terminal", "t1"] }]);
    assert.deepEqual(h.reads, [`/app/mods/namedrop-${action}/config.json`]);
    assert.deepEqual(h.closed, ["tiny"]);
    assert.deepEqual(h.notices, []);
  }
});

test("checking performs no reads, processes, notifications, or overlay changes", async () => {
  const h = await launch("name", { checking: true });
  assert.deepEqual([h.reads, h.calls, h.notices, h.closed], [[], [], [], []]);
});

test("missing and remote focus produces a short title, a full body, and closes", async () => {
  for (const terminal of [null, "remote/t1"]) {
    const h = await launch("activate", { terminal });
    assert.deepEqual(h.calls, []);
    assert.deepEqual(h.notices, [{ title: "Namedrop: Activate failed", body: "Focus a local terminal first.", level: "error" }]);
    assert.deepEqual(h.closed, ["tiny"]);
  }
});

test("structured action errors retain their complete message in the body", async () => {
  const message = "unsafe checkout ".repeat(80);
  const h = await launch("activate", { result: { code: 65, stdout: JSON.stringify({ error: { message } }), stderr: "fallback" } });
  assert.deepEqual(h.notices, [{ title: "Namedrop: Activate failed", body: message.trim(), level: "error" }]);
  assert.deepEqual(h.closed, ["tiny"]);
});

test("stderr and malformed config errors close without starting another mod", async () => {
  const h = await launch("doctor", { result: { code: 1, stderr: "core unavailable" } });
  assert.equal(h.notices[0].body, "core unavailable");
  for (const config of ['{}', '{"namedrop":"relative"}', 'bad-json']) {
    const invalid = await launch("name", { config });
    assert.deepEqual(invalid.calls, []); assert.equal(invalid.notices.length, 1); assert.deepEqual(invalid.closed, ["tiny"]);
  }
});

for (const failure of ["status", "rejection"]) {
  test(`launcher stays open while exec is pending, then reports ${failure} and closes`, async () => {
    let settle, reject;
    const execution = new Promise((resolve, fail) => { settle = resolve; reject = fail; });
    const h = await launch("activate", {
      execute: () => execution,
      pending: ({ calls, notices, closed }) => {
        assert.equal(calls.length, 1);
        assert.deepEqual(closed, [], "stay open until exec finishes so the failure toast survives");
        assert.deepEqual(notices, []);
        if (failure === "status") settle({ code: 1, stderr: "action refused" });
        else reject(new Error("action refused"));
      },
    });
    assert.deepEqual(h.closed, ["tiny"]);
    assert.deepEqual(h.notices, [{ title: "Namedrop: Activate failed", body: "action refused", level: "error" }]);
  });
}
