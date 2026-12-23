# The phone layout

Phones and the Tauri mobile app open a layout of their own, with a tab bar
(Home, Agent, Images, More). Everything else opens the full layout.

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

## What is kept on the device

`localStorage` only: the layout choice, the appearance choice, and the
profiles (name, pinned tiles, recently opened tiles, last tab, screen and chat
id). Profiles only change how the app looks. They don't protect or separate
chats. If the device refuses to store, More says so.

## Offline

The shell opens from the files the service worker (or the app) holds, shows
"Can't reach Harness." and tries again by itself. Screens opened for the first
time while offline cannot load.

## Not there yet

Agents, images, library, projects, scheduled tasks, code,
plugins, voice, settings and widgets. Starting a task from the phone layout.
Some slash commands answer that their screen is in the full layout. Chat from a
real phone is not possible yet: the gateway answers only on its own computer,
and a phone's sign-in covers approvals only. That follows separately. Not tried
on a real phone. There is no iOS project in the repository.
The temporary chat is described in [temporary-chat.md](temporary-chat.md).
