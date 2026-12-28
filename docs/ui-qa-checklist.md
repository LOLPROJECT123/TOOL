# UI & Screenshot QA Checklist

Release verification checklist for the **Desktop** and **Mobile** web layouts.
Baseline: `main` (`7845d78`).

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
| Local Only locked (`env`) | Start gateway with `HARNESS_LOCAL_ONLY=1`; **Mobile Settings** badge says `On` with `"Locked on by HARNESS_LOCAL_ONLY."` below it; **Desktop** shows `"Local Only is locked by HARNESS_LOCAL_ONLY where the gateway was started. Remove it there and restart TOOL to change this."` | [ ] | [ ] | [ ] |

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
- [ ] With a request waiting, the **More** tab and the **Projects** tile carry its number, the same as Home says, and nothing moves when it appears; with the inbox unreadable they show `?`.
- [ ] **Artifacts** tile opens from **More**; starter templates (**Doc Brief**, **Slide Deck**, **Feature Spec**, etc.) make version 1, saved by TOOL.
- [ ] Unsaved words trigger a warning on `beforeunload` (closing/refreshing tab); once TOOL confirmed the save there is no warning.
- [ ] After the session expires, documents are gone from the page and unsaved words are not shown; after signing in from another tab they are there again.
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
- [ ] Voice view loads cleanly without horizontal scroll at `320 px` and respects light/dark theme contrast.
- [ ] Record asks for the microphone only after the press, shows the time with Stop and Discard, and says plainly when it can't record.
- [ ] Error and denied/unavailable states use plain language.

### 10. Code (`code`)
- [ ] **Code** tile opens from the **More** tile grid (`web/src/mobile/code/entry.tsx`, `place = 'tile'`).
- [ ] Three segmented views (**Worktrees**, **Changes**, **Reviews**) wrap cleanly at `320 px` / `390 px` and `200%` text zoom with no horizontal page scroll.
- [ ] **Worktrees:** managed worktrees (directly under `<mainPath>/.harness-worktrees/<task_id>`) show **View diff** and **Delete**; agent-leased `agent-` copies hide **Delete**.
- [ ] Uncounted or unreadable `dirty_files` show `"Not counted"` / `"Changes unreadable"` instead of `"Clean"`.
- [ ] **Diff sheet:** paginates at `400` lines with **Show more**, offers **Copy diff**, lists untracked/new files as `"New file, contents not shown"`, reveals hidden/control/bidi characters as `⟨U+XXXX⟩`, and scrolls horizontally inside the diff box without overflowing the screen.
- [ ] **Create & Delete sheets:** validates task id (`<= 64` chars) and base branch ref; delete warns about uncommitted changes and shows **Force delete** only when dirty, uncounted, or git reports modified/untracked files (never for locked worktrees).
- [ ] Sticky banner (`.m-code-banner`) scrolls into view on worktree create/delete results; refresh failures keep the last loaded list visible.
- [ ] **Changes** (OpenSpec) and **Reviews** (PR feedback + Checkpoints) handle empty, error, and 403 refusal states in plain language; PR feedback shows the untrusted-content notice.

### 11. Scheduled (`scheduled`)
- [ ] **Scheduled** tile opens from the **More** tile grid (`web/src/mobile/scheduled/entry.tsx`, `place = 'tile'`).
- [ ] Top notice reads: `"TOOL reminds you of these tasks. It never runs them. Reminders show here and in Needs you; no alert is sent. They show while TOOL is running, and late ones after it starts again."` Nothing on the screen says a task will run.
- [ ] Due reminders show with **Put away**; one put away is also gone from **Needs you**. With the reminders unreadable the screen says so, never “Nothing due.”
- [ ] History rows of reminders read “Reminded”; event tasks say when they remind, or that TOOL can't notice their event yet; stored phone and desktop alerts read “not available”; the text of a task is “Note to yourself”.
- [ ] Create, pause, edit, and view the history of saved task entries; empty, loading, error, and 403 refusal states render in plain language.
- [ ] Form validation handles one-time, recurring (hourly / daily / weekly / 5-part cron), and event triggers cleanly without horizontal scroll at `320 px` or `200%` text zoom.

### 12. Composer Usage Meter (`web/src/components/usage-meter`)
- [ ] Mounted in the phone layout composer (`web/src/mobile/home/Composer.tsx`, rendering `UsageMeterStrip` above the message box).
- [ ] Displays compact context ring and pills; opens the details sheet (`mode='sheet'` on mobile, `mode='popover'` at `>= 768px`).
- [ ] Unknown or unreadable values stay unknown (never `0`), transient refresh errors preserve the last successful answer with a `"stale"` indicator, and `403` hides the meter cleanly.
- [ ] Does not fire requests when sending starts; refreshes when a reply finishes or when returning to a visible tab.
- [ ] *Not wired yet:* the full desktop layout (`web/src/App.tsx`) still uses the existing `.context-meter` bar and does not mount `UsageMeterStrip` yet.

### 13. Context Tuck Chip (`web/src/components/ContextTuckChip.tsx`)
- [ ] Rendered inline in desktop (`web/src/App.tsx`) and mobile (`web/src/mobile/home/Messages.tsx`) chat threads when earlier messages are tucked away by `/compact` or automatic compaction.
- [ ] **Show them** / **Hide them** opens stored originals after hash verification (showing `✓ verified` or `not verified`); **Put back** restores the snapshot without mutating data on error.
- [ ] Displays message range, before/after token counts, bytes kept on this computer, and the **Short version** summary note.
- [ ] *Backend only for settings:* automatic compaction routes live on the gateway (see [auto-compact.md](auto-compact.md)), while dedicated auto-compact settings controls are not wired into the UI yet.

