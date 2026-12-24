# UI & Screenshot QA Checklist

Release verification checklist for the **Desktop** and **Mobile** web layouts.
Baseline: `main` (`2091862`).

Items marked **Once merged** or **Once wired** track pending PRs or unmounted components and are not expected to be active on `main` yet.

---

## Before you start

1. Install dependencies and build the web UI from `web/`:
   ```bash
   cd web
   npm ci
   npm run build
   ```
   (On Windows PowerShell, use `npm.cmd ci` and `npm.cmd run build` if script execution policies block `npm`.)
2. Start the gateway (`harnessd`), then open the sign-in link it prints in your browser.
3. **Open the phone layout on a computer:** open browser DevTools device mode, select an Android phone preset (e.g., Pixel 7 / `390×844` or `320×568`), and **reload the page**. The `"Phone layout"` button only appears after you have previously left the phone layout via `"Open the full layout"`.
4. **200% text zoom:** set browser zoom to `200%` (or font scaling to `200%` in device/OS accessibility settings) and reload at `320×568`.
5. **Environment lock (`HARNESS_LOCAL_ONLY=1`):** stop the gateway, start it with `HARNESS_LOCAL_ONLY=1` in the environment, then reload the page. In **Settings**, the badge should say `On` with `"Locked on by HARNESS_LOCAL_ONLY."` below it.
6. **403 paired-phone refusal:** covered by automated tests only unless you pair a phone token with restricted scopes and open the UI with that token.

---

## How to run automated UI tests

