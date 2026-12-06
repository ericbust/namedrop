export const actionLabels = {"activate": "Activate", "name": "Name this pane", "manage": "Manage", "doctor": "Doctor", "status": "Agent status", "tour": "Tour", "channels": "Channels", "pause": "Pause", "resume": "Resume", "deactivate": "Deactivate"};
export const actions = ["activate", "name", "manage", "doctor", "status", "tour", "channels", "pause", "resume", "deactivate"];

const statusWords = new Map(Object.entries({
  working: "Working", busy: "Working", running: "Working",
  blocked: "Needs you", attention: "Needs you",
  idle: "Idle", ready: "Idle", empty: "No agent", none: "No agent",
}));

const pills = new Map(Object.entries({
  Working: ["●", "working", "working"], Idle: ["●", "idle", "idle"],
  "Needs you": ["▲", "needs you", "blocked"], "Delivery off": ["✕", "delivery off", "blocked"],
  Failed: ["✕", "failed", "blocked"], Held: ["▲", "held", "blocked"], Cancelled: ["▲", "cancelled", "blocked"],
  Sent: ["●", "sent", "ansi4"], Received: ["●", "received", "ansi4"], Settled: ["●", "settled", "ansi4"],
  Done: ["○", "Done", "done"], "No agent": ["○", "No agent", "muted"], Error: ["○", "Error", "blocked"],
  Unknown: ["○", "unknown", "unknown"], "": ["○", "unknown", "unknown"],
}));

export function statusDisplay(value) {
  const status = String(value ?? "").trim().toLowerCase();
  const label = status.replace(/[_-]/g, " ").replace(/\s+/g, " ").trim();
  const wordFallback = label ? label[0].toUpperCase() + label.slice(1) : "";
  const statusWord = statusWords.get(status) ?? wordFallback;
  const [glyph, word, color] = pills.get(statusWord) ?? ["○", statusWord, "unknown"];
  return { glyph, word, color };
}

export function rosterFailure(result) {
  try {
    const message = JSON.parse(result.stdout ?? "")?.error?.message;
    if (typeof message === "string" && message.trim()) return message.trim();
  } catch {}
  return String(result.stderr ?? "").trim() || `Roster exited with status ${result.code}.`;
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
    this.overflow = new Map();
    this.last = -Infinity;
    this.seen = new Map();
  }

  add(notice) {
    if (this.overflow.size || this.pending.length === 3) {
      for (const item of [...this.pending, notice]) {
        const previous = this.overflow.get(item.space);
        this.overflow.set(item.space, {
          count: (previous?.count ?? 0) + 1,
          level: item.level === "error" || previous?.level === "error" ? "error" : null,
        });
      }
      this.pending = [];
    } else this.pending.push(notice);
  }

  retainSpace(space) {
    this.pending = this.pending.filter((notice) => notice.space === undefined || notice.space === space);
    for (const scope of this.overflow.keys()) {
      if (scope !== undefined && scope !== space) this.overflow.delete(scope);
    }
  }

  observe(rows, space) {
    const next = new Map();
    for (const row of rows) {
      const previous = this.seen.get(row.terminal);
      if (previous && previous !== "needs you" && row.status.word === "needs you") {
        this.add({ space, title: `@${row.alias} needs you`, action: { name: "agent.focus", args: { terminal: row.terminal } } });
      }
      next.set(row.terminal, row.status.word);
    }
    this.seen = next;
  }

  take(now) {
    if (now < this.last + 1000 || (!this.pending.length && !this.overflow.size)) return null;
    const overflow = [...this.overflow.values()];
    const { space: _space, ...notice } = overflow.length ? {
      title: `${overflow.reduce((count, item) => count + item.count, 0)} more updates`,
      ...(overflow.some((item) => item.level === "error") ? { level: "error" } : {}),
    } : this.pending.shift();
    this.overflow.clear();
    this.last = now;
    return notice;
  }

  delay(now) {
    return this.pending.length || this.overflow.size ? Math.max(0, this.last + 1000 - now) : null;
  }
}
