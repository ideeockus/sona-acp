<!-- The models agents can run on (D104): what Pi offers with the keys it has, grouped by
     provider. Read-only: a provider appears once the control plane passes its key to Pi
     (provider_env in the config); without a key it is not here and not in the card form. -->
<script lang="ts">
  import { api, ApiError } from "../lib/api";
  import { modelLabel } from "../lib/format";
  import type { Agent, ModelInfo } from "../lib/types";

  let models = $state<ModelInfo[] | null>(null);
  let agents = $state<Agent[]>([]);
  let error = $state<string | null>(null);

  $effect(() => {
    // Pi is asked in a short container: once per visit, not on a timer.
    void Promise.all([api.get<ModelInfo[]>("/models"), api.get<Agent[]>("/agents")])
      .then(([m, a]) => ((models = m), (agents = a)))
      .catch((e) => (error = e instanceof ApiError ? (e.body.detail ?? e.body.kind) : "Could not ask Pi."));
  });

  const providers = $derived([...new Set((models ?? []).map((m) => m.provider))].sort());
  const users = (provider: string, id: string) =>
    agents.filter((a) => a.model.provider === provider && a.model.id === id).map((a) => a.alias);
</script>

<header class="screen-header">
  <h1>Models</h1>
  <span class="mono small muted">{models ? `${models.length} models from ${providers.length} providers` : "asking Pi…"}</span>
</header>

<div class="screen-body">
  {#if error}
    <p class="error" role="alert">{error}</p>
  {:else if models?.length === 0}
    <p class="empty">Pi has no models: the control plane passes no provider key. Name the key's variable in provider_env in its config.</p>
  {/if}
  {#each providers as provider (provider)}
    <section class="panel">
      <div class="panel-head"><h2 class="mono">{provider}</h2></div>
      <div class="table-wrap">
        <table>
          <tbody>
            {#each (models ?? []).filter((m) => m.provider === provider) as m (m.id)}
              {@const on = users(provider, m.id)}
              <tr>
                <td class="mono">{m.id}</td>
                <td class="muted">{modelLabel(m)}</td>
                <td class="mono small">{#each on as a, i (a)}{#if i > 0}, {/if}<a class="agent" href="/agents/{a}" style="--hue: {agents.find((x) => x.alias === a)?.hue ?? 28}">{a}</a>{/each}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    </section>
  {/each}
</div>
