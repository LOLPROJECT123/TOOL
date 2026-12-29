// The phone screen shows each reply that could not be saved, with a way to close it.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { elements, mount, words } from '../shell/testing/screenStand.mjs';

const { Messages } = await import('./Messages.tsx');

test('each unsaved reply is on the phone screen until it is closed', async () => {
  const closed = [];
  const chat = {
    events: [],
    streamingText: null,
    sending: false,
    metrics: null,
    unsaved: [
      { n: 1, text: 'first', why: 'Not saved, one.' },
      { n: 2, text: 'second', why: 'Not saved, two.' },
    ],
    closeUnsaved: (n) => closed.push(n),
  };
  const view = mount(Messages, { chat });
  const all = elements(view.tree);
  assert.deepEqual(all.filter((e) => e.type?.name === 'MarkdownRenderer').map((e) => e.props.content), ['first', 'second']);
  for (const why of ['Not saved, one.', 'Not saved, two.']) assert.ok(words(view.tree).includes(why), words(view.tree));
  assert.deepEqual(all.filter((e) => e.type?.name === 'CopyButton').map((e) => e.props.text), ['first', 'second']);
  const close = all.filter((e) => e.props['aria-label'] === 'Close this unsaved reply');
  close[1].props.onClick();
  assert.deepEqual(closed, [2]);
  view.unmount();
});
