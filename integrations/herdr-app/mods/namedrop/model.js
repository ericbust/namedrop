export const actions = ["activate", "name", "manage", "doctor", "status", "tour", "channels", "pause", "resume", "deactivate"];

const statuses = new Map(Object.entries({
  working: ["●", "working", "working"], busy: ["●", "working", "working"], running: ["●", "working", "working"],
  blocked: ["▲", "needs you", "blocked"], attention: ["▲", "needs you", "blocked"],
  done: ["○", "Done", "done"], idle: ["●", "idle", "idle"], ready: ["●", "idle", "idle"],
  empty: ["○", "No agent", "muted"], none: ["○", "No agent", "muted"],
  error: ["○", "Error", "blocked"], unknown: ["○", "unknown", "unknown"],
  "": ["○", "", "muted"],
}));

export function statusDisplay(value) {
  const status = String(value ?? "").trim().toLowerCase();
  const label = status.replace(/[_-]/g, " ").replace(/\s+/g, " ").trim();
  const wordFallback = label ? label[0].toUpperCase() + label.slice(1) : "";
  const [glyph, word, color] = statuses.get(status) ?? ["○", wordFallback, "unknown"];
  return { glyph, word, color };
}

export function addressRows(stdout) {
  const result = JSON.parse(stdout);
  if (result.status !== "ok" || result.operation !== "address.list" || !Array.isArray(result.data)) {
    throw new Error(result.error?.message ?? "Invalid Namedrop address list response.");
  }
  return result.data.filter((row) => typeof row.alias === "string" && typeof row.pane_id === "string" && !row.retired);
}

export function roster(terminals, records, space) {
  if (!space) return [];
  const saved = new Map(records.map((row) => [row.pane_id, row]));
  return terminals.filter((terminal) => terminal.state === "live" && !terminal.address.includes("/")
    && terminal.labels?.["herdr.space"] === space)
    .flatMap((terminal) => {
      const labels = terminal.labels ?? {};
      const record = saved.get(terminal.address);
      const alias = labels["namedrop.name"] || record?.alias;
      if (!alias) return [];
      const status = labels["namedrop.status"] || terminal.status || record?.agent_status;
      return [{ terminal: terminal.address, alias: alias.replace(/^@/, ""), status: statusDisplay(status?.trim() ? status : "empty") }];
    })
    .sort((a, b) => a.alias < b.alias ? -1 : a.alias > b.alias ? 1 : 0);
}

export class Notices {
  constructor() {
    this.pending = [];
    this.overflow = 0;
    this.overflowLevel = null;
    this.last = -Infinity;
    this.seen = new Map();
  }

  add(notice) {
    if (this.overflow || this.pending.length === 3) {
      this.overflow += this.pending.length + 1;
      if (notice.level === "error" || this.pending.some((item) => item.level === "error")) this.overflowLevel = "error";
      this.pending = [];
    } else this.pending.push(notice);
  }

  observe(rows) {
    const next = new Map();
    for (const row of rows) {
      const previous = this.seen.get(row.terminal);
      if (previous && previous !== "needs you" && row.status.word === "needs you") {
        this.add({ title: `@${row.alias} needs you`, action: { name: "agent.focus", args: { terminal: row.terminal } } });
      }
      next.set(row.terminal, row.status.word);
    }
    this.seen = next;
  }

  take(now) {
    if (now < this.last + 1000 || (!this.pending.length && !this.overflow)) return null;
    const notice = this.overflow ? {
      title: `${this.overflow} more updates`,
      ...(this.overflowLevel ? { level: this.overflowLevel } : {}),
    } : this.pending.shift();
    this.overflow = 0;
    this.overflowLevel = null;
    this.last = now;
    return notice;
  }

  delay(now) {
    return this.pending.length || this.overflow ? Math.max(0, this.last + 1000 - now) : null;
  }
}
