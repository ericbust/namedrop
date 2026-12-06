import assert from "node:assert/strict";
import test from "node:test";
import { readFileSync } from "node:fs";
import { harness, find, textOf, deferred, response } from "./harness.js";
import { actions, actionLabels } from "../mods/namedrop/model.js";

test("overlay offers docking with one confirmation note and absolute configured execution", async () => {
  const h = harness({ config: JSON.stringify({namedrop:"/scratch/namedrop"}) }); await h.settle();
  assert.match(textOf(h.render()), /Dock on the right/);
  const before = h.calls.length;
  find(h.render(), "namedrop-dock").handlers.click({}, h.cx); await h.settle();
  assert.equal(h.calls.length, before);
  assert.equal(textOf(h.render()).match(/stops receiving Herdr layout updates/g).length, 1);
  assert.match(textOf(h.render()), /Docking makes a personal copy/);
  assert.doesNotMatch(textOf(h.render()), /edits.*in place/);
  find(h.render(), "namedrop-dock").handlers.click({}, h.cx); await h.settle();
  assert.deepEqual(h.calls.at(-1), {binary:"/scratch/namedrop", args:["hc","dock"], at:0});
  h.view.close();
});
test("all action buttons work before docking and labels come from the action table", async () => {
  const h = harness(); await h.settle();
  for (const name of actions) {
    const button=find(h.render(), `namedrop-action-${name}`);
    assert.equal(textOf(button),actionLabels[name]);
    button.handlers.click({},h.cx); await h.settle();
    assert.ok(h.calls.some(c=>JSON.stringify(c.args)===JSON.stringify(["hc","action",name,"--terminal","t1b"])));
  }
  h.view.close();
});
test("duplicate confirmation cannot start concurrent docking and failures remain visible", async () => {
  const pending=deferred(); const h=harness({config:'{"namedrop":"/scratch/nd"}',exec:(_binary,args)=>args[1]==="dock"?pending.promise:response()});
  await h.settle();h.view.dock(h.cx);await h.settle();h.view.dock(h.cx);h.view.dock(h.cx);await h.settle();
  assert.equal(h.calls.filter(c=>c.args[1]==="dock").length,1);
  pending.resolve({code:1,stdout:JSON.stringify({status:"error",error:{message:"layout is read only"}}),stderr:""});await h.settle();assert.match(textOf(h.render()),/layout is read only/);h.view.close();
});
test("checking has no tasks, reads, execs, commands or docking side effects", async () => {
  const h=harness({checking:true});h.render();h.view.dock(h.cx);await h.settle();
  assert.equal(h.spawned,0);assert.equal(h.calls.length,0);assert.equal(h.commands.length,0);h.view.close();
});
test("palette opens the panel even while no mod instance is shown", () => {
  const manifest=JSON.parse(readFileSync(new URL('../mods/namedrop/mod.json',import.meta.url)));
  assert.equal(manifest.place,"none");assert.ok(manifest.palette.some(item=>item.command==="mod.open"&&item.args?.name==="namedrop"));
});
test("owned dock copy keeps the roster primary while commands stay available", async () => {
  const h=harness({props:{namedropOwner:"namedrop-dock-v1"}});await h.settle();
  assert.equal(find(h.render(),"namedrop-dock"),undefined);
  assert.equal(find(h.render(),"namedrop-action-name"),undefined);
  assert.ok(find(h.render(),"namedrop-roster"));
  await h.command("name");assert.ok(h.calls.some(c=>c.args[1]==="action"&&c.args[2]==="name"));h.view.close();
});
test("closing while config is pending never executes docking", async () => {
  const h=harness({config:'{"namedrop":"/scratch/nd"}'});h.view.dock(h.cx);h.view.dock(h.cx);h.view.close();await h.settle();
  assert.equal(h.calls.filter(c=>c.args[1]==="dock").length,0);
});

