# The phone layout

Phones and the Tauri mobile app open a layout of their own, with a tab bar
(Home, Agent, Images, More). Everything else opens the full layout.

## What waits for you

A small number on the More tab and on the Projects tile says how many requests
wait for the owner; above 99 it reads "99+". It is the same reading as the line
on Home (`web/src/mobile/shell/waiting.ts`), asked on every tab, every 20
seconds while the page is visible and Harness can be reached. "?" means it could not be checked. There is none before the
first answer, when nothing waits, after sign-out, and on a device that may not
read the inbox.

## Which layout opens

Decided once, when the app starts, in `web/src/mobile/shell/layout.ts`:

1. The owner's last choice on this device, if there is one.
2. The Tauri app on Android, iPhone or iPad: the phone layout.
3. Android or iOS, with a finger as the main pointer and a screen whose
   shorter side is 600 px or less: the phone layout.
4. Else the full layout. Windows, macOS and Linux devices keep it, also small
   touch ones.

The screen is measured, not the window, so resizing a window changes nothing.
"Open the full layout" is under More. After that, a "Phone layout" button in
the full layout switches back. Only the chosen layout is loaded.

## Adding a screen

Add `web/src/mobile/<name>/entry.tsx`. It is found when the app is built;
there is no list to edit.

```tsx
import { lazy } from 'react';

export const id = 'library'; // a-z, 0-9 and "-", starting with a letter
export const title = 'Library';
export const icon = 'M5 5h14v14H5z'; // SVG path data, 24 x 24 box, stroked
export const place = 'tile'; // 'tile' or 'tab'
export const Component = lazy(() => import('./LibraryScreen'));

// Optional: what a long press on the screen's tab lists (tabs only).
export const recents = async () => [{ id: '1', title: 'Last thing' }];
```

Rules:

- `place: 'tab'` works only with the id `agent` or `images`. Without an entry
  those tabs say "Not available yet". With an `agent` entry, the Task switch
  on Home opens it.
- `place: 'tile'` adds a tile to More. There is no tile without an entry.
- The ids `home` and `more` are taken. An entry that breaks a rule, cannot be
  loaded, or repeats an id (first by folder name wins) is left out, and More
  says so. The other screens work as usual.
- Each `entry.tsx` is loaded on its own when the shell starts, so keep it small
  and put the screen in the lazy component.
- `recents` must give a list of `{ id, title }`. If it throws or gives
  something else, the Recent panel says it could not read them.

The component is the default export of its file and receives these props:

```ts
interface ScreenProps {
  itemId: string | null; // the recent item that was picked, else null
  openChat?: (id: string) => void; // tiles only: shows a chat on Home, with a way back
}
```

It is drawn inside a scrolling area below a header that already shows the
title, a Recent button and, for tiles, Back. It is mounted while it is shown
and unmounted when the owner leaves it.

## What a screen should follow

- Requests use `fetch`, `getJson` or `postJson` (`shell/reach.ts`) with
  relative `/api/...` addresses. The existing sign-in is added. No token in a
  URL, no address from outside.
- A refused request (403) reads "This device may not do this."
  (`problemText`). A value that could not be read says so; it is not 0.
- Model text goes through `MarkdownRenderer`; other text is plain text.
- Use the classes and colour variables of `theme.css`. Touch targets are at
  least 44 px, the width starts at 320 px, sizes are in `rem`.
- A long press always has a visible button for the same thing (see
  `useLongPress` and the tile menu).
- Panels over the screen use `shell/Sheet.tsx`.
- Do not store chat text or titles on the device.

## Chat

- A new chat starts on a model on this computer, as Local Only. When the
  gateway has `GET /api/model-picker/starting-model`, its answer is used; if
  that fails, the built-in model. A paid provider is used only after the owner
  picks it. When the gateway says it passed over every model found, one line on
  Home says the built-in model is used.
- The privacy chip shows the level messages are really sent with: the stricter
  of the chat's own and the chosen one.
