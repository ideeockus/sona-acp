<!-- Who may write to whom (D50, D124, D126). Outside the team, in the left lane: the
     operator, @scheduler and adapters; agents in the rest, arranged by dragging. A link
     is drawn from a node's ring to another node, or switched in the panel or the table.
     Changes gather in the bar below and are saved together as one change of links. -->
<script lang="ts">
  import { api, ApiError } from "../lib/api";
  import { poll } from "../lib/poll.svelte";
  import { session } from "../lib/session.svelte";
  import type { Adapter, Agent, Schedule } from "../lib/types";

  type Kind = "user" | "scheduler" | "adapter" | "agent";
  type Node = { id: string; kind: Kind; label: string; sub: string; hue: number; x: number; y: number };
  type Selected = { type: "node"; id: string } | { type: "pair"; a: string; b: string } | { type: "refused"; a: string; b: string };
  type Drag =
    | { mode: "move"; id: string; dx: number; dy: number }
    | { mode: "link"; id: string; over: string | null; cursor: { x: number; y: number } | null };

  const SCHEDULER = "scheduler";
  const W = 900;
  const LANE = 210;
  /** Arranged agents are kept per browser: where they sit is nobody else's business. */
  const PLACES = "team-places";

  let agents = $state<Agent[]>([]);
  let adapters = $state<Adapter[]>([]);
  let schedules = $state<Schedule[]>([]);
  let loaded = $state(false);
  let places = $state<Record<string, { x: number; y: number }>>(readPlaces());
  /** Links allowed or taken back here and not saved yet, as `from>to`. */
  let added = $state(new Set<string>());
  let removed = $state(new Set<string>());
  let selected = $state<Selected | null>(null);
  let view = $state<"graph" | "table">("graph");
  let drag = $state<Drag | null>(null);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let svg = $state<SVGSVGElement>();

  poll(async () => {
    [agents, adapters, schedules] = await Promise.all([
      api.get<Agent[]>("/agents"),
      api.get<Adapter[]>("/adapters"),
      api.get<Schedule[]>("/schedules"),
    ]);
    loaded = true;
  });

  function readPlaces(): Record<string, { x: number; y: number }> {
    try {
      return JSON.parse(localStorage.getItem(PLACES) ?? "{}");
    } catch {
      return {};
    }
  }
  function keepPlaces() {
    try {
      localStorage.setItem(PLACES, JSON.stringify(places));
    } catch {
      // Not kept: the next visit starts from the grid.
    }
  }

  const me = $derived(session.alias ?? "user");
  /** Agents that have a schedule: @scheduler writes to them by it (D107). */
  const scheduled = $derived(new Set(schedules.map((s) => s.agent)));

  const outside = $derived.by((): Omit<Node, "x" | "y">[] => [
    { id: me, kind: "user", label: me, sub: "writes to every agent", hue: 28 },
    ...(scheduled.size ? [{ id: SCHEDULER, kind: "scheduler" as const, label: "@scheduler", sub: "by its schedules", hue: 28 }] : []),
    ...adapters.map((a) => ({ id: a.alias, kind: "adapter" as const, label: `@${a.alias}`, sub: a.title, hue: 28 })),
  ]);

  /** Agents not arranged yet fill a grid, three to a row, the middle one lower: in a
      straight row the lines between neighbours would run over each other. */
  const grid = (i: number) => ({
    x: LANE + 110 + (i % 3) * 230,
    y: 110 + Math.floor(i / 3) * 180 + (i % 3 === 1 ? 90 : 0),
  });

  const nodes = $derived.by((): Node[] => {
    const step = Math.min(130, 440 / Math.max(outside.length - 1, 1));
    return [
      // Lower than the first row of agents, so the operator's lines cross it, not run along it.
      ...outside.map((n, i) => ({ ...n, x: 40, y: 150 + i * step })),
      ...agents.map((a, i) => ({
        id: a.alias,
        kind: "agent" as const,
        label: a.alias,
        sub: a.state === "disabled" ? "disabled" : a.title,
        hue: a.hue ?? 28,
        ...(places[a.alias] ?? grid(i)),
      })),
    ];
  });
  const byId = $derived(new Map(nodes.map((n) => [n.id, n])));
  const height = $derived(Math.max(380, ...nodes.map((n) => n.y + 70)));

  const key = (from: string, to: string) => `${from}>${to}`;
  const ends = (k: string) => k.split(">") as [string, string];

  /** What is saved: each sender's list, as far as both ends are on the graph. */
  const saved = $derived.by(() => {
    const all = new Set<string>();
    for (const s of [...agents, ...adapters]) {
      for (const to of s.allow_message_to) if (byId.has(to)) all.add(key(s.alias, to));
    }
    return all;
  });
  const has = (from: string, to: string) => {
    const k = key(from, to);
    return (saved.has(k) || added.has(k)) && !removed.has(k);
  };
  const changes = $derived([
    ...[...added].filter((k) => !saved.has(k)).map((k) => ({ k, on: true })),
    ...[...removed].filter((k) => saved.has(k)).map((k) => ({ k, on: false })),
  ]);

  /** Which way a link may go at all: the rule of Registry, so the switch is off instead of an error. */
  function allowed(from: string, to: string): boolean {
    const f = byId.get(from);
    const t = byId.get(to);
    if (!f || !t || from === to) return false;
    if (f.kind === "user" || f.kind === "scheduler") return false;
    if (f.kind === "adapter") return t.kind === "agent";
    return t.kind === "agent" || t.kind === "user";
  }
  /** Fixed either way: the operator and @scheduler write to agents without a setting. */
  const always = (from: string, to: string) =>
    byId.get(to)?.kind === "agent" && (byId.get(from)?.kind === "user" || (from === SCHEDULER && scheduled.has(to)));

  function why(from: string, to: string): string {
    const f = byId.get(from);
    const t = byId.get(to);
    if (!f || !t) return "";
    if (from === to) return "Not to itself.";
    if (f.kind === "user") return `${me} writes to every agent anyway: that is not a setting.`;
    if (f.kind === "scheduler") return "@scheduler writes what its schedules say: set them on Schedules.";
    if (t.kind === "adapter") return `${t.label} brings events in and reads nothing.`;
    if (t.kind === "scheduler") return "Nobody writes to @scheduler.";
    if (f.kind === "adapter") return "Adapters write only to agents.";
    return "";
  }

  function toggle(from: string, to: string, on: boolean) {
    if (!allowed(from, to)) return;
    const k = key(from, to);
    const a = new Set(added);
    const r = new Set(removed);
    if (on) {
      r.delete(k);
      if (!saved.has(k)) a.add(k);
    } else {
      a.delete(k);
      if (saved.has(k)) r.add(k);
    }
    added = a;
    removed = r;
    error = null;
  }

  function discard() {
    added = new Set();
    removed = new Set();
    error = null;
  }

  async function save() {
    const link = (k: string) => {
      const [from, to] = ends(k);
      return { from, to };
    };
    busy = true;
    error = null;
    try {
      await api.request("PATCH", "/links", {
        allow: changes.filter((c) => c.on).map((c) => link(c.k)),
        revoke: changes.filter((c) => !c.on).map((c) => link(c.k)),
      });
      [agents, adapters] = await Promise.all([api.get<Agent[]>("/agents"), api.get<Adapter[]>("/adapters")]);
      discard();
    } catch (e) {
      error = e instanceof ApiError ? (e.body.detail ?? e.body.kind) : "Could not save.";
    } finally {
      busy = false;
    }
  }

  // Leaving with changes not saved asks first.
  $effect(() => {
    if (!changes.length) return;
    const stay = (e: BeforeUnloadEvent) => e.preventDefault();
    addEventListener("beforeunload", stay);
    return () => removeEventListener("beforeunload", stay);
  });

  // ---------- graph ----------

  function point(e: PointerEvent) {
    const m = svg!.getScreenCTM()!.inverse();
    return new DOMPoint(e.clientX, e.clientY).matrixTransform(m);
  }

  /** A straight line between two nodes, moved aside by `shift` so a pair's two lines run side by side. */
  function line(a: Node, b: Node, shift: number) {
    const dx = b.x - a.x;
    const dy = b.y - a.y;
    const len = Math.hypot(dx, dy) || 1;
    const [ux, uy] = [dx / len, dy / len];
    const [ox, oy] = [-uy * shift, ux * shift];
    const r = 16;
    const tip = { x: b.x - ux * r + ox, y: b.y - uy * r + oy };
    const back = (angle: number) => `${tip.x - Math.cos(angle) * 10},${tip.y - Math.sin(angle) * 10}`;
    const angle = Math.atan2(uy, ux);
    return {
      d: `M${a.x + ux * r + ox},${a.y + uy * r + oy} L${tip.x - ux * 6},${tip.y - uy * 6}`,
      head: `${tip.x},${tip.y} ${back(angle - 0.42)} ${back(angle + 0.42)}`,
    };
  }

  const focus = $derived(selected?.type === "node" ? selected.id : null);
  const isPair = (from: string, to: string) =>
    selected?.type === "pair" && ((selected.a === from && selected.b === to) || (selected.a === to && selected.b === from));

  /** Every link to draw: what holds now, and what is taken back but not saved. */
  const drawn = $derived.by(() => {
    const all = [...new Set([...saved, ...added])].filter((k) => saved.has(k) || !removed.has(k));
    return all.map((k) => {
      const [from, to] = ends(k);
      const state = removed.has(k) ? "gone" : !saved.has(k) ? "new" : isPair(from, to) ? "sel" : "";
      const both = all.includes(key(to, from));
      return { k, from, to, state, both };
    });
  });
  const fixed = $derived.by(() => {
    const lines: { from: string; to: string }[] = agents.map((a) => ({ from: me, to: a.alias }));
    for (const to of scheduled) if (byId.get(to)?.kind === "agent") lines.push({ from: SCHEDULER, to });
    return lines;
  });
  const faint = (from: string, to: string) => !!focus && from !== focus && to !== focus;

  function down(e: PointerEvent, n: Node) {
    selected = { type: "node", id: n.id };
    if (n.kind !== "agent") return;
    const p = point(e);
    drag = { mode: "move", id: n.id, dx: p.x - n.x, dy: p.y - n.y };
    svg!.setPointerCapture(e.pointerId);
  }
  function startLink(e: PointerEvent, n: Node) {
    e.stopPropagation();
    selected = { type: "node", id: n.id };
    drag = { mode: "link", id: n.id, over: null, cursor: null };
    svg!.setPointerCapture(e.pointerId);
  }
  function move(e: PointerEvent) {
    if (!drag) return;
    const p = point(e);
    if (drag.mode === "move") {
      const x = Math.round(Math.max(LANE + 30, Math.min(W - 30, p.x - drag.dx)));
      const y = Math.round(Math.max(70, Math.min(height - 30, p.y - drag.dy)));
      places = { ...places, [drag.id]: { x, y } };
    } else {
      const from = drag.id;
      const hit = nodes.find((n) => n.id !== from && Math.hypot(n.x - p.x, n.y - p.y) < 22);
      drag = { ...drag, cursor: { x: p.x, y: p.y }, over: hit?.id ?? null };
    }
  }
  function up() {
    if (drag?.mode === "move") keepPlaces();
    if (drag?.mode === "link" && drag.over) {
      const [from, to] = [drag.id, drag.over];
      if (allowed(from, to)) {
        toggle(from, to, true);
        selected = { type: "pair", a: from, b: to };
      } else {
        selected = { type: "refused", a: from, b: to };
      }
    }
    drag = null;
  }
  function arrange() {
    places = {};
    keepPlaces();
  }

  const onKey = (e: KeyboardEvent, act: () => void) => (e.key === "Enter" || e.key === " ") && (e.preventDefault(), act());
  const labelLeft = (n: Node) => n.kind === "agent" && n.x > W - 200;

  // ---------- panel and table ----------

  const name = (id: string) => byId.get(id)?.label ?? id;
  const hue = (id: string) => byId.get(id)?.hue ?? 28;
  const kindName: Record<Kind, string> = { user: "operator", scheduler: "schedules", adapter: "adapter", agent: "agent" };
  const others = (id: string) => nodes.filter((o) => o.id !== id);
  const tableRows = $derived([...nodes.filter((n) => n.kind !== "agent"), ...nodes.filter((n) => n.kind === "agent")]);
  const tableCols = $derived([...nodes.filter((n) => n.kind === "agent"), ...nodes.filter((n) => n.kind === "user")]);
