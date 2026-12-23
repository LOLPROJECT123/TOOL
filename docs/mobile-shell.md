# The phone layout

Phones and the Tauri mobile app open a layout of their own, with a tab bar
(Home, Agent, Images, More). Everything else opens the full layout.

## Which layout opens

Decided once, when the app starts, in `web/src/mobile/shell/layout.ts`:

1. The owner's last choice on this device, if there is one.
2. The Tauri app on Android, iPhone or iPad: the phone layout.
3. A finger as the main pointer and a screen whose shorter side is 600 px or
   less: the phone layout.
4. Else the full layout.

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
- The ids `home` and `more` are taken. An entry that breaks a rule, or repeats
  an id (first by folder name wins), is left out.
- `entry.tsx` is loaded with the shell, so keep it small and put the screen in
  the lazy component.

The component is the default export of its file and receives one prop:

```ts
interface ScreenProps {
  itemId: string | null; // the recent item that was picked, else null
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

## What is kept on the device

`localStorage` only: the layout choice, the appearance choice, and the
profiles (name, pinned tiles, recently opened tiles, last tab, screen and chat
id). Profiles only change how the app looks. They don't protect or separate
chats.

## Offline

The shell opens from the files the service worker (or the app) holds, shows
"Can't reach Harness." and tries again by itself. Screens opened for the first
time while offline cannot load.

## Not there yet

Temporary chat, agents, images, library, projects, scheduled tasks, code,
plugins, voice, settings and widgets. Starting a task from the phone layout.
Some slash commands answer that their screen is in the full layout. Not tried
on a real phone. There is no iOS project in the repository.