for (const props of [null, {}, { namedropOwner: "someone-else" }]) {
  test(`panel with ${JSON.stringify(props)} props has no overlay controls`, async () => {
    const h = harness({ props }); await h.settle();
    assert.equal(find(h.render(), "namedrop-dock"), undefined);
    for (const name of actions) assert.equal(find(h.render(), `namedrop-action-${name}`), undefined);
    assert.ok(find(h.render(), "namedrop-roster"));
    h.view.dock(h.cx); await h.settle(); h.view.dock(h.cx); await h.settle();
    assert.equal(h.calls.filter(call => call.args[1] === "dock").length, 0);
    h.view.close();
  });
}
test("host overlay context wins over ownership props and closes its own overlay", async () => {
  const h = harness({ props: { overlay: "overlay-123", namedropOwner: "namedrop-dock-v1" } });
  await h.settle();
  assert.ok(find(h.render(), "namedrop-dock"));
  for (const name of actions) assert.ok(find(h.render(), `namedrop-action-${name}`));
  h.view.dock(h.cx); await h.settle(); h.view.dock(h.cx); await h.settle();
  assert.deepEqual(h.runs.at(-1), { name: "overlay.close", args: { id: "overlay-123" } });
  h.view.close();
});
for (const [result, message] of [
  [{ code: 2, stdout: "invalid JSON", stderr: "  cannot connect  " }, "cannot connect"],
  [{ code: 3, stdout: '{"error":{"message":"  "}}', stderr: "" }, "Namedrop docking exited with status 3."],
  [{ code: 4, stdout: '{"error":{"message":"  layout changed  "}}', stderr: "wrong fallback" }, "layout changed"],
]) {
  test(`docking failure displays ${message}`, async () => {
    const h = harness({ exec: (_binary, args) => args[1] === "dock" ? result : response() });
    await h.settle(); h.view.dock(h.cx); await h.settle(); h.view.dock(h.cx); await h.settle();
    assert.equal(h.view.error, message);
    assert.ok(textOf(h.render()).includes(message));
    assert.equal(h.runs.length, 0);
    h.view.close();
  });
}

test("personal layout confirmation says edits in place without claiming a clone", async () => {
  const h = harness({ layout: "my-layout" }); await h.settle();
  h.view.dock(h.cx); await h.settle();
  assert.match(textOf(h.render()), /edits the current personal layout in place/);
  assert.doesNotMatch(textOf(h.render()), /personal copy|stops receiving/);
  h.view.close();
});
test("changing layouts requires a fresh confirmation for the new layout", async () => {
  const h = harness(); await h.settle(); h.view.dock(h.cx); await h.settle();
  h.layout = "my-layout"; h.view.dock(h.cx); await h.settle();
  assert.equal(h.calls.filter(call => call.args[1] === "dock").length, 0);
  assert.match(textOf(h.render()), /edits the current personal layout in place/);
  h.view.dock(h.cx); await h.settle();
  assert.equal(h.calls.filter(call => call.args[1] === "dock").length, 1);
  h.view.close();
});
test("missing installed registry fails visibly without offering an incorrect confirmation", async () => {
  const h = harness({ installed: null }); await h.settle(); h.view.dock(h.cx); await h.settle();
  assert.match(textOf(h.render()), /Cannot determine which layouts Herdr ships/);
  assert.equal(h.view.dockConfirmed, null);
  assert.equal(h.calls.filter(call => call.args[1] === "dock").length, 0);
  h.view.close();
});

test("shipped confirmation follows installed registry rather than hardcoded layout names", async () => {
  const h = harness({ layout: "future-layout", installed: '{"layout:future-layout":{}}' });
  await h.settle(); h.view.dock(h.cx); await h.settle();
  assert.match(textOf(h.render()), /personal copy/);
  assert.doesNotMatch(textOf(h.render()), /edits.*in place/);
  h.layout = "custom";
  assert.doesNotMatch(textOf(h.render()), /personal copy|Confirm docking/);
  h.view.close();
});
test("hidden dock keeps the overlay open and displays the binary's show hint", async () => {
  const h = harness({ exec: (_binary, args) => args[1] === "dock"
    ? { code: 0, stdout: JSON.stringify({ data: { docked: false, hint: "Select Namedrop in its stack." } }) }
    : response() });
  await h.settle(); h.view.dock(h.cx); await h.settle(); h.view.dock(h.cx); await h.settle();
  assert.match(textOf(h.render()), /Select Namedrop in its stack/);
  assert.equal(h.runs.length, 0);
  h.view.close();
});
