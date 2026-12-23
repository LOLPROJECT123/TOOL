# Accessibility (WCAG 2.2 AA) & i18n Guide

This guide documents the shared accessibility, localization, and RTL foundation in `web/src/i18n/`.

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

Inside any web or mobile screen:

```tsx
import { useI18n } from '../i18n/index.ts';

function UsageSummary({ count, amount }: { count?: number; amount?: number }) {
  const { t, dir, formatCount, formatCurrency, formatRelativeMinutes } = useI18n();

  return (
    <section dir={dir} aria-label={t('usage.label.usage')}>
      <p>{t('common.itemCount', { count: formatCount(count) })}</p>
      <p>{formatCurrency(amount, 'USD')}</p>
      <p>{formatRelativeMinutes(-5)}</p>
    </section>
  );
}
```

### Key Rules

- **No raw HTML in translations**: `translate()` performs plain-text `{{param}}` interpolation only.
- **Honest unknown values**: `formatCount`, `formatCurrency`, `formatShortDate`, and `formatRelativeMinutes` never throw and return the localized `Unknown` string (`error.unknown`) for `NaN`, non-finite numbers, or invalid dates—never `0` or `NaN`.
- **Key parity**: Every new key added to `web/src/i18n/locales/en.ts` must also be added to `es.ts`, `fr.ts`, and `ar.ts`. TypeScript enforces this and `node --test src/i18n/i18n.test.mjs` verifies no missing or empty strings.
- **BCP-47 resolution**: `resolveLocale(preferred, navigator.languages)` matches regional tags such as `es-MX -> es` and `ar-SA -> ar`, falling back to `en`.

## Accessibility Utilities (`web/src/i18n/a11y.tsx`)

### `SkipLink`
Renders a keyboard-focusable link targeting `#main-content` (hidden visually until focused, minimum 44x44px hit target). Make sure your primary `<main>` element has `id="main-content"`.

### `AnnouncerProvider`, `useAnnouncer()`, and `LiveRegion`
Use `announce(message, { politeness: 'polite' | 'assertive' })` for async state changes (such as switching locale, saving settings, or connection errors). Identical consecutive messages within 1200ms and bursts faster than 250ms are suppressed so timers do not spam screen readers.

### `useFocusTrap(containerRef, active, onEscape)`
Use inside modals, bottom sheets, drawers, and popovers:

```tsx
const sheetRef = useRef<HTMLDivElement>(null);
useFocusTrap(sheetRef, isOpen, onClose);
```

- Moves focus into the container when `active` becomes `true`.
- Cycles `Tab` and `Shift+Tab` inside focusable descendants.
- Calls `onEscape` when `Escape` is pressed.
- Restores focus to the triggering element on close.

### `rovingTabIndexKeyDown(event, currentIndex, count, orientation, dir)`
Use for tabs, segmented controls, and toolbars. Supports `ArrowLeft`, `ArrowRight`, `ArrowUp`, `ArrowDown`, `Home`, and `End`. In `dir === 'rtl'`, `ArrowRight` moves backward and `ArrowLeft` moves forward.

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

## 320px / 200% Zoom / 44px Touch-Target Checklist

- [ ] **320px viewport (WCAG 1.4.10 Reflow)**: No horizontal scrolling on core screens at 320px width; toolbars and chips wrap or scroll inside labeled containers.
- [ ] **200% zoom (WCAG 1.4.4 Resize Text)**: Text remains readable without clipping, overlapping badges, or disappearing controls.
- [ ] **44px touch target (WCAG 2.5.8 / mobile)**: Buttons, tab items, icon actions, and sheet close controls meet `2.75rem x 2.75rem` (apply `.touch-target` or `.touch-target-block`).
- [ ] **Keyboard focus**: Visible focus ring (`:focus-visible`) on every interactive control; focus order follows visual order; dialogs trap and restore focus.
- [ ] **Reduced motion & contrast**: Respects `@media (prefers-reduced-motion: reduce)` and `@media (prefers-contrast: more)`.
