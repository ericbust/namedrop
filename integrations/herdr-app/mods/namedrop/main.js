import { View, div } from "gpui-kit";
import { v_flex, h_flex, Button } from "gpui-base";
import { terminals, terminalRows, focused, spaces, theme, run, exec, appHome, readTextFile, checking, nextCommand, notify, props, shared } from "herdr";
import { actionLabels, actions, addressRows, roster, Notices, rosterFailure } from "./model.js";

function shownSpace() {
  return focused()?.space ?? spaces().find((space) => space.active)?.id;
}

export default class Namedrop extends View {
  init(_props, cx) {
    this.closed = false;
    this.overlay = props()?.overlay;
    this.docked = !this.overlay;
    this.popups = new Map();
    this.records = [];
    this.notices = new Notices();
    this.generation = 0;
    this.lastRead = -Infinity;
    this.scope = null;
    this.error = null;
    if (checking()) return;
    this.config = readTextFile(appHome() + "/mods/namedrop/config.json").then((text) => {
      const config = text === null ? {} : JSON.parse(text);
      if (config.namedrop !== undefined && (typeof config.namedrop !== "string" || !config.namedrop.startsWith("/"))) {
        throw new Error("Namedrop config must contain an absolute binary path.");
      }
      return config;
    });
    cx.spawn(async (cx) => {
      try {
        this.settings = await this.config;
        if (this.closed) return;
        this.changed(cx);
        cx.notify();
      } catch (error) {
        if (!this.closed) { this.error = String(error.message ?? error); cx.notify(); }
      }
    });
    this.commands = cx.spawn(async (cx) => {
      while (!this.closed) {
        const command = await nextCommand();
        if (this.closed) return;
        if (command === "ping") continue;
        if (command.startsWith("toast:")) {
          try {
            const notice = JSON.parse(command.slice(6));
            if (typeof notice.title === "string" && notice.title.length <= 160 && typeof notice.body === "string" && notice.body.length <= 1024) {
              this.toast({ title: notice.title, body: notice.body, level: "info" }, cx);
            }
          } catch {}
          continue;
        }
        if (actions.includes(command)) this.command(command, cx);
      }
    });
  }

  dock(cx) {
    if (checking() || this.closed || this.docked || this.docking || this.dockPreparing) return;
    const layout = shared("layout");
    if (!this.dockConfirmed || this.dockConfirmed.layout !== layout) {
      this.dockConfirmed = null;
      this.dockPreparing = true;
      cx.spawn(async (cx) => {
        try {
          if (typeof layout !== "string" || !layout) throw new Error("Cannot determine the current layout.");
          const text = await readTextFile(appHome() + "/installed.json");
          if (this.closed) return;
          if (text === null) throw new Error("Cannot determine which layouts Herdr ships.");
          const installed = JSON.parse(text);
          if (!installed || typeof installed !== "object" || Array.isArray(installed)) throw new Error("Invalid Herdr installed layout registry.");
          if (shared("layout") === layout) this.dockConfirmed = { layout, shipped: Object.prototype.hasOwnProperty.call(installed, `layout:${layout}`) };
        } catch (error) {
          if (!this.closed) this.error = String(error.message ?? error);
        } finally { this.dockPreparing = false; if (!this.closed) cx.notify(); }
      });
      return;
    }
    this.docking = true;
    cx.spawn(async (cx) => {
      try {
        const config = await this.config;
        if (this.closed) return;
        const result = await exec(config.namedrop ?? "namedrop", ["hc", "dock"]);
        if (this.closed) return;
        if (result.code !== 0) {
          let message;
          try { message = JSON.parse(result.stdout ?? "")?.error?.message; } catch {}
          throw new Error(typeof message === "string" && message.trim() ? message.trim()
            : result.stderr?.trim() || `Namedrop docking exited with status ${result.code}.`);
        }
        let report;
        try { report = JSON.parse(result.stdout ?? "")?.data; } catch {}
        if (report?.docked === false) throw new Error(report.hint || "Show Namedrop's panel in the Herdr app and try again.");
        this.dockConfirmed = false;
        run("overlay.close", { id: this.overlay });
        cx.notify();
      } catch (error) {
        if (!this.closed) { this.error = String(error.message ?? error); cx.notify(); }
      } finally { this.docking = false; }
    });
  }

