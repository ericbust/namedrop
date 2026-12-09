import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

const template = readFileSync(new URL("../popup/main.js", import.meta.url), "utf8");
const manifest = JSON.parse(readFileSync(new URL("../popup/mod.json", import.meta.url), "utf8"));
const pending = (address, extra = {}) => ({ address, state: "live", labels: { "namedrop.popup": "true" }, ...extra });

function launch(options = {}) {
  const opened = [], closed = [], notices = [], reads = [], events = [];
  const api = {
    View: class {}, div: () => ({}), checking: () => options.checking ?? false,
    closeOverlay: (id) => { closed.push(id); events.push("close"); },
    notify: (notice) => { notices.push(notice); events.push("notify"); if (options.notifyThrows) throw new Error("notice failed"); },
    openOverlay: (spec) => { opened.push(spec); events.push("open"); if (options.openThrows) throw new Error("cannot open"); },
    props: () => ({ overlay: "tiny" }), settings: () => options.settings ?? {},
    terminalRows: (address, from, count) => { reads.push([address, from, count]); return address === "viewed" ? [] : null; },
    terminals: () => { scans++; if (options.scanThrows) throw "scan failed";
      return typeof options.terminals === "function" ? options.terminals(scans) : options.terminals ?? []; },
  };
  let scans = 0, now = 0;
  const timers = [];
  const realNow = Date.now;
  Date.now = () => now;
  const source = template.replace(/^import .*;\n/gm, "").replace("export function", "function")
    .replace("export default class", "class");
  const { Mod, popupSize } = new Function(...Object.keys(api), source + "\nreturn { Mod: NamedropPopup, popupSize };")(...Object.values(api));
  const view = new Mod();
  let error;
  const cx = { timer: { after: (ms, body) => timers.push([ms, body]) } };
  try {
    try { view.init({}, cx); } catch (caught) { error = caught; }
    while (timers.length) {
      const [ms, body] = timers.shift();
      now += ms;
      if (options.closeAt !== undefined && now >= options.closeAt) { view.close(); }
      try { body(cx); } catch (caught) { error = caught; }
    }
  } finally { Date.now = realNow; }
  return { opened, closed, notices, reads, events, popupSize, error, scans, waited: now };
}

test("hidden entry opens every pending local popup as a centered terminal dialog and closes synchronously", () => {
  assert.deepEqual(manifest, { place: "none", overlay: { width: 1, height: 1 } });
  const h = launch({ terminals: [pending("t1"), pending("t2")] });
  assert.deepEqual(h.opened, ["t1", "t2"].map(terminal => ({ kind: "dialog", width: 706, height: 528,
    layout: { type: "block", content: { terminal } } })));
  assert.deepEqual(h.reads, [["t1", 0, 0], ["t2", 0, 0]]);
  assert.deepEqual(h.closed, ["tiny"]);
  assert.deepEqual(h.events, ["open", "open", "close"]);
  assert.deepEqual(h.notices, []);
});

test("viewed, remote, dead and unlabelled terminals are skipped", () => {
  const h = launch({ terminals: [pending("viewed"), pending("remote/t1"), pending("finished", { state: "finished" }),
    pending("lost", { state: "lost" }), pending("unlabelled", { labels: {} }), pending("boolean", { labels: { "namedrop.popup": true } }),
    pending("no-labels", { labels: undefined }), pending("t1")] });
  assert.deepEqual(h.reads, [["viewed", 0, 0], ["t1", 0, 0]]);
  assert.equal(h.opened.length, 1);
  assert.equal(h.opened[0].layout.content.terminal, "t1");
});

test("checking does nothing, and no candidates closes quietly", () => {
  const checking = launch({ checking: true, terminals: [pending("t1")] });
  assert.deepEqual([checking.opened, checking.closed, checking.notices, checking.reads], [[], [], [], []]);
  const empty = launch();
  assert.deepEqual([empty.opened, empty.closed, empty.notices], [[], ["tiny"], []]);
  assert.ok(empty.waited >= 2000 && empty.waited < 2100, String(empty.waited));
});

test("a popup the app learns about late still opens, then the mod closes", () => {
  const h = launch({ terminals: (scan) => scan < 4 ? [] : [pending("t1")] });
  assert.equal(h.scans, 4);
  assert.deepEqual(h.opened.map((spec) => spec.layout.content.terminal), ["t1"]);
  assert.deepEqual(h.events, ["open", "close"]);
});

test("a mod closed while waiting stops looking and opens nothing", () => {
  const h = launch({ terminals: (scan) => scan < 4 ? [] : [pending("t1")], closeAt: 100 });
  assert.deepEqual([h.opened, h.closed], [[], []]);
  assert.ok(h.scans <= 2, String(h.scans));
});

test("open or scan failures notify and always close; even a failed notification closes", () => {
  for (const options of [{ openThrows: true }, { scanThrows: true }, { openThrows: true, notifyThrows: true }]) {
    const h = launch({ terminals: [pending("t1")], ...options });
    assert.deepEqual(h.closed, ["tiny"]);
    assert.deepEqual(h.notices, [{ title: "Namedrop: popup failed", body: options.scanThrows ? "scan failed" : "cannot open", level: "error" }]);
    assert.equal(h.events.at(-1), "close");
    assert.equal(Boolean(h.error), Boolean(options.notifyThrows));
  }
});

test("size follows font, cell multipliers and numeric or vertical/horizontal padding without double zoom", () => {
  const size = launch().popupSize;
  assert.deepEqual(size({}), { width: 706, height: 528 });
  assert.deepEqual(size({ font_size: 20 }), { width: 1008, height: 754 });
  assert.deepEqual(size({ font_size: 20, terminal_cell_width: 1.5, terminal_line_height: 2 }), { width: 1512, height: 1508 });
  assert.deepEqual(size({ terminal_padding: 10 }), { width: 726, height: 548 });
  assert.deepEqual(size({ terminal_padding: [10, 6] }), { width: 718, height: 548 });
  for (const zoom of [0.5, 1, 2, 3]) assert.deepEqual(size({ zoom }), size({}));
});
