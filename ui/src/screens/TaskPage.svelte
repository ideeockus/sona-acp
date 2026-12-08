<!-- A task: what it is about, its Runs and history, and the operator's answer. An answer
     to needs_human is a message to the assignee: a note would wake nobody (docs/ui.md).
     Reopening a closed task writes to the assignee too, who goes on in the task's session (D131). -->
<script lang="ts">
  import Confirm from "../components/Confirm.svelte";
  import { api, ApiError } from "../lib/api";
  import { bytes, clock, dollars, since } from "../lib/format";
  import { markdown } from "../lib/markdown";
  import { poll } from "../lib/poll.svelte";
  import { nearLimit, ofLimit, spend, took } from "../lib/runs";
  import { session } from "../lib/session.svelte";
  import { statusLabel } from "../lib/tasks";
  import type { Alias, Change, ChainSpend, FileInfo, RunRecord, Spend, Task, TaskView } from "../lib/types";

  let { id }: { id: string } = $props();

  let view = $state<TaskView | null>(null);
  /** The newest of its Runs; `spent` counts them all. */
  let runs = $state<RunRecord[]>([]);
  let spent = $state<Spend | null>(null);
  let chain = $state<ChainSpend | null>(null);
  /** The task's space: files everyone on it shares, its result among them (D111). */
  let files = $state<FileInfo[]>([]);
  /** Titles of the tasks it links to, by id. */
  let titles = $state<Record<string, string>>({});
  let missing = $state(false);
  let answer = $state("");
  let note = $state("");
  let left = $state("");
  let error = $state<string | null>(null);
  let busy = $state(false);
  let sent = $state(false);
  let now = $state(Date.now());

  poll(async () => {
    try {
      [view, runs, spent, files] = await Promise.all([
        api.get<TaskView>(`/tasks/${id}`),
        api.get<RunRecord[]>(`/runs?session=task-${id}`),
        spend({ session: `task-${id}` }),
        api.get<FileInfo[]>(`/files?task=${id}`),
      ]);
      // The chain its latest Run spends in; one the operator made has none of its own.
      const of = runs[0]?.correlation_id ?? view.task.correlation_id;
      chain = of ? await api.get<ChainSpend>(`/chains/${of}/spend`) : null;
      now = Date.now();
      const unknown = view.task.related.filter((r) => !(r in titles));
      for (const linked of await Promise.all(unknown.map((r) => api.get<TaskView>(`/tasks/${r}`)))) {
        titles[linked.task.id] = linked.task.title;
      }
    } catch (e) {
      missing = true;
      throw e;
    }
  }, 5000);

  const task = $derived(view?.task);
  const closed = $derived(task?.status === "done" || task?.status === "cancelled");

  /** Every agent on it: its creator unless the operator made it, the assignee, and whoever wrote in it. */
  function tookPart(t: Task): Alias[] {
    const all = [...(t.creator !== session.alias ? [t.creator] : []), ...(t.assignee ? [t.assignee] : []), ...t.participants];
    return [...new Set(all)];
  }

  function describe(change: Change): string {
    switch (change.kind) {
      case "created":
        return "created";
      case "status":
        return `${statusLabel(change.from)} → ${statusLabel(change.to)}`;
      case "result":
        return `result: ${change.result.text}`;
      case "note":
        return `note: ${change.text}`;
      case "related":
        return `linked: ${titles[change.task] ?? change.task}`;
    }
  }

  async function run(action: () => Promise<unknown>) {
    busy = true;
    error = null;
    try {
      await action();
      view = await api.get<TaskView>(`/tasks/${id}`);
    } catch (e) {
      error = e instanceof ApiError ? (e.body.detail ?? e.body.kind) : "Something went wrong.";
    } finally {
      busy = false;
    }
  }

  function sendAnswer(event: SubmitEvent) {
    event.preventDefault();
    if (!task?.assignee) return;
    const to = task.assignee;
    void run(async () => {
      await api.post("/messages", { to, body: answer.trim(), subject: null, task_id: id, in_reply_to: null });
      answer = "";
      sent = true;
    });
  }

  function addNote(event: SubmitEvent) {
    event.preventDefault();
    void run(async () => {
      await api.request("PATCH", `/tasks/${id}`, { status: null, result: null, note: note.trim() });
      note = "";
    });
  }

  const close = (status: "done" | "cancelled") =>
    run(() => api.request("PATCH", `/tasks/${id}`, { status, result: null, note: null }));

  const reopen = (text: string | null) => api.request("PATCH", `/tasks/${id}`, { status: "in_progress", result: null, note: text });

  /** Reopens it with what is left, and tells the assignee: the note alone would wake nobody. */
  function goOn(event: SubmitEvent) {
    event.preventDefault();
    if (!task?.assignee) return;
    const to = task.assignee;
    const text = left.trim();
    void run(async () => {
      await reopen(text);
      await api.post("/messages", { to, body: text, subject: null, task_id: id, in_reply_to: null });
      left = "";
      sent = true;
    });
  }
