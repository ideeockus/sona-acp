<script lang="ts">
  import { api, ApiError } from "../lib/api";
  import { navigate } from "../lib/router.svelte";
  import { logout, session } from "../lib/session.svelte";
  import { applyTheme, themeChoice, type ThemeChoice } from "../lib/theme";

  let theme = $state<ThemeChoice>(themeChoice());
  const choices: { value: ThemeChoice; label: string }[] = [
    { value: "dark", label: "Dark" },
    { value: "light", label: "Light" },
    { value: "system", label: "System" },
  ];

  /** The safeguards against a runaway chain (D100, D130): set here, in force from the next Run. */
  type Limits = {
    runs_per_chain: number;
    cost_per_chain_usd: number;
    wakes_per_agent: number;
    wake_window_minutes: number;
    run_minutes: number;
  };
  const fields: { key: keyof Limits; label: string; unit: string; step: string }[] = [
    { key: "runs_per_chain", label: "Runs per chain", unit: "Runs", step: "1" },
    { key: "cost_per_chain_usd", label: "Spend per chain", unit: "USD", step: "0.5" },
    { key: "wakes_per_agent", label: "Wakes per agent", unit: "Runs", step: "1" },
    { key: "wake_window_minutes", label: "Wake window", unit: "min", step: "1" },
    { key: "run_minutes", label: "One Run at most", unit: "min", step: "1" },
  ];
  let saved = $state<Limits | null>(null);
  let edit = $state<Limits | null>(null);
  let limitsError = $state<string | null>(null);
  let saving = $state(false);
  let done = $state(false);

  api.get<Limits>("/limits").then((l) => {
    saved = l;
    edit = { ...l };
  });

  const changed = $derived(saved !== null && edit !== null && fields.some((f) => edit![f.key] !== saved![f.key]));
  const valid = $derived(edit !== null && fields.every((f) => Number.isFinite(edit![f.key]) && edit![f.key] > 0));

  async function saveLimits(event: SubmitEvent) {
    event.preventDefault();
    if (!edit) return;
    saving = true;
    limitsError = null;
    try {
      saved = await api.patch<Limits>("/limits", edit);
      edit = { ...saved };
      done = true;
    } catch (e) {
      limitsError = e instanceof ApiError ? (e.body.detail ?? e.body.kind) : "Could not save.";
    } finally {
      saving = false;
    }
  }

  async function leave() {
    await logout();
    navigate("/login", true);
  }
</script>

<header class="screen-header"><h1>Settings</h1></header>

<div class="screen-body">
  <section class="panel">
    <div class="panel-head"><h2>Theme</h2></div>
    <div class="panel-body choices" role="radiogroup" aria-label="Theme">
      {#each choices as c (c.value)}
        <label class="choice">
          <input type="radio" name="theme" value={c.value} bind:group={theme} onchange={() => applyTheme(theme)} />
          {c.label}
        </label>
      {/each}
    </div>
  </section>

  <section class="panel">
    <div class="panel-head"><h2>Limits</h2></div>
    {#if edit}
      <form class="panel-body limits" onsubmit={saveLimits}>
        <p class="muted small">
          A chain that reaches one stops until you resume it, and counts afresh from there. Changes hold from the next Run.
        </p>
        <div class="fields">
          {#each fields as f (f.key)}
            <label>
              {f.label}
              <span class="field">
                <input type="number" min={f.step} step={f.step} bind:value={edit[f.key]} oninput={() => (done = false)} required />
                <span class="mono small muted">{f.unit}</span>
              </span>
            </label>
          {/each}
        </div>
        <div class="row">
          {#if limitsError}<span class="error" role="alert">{limitsError}</span>
          {:else if done && !changed}<span class="muted small">Saved.</span>
          {:else}<span></span>{/if}
          <button class="primary" disabled={saving || !changed || !valid}>Save limits</button>
        </div>
      </form>
    {/if}
  </section>

  <section class="panel">
    <div class="panel-head"><h2>Session</h2></div>
    <div class="panel-body row">
      <span>Logged in as <span class="mono">@{session.alias}</span>. A session lasts seven days from login.</span>
      <button class="outline" onclick={leave}>Log out</button>
    </div>
  </section>
</div>

<style>
  .choices {
    display: flex;
    gap: 24px;
  }
  .choice {
    flex-direction: row;
    align-items: center;
    gap: 8px;
    color: var(--text);
    font-size: 13px;
  }
  .limits {
    display: flex;
    flex-direction: column;
    gap: 16px;
  }
  .limits p {
    margin: 0;
  }
  .fields {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(180px, 1fr));
    gap: 16px;
  }
  .field {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .field input {
    width: 100%;
  }
  .error {
    color: var(--danger);
  }
  .row {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 16px;
    flex-wrap: wrap;
  }
</style>
