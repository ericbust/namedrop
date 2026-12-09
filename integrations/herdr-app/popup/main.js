import { View, div } from "gpui-kit";
import { checking, closeOverlay, notify, openOverlay, props, settings, terminalRows, terminals } from "herdr";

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

// The app learns a new terminal shortly after Namedrop starts it, so look again for a while.
const RETRY_MS = 50;
const WAIT_MS = 2000;

export default class NamedropPopup extends View {
  init(_props, cx) {
    if (checking()) return;
    this.overlay = props()?.overlay;
    this.deadline = Date.now() + WAIT_MS;
    this.scan(cx);
  }

  scan(cx) {
    if (this.closed) return;
    let done = true;
    try {
      const pending = terminals().filter((terminal) => terminal.state === "live" && terminal.address
        && !terminal.address.includes("/") && terminal.labels?.["namedrop.popup"] === "true"
        && terminalRows(terminal.address, 0, 0) === null);
      if (!pending.length && Date.now() < this.deadline) {
        done = false;
        cx.timer.after(RETRY_MS, (cx) => this.scan(cx));
        return;
      }
      const size = popupSize(settings());
      for (const { address } of pending) {
        openOverlay({ kind: "dialog", ...size, layout: { type: "block", content: { terminal: address } } });
      }
    } catch (error) {
      notify({ title: "Namedrop: popup failed", body: String(error.message ?? error), level: "error" });
    } finally {
      if (done) this.finish();
    }
  }

  finish() {
    this.closed = true;
    if (this.overlay) closeOverlay(this.overlay);
  }

  close() { this.closed = true; }

  render() { return div(); }
}
