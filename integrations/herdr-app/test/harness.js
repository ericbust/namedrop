import { readFileSync } from "node:fs";
import * as model from "../mods/namedrop/model.js";

class Element {
  constructor(id) { this.nodeId = id; this.items = []; this.handlers = {}; }
  id(value) { this.nodeId = value; return this.proxy; }
  child(value) { this.items.push(value); return this.proxy; }
  children(values) { this.items.push(...values); return this.proxy; }
  when(condition, body) { return condition ? body(this.proxy) : this.proxy; }
  on_click(handler) { this.handlers.click = handler; return this.proxy; }
  text_color(value) { this.color = value; return this.proxy; }
}

function element(id) {
  const value = new Element(id);
  value.proxy = new Proxy(value, { get(target, key) {
    if (key in target) return typeof target[key] === "function" ? target[key].bind(target) : target[key];
    return () => target.proxy;
  } });
  return value.proxy;
}

export const terminal = (address, alias, status = "idle", space = "sp1") => ({ address, state: "live", status, labels: {
  "herdr.space": space, "namedrop.name": alias,
} });
export const response = (rows = []) => ({ code: 0, stdout: JSON.stringify({ status: "ok", operation: "address.list", data: rows }), stderr: "" });

export function harness(options = {}) {
  const h = { now: 0, terminals: [terminal("t1b", "writer")], focus: { terminal: "t1b", space: "sp1" },
    layout: options.layout ?? "main", views: new Set(), calls: [], notifications: [], runs: [], timers: [], errors: [], commands: [], cancelled: [], redraws: 0, spawned: 0, contextUses: [] };
  const context = (kind) => ({
    notify() { h.redraws++; }, stop_propagation() {},
    spawn(body) {
      h.spawned++; h.contextUses.push(kind);
      const task = { cancel: () => h.cancelled.push(task) };
      Promise.resolve().then(() => body(context("task"))).catch((error) => h.errors.push(error));
      return task;
    },
    timer: { after(delay, body) {
      h.contextUses.push(kind);
      const timer = { at: h.now + delay, body, cancel: () => { timer.cancelled = true; } };
      h.timers.push(timer);
      return timer;
    } },
  });
  const cx = context("event");
  const api = {
    View: class {}, div: element, v_flex: element, h_flex: element, Button: { new: element },
    terminalRows: (terminal) => h.views.has(terminal) ? { total: 0, rows: [] } : null,
    terminals: () => h.terminals, focused: () => h.focus, spaces: () => [{ id: h.focus?.space ?? "sp1", active: true }],
    theme: () => Object.fromEntries(["foreground", "muted", "hover", "working", "blocked", "done", "idle", "unknown", "ansi4"].map((key) => [key, key])),
    run: (name, args) => h.runs.push({ name, args }),
    exec: async (binary, args) => { h.calls.push({ binary, args, at: h.now }); return options.exec ? options.exec(binary, args) : response(); },
    appHome: () => "/scratch/app-home", readTextFile: async (path) => path.endsWith("/installed.json")
      ? (options.installed === undefined ? JSON.stringify({ "layout:main": {} }) : options.installed)
      : options.config === undefined ? null : options.config,
    shared: () => h.layout,
    checking: () => options.checking ?? false, props: () => options.props === undefined ? { overlay: "mod-namedrop" } : options.props,
    nextCommand: () => new Promise((resolve) => h.commands.push(resolve)),
    notify: (notice) => {
      if (h.rendering) throw new Error("notify during render");
      h.notifications.push({ ...notice, at: h.now });
    },
    ...model, Date: { now: () => h.now },
  };
  const source = readFileSync(new URL("../mods/namedrop/main.js", import.meta.url), "utf8")
    .replace(/^import .*;\n/gm, "").replace("export default class", "return class");
  const Mod = new Function(...Object.keys(api), source)(...Object.values(api));
  h.view = new Mod();
  h.cx = cx;
  h.view.init({}, context("init"));
  h.settle = async () => {
    for (let i = 0; i < 20; i++) await Promise.resolve();
    if (h.errors.length) throw h.errors[0];
  };
  h.advance = async (until) => {
    for (;;) {
      const timer = h.timers.filter((timer) => !timer.cancelled && !timer.fired && timer.at <= until).sort((a, b) => a.at - b.at)[0];
      if (!timer) break;
      h.now = timer.at; timer.fired = true; timer.body(context("timer")); await h.settle();
    }
    h.now = until;
    await h.settle();
  };
  h.command = async (name) => { h.commands.shift()(name); await h.settle(); await h.advance(h.now); };
  h.render = () => {
    h.rendering = true;
    try { return h.view.render(context("render")); } finally { h.rendering = false; }
  };
  return h;
}

export function textOf(tree) {
  return typeof tree === "string" ? tree : (tree?.items ?? []).map(textOf).join(" ");
}
export function find(tree, id) {
  if (tree?.nodeId === id) return tree;
  for (const child of tree?.items ?? []) { const result = find(child, id); if (result) return result; }
}
export function deferred() { let resolve; const promise = new Promise((done) => { resolve = done; }); return { promise, resolve }; }
