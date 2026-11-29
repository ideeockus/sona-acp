<!-- Who may write to whom (D50, D124): agents, the operator and adapters on one graph.
     A pair is picked by its two nodes or by the line between them, and set in words:
     both ways, one way, neither. Each choice saves the card or the adapter at once. -->
<script lang="ts">
  import { api, ApiError } from "../lib/api";
  import { poll } from "../lib/poll.svelte";
  import { session } from "../lib/session.svelte";
  import type { Adapter, Agent } from "../lib/types";

  type Kind = "agent" | "you" | "adapter";
  type Node = { alias: string; kind: Kind; hue: number; x: number; y: number };

  let agents = $state<Agent[]>([]);
  let adapters = $state<Adapter[]>([]);
  /** Up to two nodes; two make the pair the panel sets. */
  let picked = $state<string[]>([]);
  let error = $state<string | null>(null);
  let busy = $state(false);

  poll(async () => {
    [agents, adapters] = await Promise.all([api.get<Agent[]>("/agents"), api.get<Adapter[]>("/adapters")]);
  });

  const W = 640;
  const H = 440;
  const R = 160;

  /** You at the top, then the agents, then the adapters, around one circle. */
  const nodes = $derived.by((): Node[] => {
    const all: Omit<Node, "x" | "y">[] = [
      ...(session.alias ? [{ alias: session.alias, kind: "you" as const, hue: 28 }] : []),
      ...agents.map((a) => ({ alias: a.alias, kind: "agent" as const, hue: a.hue ?? 28 })),
      ...adapters.map((a) => ({ alias: a.alias, kind: "adapter" as const, hue: 28 })),
    ];
    return all.map((n, i) => {
      const angle = -Math.PI / 2 + (i * 2 * Math.PI) / Math.max(all.length, 1);
      return { ...n, x: W / 2 + R * Math.cos(angle), y: H / 2 + R * Math.sin(angle) };
    });
  });

  const node = (alias: string) => nodes.find((n) => n.alias === alias);

  /** Whom each sender may write to: an agent's card, an adapter's settings. */
  function writesTo(alias: string): string[] {
    return agents.find((a) => a.alias === alias)?.allow_message_to ?? adapters.find((a) => a.alias === alias)?.allow_message_to ?? [];
  }

  /** Every pair with a link, once, and which ways it goes. */
  const links = $derived.by(() => {
    const pairs = new Map<string, { a: string; b: string; ab: boolean; ba: boolean }>();
    for (const sender of nodes) {
      for (const to of writesTo(sender.alias)) {
        if (!node(to)) continue;
        const [a, b] = [sender.alias, to].sort() as [string, string];
        const key = `${a} ${b}`;
        const pair = pairs.get(key) ?? { a, b, ab: false, ba: false };
        if (sender.alias === a) pair.ab = true;
        else pair.ba = true;
        pairs.set(key, pair);
      }
    }
    return [...pairs.values()];
  });

  /** The line between two nodes, stopped short of both so the arrows show. */
  function segment(a: Node, b: Node) {
    const dx = b.x - a.x;
    const dy = b.y - a.y;
    const length = Math.hypot(dx, dy) || 1;
    const gap = 12;
    return {
      x1: a.x + (dx / length) * gap,
      y1: a.y + (dy / length) * gap,
      x2: b.x - (dx / length) * gap,
      y2: b.y - (dy / length) * gap,
    };
  }

  function pick(alias: string) {
    error = null;
    if (picked.includes(alias)) picked = picked.filter((p) => p !== alias);
    else picked = picked.length === 2 ? [alias] : [...picked, alias];
  }

  const pair = $derived(picked.length === 2 ? { a: node(picked[0]!), b: node(picked[1]!) } : null);
  const isPicked = (a: string, b: string) => picked.length === 2 && picked.includes(a) && picked.includes(b);

  /** Who in the pair may decide to write: only agents and adapters have a list. */
  const canSend = (n: Node | undefined, to: Node | undefined) =>
    !!n && !!to && n.kind !== "you" && !(n.kind === "adapter" && to.kind !== "agent");

  type Way = "both" | "ab" | "ba" | "none";
  function way(a: string, b: string): Way {
    const ab = writesTo(a).includes(b);
    const ba = writesTo(b).includes(a);
    return ab && ba ? "both" : ab ? "ab" : ba ? "ba" : "none";
  }

  async function setWrites(sender: Node, to: string, on: boolean) {
    const list = writesTo(sender.alias);
    if (list.includes(to) === on) return;
    const allow_message_to = on ? [...list, to] : list.filter((x) => x !== to);
    if (sender.kind === "agent") {
      const { state: _, ...card } = agents.find((a) => a.alias === sender.alias)!;
      await api.put(`/agents/${sender.alias}`, { ...card, allow_message_to });
    } else {
      const adapter = adapters.find((a) => a.alias === sender.alias)!;
      await api.put(`/adapters/${sender.alias}`, { ...adapter, allow_message_to });
    }
  }

  async function choose(w: Way) {
    const p = pair;
    if (!p?.a || !p.b) return;
    busy = true;
    error = null;
    try {
      if (canSend(p.a, p.b)) await setWrites(p.a, p.b.alias, w === "both" || w === "ab");
      if (canSend(p.b, p.a)) await setWrites(p.b, p.a.alias, w === "both" || w === "ba");
    } catch (e) {
      error =
        e instanceof ApiError && e.status === 409
          ? "A card changed meanwhile: look again and repeat."
          : e instanceof ApiError
            ? (e.body.detail ?? e.body.kind)
            : "Could not save.";
    } finally {
      [agents, adapters] = await Promise.all([api.get<Agent[]>("/agents"), api.get<Adapter[]>("/adapters")]);
      busy = false;
    }
  }

  const name = (n: Node) => (n.kind === "you" ? "you" : n.alias);
  /** Labels sit outside the circle: to the left of nodes on the left half. */
  const anchor = (n: Node) => (Math.abs(n.x - W / 2) < 4 ? "middle" : n.x < W / 2 ? "end" : "start");
  const labelX = (n: Node) => n.x + (anchor(n) === "end" ? -12 : anchor(n) === "start" ? 12 : 0);
  const labelY = (n: Node) => n.y + (anchor(n) === "middle" ? (n.y < H / 2 ? -14 : 22) : 4);
