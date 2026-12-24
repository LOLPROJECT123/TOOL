# Accessibility Helpers & i18n Guide

This guide documents the shared accessibility helpers, localization catalogs, and RTL foundation in `web/src/i18n/`.

> **Current status:** No screen is translated yet and no language switcher is mounted yet. `LocaleProvider` defaults to English (`'en'`) unless an explicit `initialLocale` prop or a saved choice in `localStorage` is present.

## Supported Locales

| Code | Language | Direction |
| ---- | -------- | --------- |
| `en` | English (default) | `ltr` |
| `es` | Español | `ltr` |
| `fr` | Français | `ltr` |
| `ar` | العربية | `rtl` |

Only the selected locale tag is persisted to `localStorage` under `harness.ui.locale.v1` (wrapped in `try/catch`).

## Adopting `useI18n()`

Wrap the app root once with `LocaleProvider` and import `a11y.css`:

```tsx
import { LocaleProvider } from './i18n/index.ts';
import { AnnouncerProvider, SkipLink } from './i18n/a11y.tsx';
import './i18n/a11y.css';

export function Root() {
  return (
    <LocaleProvider>
      <AnnouncerProvider>
        <SkipLink href="#main-content" />
        <App />
      </AnnouncerProvider>
    </LocaleProvider>
  );
}
```

Note that `a11y.css` sets global `:focus-visible` outlines and `@media (prefers-reduced-motion: reduce)` rules once imported.

Inside any web or mobile screen:

```tsx
import { useI18n } from '../i18n/index.ts';

function UsageSummary({ count, amount }: { count?: number; amount?: number }) {
  const { t, dir, formatCurrency, formatRelativeMinutes } = useI18n();

  return (
    <section dir={dir} aria-label={t('usage.label.usage')}>
      <p>{formatCurrency(amount, 'USD')}</p>
      <p>{formatRelativeMinutes(-5)}</p>
    </section>
  );
}
```

### Key Rules

- **Default to English**: `LocaleProvider` uses `getStoredOrDefaultLocale()` and does **not** auto-switch to `navigator.languages` while screens are still in English. `resolveLocale(preferred, navigator.languages)` is kept as a pure helper for when screens are translated.
- **No raw HTML in translations**: `translate()` performs plain-text `{{param}}` interpolation only.
- **Honest unknown values**: `formatCount`, `formatItemCount`, `formatCurrency`, `formatShortDate`, and `formatRelativeMinutes` never throw and return the localized `Unknown` string (`error.unknown`) for `NaN`, non-finite numbers, or invalid dates—never `0` or `NaN`.
- **Small positive costs**: `formatCurrency` never rounds `0 < amount < 0.01` down to `$0.00`; it returns localized `"less than <formatted 0.01>"` using `Intl.NumberFormat` (or exact precision when the caller sets `maximumFractionDigits > 2`). Unknown currency codes are appended visibly instead of silently dropped.
- **BCP-47 tags preserved**: `LocaleProvider` tracks both `locale` (`'en' | 'es' | 'fr' | 'ar'`) and `numberLocale` (via `resolveNumberLocaleTag(locale, navigator.languages)`), passing the full BCP-47 tag (e.g. `es-MX`) into `Intl.*` formatters.
- **Date-only strings**: `formatShortDate` parses `"YYYY-MM-DD"` in local calendar time (not UTC midnight) and includes the year when it differs from the current calendar year.
- **Key parity**: Every new key added to `web/src/i18n/locales/en.ts` must also be added to `es.ts`, `fr.ts`, and `ar.ts`. TypeScript enforces this and `node --test src/i18n/i18n.test.mjs` verifies no missing or empty strings.

## Accessibility Helpers (`web/src/i18n/a11y.tsx`)

### `SkipLink`
Renders a keyboard-focusable link targeting `#main-content` (hidden visually until focused, minimum 44x44px hit target). The host page must add `id="main-content"` to its primary `<main>` element when mounting `SkipLink`.

In `a11y.css`, `.skip-link` uses `var(--accent)` (with `#1a73e8` only as the light-mode fallback and `#8ab4f8` as the `[data-theme='dark']` fallback) with `#ffffff` / `#131314` text.

### `AnnouncerProvider`, `useAnnouncer()`, and `LiveRegion`
Use `announce(message, { politeness: 'polite' | 'assertive' })` for async state changes (such as switching locale, saving settings, or connection errors). Exact consecutive duplicates within `1200ms` are suppressed; distinct messages arriving within `250ms` are FIFO-queued and drained sequentially so none are dropped.