</script>

{#snippet who(id: string)}<span class="agent" style="--hue: {hue(id)}">{name(id)}</span>{/snippet}

{#snippet sw(from: string, to: string)}
  {@const ok = allowed(from, to)}
  {@const on = ok ? has(from, to) : always(from, to)}
  {#if !ok}<span class="fixed">{on ? "always" : "never"}</span>{/if}
  <button
    class="switch"
    role="switch"
    aria-checked={on}
    aria-label="{name(from)} may write to {name(to)}"
    disabled={!ok || busy}
    onclick={() => toggle(from, to, !on)}
  ></button>
{/snippet}

<header class="screen-header">
  <h1>Team</h1>
  <div class="seg" role="group" aria-label="View">
    <button aria-pressed={view === "graph"} onclick={() => (view = "graph")}>Graph</button>
    <button aria-pressed={view === "table"} onclick={() => (view = "table")}>Table</button>
  </div>
  <span class="legend mono small muted">
    <span><i class="solid"></i>allowed here</span>
    <span><i class="dotted"></i>always: {me} → agents, a schedule → its agent</span>
    <span class="accent"><i class="solid"></i>not saved yet</span>
  </span>
</header>

<div class="screen-body">
  <section class="panel work">
    {#if view === "graph"}
      <div class="canvas">
        <svg
          bind:this={svg}
          viewBox="0 0 {W} {height}"
          style="height: {height}px"
          aria-label="Who may write to whom"
          role="application"
          onpointermove={move}
          onpointerup={up}
          onpointercancel={() => (drag = null)}
        >
          <rect class="lane" x="0" y="0" width={LANE} height={height} />
          <line class="lane-line" x1={LANE} y1="0" x2={LANE} y2={height} />
          <text class="lane-title" x="20" y="30">Outside the team</text>
          <text class="lane-hint" x="20" y="46">{me}, schedules, adapters</text>
          <text class="lane-title" x={LANE + 24} y="30">Agents</text>
          <text class="lane-hint" x={LANE + 24} y="46">
            drag to arrange · drag from a ring to link
          </text>
          {#if Object.keys(places).length}
            <text class="lane-hint reset" x={W - 20} y="30" text-anchor="end" role="button" tabindex="0"
              onclick={arrange} onkeydown={(e) => onKey(e, arrange)}>arrange again</text>
          {/if}

          {#each fixed as f (key(f.from, f.to))}
            {@const a = byId.get(f.from)}
            {@const b = byId.get(f.to)}
            {#if a && b}
              <path class="implicit" class:faint={faint(f.from, f.to)} d={line(a, b, 0).d} />
            {/if}
          {/each}

          {#each drawn as l (l.k)}
            {@const geo = line(byId.get(l.from)!, byId.get(l.to)!, l.both ? 4 : 0)}
            {@const pick = () => (selected = { type: "pair", a: l.from, b: l.to })}
            <g class="link {l.state}" class:faint={faint(l.from, l.to)}>
              <path class="edge" d={geo.d} />
              <polygon class="head" points={geo.head} />
              <path
                class="hit"
                d={geo.d}
                role="button"
                tabindex="0"
                aria-label="{name(l.from)} to {name(l.to)}"
                onclick={pick}
                onkeydown={(e) => onKey(e, pick)}
              />
            </g>
          {/each}

          {#each nodes as n (n.id)}
            {@const left = labelLeft(n)}
            <g
              class="node {n.kind}"
              class:sel={focus === n.id}
              class:target={drag?.mode === "link" && drag.over === n.id}
              class:dim={drag?.mode === "link" && drag.id !== n.id && !allowed(drag.id, n.id)}
              transform="translate({n.x},{n.y})"
              style="--hue: {n.hue}"
              role="button"
              tabindex="0"
              aria-label={n.label}
              onpointerdown={(e) => down(e, n)}
              onkeydown={(e) => onKey(e, () => (selected = { type: "node", id: n.id }))}
            >
              <circle class="halo" r="15" />
              {#if n.kind === "adapter" || n.kind === "scheduler"}
                <rect class="disc" x="-8" y="-8" width="16" height="16" />
              {:else}
                <circle class="disc" r={n.kind === "user" ? 10 : 9} />
              {/if}
              <text class="label" x={left ? -18 : 18} y="1" text-anchor={left ? "end" : "start"}>{n.label}</text>
              <text class="sub" x={left ? -18 : 18} y="16" text-anchor={left ? "end" : "start"}>
                {n.sub.length > 28 ? `${n.sub.slice(0, 27)}…` : n.sub}
              </text>
              {#if n.kind === "agent" || n.kind === "adapter"}
                <circle class="ring" cy="-17" r="4.5" onpointerdown={(e) => startLink(e, n)} role="presentation" />
              {/if}
            </g>
          {/each}

          {#if drag?.mode === "link" && drag.cursor}
            {@const a = byId.get(drag.id)}
            {#if a}<path class="drag-line" d="M{a.x},{a.y} L{drag.cursor.x},{drag.cursor.y}" />{/if}
          {/if}
        </svg>
      </div>
    {:else}
      <div class="matrix-wrap">
        <table class="matrix">
          <thead>
            <tr>
              <th class="corner">from ↓ · to →</th>
              {#each tableCols as c (c.id)}<th>{@render who(c.id)}</th>{/each}
            </tr>
          </thead>
          <tbody>
            {#each tableRows as r, i (r.id)}
              <tr class:sep={i > 0 && r.kind === "agent" && tableRows[i - 1]?.kind !== "agent"}>
                <th>{@render who(r.id)}</th>
                {#each tableCols as c (c.id)}
                  {#if r.id === c.id}
                    <td><span class="cell self" aria-label="itself"></span></td>
                  {:else}
                    {@const ok = allowed(r.id, c.id)}
                    {@const on = ok ? has(r.id, c.id) : always(r.id, c.id)}
                    <td>
                      <button
                        class="cell"
                        class:new={changes.some((x) => x.k === key(r.id, c.id))}
                        role="switch"
                        aria-checked={on}
                        aria-label="{name(r.id)} to {name(c.id)}"
                        disabled={!ok || busy}
                        onclick={() => toggle(r.id, c.id, !on)}>{!ok ? (on ? "always" : "—") : on ? "✓" : ""}</button
                      >
                    </td>
                  {/if}
                {/each}
              </tr>
            {/each}
          </tbody>
        </table>
        <p class="hint">“always” and “—” are fixed by what the sender is. @scheduler writes to whoever has a schedule.</p>
      </div>
    {/if}
  </section>

  <section class="panel side" aria-live="polite">
    {#if selected?.type === "refused"}
      <div class="panel-head"><h2>Not a link</h2></div>
      <p class="panel-body muted">{why(selected.a, selected.b)}</p>
    {:else if selected?.type === "pair" && byId.has(selected.a) && byId.has(selected.b)}
      {@const { a, b } = selected}
      <div class="panel-head"><h2>{@render who(a)} <small>and</small> {@render who(b)}</h2></div>
      <div class="panel-body rows">
        <div class="row"><span class="name">{@render who(a)} → {@render who(b)}</span>{@render sw(a, b)}</div>
        <div class="row"><span class="name">{@render who(b)} → {@render who(a)}</span>{@render sw(b, a)}</div>
        {#each [why(a, b), why(b, a)].filter(Boolean) as text (text)}<p class="hint">{text}</p>{/each}
        {#if allowed(a, b) || allowed(b, a)}
          <button class="text-button danger" disabled={busy} onclick={() => (toggle(a, b, false), toggle(b, a, false))}>
            Remove both directions
          </button>
        {/if}
      </div>
    {:else if selected?.type === "node" && byId.has(selected.id)}
      {@const n = byId.get(selected.id)!}
      {@const writes = others(n.id).filter((o) => allowed(n.id, o.id) || always(n.id, o.id))}
      {@const hears = others(n.id).filter((o) => allowed(o.id, n.id) || always(o.id, n.id))}
      <div class="panel-head">
        <h2>{@render who(n.id)} <small>{kindName[n.kind]}</small></h2>
        {#if n.kind === "agent"}<a class="text-button" href="/agents/{encodeURIComponent(n.id)}">Open</a>{/if}
      </div>
      <div class="panel-body rows">
        <p class="hint">
          {#if n.kind === "user"}You write to every agent: that is not a setting. Below: who may write to you.
          {:else if n.kind === "scheduler"}Each schedule writes to its agent: set them on Schedules. Nobody writes to it.
          {:else if n.kind === "adapter"}{n.sub}. Brings events in and reads nothing: it writes only to agents.
          {:else}{n.sub}{/if}
        </p>
        {#if writes.length}
          <h3>Writes to</h3>
          {#each writes as o (o.id)}<div class="row"><span class="name">{@render who(o.id)}</span>{@render sw(n.id, o.id)}</div>{/each}
        {/if}
        {#if hears.length}
          <h3>Hears from</h3>
          {#each hears as o (o.id)}<div class="row"><span class="name">{@render who(o.id)}</span>{@render sw(o.id, n.id)}</div>{/each}
        {/if}
      </div>
    {:else}
      <div class="panel-head"><h2>Who writes to whom</h2></div>
      <p class="panel-body muted">
        {loaded && !agents.length ? "No agents yet." : "Pick a node to see all of its links, or a line for that pair."}
      </p>
    {/if}
  </section>

  {#if changes.length || error}
    <section class="panel changes">
      <span class="list mono small">
        {#each changes as c (c.k)}
          {@const [from, to] = ends(c.k)}
          <span class={c.on ? "add" : "del"}>{c.on ? "+" : "−"} {name(from)} → {name(to)}</span>
        {/each}
      </span>
      {#if error}<span class="error" role="alert">{error}</span>{/if}
      <button class="outline" disabled={busy || !changes.length} onclick={discard}>Discard</button>
      <button class="primary" disabled={busy || !changes.length} onclick={save}>Save changes</button>
    </section>
  {/if}
</div>

<style>
  .seg {
    display: inline-flex;
    border: 1px solid var(--line-strong);
    border-radius: 4px;
    overflow: hidden;
    margin-right: auto;
  }
  .seg button {
    border: 0;
    border-radius: 0;
    background: none;
    padding: 4px 12px;
    font-size: 12px;
    color: var(--muted);
    cursor: pointer;
  }
  .seg button[aria-pressed="true"] {
    background: var(--accent-soft);
    color: var(--accent-text);
  }
  .legend {
    display: flex;
    flex-wrap: wrap;
    gap: 16px;
  }
  .legend span {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .legend i {
    width: 18px;
    border-top: 1.6px solid var(--line-strong);
  }
  .legend i.dotted {
    border-top-style: dotted;
  }
  .legend .accent {
    color: var(--accent-text);
  }
  .legend .accent i {
    border-color: var(--accent);
  }

  .work {
    flex: 999 1 560px;
  }
  .side {
    flex: 1 1 260px;
  }
  .canvas {
    overflow-x: auto;
  }
  svg {
    display: block;
    width: 100%;
    min-width: 760px;
    user-select: none;
  }
  .lane {
    fill: var(--bg);
    opacity: 0.6;
  }
  .lane-line {
    stroke: var(--line-strong);
    stroke-dasharray: 3 4;
  }
  .lane-title {
    font: 600 10px var(--mono);
    letter-spacing: 0.08em;
    text-transform: uppercase;
    fill: var(--muted);
  }
  .lane-hint {
    font: 10px var(--mono);
    fill: var(--muted);
  }
  .reset {
    cursor: pointer;
    fill: var(--accent-text);
  }

  .edge {
    fill: none;
    stroke: var(--line-strong);
    stroke-width: 1.6;
  }
  .head {
    fill: var(--line-strong);
  }
  .hit {
    fill: none;
    stroke: transparent;
    stroke-width: 14;
    cursor: pointer;
    outline: none;
  }
  .link:hover .edge,
  .link.sel .edge,
  .link.new .edge,
  .link:has(.hit:focus-visible) .edge {
    stroke: var(--accent);
  }
  .link:hover .head,
  .link.sel .head,
  .link.new .head {
    fill: var(--accent);
  }
  .link.sel .edge {
    stroke-width: 2.2;
  }
  .link.gone .edge {
    stroke: var(--danger);
    stroke-dasharray: 2 4;
  }
  .link.gone .head {
    fill: var(--danger);
  }
  .implicit {
    fill: none;
    stroke: var(--line-strong);
    stroke-width: 1.2;
    stroke-dasharray: 1 5;
  }
  .faint {
    opacity: 0.2;
  }
  .drag-line {
    fill: none;
    stroke: var(--accent);
    stroke-width: 1.6;
    stroke-dasharray: 4 4;
    pointer-events: none;
  }

  /* A node drags, so a touch on it never scrolls; the empty canvas still does. */
  .node {
    cursor: pointer;
    outline: none;
    touch-action: none;
  }
  .node.agent {
    cursor: grab;
  }
  .node .disc {
    fill: hsl(var(--hue) var(--agent-s) var(--agent-l));
  }
  .node.adapter .disc,
  .node.scheduler .disc {
    fill: var(--muted);
  }
  .node.user .disc {
    fill: var(--accent);
  }
  .halo {
    fill: none;
    stroke: transparent;
    stroke-width: 3;
  }
  .node.sel .halo,
  .node.target .halo,
  .node:focus-visible .halo {
    stroke: var(--accent);
  }
  .node.dim {
    opacity: 0.35;
  }
  .label {
    font: 500 13px var(--mono);
    fill: hsl(var(--hue) var(--agent-s) var(--agent-l));
  }
  .node:not(.agent) .label {
    fill: var(--text);
  }
  .node.user .label {
    fill: var(--accent-text);
    font-weight: 600;
  }
  .sub {
    font: 10px var(--mono);
    fill: var(--muted);
  }
  .ring {
    fill: var(--surface);
    stroke: var(--accent);
    stroke-width: 1.5;
    opacity: 0;
    cursor: crosshair;
  }
  .node:hover .ring,
  .node.sel .ring {
    opacity: 1;
  }

  h2 {
    margin: 0;
    font-size: 13px;
    font-weight: 600;
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    align-items: baseline;
  }
  h2 small {
    font: 11px var(--mono);
    font-weight: 400;
    color: var(--muted);
  }
  h3 {
    margin: 8px 0 2px;
    font: 600 10px var(--mono);
    letter-spacing: 0.08em;
    text-transform: uppercase;
    color: var(--muted);
  }
  .rows {
    display: flex;
    flex-direction: column;
    gap: 6px;
    align-items: stretch;
  }
  .rows .text-button {
    align-self: flex-start;
    margin-top: 6px;
  }
  .row {
    display: flex;
    align-items: center;
    gap: 8px;
    font: 12px var(--mono);
  }
  .name {
    flex: 1;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .fixed {
    font-size: 11px;
    color: var(--muted);
  }
  .hint {
    margin: 0;
    font-size: 12px;
    color: var(--muted);
  }
  .switch {
    position: relative;
    flex: none;
    width: 28px;
    height: 16px;
    padding: 0;
    border: 1px solid var(--line-strong);
    background: var(--bg);
    cursor: pointer;
  }
  .switch::after {
    content: "";
    position: absolute;
    top: 2px;
    left: 2px;
    width: 10px;
    height: 10px;
    border-radius: 2px;
    background: var(--muted);
    transition: left 0.12s;
  }
  .switch[aria-checked="true"] {
    border-color: var(--accent);
    background: var(--accent-soft);
  }
  .switch[aria-checked="true"]::after {
    left: 14px;
    background: var(--accent);
  }
  .switch:disabled {
    opacity: 0.45;
    cursor: default;
  }
  @media (prefers-reduced-motion: reduce) {
    .switch::after {
      transition: none;
    }
  }

  .matrix-wrap {
    overflow: auto;
    padding: 18px;
  }
  .matrix {
    width: auto;
    font: 12px var(--mono);
  }
  .matrix :is(th, td) {
    padding: 0;
    border: 1px solid var(--line);
    text-align: center;
  }
  .matrix thead th {
    padding: 8px 10px;
    white-space: nowrap;
    font-size: 12px;
  }
  .matrix tbody th {
    padding: 6px 12px;
    text-align: left;
    white-space: nowrap;
    font-size: 12px;
  }
  .matrix .corner {
    font-size: 10px;
    color: var(--muted);
    text-align: left;
  }
  .matrix tr.sep :is(th, td) {
    border-top: 2px solid var(--line-strong);
  }
  .cell {
    display: block;
    width: 64px;
    height: 34px;
    border: 0;
    border-radius: 0;
    background: none;
    color: var(--muted);
    cursor: pointer;
  }
  .cell[aria-checked="true"] {
    background: var(--accent-soft);
    color: var(--accent-text);
  }
  .cell.new {
    box-shadow: inset 0 0 0 1.5px var(--accent);
  }
  .cell:disabled {
    cursor: default;
  }
  .cell.self {
    background: repeating-linear-gradient(45deg, transparent 0 4px, var(--line) 4px 5px);
  }
  .matrix-wrap .hint {
    margin-top: 12px;
  }

  .changes {
    position: sticky;
    bottom: 0;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 12px;
    padding: 10px 18px;
  }
  .changes .list {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-wrap: wrap;
    gap: 4px 14px;
  }
  .add {
    color: var(--accent-text);
  }
  .del {
    color: var(--danger);
  }
</style>
