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
  await h.settle();h.view.dock(h.cx);h.view.dock(h.cx);h.view.dock(h.cx);await h.settle();
  assert.equal(h.calls.filter(c=>c.args[1]==="dock").length,1);
  pending.resolve({code:1,stderr:"layout is read only"});await h.settle();assert.match(textOf(h.render()),/layout is read only/);h.view.close();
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