### `useFocusTrap(containerRef, active, onEscape)`
Use inside modals, bottom sheets, drawers, and popovers:

```tsx
const sheetRef = useRef<HTMLDivElement>(null);
useFocusTrap(sheetRef, isOpen, onClose);
```

- Moves focus into the container when `active` becomes `true`.
- Filters out hidden/invisible focusable elements (`hidden`, `disabled`, `aria-hidden="true"` ancestors, `display: none`, `visibility: hidden`, or zero client rects).
- Maintains a stack of active traps so pressing `Escape` only invokes `onEscape` for the topmost active panel.
- Cycles `Tab` and `Shift+Tab` inside visible focusable descendants.
- Restores focus to the triggering element on close.

### `rovingTabIndexKeyDown(event, currentIndex, count, orientation, dir)`
Use for tabs, segmented controls, and toolbars. Supports `ArrowLeft`, `ArrowRight`, `ArrowUp`, `ArrowDown`, `Home`, and `End`. In `dir === 'rtl'`, `ArrowRight` moves backward and `ArrowLeft` moves forward.

### `LocaleSwitcher` (`web/src/i18n/LocaleSwitcher.tsx`)
Ready-to-mount, `>=44px` language picker supporting `en` (English), `es` (Español), `fr` (Français), and `ar` (العربية — RTL). Not mounted in the app yet.

- Displays native endonyms with `lang` and `dir` attributes on each option.
- Uses RTL-aware arrow-key navigation via `rovingTabIndexKeyDown` (`orientation: 'both'`, supporting Left/Right/Up/Down).
- Announces language switches politely in the **newly selected** locale via `useAnnouncer()`.
- Wraps cleanly at 320px viewport width and 200% text zoom using `.locale-switcher` styles in `a11y.css`.

### `a11yAudit` Helpers (`web/src/i18n/a11yAudit.ts`)
Pure, zero-DOM-dependency check functions (re-exported from `web/src/i18n/index.ts`):

- `contrastRatio(hexFg, hexBg)`: Computes WCAG 2.x luminance contrast ratio for 3- or 6-digit hex colors (returns `null` on invalid input).
- `meetsWcagAA(hexFg, hexBg, largeText?)`: Checks `>= 4.5:1` for normal text or `>= 3.0:1` for large text/UI components.
- `checkHeadingOrder(levels)`: Reports skipped heading levels (such as `h1 -> h3`) or invalid levels outside `1..6`.
- `meetsTouchTarget(widthPx, heightPx)`: Verifies both dimensions are `>= 44px`.
- `hasAccessibleName({ text, ariaLabel, ariaLabelledBy })`: Checks that an interactive control exposes a non-empty accessible name.

## RTL Layout Rules

- `LocaleProvider` automatically sets `document.documentElement.lang` and `document.documentElement.dir`.
- Prefer CSS logical properties in new styles:
  - `margin-inline-start` / `margin-inline-end` instead of `margin-left` / `margin-right`
  - `padding-inline` / `padding-block` instead of `padding-left`/`right` and `padding-top`/`bottom`
  - `inset-inline-start` / `inset-inline-end` instead of `left` / `right`
  - `border-inline-start` / `border-inline-end` instead of `border-left` / `border-right`
  - `text-align: start` / `end` instead of `left` / `right`
- Mirror directional icons (chevrons, back/next arrows) when `[dir="rtl"]`.
- Verify Arabic (`ar`) screens visually to ensure controls, focus order, and arrow-key navigation match reading direction.

## Rule References & Checklist

- [ ] **320px viewport (WCAG 1.4.10 Reflow)**: No horizontal scrolling on core screens at 320px width; toolbars and chips wrap or scroll inside labeled containers.
- [ ] **200% zoom (WCAG 1.4.4 Resize Text)**: Text remains readable without clipping, overlapping badges, or disappearing controls.
- [ ] **Touch targets**: `44px` is WCAG 2.5.5 (AAA) Target Size (Enhanced); WCAG 2.5.8 (AA) Target Size (Minimum) requires `24px`. Apply `.touch-target` or `.touch-target-block` for `44x44px` mobile hit areas.
- [ ] **Keyboard focus (WCAG 2.4.7 Focus Visible)**: Visible focus ring (`:focus-visible`) on every interactive control; focus order follows visual order; dialogs trap and restore focus. (Note: WCAG 2.4.11 is *Focus Not Obscured*, not focus rings.)
- [ ] **Reduced motion & contrast**: Respects `@media (prefers-reduced-motion: reduce)` and `@media (prefers-contrast: more)`.