- If the connection drops while a message is sent and the chat cannot be read,
  the words come back to the box, the app keeps looking, and it removes them
  again once they turn out to be in the chat. It removes whole words only: a
  longer word typed since stays. Until that is known, sending a
  message that is those words, or begins with them, asks first. A message that
  turns out not to have arrived is said to be back in the box. The same holds for a message typed with `//`.
- Reading a chat, the chat list, what needs you, the privacy setting and a
  chat's pinned model is given up after 8 seconds, and looking for models after
  30. Changes are not cut off, and reads made by the reused parts (the queue,
  the model picker, commands) have no limit of their own.
- If the gateway says a reply is already being written when words are sent, the
  chat is read before they are queued, so they are not stored twice.
- With hardly any height (a phone on its side with the keyboard up), the model
  and privacy chips become one button beside the message box. The command menu
  and "Unknown command" still show. While typing or while a reply runs, the
  header makes room too, as it does for the question about a lost message. With
  very large text on a very small screen, its buttons come first and the words
  scroll; the message box is one line high meanwhile. The header makes room for
  any other message beside the box too, with its button next to the words
  and the box one line high. Each message there
  can be closed.
- With little height, as with very large text on a small phone, the model and
  privacy chips make room for a message beside the box, and come back when it is
  closed.
- A new chat is created once its model has been checked, just before the first
  message is sent.
- Send and Stop share a place. For half a second after one turns into the
  other, a press on that button does nothing, by finger, mouse or keyboard: the
  button dims and a screen reader is told. Enter in the message box works at
  once.
- When words cannot be queued because it is not known whether they arrived, the
  reason stays until the owner types, sends or closes it. Once the chat can be
  read, the screen says whether the message arrived, also after it was closed,
  and says why if the words leave the box.
- Stop before a message has left ends only the waiting: a reply that another
  device has running in that chat goes on.
- The Local Only lock is read again when Home is shown, when the page comes back
  to the front, before each send and before queueing. If it was turned on
  elsewhere, the screen says so and the words stay in the box. While it cannot be read, privacy shows
  as unknown and messages are sent as Local Only.

## Screens on `main`

### Tabs

- **Home** (`web/src/mobile/home/`): Chat, queue / send-now, `/btw` side
  questions, model picker, the `Local Only` privacy chip, and the composer
  usage meter (`web/src/components/usage-meter/`).
  Under the greeting, **Today** (`web/src/mobile/home/agenda/`) lists due
  reminders and the tasks with a time later today, each with a way to
  Scheduled. It reads when Home is shown and shown again, changes nothing, and
  a read that failed is "Could not check".
- **Agent** (`web/src/mobile/agent/`, tab `agent`): View active and recent
  agents, owner-only steps, and stop background commands. Starting agents from
  the phone is not available yet.
- **Images** (`web/src/mobile/images/`, tab `images`): Local geometric pattern
  maker. There is no image generation model yet.

### Tiles under More

- **Temporary chat** (`web/src/mobile/temp/`, tile `temp-chat`): In-memory
  only, wiped on close or reload. See [temporary-chat.md](temporary-chat.md).
- **Library** (`web/src/mobile/library/`, tile `library`): Search across
  workspace files, images, and chats (searches the last 40 messages per chat,
  and files up to 256 KB). A tap opens a chat on Home or a picture over the
  list; files cannot be opened yet.
- **Cited search** (`web/src/mobile/search/`, tile `cited-search`): Looks
  for words in the workspace files and names the file and line of each match
  (the best 10). Nothing goes to the web.
- **Projects** (`web/src/mobile/projects/`, tile `projects`): Groups workspace
  chats and waiting-on-you requests.
- **Artifacts** (`web/src/mobile/artifacts/`, tile `artifacts`): Markdown docs
  and decks saved by TOOL, with versions and export. Unsaved words stay in
  memory only (no titles or text stored in `localStorage`); after a session
  expires they show again once the owner can read the list.
- **Code** (`web/src/mobile/code/`, tile `code`): Git worktrees, paginated
  diffs, OpenSpec changes, PR feedback, and checkpoints.
