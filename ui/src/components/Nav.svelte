<script lang="ts">
  import { route } from "../lib/router.svelte";
  import { session } from "../lib/session.svelte";

  let { unread }: { unread: number } = $props();

  // Storage comes later: no data, no item. A group's heading only groups.
  const GROUPS = ["Triggers", "Agents", "Integrations"];
  const items = [
    { href: "/", label: "Overview", top: true },
    { href: "/triggers", label: "Triggers", top: true },
    { href: "/triggers", label: "Schedules" },
    { href: "/adapters", label: "Adapters" },
    { href: "/agents", label: "Agents", top: true },
    { href: "/agents", label: "Registry" },
    { href: "/team", label: "Team" },
    { href: "/messages", label: "Messages" },
    { href: "/journal", label: "Journal" },
    { href: "/tasks", label: "Tasks", top: true },
    { href: "/skills", label: "Integrations", top: true },
    { href: "/skills", label: "Skills" },
    { href: "/models", label: "Models" },
  ];

  /** On a phone the menu folds into a bar; it opens on demand and closes on the way. */
  let open = $state(false);
  $effect(() => {
    void route.path;
    open = false;
  });
  const here = $derived(
    route.path === "/settings" ? "Settings" : (items.find((i) => !GROUPS.includes(i.label) && current(i.href, i.label))?.label ?? ""),
  );

  function current(href: string, label: string): boolean {
    const path = route.path;
    if (GROUPS.includes(label)) return false;
    if (href === "/") return path === "/";
    if (label === "Registry") return path.startsWith("/agents") || path.startsWith("/runs");
    return path.startsWith(href);
  }
</script>

<nav aria-label="Main" class:open>
  <div class="bar">
    <a class="brand" href="/">
      <img src="/logo.png" alt="" width="18" height="18" />
      <span>sona</span>
    </a>
    <span class="here">{here}{#if unread > 0 && here !== "Messages"} <span class="mono small live">· {unread} unread</span>{/if}</span>
    <button class="text-button menu" aria-expanded={open} aria-controls="menu" onclick={() => (open = !open)}>{open ? "Close" : "Menu"}</button>
  </div>
  <div class="items" id="menu">
    {#each items as item (item.label)}
      <a
        href={item.href}
        class:top={item.top}
        class:sub={!item.top}
        aria-current={current(item.href, item.label) ? "page" : undefined}
      >
        <span>{item.label}</span>
        {#if item.label === "Messages" && unread > 0}<span class="mono small live">{unread}</span>{/if}
      </a>
    {/each}
  </div>
  <div class="bottom" id="menu-bottom">
    <a class="top" href="/settings" aria-current={route.path === "/settings" ? "page" : undefined}>Settings</a>
    <span class="mono small muted who">@{session.alias}</span>
  </div>
</nav>

<style>
  nav {
    flex: 0 0 212px;
    padding: 20px 12px;
    display: flex;
    flex-direction: column;
    gap: 28px;
    border-right: 1px solid var(--line);
    position: sticky;
    top: 0;
    height: 100vh;
  }
  .brand {
    display: flex;
    justify-content: flex-start;
    align-items: center;
    gap: 10px;
    padding: 0 8px;
    font-size: 15px;
    font-weight: 600;
    letter-spacing: 0.01em;
  }
  .items,
  .bottom {
    display: flex;
    flex-direction: column;
    gap: 1px;
  }
  .bottom {
    margin-top: auto;
    padding-top: 12px;
    border-top: 1px solid var(--line);
  }
  a {
    display: flex;
    justify-content: space-between;
    align-items: baseline;
  }
  .top {
    padding: 7px 8px;
  }
  .sub {
    padding: 6px 8px 6px 22px;
    color: var(--muted);
  }
  a[aria-current="page"] {
    color: var(--accent-text);
    background: var(--accent-soft);
    font-weight: 500;
  }
  .who {
    padding: 7px 8px;
  }
  .bar {
    display: flex;
    align-items: center;
    gap: 12px;
  }
  .here,
  .menu {
    display: none;
  }
  /* A phone: a bar on top, the menu below it when opened. */
  @media (max-width: 720px) {
    nav {
      position: sticky;
      z-index: 10;
      height: auto;
      flex: 1 1 100%;
      padding: 12px 16px;
      gap: 0;
      background: var(--bg);
      border-right: 0;
      border-bottom: 1px solid var(--line);
    }
    .here {
      display: block;
      flex: 1;
      color: var(--muted);
    }
    .menu {
      display: block;
      font-size: 13px;
    }
    .items,
    .bottom {
      display: none;
    }
    .open .items {
      display: flex;
      padding-top: 12px;
    }
    .open .bottom {
      display: flex;
      margin-top: 12px;
    }
    .top,
    .sub,
    .who {
      padding-top: 10px;
      padding-bottom: 10px;
    }
  }
</style>
