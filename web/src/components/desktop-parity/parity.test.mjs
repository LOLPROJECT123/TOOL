import assert from 'node:assert/strict';
import test from 'node:test';
import {
  CANONICAL_SLOTS,
  buildParitySlots,
  getAvailableSlots,
  getUnavailableSlots,
  nextNavIndex,
  resolveInitialSlotId,
} from './registry.ts';

const StubComponent = () => null;

const makeEntry = (overrides = {}) => ({
  id: 'agent',
  title: 'Agent Screen',
  icon: 'M4 4h16v16H4z',
  place: 'tab',
  Component: StubComponent,
  ...overrides,
});

test('canonical slots are the 8 expected ids in exact order', () => {
  assert.deepEqual(
    CANONICAL_SLOTS.map((slot) => slot.id),
    ['agent', 'code', 'images', 'projects', 'scheduled', 'plugins', 'voice', 'settings'],
  );
});

test('buildParitySlots marks all canonical slots unavailable when nothing is discovered', () => {
  const { slots, problems } = buildParitySlots([]);
  assert.equal(problems.length, 0);
  assert.equal(slots.length, 8);
  assert.equal(getAvailableSlots(slots).length, 0);
  assert.equal(getUnavailableSlots(slots).length, 8);
  for (const slot of slots) {
    assert.equal(slot.available, false);
    assert.equal(slot.entry, null);
    assert.equal(slot.isExtra, false);
  }
});

test('buildParitySlots merges discovered canonical entries and appends extra valid tiles', () => {
  const { slots, problems } = buildParitySlots([
    { path: '../../mobile/agent/entry.tsx', module: makeEntry({ id: 'agent', title: 'Agent Hub', place: 'tab' }) },
    { path: '../../mobile/settings/entry.tsx', module: makeEntry({ id: 'settings', title: 'Settings', place: 'tile' }) },
    { path: '../../mobile/temp/entry.tsx', module: makeEntry({ id: 'temp-chat', title: 'Temporary chat', place: 'tile' }) },
    { path: '../../mobile/artifacts/entry.tsx', module: makeEntry({ id: 'artifacts', title: 'Artifacts', place: 'tile' }) },
  ]);

  assert.equal(problems.length, 0);
  assert.equal(slots.length, 10);

  const agent = slots.find((s) => s.id === 'agent');
  assert.equal(agent?.available, true);
  assert.equal(agent?.title, 'Agent Hub');
  assert.equal(agent?.isExtra, false);

  const code = slots.find((s) => s.id === 'code');
  assert.equal(code?.available, false);
  assert.equal(code?.entry, null);

  const settings = slots.find((s) => s.id === 'settings');
  assert.equal(settings?.available, true);
  assert.equal(settings?.isExtra, false);

  // Extras appear after canonical 8, sorted by id
  assert.deepEqual(
    slots.slice(8).map((s) => ({ id: s.id, isExtra: s.isExtra, available: s.available })),
    [
      { id: 'artifacts', isExtra: true, available: true },
      { id: 'temp-chat', isExtra: true, available: true },
    ],
  );

  assert.equal(getAvailableSlots(slots).length, 4);
  assert.equal(getUnavailableSlots(slots).length, 6);
});

test('buildParitySlots rejects malformed, reserved, unloaded, and duplicate entries', () => {
  const { slots, problems } = buildParitySlots([
    { path: '../../mobile/bad-id/entry.tsx', module: makeEntry({ id: 'Bad_Id', place: 'tile' }) },
    { path: '../../mobile/reserved/entry.tsx', module: makeEntry({ id: 'home', place: 'tile' }) },
    { path: '../../mobile/no-title/entry.tsx', module: makeEntry({ id: 'voice', title: '   ', place: 'tile' }) },
    { path: '../../mobile/no-comp/entry.tsx', module: makeEntry({ id: 'code', place: 'tile', Component: undefined }) },
    { path: '../../mobile/bad-tab/entry.tsx', module: makeEntry({ id: 'plugins', place: 'tab' }) },
    { path: '../../mobile/broken/entry.tsx', module: null },
    { path: '../../mobile/a-images/entry.tsx', module: makeEntry({ id: 'images', title: 'First Images', place: 'tab' }) },
    { path: '../../mobile/b-images/entry.tsx', module: makeEntry({ id: 'images', title: 'Second Images', place: 'tab' }) },
  ]);

  assert.equal(problems.length, 7);
  const available = getAvailableSlots(slots);
  assert.equal(available.length, 1);
  assert.equal(available[0].id, 'images');
  assert.equal(available[0].title, 'First Images');
});

test('resolveInitialSlotId prefers requested id, then first available, then first canonical', () => {
  const empty = buildParitySlots([]).slots;
  assert.equal(resolveInitialSlotId(empty), 'agent');
  assert.equal(resolveInitialSlotId(empty, 'settings'), 'settings');
  assert.equal(resolveInitialSlotId(empty, 'nonexistent'), 'agent');

  const partial = buildParitySlots([
    { path: '../../mobile/voice/entry.tsx', module: makeEntry({ id: 'voice', title: 'Voice', place: 'tile' }) },
  ]).slots;
  assert.equal(resolveInitialSlotId(partial), 'voice');
  assert.equal(resolveInitialSlotId(partial, 'code'), 'code');
});

test('nextNavIndex handles arrow keys, Home, End, wrapping, and non-nav keys', () => {
  assert.equal(nextNavIndex(0, 'ArrowDown', 4), 1);
  assert.equal(nextNavIndex(3, 'ArrowDown', 4), 0);
  assert.equal(nextNavIndex(0, 'ArrowRight', 4), 1);
  assert.equal(nextNavIndex(0, 'ArrowUp', 4), 3);
  assert.equal(nextNavIndex(2, 'ArrowLeft', 4), 1);
  assert.equal(nextNavIndex(2, 'Home', 4), 0);
  assert.equal(nextNavIndex(1, 'End', 4), 3);
  assert.equal(nextNavIndex(1, 'Enter', 4), null);
  assert.equal(nextNavIndex(0, 'ArrowDown', 0), null);
});
