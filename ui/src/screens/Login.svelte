<!-- The credential is exchanged for a session cookie and forgotten (D103). The look is
     the site's (docs/ui.md): a digital portrait in the dark theme, a film photo with
     grain in the light one. -->
<script lang="ts">
  import { ApiError } from "../lib/api";
  import { navigate, route } from "../lib/router.svelte";
  import { login } from "../lib/session.svelte";
  import { applyTheme, shownTheme } from "../lib/theme";

  let credential = $state("");
  let shown = $state(false);
  let error = $state<string | null>(null);
  let busy = $state(false);
  let theme = $state(shownTheme());

  /** The other theme, kept as the choice Settings shows. */
  function switchTheme() {
    theme = theme === "dark" ? "light" : "dark";
    applyTheme(theme);
  }

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    busy = true;
    error = null;
    try {
      await login(credential.trim());
      credential = "";
      const next = route.query.get("next");
      navigate(next?.startsWith("/") && !next.startsWith("//") ? next : "/", true);
    } catch (e) {
      error = e instanceof ApiError && e.status === 401 ? "This credential is not valid." : "Could not log in.";
    } finally {
      busy = false;
    }
  }
</script>

<div class="page">
  <div class="art" aria-hidden="true"></div>
  <div class="grain" aria-hidden="true"></div>

  <div class="frame">
    <header>
      <img src="/logo.png" alt="" width="24" height="24" />
      <span class="name">sona</span>
      <button
        type="button"
        class="theme"
        aria-label={theme === "dark" ? "Light theme" : "Dark theme"}
        title={theme === "dark" ? "Light theme" : "Dark theme"}
        onclick={switchTheme}
      >
        <svg aria-hidden="true" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round">
          {#if theme === "dark"}
            <circle cx="12" cy="12" r="4" />
            <path d="M12 2v2M12 20v2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M2 12h2M20 12h2M4.9 19.1l1.4-1.4M17.7 6.3l1.4-1.4" />
          {:else}
            <path d="M20 14.5A8 8 0 1 1 9.5 4a6.5 6.5 0 0 0 10.5 10.5z" />
          {/if}
        </svg>
      </button>
    </header>

    <main>
      <form onsubmit={submit}>
        <div class="title">
          <span class="eyebrow">Agent control plane</span>
          <h1>Log in</h1>
        </div>

        <label>
          Operator credential
          <span class="field">
            <input
              type={shown ? "text" : "password"}
              name="credential"
              autocomplete="current-password"
              spellcheck="false"
              placeholder="sona_plane_op_…"
              bind:value={credential}
              required
            />
            <button
              type="button"
              class="eye"
              aria-label={shown ? "Hide credential" : "Show credential"}
              aria-pressed={shown}
              onclick={() => (shown = !shown)}
            >
              <svg aria-hidden="true" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round">
                <path d="M2 12s3.6-7 10-7 10 7 10 7-3.6 7-10 7S2 12 2 12z" />
                <circle cx="12" cy="12" r="3" />
                {#if shown}<path d="M4 4l16 16" />{/if}
              </svg>
            </button>
          </span>
        </label>

        {#if error}<p class="error" role="alert">{error}</p>{/if}

        <button class="primary go" disabled={busy || !credential.trim()}>
          Log in
          <svg aria-hidden="true" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
            <path d="M5 12h14" />
            <path d="M13 6l6 6-6 6" />
          </svg>
        </button>
        <p class="hint"><code>control-plane init</code> printed it once.</p>
      </form>
    </main>
  </div>
</div>

<style>
  .page {
    position: relative;
    min-height: 100vh;
    min-height: 100dvh;
    overflow: hidden;
    background: var(--bg);
  }

  /* Dark: the portrait fills the page and fades into the ground behind the form. */
  .art {
    position: absolute;
    inset: 0;
    background-image:
      radial-gradient(ellipse 60% 85% at 70% 45%, rgba(5, 4, 3, 0) 0%, rgba(5, 4, 3, 0.6) 72%, var(--bg) 100%),
      linear-gradient(90deg, var(--bg) 0%, var(--bg) 30%, rgba(5, 4, 3, 0) 62%),
      url("/login/digital.jpg");
    background-size: cover;
    background-position: center, center, 70% 40%;
  }
  .grain {
    display: none;
  }

  /* Light: the photo takes the right part, grain over the whole page. */
  :global([data-theme="light"]) .art {
    left: auto;
    width: 44%;
    background-image: url("/login/film.jpg");
    background-position: 38% 36%;
  }
  :global([data-theme="light"]) .grain {
    display: block;
    position: absolute;
    inset: 0;
    pointer-events: none;
    background: url("/login/grain.png") 0 0 / 200px 200px;
    mix-blend-mode: overlay;
  }

  .frame {
    position: relative;
    min-height: 100vh;
    min-height: 100dvh;
    max-width: 1240px;
    margin: 0 auto;
    padding: 0 clamp(24px, 5vw, 48px);
    display: flex;
    flex-direction: column;
  }
  header {
    padding: 28px 0;
    display: flex;
    align-items: center;
    gap: 12px;
  }
  .theme {
    margin-left: auto;
    width: 40px;
    height: 40px;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 0;
    border: 1px solid var(--line);
    border-radius: 4px;
    background: color-mix(in srgb, var(--surface) 72%, transparent);
    backdrop-filter: blur(8px);
    color: var(--muted);
    cursor: pointer;
  }
  .theme:hover {
    color: var(--text);
    border-color: var(--line-strong);
  }
  .name {
    font-size: 18px;
    font-weight: 600;
    letter-spacing: 0.01em;
  }
  main {
    flex: 1;
    display: flex;
    align-items: center;
    padding: 40px 0 112px;
  }

  form {
    width: 100%;
    max-width: 400px;
    padding: 36px;
    display: flex;
    flex-direction: column;
    gap: 24px;
    background: rgba(14, 10, 7, 0.55);
    border: 1px solid rgba(239, 230, 220, 0.1);
    -webkit-backdrop-filter: blur(14px);
    backdrop-filter: blur(14px);
  }
  :global([data-theme="light"]) form {
    padding: 0;
    background: none;
    border: 0;
    -webkit-backdrop-filter: none;
    backdrop-filter: none;
  }

  .title {
    display: flex;
    flex-direction: column;
    gap: 8px;
    padding-bottom: 4px;
  }
  .eyebrow {
    font-family: var(--mono);
    font-size: 11px;
    letter-spacing: 0.24em;
    text-transform: uppercase;
    color: var(--muted);
  }
  h1 {
    margin: 0;
    font-size: 30px;
    font-weight: 400;
    line-height: 1.15;
    letter-spacing: -0.015em;
  }

  label {
    display: flex;
    flex-direction: column;
    gap: 8px;
    font-size: 13px;
    font-weight: 500;
  }
  .field {
    position: relative;
  }
  .field input {
    height: 46px;
    padding: 0 46px 0 14px;
    font-size: 14px;
    font-weight: 400;
    background: rgba(5, 4, 3, 0.6);
    border-color: rgba(239, 230, 220, 0.18);
    transition:
      border-color 0.15s ease,
      box-shadow 0.15s ease;
  }
  :global([data-theme="light"]) .field input {
    background: var(--surface);
    border-color: var(--line-strong);
  }
  .field input:focus {
    border-color: var(--accent);
    box-shadow: 0 0 0 3px rgba(247, 135, 27, 0.18);
  }
  .eye {
    position: absolute;
    top: 1px;
    right: 1px;
    width: 44px;
    height: 44px;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 0;
    border: 0;
    border-radius: 4px;
    background: none;
    color: var(--muted);
    cursor: pointer;
  }
  .eye:hover {
    color: var(--accent-text);
  }

  .error {
    margin: 0;
    color: var(--danger);
  }

  .go {
    margin-top: 4px;
    height: 46px;
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 10px;
    font-size: 14px;
    letter-spacing: 0.01em;
    box-shadow:
      inset 0 1px 0 rgba(255, 255, 255, 0.28),
      0 12px 28px -12px rgba(247, 135, 27, 0.7);
    transition:
      background 0.15s ease,
      transform 0.05s ease;
  }
  .go:not(:disabled):hover {
    background: #ff9433;
  }
  .go:not(:disabled):active {
    transform: translateY(1px);
  }

  .hint {
    margin: -8px 0 0;
    font-size: 12px;
    color: var(--muted);
  }
  code {
    font-family: var(--mono);
  }

  /* Phone: the photo becomes a band above the form; the portrait stays behind it. */
  @media (max-width: 720px) {
    main {
      align-items: flex-start;
      padding: 24px 0 64px;
    }
    form {
      padding: 28px 24px;
    }
    /* The form sits on top: the portrait fades in below it, not from the side. */
    .art {
      background-image:
        linear-gradient(180deg, var(--bg) 0%, rgba(5, 4, 3, 0.7) 40%, rgba(5, 4, 3, 0) 75%),
        url("/login/digital.jpg");
      background-position: center, 64% 50%;
    }
    :global([data-theme="light"]) .art {
      width: 100%;
      height: 220px;
      bottom: auto;
    }
    :global([data-theme="light"]) .frame {
      padding-top: 220px;
    }
    :global([data-theme="light"]) header {
      padding-top: 24px;
    }
  }
</style>