</script>

{#if view && task}
  <header class="screen-header">
    <h1><a class="muted" href="/tasks">Tasks /</a> {task.title}</h1>
    <div class="head-right">
      <span class="mono" class:live={task.status === "needs_human"} class:muted={closed}>{statusLabel(task.status)}</span>
      {#if !closed}
        <Confirm label="Done" question="Close as done?" confirm="Close" onconfirm={() => close("done")} />
        <Confirm label="Cancel task" question="Cancel this task?" confirm="Cancel task" danger onconfirm={() => close("cancelled")} />
      {:else if !task.assignee}
        <Confirm label="Reopen" question="Reopen this task?" confirm="Reopen" onconfirm={() => run(() => reopen(null))} />
      {/if}
    </div>
  </header>

  <div class="screen-body">
    <div class="main-col">
      {#if task.status === "needs_human" && task.assignee}
        <section class="panel">
          <div class="panel-head"><h2>Your answer</h2><span class="mono small muted">a message to @{task.assignee} about this task</span></div>
          <form class="panel-body" onsubmit={sendAnswer}>
            <textarea rows="3" bind:value={answer} placeholder="Answer @{task.assignee}…" aria-label="Answer"></textarea>
            <div class="row">
              {#if sent}<span class="mono small muted">Sent. It wakes @{task.assignee}.</span>{/if}
              <button class="primary" disabled={busy || !answer.trim()}>Send answer</button>
            </div>
          </form>
        </section>
      {/if}

      {#if closed && task.assignee}
        <section class="panel">
          <div class="panel-head"><h2>Go on</h2><span class="mono small muted">reopens it; @{task.assignee} goes on with what it knows</span></div>
          <form class="panel-body" onsubmit={goOn}>
            <textarea rows="3" bind:value={left} placeholder="What is left to do…" aria-label="What is left"></textarea>
            <div class="row">
              <button class="primary" disabled={busy || !left.trim()}>Reopen and send</button>
            </div>
          </form>
        </section>
      {:else if sent && task.assignee}
        <p class="mono small muted">Sent. It wakes @{task.assignee}.</p>
      {/if}

      {#if task.result}
        <!-- What the agents wrote: Markdown, raw HTML stays text. -->
        <section class="panel result">
          <div class="panel-head"><h2>Result</h2></div>
          <div class="panel-body md">{@html markdown(task.result.text)}</div>
          {#if task.result.links.length}
            <ul class="panel-body links">
              {#each task.result.links as link (link)}
                <li class="mono small">
                  {#if /^https?:\/\//.test(link)}<a href={link} target="_blank" rel="noopener noreferrer">{link} ↗</a>{:else}{link}{/if}
                </li>
              {/each}
            </ul>
          {/if}
        </section>
      {/if}

      <section class="panel">
        <div class="panel-head"><h2>Context</h2><span class="mono small muted">by @{task.creator}</span></div>
        {#if task.context}
          <div class="panel-body md">{@html markdown(task.context)}</div>
        {:else}
          <p class="panel-body muted">No context given.</p>
        {/if}
      </section>

      {#if files.length}
        <section class="panel">
          <div class="panel-head"><h2>Files</h2><span class="mono small muted">shared by everyone on the task</span></div>
          {#each files as f (f.id)}
            <div class="file">
              <a class="mono" href="/v1/files/{f.id}" download={f.name}>↓ {f.name}</a>
              <span class="mono small muted">{bytes(f.size)} · @{f.owner} · {since(f.created_at, now)} ago</span>
            </div>
          {/each}
        </section>
      {/if}

      <section class="panel">
        <div class="panel-head">
          <h2>Runs</h2>
          <span class="mono small muted">
            {#if spent && spent.runs > runs.length}latest {runs.length} of {spent.runs} ·{/if}
            <a class="muted" href="/journal?task={id}">Journal</a>
          </span>
        </div>
        <div class="table-wrap">
          <table class="runs">
            <thead><tr><th>Agent</th><th>Started</th><th>Took</th><th>Outcome</th><th>Cost</th></tr></thead>
            <tbody class="mono">
              {#each runs as r (r.run_id)}
                <tr>
                  <td><a href="/runs/{r.run_id}">{r.agent}</a></td>
                  <td>{clock(r.started_at)}</td>
                  <td>{took(r, now)}</td>
                  <td class:live={r.outcome === "running"} class:failed={r.outcome === "error"}>{r.outcome}</td>
                  <td>{dollars(r.usage.cost_micros)}</td>
                </tr>
              {:else}
                <tr><td colspan="5" class="muted plain">No Runs yet.</td></tr>
              {/each}
            </tbody>
          </table>
        </div>
      </section>

      <section class="panel">
        <div class="panel-head"><h2>History</h2></div>
        <div class="table-wrap">
          <table>
            <tbody>
              {#each view.history as h, i (i)}
                <tr>
                  <td class="mono muted narrow">{clock(h.at)}</td>
                  <td class="mono narrow">@{h.who}</td>
                  <td class="pre">{describe(h.change)}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
        {#if !closed}
          <form class="panel-body note" onsubmit={addNote}>
            <input bind:value={note} placeholder="Add a note to the history" aria-label="Note" />
            <button class="outline" disabled={busy || !note.trim()}>Add note</button>
          </form>
        {/if}
      </section>
      {#if error}<p class="error" role="alert">{error}</p>{/if}
    </div>

    <section class="panel details">
      <div class="panel-head"><h2>Details</h2></div>
      <dl class="panel-body">
        <dt>Assignee</dt><dd class="mono">{task.assignee ? `@${task.assignee}` : "—"}</dd>
        <dt>Took part</dt>
        <dd class="mono">{tookPart(task).map((m) => `@${m}`).join(", ") || "—"}</dd>
        <dt>Created</dt><dd class="mono">{clock(task.created_at)} by @{task.creator}</dd>
        {#if spent}
          <dt>Spent</dt>
          <dd class="mono">{dollars(spent.cost_micros)} · {spent.runs === 1 ? "1 Run" : `${spent.runs} Runs`}{spent.failed ? ` · ${spent.failed} failed` : ""}</dd>
        {/if}
        {#if chain}
          <dt>Chain</dt>
          <dd class="mono" class:failed={nearLimit(chain)} title="{chain.runs} of {chain.runs_limit} Runs">
            {ofLimit(chain)}{chain.since ? " since resumed" : ""}
          </dd>
        {/if}
        {#if task.deadline}<dt>Deadline</dt><dd class="mono">{clock(task.deadline)} · {since(task.deadline, now)}</dd>{/if}
        {#if task.parent_id}<dt>Parent</dt><dd class="mono"><a href="/tasks/{task.parent_id}">task</a></dd>{/if}
        {#if task.related.length}
          <dt>Builds on</dt>
          <dd>
            <ul class="related">
              {#each task.related as r (r)}<li><a href="/tasks/{r}">{titles[r] ?? "task"}</a></li>{/each}
            </ul>
          </dd>
        {/if}
      </dl>
    </section>
  </div>
{:else if missing}
  <header class="screen-header"><h1>No such task</h1></header>
  <p class="empty"><a class="live" href="/tasks">Tasks</a></p>
{/if}

<style>
  .head-right {
    display: flex;
    gap: 12px;
    align-items: center;
    flex-wrap: wrap;
  }
  .main-col {
    flex: 999 1 520px;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 24px;
  }
  .details {
    flex: 1 1 260px;
  }
  .pre {
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .result {
    border-color: var(--line-strong);
  }
  .links {
    margin: 0;
    padding-top: 0;
    list-style: none;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  form {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .row {
    display: flex;
    gap: 12px;
    align-items: center;
    justify-content: flex-end;
  }
  .note {
    flex-direction: row;
    border-top: 1px solid var(--line);
  }
  .note button {
    white-space: nowrap;
  }
  .narrow {
    width: 1%;
    white-space: nowrap;
  }
  .plain {
    font-family: var(--sans);
  }
  dl {
    margin: 0;
    display: grid;
    grid-template-columns: auto 1fr;
    gap: 6px 16px;
  }
  dt {
    color: var(--muted);
    font-size: 12px;
  }
  dd {
    margin: 0;
  }
  .related {
    margin: 0;
    padding: 0;
    list-style: none;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .file {
    padding: 10px 18px;
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    justify-content: space-between;
    gap: 6px 16px;
    border-top: 1px solid var(--line);
  }
  /* A phone keeps who, when and how a Run ended; the rest is on wider screens. */
  @media (max-width: 720px) {
    .runs :is(th, td):nth-child(3),
    .runs :is(th, td):nth-child(5) {
      display: none;
    }
  }
</style>
