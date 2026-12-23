import assert from 'node:assert/strict';
import test from 'node:test';
import {
  CANONICAL_SLOTS,
  buildParitySlots,
  filterParitySlots,
  getAvailableSlots,
  getUnavailableSlots,
  nextNavIndex,
  resolveInitialSlotId,
  summarizeAvailability,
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

test('filterParitySlots matches by title or id case-insensitively and handles empty queries', () => {
  const { slots } = buildParitySlots([
    { path: '../../mobile/temp/entry.tsx', module: makeEntry({ id: 'temp-chat', title: 'Temporary chat', place: 'tile' }) },
  ]);

  assert.equal(filterParitySlots(slots, '').length, 9);
  assert.equal(filterParitySlots(slots, '   ').length, 9);
  assert.deepEqual(
    filterParitySlots(slots, 'SET').map((s) => s.id),
    ['settings'],
  );
  assert.deepEqual(
    filterParitySlots(slots, 'temp-ch').map((s) => s.id),
    ['temp-chat'],
  );
  assert.deepEqual(
    filterParitySlots(slots, 's').map((s) => s.id),
    ['images', 'projects', 'scheduled', 'plugins', 'settings'],
  );
  assert.equal(filterParitySlots(slots, 'zzzz-missing').length, 0);
});

test('summarizeAvailability reports honest available/total counts and label', () => {
  const empty = buildParitySlots([]).slots;
  assert.deepEqual(summarizeAvailability(empty), {
    available: 0,
    total: 8,
    label: '0 of 8 screens in this build',
  });

  const partial = buildParitySlots([
    { path: '../../mobile/agent/entry.tsx', module: makeEntry({ id: 'agent', title: 'Agent', place: 'tab' }) },
    { path: '../../mobile/temp/entry.tsx', module: makeEntry({ id: 'temp-chat', title: 'Temporary chat', place: 'tile' }) },
  ]).slots;
  assert.deepEqual(summarizeAvailability(partial), {
    available: 2,
    total: 9,
    label: '2 of 9 screens in this build',
  });
});

test('nextNavIndex wraps correctly across filtered slot lists', () => {
  const { slots } = buildParitySlots([
    { path: '../../mobile/temp/entry.tsx', module: makeEntry({ id: 'temp-chat', title: 'Temporary chat', place: 'tile' }) },
  ]);
  const filtered = filterParitySlots(slots, 'ag');
  assert.deepEqual(filtered.map((s) => s.id), ['agent', 'images']);
  assert.equal(nextNavIndex(0, 'ArrowDown', filtered.length), 1);
  assert.equal(nextNavIndex(1, 'ArrowDown', filtered.length), 0);
  assert.equal(nextNavIndex(0, 'ArrowUp', filtered.length), 1);
  assert.equal(nextNavIndex(0, 'End', filtered.length), 1);

  const noMatches = filterParitySlots(slots, 'does-not-exist');
  assert.equal(nextNavIndex(0, 'ArrowDown', noMatches.length), null);
});
