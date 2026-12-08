import { api } from "./api";
import { dollars } from "./format";
import type { ChainSpend, RunRecord, Spend } from "./types";

export function startOfToday(): number {
  const d = new Date();
  d.setHours(0, 0, 0, 0);
  return d.getTime();
}

export const DAY = 86_400_000;

/** What every Run that matches spent; `since` in local milliseconds. */
export function spend(filter: { agent?: string; session?: string; since?: number }): Promise<Spend> {
  const query = new URLSearchParams();
  if (filter.agent) query.set("agent", filter.agent);
  if (filter.session) query.set("session", filter.session);
  if (filter.since !== undefined) query.set("since", new Date(filter.since).toISOString());
  const q = query.toString();
  return api.get<Spend>(`/runs/spend${q ? `?${q}` : ""}`);
}

/** Spent of the limit, e.g. "$1.20 / $5.00". */
export function ofLimit(c: ChainSpend): string {
  return `${dollars(c.cost_micros)} / ${dollars(c.cost_limit_micros)}`;
}

/** The chain is at four fifths of its money or its Runs: about to be halted. */
export function nearLimit(c: ChainSpend): boolean {
  return c.cost_micros * 5 >= c.cost_limit_micros * 4 || c.runs * 5 >= c.runs_limit * 4;
}

export function took(run: RunRecord, now = Date.now()): string {
  const end = run.finished_at ? Date.parse(run.finished_at) : now;
  const seconds = Math.max(0, Math.round((end - Date.parse(run.started_at)) / 1000));
  if (seconds < 60) return `${seconds}s`;
  if (seconds < 3600) return `${Math.round(seconds / 60)}m`;
  return `${Math.floor(seconds / 3600)}h ${Math.round((seconds % 3600) / 60)}m`;
}
