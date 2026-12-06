import test from "node:test";
import assert from "node:assert/strict";
import { harness, terminal } from "./harness.js";

function popup(address) {
  const value = terminal(address, "");
  value.labels["namedrop.popup"] = "true";
  return value;
}

test("popup view dismissal and replacement retire only the detached popup", async () => {
  const h = harness(); await h.settle();
  h.terminals.push(popup("t2")); h.views.add("t2"); h.render();
  await h.advance(250);
  assert.deepEqual(h.runs, []);
  h.terminals.push(popup("t3")); h.views.delete("t2"); h.views.add("t3"); h.render();
  await h.advance(750);
  assert.ok(h.runs.length > 0);
  assert.ok(h.runs.every((call) => call.name === "terminal.kill" && call.args.terminal === "t2"));
  h.terminals = h.terminals.filter((value) => value.address !== "t2");
  h.views.delete("t3");
  await h.advance(1000);
  assert.deepEqual(h.runs.at(-1), { name: "terminal.kill", args: { terminal: "t3" } });
});

test("startup grace allows attachment and retires a popup dismissed before observation", async () => {
  const h = harness(); await h.settle();
  h.terminals.push(popup("t2"), popup("t3")); h.render();
  await h.advance(4750);
  assert.deepEqual(h.runs, []);
  h.views.add("t3");
  await h.advance(5000);
  assert.deepEqual(h.runs, [{ name: "terminal.kill", args: { terminal: "t2" } }]);
});

test("ordinary and remote terminals never enter popup ownership and idle polling stops", async () => {
  const h = harness(); await h.settle();
  h.terminals.push(popup("remote/t2")); h.render();
  await h.advance(10000);
  assert.deepEqual(h.runs, []);
  assert.equal(h.view.popupTimer, undefined);
  h.terminals.push(popup("t3")); h.views.add("t3"); h.render();
  await h.advance(10250);
  h.terminals = h.terminals.filter((value) => value.address !== "t3");
  h.views.delete("t3");
  await h.advance(10500);
  assert.equal(h.view.popupTimer, null);
  assert.equal(h.view.popups.size, 0);
  assert.deepEqual(h.runs, []);
});