  command(name, cx) {
    const terminal = focused()?.terminal;
    cx.spawn(async (cx) => {
      try {
        if (!terminal || terminal.includes("/")) throw new Error("Focus a local terminal first.");
        const config = await this.config;
        if (this.closed) return;
        const result = await exec(config.namedrop ?? "namedrop", ["hc", "action", name, "--terminal", terminal]);
        if (this.closed) return;
        if (result.code !== 0) throw new Error(result.stderr?.trim() || `Namedrop ${name} failed`);
        this.signature = null;
        this.changed(cx);
      } catch (error) {
        if (!this.closed) {
          const message = String(error.message ?? error).trim() || `Namedrop ${name} failed`;
          this.toast({ title: message.length > 160 ? message.slice(0, 159) + "…" : message, level: "error" }, cx);
        }
      }
    });
  }

  watchPopups(cx) {
    if (this.closed || checking() || this.popupTimer) return;
    const owned = terminals().filter((terminal) => terminal.state === "live"
      && !terminal.address.includes("/") && terminal.labels?.["namedrop.popup"] === "true");
    const live = new Set(owned.map((terminal) => terminal.address));
    for (const address of this.popups.keys()) if (!live.has(address)) this.popups.delete(address);
    for (const { address } of owned) {
      if (!this.popups.has(address)) this.popups.set(address, { seen: false, deadline: Date.now() + 5000 });
    }
    if (!this.popups.size) return;
    this.popupTimer = cx.timer.after(250, (cx) => {
      this.popupTimer = null;
      if (this.closed) return;
      const live = new Set(terminals().filter((terminal) => terminal.state === "live"
        && terminal.labels?.["namedrop.popup"] === "true").map((terminal) => terminal.address));
      for (const [terminal, owner] of this.popups) {
        if (!live.has(terminal)) continue;
        if (terminalRows(terminal, 0, 0) !== null) owner.seen = true;
        else if (owner.seen || Date.now() >= owner.deadline) run("terminal.kill", { terminal });
      }
      this.watchPopups(cx);
    });
  }

  changed(cx) {
    this.watchPopups(cx);
    if (this.closed || !this.settings) return;
    const focus = focused();
    const space = shownSpace();
    const local = space ? terminals().filter((terminal) => terminal.state === "live" && !terminal.address.includes("/") && terminal.labels?.["herdr.space"] === space) : [];
    const pane = focus?.terminal && local.some((terminal) => terminal.address === focus.terminal) ? focus.terminal : local[0]?.address;
    const scope = space;
    if (scope !== this.scope) {
      this.scope = scope;
      this.generation++;
      this.records = [];
      this.notices.seen.clear();
      this.notices.retainSpace(space);
      this.toastTimer?.cancel();
      this.toastTimer = null;
      this.error = null;
      this.dirty = false;
      this.readTimer?.cancel();
      this.readTimer = null;
    }
    this.context = { space, pane };
    const signature = JSON.stringify([scope, local.map((terminal) => [terminal.address, terminal.status, terminal.labels])]);
    if (signature === this.signature) return;
    this.signature = signature;
    this.notices.observe(roster(local, this.records, space), space);
    this.flush(cx);
    if (!space || !pane) return;
    this.dirty = true;
    this.read(cx);
  }

