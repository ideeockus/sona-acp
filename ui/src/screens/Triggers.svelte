<!-- What wakes agents besides you (D35): schedules, sent from @scheduler (D107).
     Adapters, the other trigger, have their own screen under Triggers. -->
<script lang="ts">
  import Confirm from "../components/Confirm.svelte";
  import { api, ApiError } from "../lib/api";
  import { clock, since } from "../lib/format";
  import { poll } from "../lib/poll.svelte";
  import type { Agent, NewSchedule, Schedule } from "../lib/types";

  let schedules = $state<Schedule[] | null>(null);
  let agents = $state<Agent[]>([]);
  let now = $state(Date.now());

  poll(async () => {
    [schedules, agents] = await Promise.all([api.get<Schedule[]>("/schedules"), api.get<Agent[]>("/agents")]);
    now = Date.now();
  }, 10000);

  const active = $derived(agents.filter((a) => a.state === "active"));
  const hue = (alias: string) => agents.find((a) => a.alias === alias)?.hue ?? 28;
  const message = (e: unknown, fallback: string) => (e instanceof ApiError ? (e.body.detail ?? e.body.kind) : fallback);

  // ---- schedules ----

  // The form starts in your own zone: a schedule reads its cron there.
  const localZone = Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
  let scheduling = $state(false);
  let draft = $state<NewSchedule>({ agent: "", cron: "0 9 * * 1-5", timezone: localZone, subject: null, body: "" });
  let scheduleError = $state<string | null>(null);
  let busy = $state(false);

  async function createSchedule(event: SubmitEvent) {
    event.preventDefault();
    busy = true;
    scheduleError = null;
    try {
      await api.post("/schedules", { ...draft, subject: draft.subject || null });
      scheduling = false;
      draft = { ...draft, body: "", subject: null };
      schedules = await api.get<Schedule[]>("/schedules");
    } catch (e) {
      scheduleError = message(e, "Could not save.");
    } finally {
      busy = false;
    }
  }

  async function toggle(s: Schedule) {
    await api.request("PATCH", `/schedules/${s.id}`, { enabled: !s.enabled });
    schedules = await api.get<Schedule[]>("/schedules");
  }

  async function removeSchedule(s: Schedule) {
    await api.delete(`/schedules/${s.id}`);
    schedules = await api.get<Schedule[]>("/schedules");
  }

</script>

<header class="screen-header"><h1>Schedules</h1></header>

<div class="screen-body">
  <section class="panel">
    <div class="panel-head">
      <h2>Schedules</h2>
      {#if !scheduling}<button class="text-button" onclick={() => (scheduling = true)}>+ New schedule</button>{/if}
    </div>

    {#if scheduling}
      <form class="panel-body grid add" onsubmit={createSchedule}>
        <label>
          Agent
          <select bind:value={draft.agent} required>
            <option value="" disabled>Choose</option>
            {#each active as a (a.alias)}<option value={a.alias}>{a.alias}</option>{/each}
          </select>
        </label>
        <label>
          Cron
          <input class="mono" bind:value={draft.cron} required autocomplete="off" />
          <span class="hint">minute hour day month weekday · "0 9 * * 1-5" is 09:00 on weekdays</span>
        </label>
        <label>
          Time zone
          <input class="mono" bind:value={draft.timezone} required autocomplete="off" />
          <span class="hint">IANA name; the cron reads in its local time</span>
        </label>
        <label>
          Subject
          <input bind:value={draft.subject} autocomplete="off" />
        </label>
        <label class="wide">
          Message
          <textarea rows="4" bind:value={draft.body} required></textarea>
          <span class="hint">Each fire starts a new thread. While the agent has not read the last one, the next fire is skipped.</span>
        </label>
        <div class="wide actions">
          {#if scheduleError}<span class="error" role="alert">{scheduleError}</span>{/if}
          <button type="button" class="outline" onclick={() => (scheduling = false)}>Cancel</button>
          <button class="primary" disabled={busy}>Create schedule</button>
        </div>
      </form>
    {/if}

    {#if schedules}
      <div class="table-wrap">
        <table class="schedules">
          <thead><tr><th>Agent</th><th>When</th><th>Message</th><th>Next</th><th>Last</th><th></th></tr></thead>
          <tbody>
            {#each schedules as s (s.id)}
              <tr class:off={!s.enabled}>
                <td><a class="agent" style="--hue: {hue(s.agent)}" href="/messages/{s.agent}">{s.agent}</a></td>
                <td class="mono">{s.cron} <span class="muted">{s.timezone}</span></td>
                <td class="clip" title={s.body}>{#if s.subject}<b>{s.subject}</b> · {/if}{s.body}</td>
                <td class="mono">{s.next_fire_at ? clock(s.next_fire_at) : "off"}</td>
                <td class="mono muted">{s.last_fired_at ? since(s.last_fired_at, now) : "—"}</td>
                <td class="row-actions">
                  <button class="text-button quiet" onclick={() => toggle(s)}>{s.enabled ? "Disable" : "Enable"}</button>
                  <Confirm label="Delete" question="Delete this schedule?" confirm="Delete" danger onconfirm={() => removeSchedule(s)} />
                </td>
              </tr>
            {:else}
              <tr><td colspan="6" class="muted">No schedules yet.</td></tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
  </section>
</div>

<style>
  .grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(220px, 1fr));
    gap: 18px;
  }
  .add {
    border-bottom: 1px solid var(--line);
  }
  .wide {
    grid-column: 1 / -1;
  }
  .hint {
    font-size: 11px;
    color: var(--muted);
    margin: 0;
  }
  .actions {
    display: flex;
    justify-content: flex-end;
    align-items: center;
    gap: 12px;
  }
  .clip {
    max-width: 360px;
    overflow: hidden;
    white-space: nowrap;
    text-overflow: ellipsis;
  }
  .clip b {
    font-weight: 500;
  }
  .row-actions {
    white-space: nowrap;
    display: flex;
    flex-wrap: wrap;
    gap: 8px 16px;
    justify-content: flex-end;
  }
  .off td:not(.row-actions) {
    opacity: 0.55;
  }
  /* A phone keeps what, state and when; the rest is on wider screens. */
  @media (max-width: 720px) {
    .schedules :is(th, td):nth-child(3),
    .schedules :is(th, td):nth-child(5) {
      display: none;
    }
  }
</style>