### 14. Core Desktop Shared Panels (`web/src/App.tsx`)
- [ ] `ModelPicker`: opens beside the model list, reflects pin/availability state, and enforces owner/privacy checks.
- [ ] `ChatQueue`: `/queue` shows the waiting-messages panel (including when empty), supporting edit, reorder, remove, **Continue** when paused, and **Send again** for unsure items.
- [ ] `ContextPanel`: opens for the active session without stale data after switching chats.
- [ ] `TracePanel`: opens for the active session and updates cleanly when switching chats.

---

## Once wired (not yet reachable on `main`)

These components exist on `main`, but nothing mounts them in `web/src/App.tsx`, `web/src/main.tsx`, or `web/src/mobile/shell/` yet. Run these checks once wired into the app shell.

### Onboarding, Empty & Error States (`src/components/onboarding`)
- [ ] First-run readiness check starts as `Checking` (never `Off`/`False`).
- [ ] Empty states display plain-language copy with no developer jargon.
- [ ] `parseHealthResult` distinguishes `403` (`"This device may not do this."`), `401` (`"Not signed in to this gateway."`), and `0`/`5xx` unreachable states; `classifyReadinessError` maps `403` (`forbidden`), `0` (`offline`), `408`/`504`/timeout (`timeout`), and `5xx`/malformed/`401` (`unreadable`, `"Could not read this right now."`).
- [ ] Storage failures (blocked `localStorage`) degrade gracefully without crashing the shell.

### Desktop/Mobile Parity Hub (`src/components/desktop-parity`, PR #173)
- [ ] Auto-discovers mobile `entry.tsx` modules filtered by `DESKTOP_ALLOWED_IDS` (`temp-chat`, `images`, `library`, `artifacts`, `scheduled`, `plugins`); non-allowlisted screens (`agent`, `code`, `os-integration`, `voice`, `settings`, `projects`) stay excluded.
- [ ] Any missing canonical slot remains honestly marked `"Not in build"` / `"Not included in this build yet."` (all six allowlisted screens, including `scheduled`, are now on `main`).
- [ ] Filter box, availability summary (`X of Y screens available`), mobile drawer toggle (`Screens`), arrow-key / `Home` / `End` focus navigation (Enter/Space activates), `Recent` items panel (Escape/outside-click close + retry), and per-screen error boundary work as expected.

### Web/Mobile A11y & i18n (`src/i18n`, PR #174)
- [ ] `LocaleProvider` supports `en`, `es`, `fr`, `ar` with BCP-47 tag matching, `dir="ltr"` / `dir="rtl"` synchronization, plain-text `{{param}}` interpolation, and safe `localStorage` fallback (defaults to `en` until user chooses another locale).
- [ ] `SkipLink`, `LiveRegion`, and `AnnouncerProvider` announce polite/assertive updates with dedupe and queuing.
- [ ] `useFocusTrap` traps `Tab`/`Shift+Tab` inside sheets/dialogs, closes only the topmost trap on `Escape`, ignores hidden/inert elements, and restores focus on close; `rovingTabIndexKeyDown` is RTL-aware for horizontal arrows.
- [ ] Pure WCAG 2.2 AA audit helpers in `src/i18n/a11yAudit.ts` verify contrast (`>= 4.5:1` normal, `>= 3.0:1` large), heading order, `44×44 px` touch targets, and accessible names.

### Quote toolbar and chips (`src/components/quote-side`, PR #178)
- [ ] `SelectionToolbar` tracks text selections inside `[data-message-id]` elements, clamps the floating toolbar to the viewport, supports `Ctrl+L` / `Cmd+L` (Quote) and `Ctrl+E` / `Cmd+E` (Side Question) plus `Escape`, and adapts touch/long-press handling on coarse pointers.
- [ ] `QuoteChipsBar` displays attached quotes with editable text (`MAX_QUOTE_CHARS`), `"Edited"` / `"Shortened to fit"` indicators, remove / clear-all controls, and jump-to-source message links.

---

## Ask about this (desktop layout)

`SideQuestionPanel` is mounted in `web/src/App.tsx`. The phone layout does not offer it.
- [ ] "Ask about this" under a reply opens the panel with the marked passage (or the whole reply) as a quote and an empty question; nothing is sent until Ask.
- [ ] A cut passage says how many characters are sent; an edited one is marked "edited".
- [ ] While the model is being checked, the panel says closing means the question is not sent; once sent, that closing does not stop it.
- [ ] Stop ends the question under way, and says when it could not confirm that.
- [ ] A paid model is offered only where paid use is allowed, and is picked for one question.
- [ ] Earlier side questions that cannot be read are said, with "Try again".
- [ ] "Add answer to composer" only fills the message box, and says when the answer was cut at 1500 characters.
- [ ] Close and Escape give the focus back to the button that opened the panel.

---

## Pending PRs — Once merged

None pending at `7845d78`. All previously tracked screen PRs are merged on `main` (see **Per-screen verification** above; unmounted components remain under **Once wired**).

---

## Sign-off

- **Build / Commit:** `_______________`
- **Tester:** `_______________`
- **Date:** `_______________`
- **Automated tests passing:** [ ] Yes [ ] No
- **Screenshots archived:** [ ] Yes [ ] No
- **Notes / Issues filed:**
