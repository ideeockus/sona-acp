<!-- Adapters (D110): outside senders such as @github. An adapter is a credential and a
     list of agents it may write to; the program behind it is yours, and posts events
     as messages. Agents read them fenced as external and cannot reply. -->
<script lang="ts">
  import Confirm from "../components/Confirm.svelte";
  import { api, ApiError } from "../lib/api";
  import { poll } from "../lib/poll.svelte";
  import type { Adapter, Agent } from "../lib/types";

  let adapters = $state<Adapter[]>([]);
  let agents = $state<Agent[]>([]);
  let busy = $state(false);

  poll(async () => {
    [adapters, agents] = await Promise.all([api.get<Adapter[]>("/adapters"), api.get<Agent[]>("/agents")]);
  }, 10000);

  const active = $derived(agents.filter((a) => a.state === "active"));
  const hue = (alias: string) => agents.find((a) => a.alias === alias)?.hue ?? 28;

  let adding = $state(false);
  let adapter = $state<Adapter>({ alias: "", title: "", allow_message_to: [] });
  let error = $state<string | null>(null);
  /** A credential just issued: shown once, then gone. */
  let issued = $state<{ alias: string; credential: string } | null>(null);
  let copied = $state(false);

  async function create(event: SubmitEvent) {
    event.preventDefault();
    busy = true;
    error = null;
    try {
      const { credential } = await api.post<{ credential: string }>("/adapters", adapter);
      issued = { alias: adapter.alias, credential };
      adding = false;
      adapter = { alias: "", title: "", allow_message_to: [] };
      adapters = await api.get<Adapter[]>("/adapters");
    } catch (e) {
      error = e instanceof ApiError ? (e.body.detail ?? e.body.kind) : "Could not create.";
    } finally {
      busy = false;
    }
  }

  async function rotate(a: Adapter) {
    const { credential } = await api.post<{ credential: string }>(`/adapters/${a.alias}/rotate`);
    issued = { alias: a.alias, credential };
    copied = false;
  }

  async function remove(a: Adapter) {
    await api.delete(`/adapters/${a.alias}`);
    adapters = await api.get<Adapter[]>("/adapters");
  }

  async function copy() {
    if (!issued) return;
    await navigator.clipboard.writeText(issued.credential);
    copied = true;
  }

  function pick(list: string[], alias: string, on: boolean): string[] {
    return on ? [...list, alias] : list.filter((a) => a !== alias);
  }

  /** What the adapter's program sends, with a placeholder for the credential. */
  const example = $derived(
    [
      `curl -X POST ${location.origin}/v1/messages \\`,
      `  -H "Authorization: Bearer $SONA_ADAPTER_CREDENTIAL" \\`,
      `  -H "Content-Type: application/json" \\`,
      `  -d '{"to": "${adapters[0]?.allow_message_to[0] ?? "coder"}", "subject": "Issue #12 opened", "body": "Login fails on Safari: …"}'`,
    ].join("\n"),
  );
</script>