  read(cx) {
    if (this.closed || !this.dirty || this.reading || this.readTimer) return;
    if (!this.context?.space || !this.context.pane) { this.dirty = false; return; }
    const delay = this.lastRead + 500 - Date.now();
    if (delay > 0) {
      this.readTimer = cx.timer.after(delay, (cx) => { this.readTimer = null; this.read(cx); });
      return;
    }
    this.dirty = false;
    this.reading = true;
    this.lastRead = Date.now();
    const generation = this.generation;
    const { space, pane } = this.context;
    cx.spawn(async (cx) => {
      try {
        const result = await exec(this.settings.namedrop ?? "namedrop", ["hc", "roster", "--terminal", pane]);
        if (this.closed || generation !== this.generation) return;
        if (result.code !== 0) throw new Error(rosterFailure(result));
        this.records = addressRows(result.stdout);
        this.error = null;
        this.notices.observe(roster(terminals(), this.records, space), space);
        this.flush(cx);
      } catch (error) {
        if (!this.closed && generation === this.generation) this.error = String(error.message ?? error);
      } finally {
        this.reading = false;
        if (!this.closed) { this.read(cx); cx.notify(); }
      }
    });
  }

  toast(notice, cx) {
    this.notices.add(notice);
    this.flush(cx);
  }

  flush(cx) {
    if (this.closed || this.toastTimer) return;
    const delay = this.notices.delay(Date.now());
    if (delay === null) return;
    this.toastTimer = cx.timer.after(delay, (cx) => {
      this.toastTimer = null;
      if (this.closed) return;
      this.notices.retainSpace(shownSpace());
      const notice = this.notices.take(Date.now());
      if (notice) notify(notice);
      this.flush(cx);
    });
  }

  render(cx) {
    if (this.dockConfirmed && this.dockConfirmed.layout !== shared("layout")) this.dockConfirmed = null;
    this.changed(cx);
    const t = theme();
    const rows = roster(terminals(), this.records, this.context?.space);
    return v_flex().id("namedrop").w_full().p(8).gap(4).text_color(t.foreground)
      .child(div().px(8).py(4).text_size(13).font_semibold().child("Namedrop"))
      .when(!this.docked, (element) => element.child(Button.new("namedrop-dock").px(8).py(5).rounded(6).text_size(12)
        .cursor_pointer().hover((style) => style.bg(t.hover))
        .on_click((_event, cx) => this.dock(cx)).child(this.dockConfirmed ? "Confirm docking" : "Dock on the right")))
      .when(Boolean(this.dockConfirmed), (element) => element.child(div().px(8).text_size(12).text_color(t.muted)
        .child(this.dockConfirmed.shipped
          ? "Docking makes a personal copy of the current layout that stops receiving Herdr layout updates."
          : "Docking edits the current personal layout in place.")))
      .when(!this.docked, (element) => element.children(actions.map((name) => Button.new(`namedrop-action-${name}`).px(8).py(5).rounded(6).text_size(12)
        .cursor_pointer().hover((style) => style.bg(t.hover))
        .on_click((_event, cx) => this.command(name, cx)).child(actionLabels[name]))))
      .child(v_flex().id("namedrop-roster").max_h(420).overflow_y_scrollbar().children(rows.map((row) =>
        Button.new(`namedrop-${row.terminal}`).w_full().px(8).py(5).rounded(6).text_size(12)
          .text_color(t.foreground).cursor_pointer().hover((style) => style.bg(t.hover))
          .accessibility_label(`@${row.alias}, ${row.status.word}`)
          .on_mouse_down("left", (_event, cx) => cx.stop_propagation())
          .on_click(() => run("pane.focus", { terminal: row.terminal }))
          .child(h_flex().w_full().gap(8).items_center()
            .child(div().flex_1().truncate().child(`@${row.alias}`))
            .child(div().text_color(t[row.status.color]).child(`${row.status.glyph} ${row.status.word}`))))))
      .when(!rows.length, (element) => element.child(div().px(8).py(4).text_size(12).text_color(t.muted).child("Name this pane with Alt+Shift+I.")))
      .when(Boolean(this.error), (element) => element.child(div().px(8).text_size(11).text_color(t.blocked).child(this.error)));
  }

  close(_cx) {
    this.closed = true;
    this.generation++;
    this.commands?.cancel();
    this.readTimer?.cancel();
    this.toastTimer?.cancel();
    this.popupTimer?.cancel();
    this.notices.pending = [];
    this.notices.overflow.clear();
  }
}
