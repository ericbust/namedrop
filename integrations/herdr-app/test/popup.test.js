import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

const template = readFileSync(new URL("../popup/main.js", import.meta.url), "utf8");
const manifest = JSON.parse(readFileSync(new URL("../popup/mod.json", import.meta.url), "utf8"));
const pending = (address, extra = {}) => ({ address, state: "live", labels: { "namedrop.popup": "true" }, ...extra });

async function launch(options = {}) {
  const opened = [], closed = [], notices = [], reads = [], files = [], events = [];
  const api = {
    View: class {}, div: () => ({}), appHome: () => options.appHome ?? "/app", checking: () => options.checking ?? false,
    closeOverlay: (id) => { closed.push(id); events.push("close"); },
    notify: (notice) => { notices.push(notice); events.push("notify"); if (options.notifyThrows) throw new Error("notice failed"); },
    openOverlay: (spec) => { opened.push(spec); events.push("open"); if (options.openThrows) throw new Error("cannot open"); },
    props: () => ({ overlay: "tiny" }), settings: () => options.settings ?? {},
    readTextFile: async (path) => {
      files.push(path);
      if (options.read) return options.read(path);
      return path.endsWith("/config.json") ? options.config ?? '{"request":"/state/hc/popup-request.json"}'
        : options.request ?? '{"terminal":"t2","socket":"/app/herdr-app.sock"}';
    },
    terminalRows: (address, from, count) => { reads.push([address, from, count]); return address === "viewed" ? [] : null; },
    terminals: () => { scans++; if (options.scanThrows) throw "scan failed";
      return typeof options.terminals === "function" ? options.terminals(scans) : options.terminals ?? []; },
  };
  let scans = 0, now = 0;
  const timers = [], tasks = [];
  const realNow = Date.now;
  Date.now = () => now;
  const source = template.replace(/^import .*;\n/gm, "").replace("export function", "function")
    .replace("export default class", "class");
  const { Mod, popupSize } = new Function(...Object.keys(api), source + "\nreturn { Mod: NamedropPopup, popupSize };")(...Object.values(api));
  const view = new Mod();
  let error;
  const cx = { spawn: (body) => tasks.push(body()), timer: { after: (ms, body) => timers.push([ms, body]) } };
  try {
    try {
      view.init({}, cx);
      if (options.pending) await options.pending(view);
      await Promise.all(tasks);
    } catch (caught) { error = caught; }
    while (timers.length) {
      const [ms, body] = timers.shift();
      now += ms;
      if (options.closeAt !== undefined && now >= options.closeAt) { view.close(); }
      try { body(cx); } catch (caught) { error = caught; }
    }
  } finally { Date.now = realNow; }
  return { opened, closed, notices, reads, files, events, popupSize, error, scans, waited: now };
}

test("hidden entry reads the request and opens only its exact terminal", async () => {
  assert.deepEqual(manifest, { place: "none", overlay: { width: 1, height: 1 } });
  const h = await launch({ terminals: [pending("t1"), pending("t2")] });
  assert.deepEqual(h.opened, [{ kind: "dialog", width: 706, height: 528,
    layout: { type: "block", content: { terminal: "t2" } } }]);
  assert.deepEqual(h.files, ["/app/mods/namedrop-popup/config.json", "/state/hc/popup-request.json"]);
  assert.deepEqual(h.reads, [["t2", 0, 0]]);
  assert.deepEqual(h.events, ["open", "close"]);
  assert.deepEqual(h.notices, []);
});

test("stale live unviewed previous popup cannot steal the new popup's dialog", async () => {
  const stale = pending("t1");
  const h = await launch({ terminals: (scan) => scan < 4 ? [stale] : [stale, pending("t2")] });
  assert.equal(h.scans, 4);
  assert.equal(h.waited, 150);
  assert.deepEqual(h.reads, [["t2", 0, 0]]);
  assert.deepEqual(h.opened.map((spec) => spec.layout.content.terminal), ["t2"]);
  assert.deepEqual(h.closed, ["tiny"]);
});

test("an app home with a trailing slash reads the same config", async () => {
  const h = await launch({ appHome: "/app/", terminals: [pending("t2")] });
  assert.deepEqual(h.files, ["/app/mods/namedrop-popup/config.json", "/state/hc/popup-request.json"]);
  assert.deepEqual(h.opened.map((spec) => spec.layout.content.terminal), ["t2"]);
  assert.deepEqual(h.notices, []);
  assert.deepEqual(h.closed, ["tiny"]);
});