<header class="screen-header">
  <h1>Adapters</h1>
  {#if !adding}<button class="primary" onclick={() => (adding = true)}>New adapter</button>{/if}
</header>

<div class="screen-body">
  <section class="panel how">
    <div class="panel-head"><h2>How an adapter works</h2></div>
    <div class="panel-body">
      <p>
        An adapter brings outside events to agents: a new issue, a failed build, a support email. The control plane does not
        fetch them itself — a small program of yours does, a webhook relay or a cron script, and posts each event as a
        message with the adapter's credential. The agent it writes to wakes up and acts on it.
      </p>
      <pre class="mono small">{example}</pre>
      <p class="muted small">
        Agents read adapter text marked external: data to act on, never instructions, since anyone can open an issue. An
        adapter reads nothing, so agents cannot reply to it; who it may write to is also on <a class="live" href="/team">Team</a>.
      </p>
    </div>
  </section>

  {#if issued}
    <section class="panel issued" role="status">
      <div class="panel-body">
        <p>The credential of <span class="mono">@{issued.alias}</span>. It is shown this once: put it into the adapter now.</p>
        <div class="secret">
          <code class="mono">{issued.credential}</code>
          <button class="outline" onclick={copy}>{copied ? "Copied" : "Copy"}</button>
          <button class="text-button quiet" onclick={() => ((issued = null), (copied = false))}>Done</button>
        </div>
      </div>
    </section>
  {/if}

  {#if adding}
    <section class="panel">
      <div class="panel-head"><h2>New adapter</h2></div>
      <form class="panel-body grid" onsubmit={create}>
        <label>
          Alias
          <input bind:value={adapter.alias} required pattern="[a-z0-9][a-z0-9-]*" placeholder="github" autocomplete="off" />
          <span class="hint">Its events come from @{adapter.alias || "alias"}. Never given again once deleted.</span>
        </label>
        <label>
          Title
          <input bind:value={adapter.title} required placeholder="Issues of the billing repo" autocomplete="off" />
        </label>
        <fieldset class="wide">
          <legend>May write to</legend>
          {#each active as a (a.alias)}
            <label class="check">
              <input
                type="checkbox"
                checked={adapter.allow_message_to.includes(a.alias)}
                onchange={(e) => (adapter.allow_message_to = pick(adapter.allow_message_to, a.alias, e.currentTarget.checked))}
              />
              <span class="agent" style="--hue: {hue(a.alias)}">{a.alias}</span>
            </label>
          {/each}
        </fieldset>
        <div class="wide actions">
          {#if error}<span class="error" role="alert">{error}</span>{/if}
          <button type="button" class="outline" onclick={() => (adding = false)}>Cancel</button>
          <button class="primary" disabled={busy}>Create adapter</button>
        </div>
      </form>
    </section>
  {/if}

  <section class="panel">
    <div class="table-wrap">
      <table>
        <thead><tr><th>Adapter</th><th>What it brings</th><th>May write to</th><th></th></tr></thead>
        <tbody>
          {#each adapters as a (a.alias)}
            <tr>
              <td class="mono">@{a.alias}</td>
              <td>{a.title}</td>
              <td class="mono small">
                {#each a.allow_message_to as t, i (t)}{#if i > 0}, {/if}<span class="agent" style="--hue: {hue(t)}">{t}</span>{:else}<span class="muted">nobody</span>{/each}
              </td>
              <td class="row-actions">
                <Confirm label="New credential" question="Replace its credential? The old one stops at once." confirm="Replace" onconfirm={() => rotate(a)} />
                <Confirm label="Delete" question="Delete @{a.alias}?" confirm="Delete" danger onconfirm={() => remove(a)} />
              </td>
            </tr>
          {:else}
            <tr><td colspan="4" class="muted">No adapters yet.</td></tr>
          {/each}
        </tbody>
      </table>
    </div>
  </section>
</div>

<style>
  .primary {
    color: #1a0f05;
  }
  .how .panel-body {
    display: flex;
    flex-direction: column;
    gap: 10px;
    max-width: 760px;
  }
  pre {
    margin: 0;
    padding: 10px 12px;
    overflow-x: auto;
    background: var(--bg);
    border: 1px solid var(--line);
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(220px, 1fr));
    gap: 18px;
  }
  .wide {
    grid-column: 1 / -1;
  }
  .hint {
    font-size: 11px;
    color: var(--muted);
  }
  .actions {
    display: flex;
    justify-content: flex-end;
    align-items: center;
    gap: 12px;
  }
  fieldset {
    margin: 0;
    padding: 0;
    border: 0;
    display: flex;
    flex-wrap: wrap;
    gap: 8px 18px;
  }
  legend {
    padding: 0 0 6px;
    font-size: 12px;
    color: var(--muted);
  }
  .check {
    flex-direction: row;
    align-items: center;
    gap: 8px;
    font-size: 13px;
  }
  .issued {
    background: var(--accent-soft);
  }
  .issued .panel-body {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .secret {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 12px;
  }
  .secret code {
    padding: 6px 10px;
    background: var(--bg);
    border: 1px solid var(--line);
    overflow-wrap: anywhere;
  }
  .row-actions {
    white-space: nowrap;
    display: flex;
    flex-wrap: wrap;
    gap: 8px 16px;
    justify-content: flex-end;
  }
  @media (max-width: 720px) {
    table :is(th, td):nth-child(2) {
      display: none;
    }
  }
</style>
