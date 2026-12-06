import test from "node:test";
import assert from "node:assert/strict";
import { harness } from "./harness.js";

test("reply toast command reaches notify through the existing command queue", async () => {
  const h = harness();
  await h.settle();
  await h.command('toast:' + JSON.stringify({ title: "Reply from @beta", body: 'quoted "reply"' }));
  assert.equal(h.notifications.length, 1);
  assert.equal(h.notifications[0].title, "Reply from @beta");
  assert.equal(h.notifications[0].body, 'quoted "reply"');
  await h.command("toast:{bad");
  await h.command('toast:' + JSON.stringify({ title: "x".repeat(161), body: "" }));
  await h.command('toast:' + JSON.stringify({ title: "ok", body: "x".repeat(1025) }));
  assert.equal(h.notifications.length, 1);
});
