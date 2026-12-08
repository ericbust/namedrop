import { View, div } from "gpui-kit";
import { appHome, checking, closeOverlay, exec, focused, notify, props, readTextFile } from "herdr";

export default class NamedropLauncher extends View {
  init(_props, cx) {
    this.closed = false;
    if (checking()) return;
    const terminal = focused()?.terminal;
    const overlay = props()?.overlay;
    cx.spawn(async () => {
      try {
        if (!terminal || terminal.includes("/")) throw new Error("Focus a local terminal first.");
        const text = await readTextFile(appHome() + "/mods/namedrop-__ACTION__/config.json");
        const config = JSON.parse(text ?? "{}");
        if (typeof config.namedrop !== "string" || !config.namedrop.startsWith("/")) {
          throw new Error("Namedrop config must contain an absolute binary path. Repair the Herdr app installation.");
        }
        if (this.closed) return;
        const result = await exec(config.namedrop, ["hc", "action", "__ACTION__", "--terminal", terminal]);
        if (result.code !== 0) {
          let message;
          try { message = JSON.parse(result.stdout ?? "")?.error?.message; } catch {}
          throw new Error(typeof message === "string" && message.trim() ? message.trim()
            : result.stderr?.trim() || `Namedrop exited with status ${result.code}.`);
        }
      } catch (error) {
        if (!this.closed) notify({ title: "Namedrop: __TITLE__ failed", body: String(error.message ?? error), level: "error" });
      } finally {
        if (!this.closed && overlay) closeOverlay(overlay);
      }
    });
  }

  render() { return div(); }
  close() { this.closed = true; }
}
