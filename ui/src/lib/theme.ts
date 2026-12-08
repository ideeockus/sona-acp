export type ThemeChoice = "dark" | "light" | "system";

const media = matchMedia("(prefers-color-scheme: light)");

export function themeChoice(): ThemeChoice {
  try {
    const stored = localStorage.getItem("theme");
    if (stored === "dark" || stored === "light") return stored;
  } catch {}
  // Nothing chosen yet: the device's own setting (docs/ui.md).
  return "system";
}

export function applyTheme(choice: ThemeChoice) {
  try {
    localStorage.setItem("theme", choice);
  } catch {}
  const light = choice === "light" || (choice === "system" && media.matches);
  document.documentElement.dataset.theme = light ? "light" : "dark";
}

/** The theme on screen now, whatever chose it. */
export function shownTheme(): "dark" | "light" {
  return document.documentElement.dataset.theme === "light" ? "light" : "dark";
}

media.addEventListener("change", () => applyTheme(themeChoice()));