Requires **Node 22+** (uses Node's native test runner and native TypeScript stripping for `.test.mjs` suites).
`.github/workflows/ci.yml` runs `npm test` (all `src/**/*.test.mjs` files) automatically on Node 22 in both the `test` and `test-macos` jobs.

### Windows (PowerShell 5.1)

```powershell
cd web
npm.cmd test
```

Run only the mobile UI regression suite:

```powershell
cd web
node --test src/mobile/shell/ui_regression.test.mjs
```

Lint and build:

```powershell
cd web
npx.cmd oxlint src/mobile/shell/ui_regression.test.mjs
npm.cmd run build
```

### macOS / Linux

```bash
cd web
npm test
node --test src/mobile/shell/ui_regression.test.mjs
npx oxlint src/mobile/shell/ui_regression.test.mjs
npm run build
```

---

## Required screenshot capture matrix

Capture screenshots for each state below and verify there is no clipping, horizontal scroll, unreadable contrast, or overlapping fixed bars.

| Check | Capture / Setting | Desktop (`1280×800`) | Mobile (`390×844`) | Narrow / Large Text (`320×568`, 200% text) |
| --- | --- | :---: | :---: | :---: |
| Light theme | Home Chat + More/Sidebar | [ ] | [ ] | [ ] |
| Dark theme | Home Chat + More/Sidebar | [ ] | [ ] | [ ] |
| Keyboard-only nav | Tab focus ring visible on header, composer, buttons, sheets | [ ] | [ ] | [ ] |
| Reduced motion | `prefers-reduced-motion: reduce` disables transitions/animations | not applicable yet | [ ] | [ ] |
| Offline banner | Stop gateway; confirm `"Can't reach Harness."` and auto-retry | not applicable yet | [ ] | [ ] |
| 403 refusal | Paired-phone / restricted token returns `"This device may not do this."` *(automated tests only unless using a paired phone token)* | not applicable yet | [ ] | [ ] |
| Local Only unlocked | Privacy chip shows Local Only toggleable; owner can change level | [ ] | [ ] | [ ] |
| Local Only locked (`env`) | Start gateway with `HARNESS_LOCAL_ONLY=1`; badge says `On` with `"Locked on by HARNESS_LOCAL_ONLY."` below it | [ ] | [ ] | [ ] |

Touch targets on mobile layouts must be at least **44 × 44 px**, and no screen should require horizontal scrolling at `320 px` width.

---

## Per-screen verification (merged on `main`)

### 1. Home Chat + Queue + `/btw`
- [ ] New chat starts on a local model with **Local Only** privacy (or built-in fallback note if gateway skipped found models).
- [ ] Sending a message shows it in the thread; **Stop** replaces **Send** in the same slot with the 0.5 s accidental-tap guard.
- [ ] Sending while a reply is streaming queues the message without duplicating it.
- [ ] `/btw` opens a side question without interrupting the main reply thread.
- [ ] Connection drop during send restores words to the box and removes whole words only if they later turn out to have arrived.
- [ ] Short-height layout (landscape phone / keyboard up / 200% text) collapses model & privacy chips into a compact button beside the box and keeps the message box usable.
- [ ] Local Only lock is re-checked on focus, before send, and before queue.

### 2. Temporary Chat (`temp-chat`)
- [ ] Accessible from the **More** tile grid (`Temporary chat`).
- [ ] Messages work inside the temporary view and clearly state they are not saved.
- [ ] Reloading the page or navigating back and reopening clears the temporary conversation completely (ephemeral).
- [ ] No chat text or titles from temporary chat are written to `localStorage`.

### 3. Agent tab (`agent`)
- [ ] Accessible from the **Agent** bottom tab and the Task switch on Home.
- [ ] Long-pressing the **Agent** tab opens Recent items (and reports honestly if they cannot be read).
- [ ] Shows owner tasks and visible agent runs; unreadable counts display as unknown rather than `0`.
- [ ] Background command sheet allows stopping only while `running`, and reports already-finished jobs honestly.
- [ ] Idle placeholder verifier/coordinator agents stay hidden until active.

### 4. Images (Patterns) & Library (`images`, `library`)
- [ ] **Images** tab loads and long-press opens Recent images (or honest error if unreadable).
- [ ] Images screen shows prompt/pattern preview without breaking at `320 px`.
- [ ] **Library** tile opens from **More**, works as a search over your items (not a list of saved items), and handles empty/error states clearly.

### 5. Projects & Artifacts (`projects`, `artifacts`)
- [ ] **Projects** tile opens from **More**; supports `All`, `Waiting`, and `Pinned` filters.
- [ ] Unreadable inbox waiting count stays unknown (never faked as `0`).
- [ ] **Artifacts** tile opens from **More**; starter templates (**Doc Brief**, **Slide Deck**, **Feature Spec**, etc.) scaffold v1 locally.
- [ ] Unsaved artifact draft triggers a warning on `beforeunload` (closing/refreshing tab); the leave warning stays after saving, until the current version is exported.
- [ ] Saving a new version keeps prior versions and allows restoring an earlier version.

### 6. Plugins & Skill Packs (`plugins`)
- [ ] **Plugins** tile opens from **More**.
- [ ] Lists **Agent descriptions**, skill packs, adapters, and MCP tools; unreadable token estimates remain unknown (never `0`).
- [ ] Blocked or unreadable skill pack versions cannot be approved.
- [ ] Import form resets `own_work` confirmation whenever repo, commit, or path changes.

### 7. Settings (`settings`)
- [ ] **Settings** tile opens from **More**.
- [ ] Local Only lock state shows `On` with `"Locked on by HARNESS_LOCAL_ONLY."` below it when locked by the environment; otherwise `On`, `Off`, or `Unknown` (never silently `Off` on failure).
- [ ] Budget/spend and principal lists use plain wording and never turn unreadable numbers into `0`.
- [ ] `"Open the full layout"` in **More** switches to desktop layout; `"Phone layout"` switches back (only shown after leaving phone layout).

### 8. OS Integration Plan & Watch Later (`os-integration`)
- [ ] **Device & OS** tile opens from **More**.
- [ ] Clearly labels OS entry points as **plan only / not wired** matching `mobile-shell/manifest.json`.
- [ ] No auth tokens appear in `harness://intent/` URIs.
- [ ] Watch Later strips secret query parameters and keeps text share snippets safely wrapped as untrusted input.

### 9. Voice (`web/src/mobile/voice`)
- [ ] Merged on `main` (`2091862`).
- [ ] Voice view loads cleanly without horizontal scroll at `320 px` and respects light/dark theme contrast.
- [ ] Phone mic recording isn't built yet; UI states this honestly rather than faking a recording state.
- [ ] Error and denied/unavailable states use plain language.

---

## Once wired (not yet reachable on `main`)

These components exist on `main`, but nothing opens them yet. Run these checks once wired into the app shell.

### Onboarding, Empty & Error States (`src/components/onboarding`)
- [ ] First-run readiness check starts as `Checking` (never `Off`/`False`).
- [ ] Empty states display plain-language copy with no developer jargon.
- [ ] Error states distinguish 403 (`"This device may not do this."`), 401 (`"Not signed in."`), offline (`"Can't reach Harness."`), timeout, and 5xx.
- [ ] Storage failures (blocked `localStorage`) degrade gracefully without crashing the shell.

---

## Pending PRs — Once merged

These rows are placeholders for PRs not yet merged on `main` (`2091862`). Run them after each PR lands.

| PR | Feature / Screen | Status | QA Check (Once merged) |
| --- | --- | --- | --- |
| #158 | Scheduled tasks | Once merged | [ ] Create, pause, edit, and run-history states on desktop + mobile; empty & error states. |
| #161 | Meter UI (composer) | Once merged | [ ] Usage/context meter displays honestly beside composer; unknown stays unknown (never `0`). |
| #165 | Mobile Code tab | Once merged | [ ] Code diff/file viewer fits `320 px`, respects theme contrast, and handles 403 safely. |
| #173 | Desktop/Mobile Parity Hub | Once merged | [ ] Parity hub lists feature availability accurately across desktop and phone layouts. |
| #174 | Web/Mobile A11y & i18n | Once merged | [ ] Screen reader labels, focus traps in sheets, RTL/long-string wrapping, and 200% zoom pass. |
| #178 | Quote + Side Question | Once merged | [ ] Selecting message text offers Quote / Side Question cleanly on desktop and touch devices. |

---

## Sign-off

- **Build / Commit:** `_______________`
- **Tester:** `_______________`
- **Date:** `_______________`
- **Automated tests passing:** [ ] Yes [ ] No
- **Screenshots archived:** [ ] Yes [ ] No
- **Notes / Issues filed:**