</script>

<header class="screen-header">
  <h1>Team</h1>
  <span class="mono small muted">who may write to whom · pick two to change it</span>
</header>

<div class="screen-body">
  <section class="panel graph">
    <svg viewBox="0 0 {W} {H}" role="img" aria-label="Who may write to whom">
      <defs>
        <marker id="arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse">
          <path d="M 0 0 L 10 5 L 0 10 z" class="head" />
        </marker>
        <marker id="arrow-on" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse">
          <path d="M 0 0 L 10 5 L 0 10 z" class="head on" />
        </marker>
      </defs>
      {#each links as l (`${l.a} ${l.b}`)}
        {@const s = segment(node(l.a)!, node(l.b)!)}
        {@const on = isPicked(l.a, l.b)}
        <g class="link" class:on onclick={() => (picked = [l.a, l.b])} role="presentation">
          <line class="hit" {...s} />
          <line
            class="edge"
            {...s}
            marker-end={l.ab ? `url(#${on ? "arrow-on" : "arrow"})` : undefined}
            marker-start={l.ba ? `url(#${on ? "arrow-on" : "arrow"})` : undefined}
          />
        </g>
      {/each}
      {#each nodes as n (n.alias)}
        <g
          class="node {n.kind}"
          class:picked={picked.includes(n.alias)}
          style="--hue: {n.hue}"
          role="button"
          tabindex="0"
          aria-pressed={picked.includes(n.alias)}
          aria-label={name(n)}
          onclick={() => pick(n.alias)}
          onkeydown={(e) => (e.key === "Enter" || e.key === " ") && (e.preventDefault(), pick(n.alias))}
        >
          {#if n.kind === "adapter"}
            <rect x={n.x - 6} y={n.y - 6} width="12" height="12" />
          {:else}
            <circle cx={n.x} cy={n.y} r="7" />
          {/if}
          <text x={labelX(n)} y={labelY(n)} text-anchor={anchor(n)}>{name(n)}</text>
        </g>
      {/each}
    </svg>
    <p class="legend mono small muted">● agent · ■ adapter: brings events in, reads nothing · → may write · ⇄ both ways</p>
  </section>

  <section class="panel side">
    {#if pair?.a && pair.b}
      {@const a = pair.a}
      {@const b = pair.b}
      {@const current = way(a.alias, b.alias)}
      {@const ab = canSend(a, b)}
      {@const ba = canSend(b, a)}
      <div class="panel-head"><h2>{name(a)} and {name(b)}</h2></div>
      <div class="panel-body choices">
        {#if !ab && !ba}
          <p class="muted">
            {a.kind === "you" || b.kind === "you" ? "You write to every agent; adapters write only to agents." : "Adapters write only to agents."}
          </p>
        {:else}
          {#if ab && ba}
            <label class="choice"><input type="radio" name="way" checked={current === "both"} disabled={busy} onchange={() => choose("both")} /> Both ways</label>
          {/if}
          {#if ab}
            <label class="choice"><input type="radio" name="way" checked={current === "ab"} disabled={busy} onchange={() => choose("ab")} /> Only {name(a)} → {name(b)}</label>
          {/if}
          {#if ba}
            <label class="choice"><input type="radio" name="way" checked={current === "ba"} disabled={busy} onchange={() => choose("ba")} /> Only {name(b)} → {name(a)}</label>
          {/if}
          <label class="choice"><input type="radio" name="way" checked={current === "none"} disabled={busy} onchange={() => choose("none")} /> Neither</label>
          {#if a.kind === "you" || b.kind === "you"}<p class="hint">You write to every agent anyway.</p>{/if}
        {/if}
        {#if error}<p class="error" role="alert">{error}</p>{/if}
      </div>
    {:else}
      <div class="panel-head"><h2>Who writes to whom</h2></div>
      <ul class="panel-body list">
        {#each nodes.filter((n) => n.kind !== "you") as n (n.alias)}
          <li>
            <span class="agent" style="--hue: {n.hue}">{n.alias}</span>
            <span class="muted">→</span>
            {#if writesTo(n.alias).length}
              {writesTo(n.alias).map((t) => (t === session.alias ? "you" : t)).join(", ")}
            {:else}
              <span class="muted">nobody</span>
            {/if}
          </li>
        {:else}
          <li class="muted">No agents yet.</li>
        {/each}
      </ul>
      <p class="panel-body hint">Pick two on the graph, or the line between them, to change what they may.</p>
    {/if}
  </section>
</div>

<style>
  .graph {
    flex: 999 1 480px;
  }
  .side {
    flex: 1 1 260px;
  }
  svg {
    display: block;
    width: 100%;
    height: auto;
  }
  .edge {
    stroke: var(--line-strong);
    stroke-width: 1.5;
  }
  .hit {
    stroke: transparent;
    stroke-width: 14;
  }
  .link {
    cursor: pointer;
  }
  .link:hover .edge,
  .link.on .edge {
    stroke: var(--accent);
  }
  .head {
    fill: var(--line-strong);
  }
  .head.on {
    fill: var(--accent);
  }
  .node {
    cursor: pointer;
    outline: none;
  }
  .node :is(circle, rect) {
    fill: hsl(var(--hue) var(--agent-s) var(--agent-l));
    stroke: var(--surface);
    stroke-width: 3;
  }
  .node.you circle,
  .node.adapter rect {
    fill: var(--muted);
  }
  .node.picked :is(circle, rect),
  .node:focus-visible :is(circle, rect) {
    stroke: var(--accent);
  }
  .node text {
    font: 12px var(--mono);
    fill: hsl(var(--hue) var(--agent-s) var(--agent-l));
  }
  .node.you text,
  .node.adapter text {
    fill: var(--muted);
  }
  .node.picked text {
    font-weight: 600;
  }
  .legend {
    padding: 0 18px 14px;
  }
  .choices {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .choice {
    flex-direction: row;
    align-items: center;
    gap: 8px;
    font-size: 13px;
    color: var(--text);
  }
  .hint {
    font-size: 11px;
    color: var(--muted);
  }
  .list {
    margin: 0;
    list-style: none;
    display: flex;
    flex-direction: column;
    gap: 6px;
    font-family: var(--mono);
    font-size: 12px;
  }
</style>
