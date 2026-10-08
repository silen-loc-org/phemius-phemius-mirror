(() => {
  const storageKey = "phemius-theme";
  const lightTheme = "eink-light";
  const darkTheme = "eink-dark";
  const root = document.documentElement;

  let theme = lightTheme;
  try {
    const savedTheme = window.localStorage.getItem(storageKey);
    if (savedTheme === lightTheme || savedTheme === darkTheme) theme = savedTheme;
  } catch {
    // Use the default theme when storage is unavailable.
  }
  root.dataset.theme = theme;

  document.addEventListener("DOMContentLoaded", () => {
    const toggle = document.querySelector("[data-theme-toggle]");
    if (!toggle) return;

    const updateToggle = () => {
      const isDark = theme === darkTheme;
      const action = isDark ? "light" : "dark";
      toggle.setAttribute("aria-label", `Switch to ${action} mode`);
      toggle.setAttribute("title", `Switch to ${action} mode`);
      toggle.setAttribute("aria-pressed", String(isDark));
      toggle.querySelector(".theme-toggle-label").textContent = isDark ? "Light" : "Dark";
      toggle.querySelector('[data-theme-icon="sun"]').hidden = !isDark;
      toggle.querySelector('[data-theme-icon="moon"]').hidden = isDark;
    };

    toggle.addEventListener("click", () => {
      theme = theme === darkTheme ? lightTheme : darkTheme;
      root.dataset.theme = theme;
      try {
        window.localStorage.setItem(storageKey, theme);
      } catch {
        // Keep the selected theme for this page when storage is unavailable.
      }
      updateToggle();
    });

    updateToggle();
  }, { once: true });
})();