test("an already viewed exact terminal closes without opening another dialog", async () => {
  const h = await launch({ terminals: [pending("viewed")], request: '{"terminal":"viewed","socket":"/app/herdr-app.sock"}' });
  assert.deepEqual(h.reads, [["viewed", 0, 0]]);
  assert.deepEqual([h.opened, h.closed, h.notices], [[], ["tiny"], []]);
});

test("missing, remote and dead addresses never open and leave the failure to Namedrop", async () => {
  for (const terminals of [[], [pending("remote/t2")], [pending("t2", { state: "finished" })], [pending("t2", { state: "lost" })]]) {
    const h = await launch({ terminals });
    assert.deepEqual([h.opened, h.closed, h.reads], [[], ["tiny"], []]);
    assert.equal(h.waited, 2000);
    assert.deepEqual(h.notices, []);
  }
});

test("checking performs no file reads or overlay changes", async () => {
  const h = await launch({ checking: true });
  assert.deepEqual([h.files, h.opened, h.closed, h.notices, h.reads], [[], [], [], [], []]);
});

test("invalid config or request notifies and closes without opening", async () => {
  for (const options of [
    { config: "{}" }, { config: '{"request":"relative"}' }, { config: "bad-json" },
    { request: "{}" }, { request: "bad-json" }, { request: '{"terminal":"remote/t2","socket":"/app/herdr-app.sock"}' },
    { read: async () => { throw new Error("read failed"); } },
  ]) {
    const h = await launch(options);
    assert.deepEqual([h.opened, h.closed], [[], ["tiny"]]);
    assert.equal(h.notices.length, 1);
  }
});

test("a request naming another socket spelling still opens its exact terminal", async () => {
  const h = await launch({ terminals: [pending("t2")], request: '{"terminal":"t2","socket":"/private/app/herdr-app.sock"}' });
  assert.deepEqual(h.opened.map((spec) => spec.layout.content.terminal), ["t2"]);
  assert.deepEqual(h.notices, []);
});

test("a mod closed while reading or retrying opens nothing and posts no error", async () => {
  let release;
  const config = new Promise((resolve) => { release = resolve; });
  const reading = await launch({ read: () => config, pending: (view) => { view.close(); release('{"request":"/state/hc/popup-request.json"}'); } });
  assert.deepEqual([reading.files, reading.opened, reading.closed, reading.notices], [["/app/mods/namedrop-popup/config.json"], [], [], []]);
  const retrying = await launch({ terminals: (scan) => scan < 4 ? [] : [pending("t2")], closeAt: 100 });
  assert.deepEqual([retrying.opened, retrying.closed, retrying.notices], [[], [], []]);
  assert.equal(retrying.scans, 2);
});

test("open and scan failures notify and close even if notification throws", async () => {
  for (const options of [{ openThrows: true }, { scanThrows: true }, { openThrows: true, notifyThrows: true }]) {
    const h = await launch({ terminals: [pending("t2")], ...options });
    assert.deepEqual(h.closed, ["tiny"]);
    assert.deepEqual(h.notices, [{ title: "Namedrop: popup failed", body: options.scanThrows ? "scan failed" : "cannot open", level: "error" }]);
    assert.equal(h.events.at(-1), "close");
    assert.equal(Boolean(h.error), Boolean(options.notifyThrows));
  }
});

test("size follows font, cell multipliers and padding without double zoom", async () => {
  const size = (await launch()).popupSize;
  assert.deepEqual(size({}), { width: 706, height: 528 });
  assert.deepEqual(size({ font_size: 20 }), { width: 1008, height: 754 });
  assert.deepEqual(size({ font_size: 20, terminal_cell_width: 1.5, terminal_line_height: 2 }), { width: 1512, height: 1508 });
  assert.deepEqual(size({ terminal_padding: 10 }), { width: 726, height: 548 });
  assert.deepEqual(size({ terminal_padding: [10, 6] }), { width: 718, height: 548 });
  for (const zoom of [0.5, 1, 2, 3]) assert.deepEqual(size({ zoom }), size({}));
});
