import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { statusDisplay } from "../mods/namedrop/model.js";
import { harness, terminal } from "./harness.js";

test("space changes retain queued error notices", async () => {
  const h = harness(); await h.settle();
  h.view.toast({ title: "first" }, h.cx); await h.advance(0);
  h.view.toast({ title: "action refused", level: "error" }, h.cx);
  h.terminals[0].status = "blocked"; h.render();
  h.focus = { space: "empty", terminal: null }; h.render();
  await h.advance(1000);
  assert.deepEqual(h.notifications.map((notice) => notice.title), ["first", "action refused"]);
});

async function overflow() {
  const h = harness();
  for (let i = 2; i <= 4; i++) h.terminals.push(terminal(`t${i}`, `agent${i}`));
  await h.settle();
  h.view.toast({ title: "first" }, h.cx); await h.advance(0);
  for (const terminal of h.terminals) terminal.status = "blocked";
  h.render();
  return h;
}

test("space changes discard needs-you overflow and preserve unscoped error counts", async () => {
  for (const withError of [false, true]) {
    const h = await overflow();
    if (withError) h.view.toast({ title: "action refused", level: "error" }, h.cx);
    h.focus = { space: "empty", terminal: null }; h.render();
    assert.equal(h.view.notices.delay(1000), withError ? 0 : null);
    await h.advance(1000);
    assert.deepEqual(h.notifications.map((notice) => notice.title), withError ? ["first", "1 more updates"] : ["first"]);
    if (withError) assert.equal(h.notifications[1].level, "error");
  }
});

test("a hidden copy checks the shown space when its toast timer fires", async () => {
  for (const burst of [false, true]) {
    const h = burst ? await overflow() : harness();
    await h.settle();
    if (!burst) { h.terminals[0].status = "blocked"; h.render(); }
    h.focus = { space: "elsewhere", terminal: "t9" };
    await h.advance(1000);
    assert.deepEqual(h.notifications.map((notice) => notice.title), burst ? ["first"] : []);
  }
});

test("needs_you and needs you aliases trigger a needs-you toast", async () => {
  for (const status of ["needs_you", "needs you", "NEEDS_YOU"]) {
    const h = harness(); await h.settle();
    h.terminals[0].status = status; h.render(); await h.advance(0);
    assert.equal(h.notifications[0]?.title, "@writer needs you", status);
  }
});

test("close cancels the toast timer itself", async () => {
  const h = harness(); await h.settle();
  h.view.toast({ title: "queued" }, h.cx);
  const timer = h.timers.find((timer) => !timer.fired && !timer.cancelled);
  assert.ok(timer);
  h.view.close(h.cx);
  assert.equal(timer.cancelled, true);
});

test("close releases queued notices", async () => {
  const h = harness(); await h.settle();
  h.view.toast({ title: "queued" }, h.cx);
  h.view.close(h.cx);
  assert.deepEqual(h.view.notices.pending, []);
});

test("close clears collapsed notices", async () => {
  const h = await overflow();
  assert.equal(h.view.notices.delay(1000), 0);
  h.view.close(h.cx);
  assert.equal(h.view.notices.take(1000), null);
});

function matchArms(source, name) {
  const body = source.match(new RegExp(`^.*fn ${name}\\([^\\n]*\\)[^{]*\\{\\n([\\s\\S]*?)^}`, "m"));
  assert.ok(body, `Cannot find Rust function ${name}`);
  const match = body[1].match(/match [^\n]+ \{\n([\s\S]*?)^    \};?$/m);
  assert.ok(match, `Cannot find match arms in Rust function ${name}`);
  return match[1].trim().split("\n").map((line) => {
    const arm = line.trim().match(/^((?:"[^"]*"(?:\s*\|\s*"[^"]*")*)|other) => (.*),$/);
    assert.ok(arm, `Cannot parse ${name} arm: ${line}`);
    return { inputs: arm[1] === "other" ? null : [...arm[1].matchAll(/"([^"]*)"/g)].map((part) => part[1]), expression: arm[2] };
  });
}

test("status rendering stays in sync with Rust status_word and pill match arms", () => {
  const words = matchArms(readFileSync(new URL("../../../src/agent_status_ui.rs", import.meta.url), "utf8"), "status_word");
  const pills = matchArms(readFileSync(new URL("../../../src/popup_chrome.rs", import.meta.url), "utf8"), "pill");
  const wordArms = words.map(({ inputs, expression }) => {
    const literal = expression.match(/^"([^"]*)"\.to_owned\(\)$/);
    assert.ok(literal || expression === "String::new()" || expression === "capitalize(other)", `Cannot parse status_word expression: ${expression}`);
    return { inputs, word: literal?.[1] ?? "" };
  });
  const pillArms = pills.map(({ inputs, expression }) => {
    const tuple = expression.match(/^\("([^"]*)", (?:"([^"]*)"|(other)), Color::\w+, Color::\w+\)$/);
    assert.ok(tuple, `Cannot parse pill expression: ${expression}`);
    return { inputs, glyph: tuple[1], word: tuple[3] ? null : tuple[2] };
  });
  assert.equal(words.at(-1).expression, "capitalize(other)");
  assert.equal(pillArms.at(-1).word, null);
  const inputs = new Set([...words, ...pills].flatMap((arm) => arm.inputs ?? []));
  for (const input of [...inputs]) if (input.includes(" ")) inputs.add(input.replaceAll(" ", "_"));
  inputs.add("future_status");
  for (const input of inputs) {
    const normalized = input.trim().toLowerCase();
    const label = normalized.replace(/[_-]/g, " ").replace(/\s+/g, " ").trim();
    const word = wordArms.find((arm) => arm.inputs?.includes(normalized))?.word ?? (label[0]?.toUpperCase() ?? "") + label.slice(1);
    const pill = pillArms.find((arm) => arm.inputs?.includes(word)) ?? pillArms.at(-1);
    const actual = statusDisplay(input);
    assert.deepEqual([actual.glyph, actual.word], [pill.glyph, pill.word ?? word], input);
  }
});
