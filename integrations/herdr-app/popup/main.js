import { View, div } from "gpui-kit";
import { appHome, checking, closeOverlay, notify, openOverlay, props, readTextFile, settings, terminalRows, terminals } from "herdr";

export function popupSize(settings) {
  const font = settings.font_size ?? 14;
  const padding = settings.terminal_padding ?? 0;
  const [vertical, horizontal] = Array.isArray(padding) ? padding : [padding, padding];
  // Layout px are designed at zoom 1; the app applies zoom to both overlay and terminal.
  // No glyph height is exposed: estimate columns at 0.6em and rows generously at 1.45em, so the
  // terminal, started at 80x24, only grows when the dialog shows it (a shrink scrolls the screen off).
  return {
    width: Math.ceil(84 * font * 0.6 * (settings.terminal_cell_width ?? 1) + 2 * horizontal),
    height: Math.ceil(26 * font * 1.45 * (settings.terminal_line_height ?? 1) + 2 * vertical),
  };
}

// The app can still list a closed popup before learning about its replacement.
const RETRY_MS = 50;
const WAIT_MS = 2000;

export default class NamedropPopup extends View {
  init(_props, cx) {
    if (checking()) return;
    this.overlay = props()?.overlay;
    const app = appHome().replace(/\/+$/, "");
    cx.spawn(async () => {
      let request;
      try {
        const config = JSON.parse(await readTextFile(app + "/mods/namedrop-popup/config.json") ?? "{}");
        if (this.closed) return;
        if (typeof config.request !== "string" || !config.request.startsWith("/")) {
          throw new Error("Namedrop popup config must contain an absolute request path. Repair the Herdr app installation.");
        }
        request = JSON.parse(await readTextFile(config.request) ?? "{}");
        if (this.closed) return;
        if (typeof request.terminal !== "string" || !request.terminal || request.terminal.includes("/")
          || request.socket !== app + "/herdr-app.sock") {
          throw new Error("The Namedrop popup request does not address a local terminal in this Herdr app window.");
        }
      } catch (error) {
        this.fail(error);
        return;
      }
      this.deadline = Date.now() + WAIT_MS;
      this.scan(cx, request);
    });
  }

  scan(cx, request) {
    if (this.closed) return;
    try {
      const terminal = terminals().find((terminal) => terminal.address === request.terminal && terminal.state === "live");
      if (!terminal && Date.now() < this.deadline) {
        cx.timer.after(RETRY_MS, (cx) => this.scan(cx, request));
        return;
      }
      if (!terminal) throw new Error("The Namedrop screen did not appear in the Herdr app.");
      if (terminalRows(request.terminal, 0, 0) === null) {
        openOverlay({ kind: "dialog", ...popupSize(settings()), layout: { type: "block", content: { terminal: request.terminal } } });
      }
    } catch (error) {
      this.fail(error);
      return;
    }
    this.finish();
  }

  fail(error) {
    if (this.closed) return;
    try {
      notify({ title: "Namedrop: popup failed", body: String(error.message ?? error), level: "error" });
    } finally {
      this.finish();
    }
  }

  finish() {
    if (this.closed) return;
    this.closed = true;
    if (this.overlay) closeOverlay(this.overlay);
  }

  close() { this.closed = true; }

  render() { return div(); }
}