- **Scheduled** (`web/src/mobile/scheduled/`, tile `scheduled`): Write down,
  pause, edit, and view the history of scheduled tasks. TOOL reminds you of these
  tasks and never runs them. Reminders show here and in Needs you; no alert is
  sent. They show while TOOL is running, late ones after it starts again. A task can also wait for an
  approval to be decided or a chat reply to finish.
- **Plugins** (`web/src/mobile/plugins/`, tile `plugins`): Review,
  approve/reject, activate/disable plugins and skill packs, lockfile check,
  LoRA adapters, and agent descriptions.
- **Repeat until done** (`web/src/mobile/strategist/`, tile `strategist`): The
  gateway asks a model again and again towards a goal, within limits set before
  the start. A paid model needs a tick for that one run, and a run goes on when
  the page is closed. See [strategist-step.md](strategist-step.md).
- **Voice** (`web/src/mobile/voice/`, tile `voice`): record speech and get it
  as text, transcribe a .wav file, and turn text into speech (see
  [voice.md](voice.md)).
- **Settings** (`web/src/mobile/settings/`, tile `settings`): Read-only
  `Local Only` status, record-timing toggle, paired devices list, spending
  summary, and gateway info.
- **Device & OS** (`web/src/mobile/os/`, tile `os-integration`): OS
  integration plan and phone-only Watch Later list. Native widgets, shortcuts,
  share sheet, and notifications are not wired yet — see
  [../mobile-shell/README.md](../mobile-shell/README.md).

## What is kept on the device

`localStorage` only:

- `harness-owner-session` (from `web/src/authFetch.ts`) — owner session token;
  this browser stays signed in until the session is removed or expires.
- `harness-theme` — full layout theme preference.
- `harness-layout` — the layout choice (phone or full layout).
- `harness-mobile-theme` — the appearance choice.
- `harness-mobile-profiles` — profiles (name, pinned tiles, recently opened
  tiles, last tab, screen, and chat id). Profiles only change how the app
  looks; they don't protect or separate chats.
- `harness.mobile.projects.pinned.v1` — pinned project IDs only.
- `harness-mobile-watch-later` — Watch Later titles and links saved on purpose
  by the owner. Watch Later is kept on this phone only and is not encrypted.
- `harness.onboarding.dismissed.v1` — onboarding dismissal flag; nothing writes
  this key yet (onboarding components are on `main` in
  `web/src/components/onboarding/`, pending wiring into `App.tsx`).

The shell also writes and immediately removes `harness-mobile-check` to detect
whether storage works. If the device refuses to store, More says so.

## Offline

The service worker keeps the app's own files, but no API answers. The shell
opens from the files the service worker (or the app) holds, shows
"Can't reach Harness." and tries again by itself. Screens opened for the first
time while offline cannot load.

## Not there yet

- Starting a task or agent from the phone layout.
- A real image generation model (the Images tab makes local geometric patterns
  only).
- Separate multi-workspace projects.
- Automatic scheduled task execution (the Scheduled tile only reminds you of
  your tasks; it never runs them).
- Wiring the new composer usage meter (`web/src/components/usage-meter/`) into
  the full desktop layout (`web/src/App.tsx`); it is mounted in the phone
  layout composer (`web/src/mobile/home/Composer.tsx`).
- Wiring for the Desktop Parity Hub (`web/src/components/desktop-parity/`),
  Quote + Side Question (`web/src/components/quote-side/`), accessibility/i18n
  helpers (`web/src/i18n/`, [accessibility-i18n.md](accessibility-i18n.md)),
  and onboarding components (`web/src/components/onboarding/`), which are on
  `main` pending integration into `App.tsx`.
- Native iOS/Android widgets, shortcuts, share sheet, and push notifications
  (contracts only in [../mobile-shell/README.md](../mobile-shell/README.md);
  there is no Xcode iOS target in the repository).
- Some slash commands answer that their screen is in the full layout.
- Chat from a real phone over a remote transport: the gateway answers only on
  its own computer, and a phone's sign-in covers approvals only. Not tried on a
  real phone.

The temporary chat is described in [temporary-chat.md](temporary-chat.md).
