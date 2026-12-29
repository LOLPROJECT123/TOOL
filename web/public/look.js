// A chosen dark look, before anything is painted. The key is THEME_KEY in src/theme.ts.
// The phone layout has a look of its own.
try {
  if (localStorage.getItem('harness-layout') !== 'mobile' && localStorage.getItem('harness-theme') === 'dark') document.documentElement.setAttribute('data-theme', 'dark');
} catch {
  /* storage refused: light */
}
