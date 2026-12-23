import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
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

const here = dirname(fileURLToPath(import.meta.url));
const StubComponent = () => null;

const makeEntry = (overrides = {}) => ({
  id: 'projects',
  title: 'Projects Screen',
  icon: 'M4 4h16v16H4z',
  place: 'tile',
  Component: StubComponent,
  ...overrides,
});

test('canonical slots are the 8 mobile-extra ids without desktop-native tabs', () => {
  assert.deepEqual(
    CANONICAL_SLOTS.map((slot) => slot.id),
    ['images', 'library', 'projects', 'artifacts', 'scheduled', 'plugins', 'voice', 'temp-chat'],
  );
  assert.equal(CANONICAL_SLOTS.some((slot) => slot.id === 'agent'), false);
  assert.equal(CANONICAL_SLOTS.some((slot) => slot.id === 'code'), false);
  assert.equal(CANONICAL_SLOTS.some((slot) => slot.id === 'settings'), false);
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

test('buildParitySlots merges discovered canonical entries and excludes phone settings', () => {
  const { slots, problems } = buildParitySlots([
    { path: '../../mobile/images/entry.tsx', module: makeEntry({ id: 'images', title: 'Images Hub', place: 'tab' }) },
    { path: '../../mobile/settings/entry.tsx', module: makeEntry({ id: 'settings', title: 'Settings', place: 'tile' }) },
    { path: '../../mobile/temp/entry.tsx', module: makeEntry({ id: 'temp-chat', title: 'Temporary chat', place: 'tile' }) },
    { path: '../../mobile/artifacts/entry.tsx', module: makeEntry({ id: 'artifacts', title: 'Artifacts', place: 'tile' }) },
    { path: '../../mobile/notes/entry.tsx', module: makeEntry({ id: 'notes', title: 'Notes', place: 'tile' }) },
  ]);

  assert.equal(problems.length, 0);
  assert.equal(slots.some((s) => s.id === 'settings'), false);

  const images = slots.find((s) => s.id === 'images');
  assert.equal(images?.available, true);
  assert.equal(images?.title, 'Images Hub');
  assert.equal(images?.isExtra, false);

  const library = slots.find((s) => s.id === 'library');
  assert.equal(library?.available, false);
  assert.equal(library?.entry, null);

  assert.deepEqual(
    slots.slice(8).map((s) => ({ id: s.id, isExtra: s.isExtra, available: s.available })),
    [{ id: 'notes', isExtra: true, available: true }],
  );

  assert.equal(getAvailableSlots(slots).length, 4);
  assert.equal(getUnavailableSlots(slots).length, 5);
});

test('buildParitySlots isolates a broken entry with a throwing getter without crashing others', () => {
  const throwingEntry = {};
  Object.defineProperty(throwingEntry, 'id', {
    get() {
      throw new Error('boom getter');
    },
  });

  const { slots, problems } = buildParitySlots([
    { path: '../../mobile/broken/entry.tsx', module: throwingEntry },
    { path: '../../mobile/projects/entry.tsx', module: makeEntry({ id: 'projects', title: 'Projects', place: 'tile' }) },
  ]);

  assert.equal(problems.length, 1);
  assert.match(problems[0], /boom getter/);
  const available = getAvailableSlots(slots);
  assert.equal(available.length, 1);
  assert.equal(available[0].id, 'projects');
});

test('buildParitySlots rejects malformed, reserved, unloaded, and duplicate entries', () => {
  const { slots, problems } = buildParitySlots([
    { path: '../../mobile/bad-id/entry.tsx', module: makeEntry({ id: 'Bad_Id', place: 'tile' }) },
    { path: '../../mobile/reserved/entry.tsx', module: makeEntry({ id: 'home', place: 'tile' }) },
    { path: '../../mobile/no-title/entry.tsx', module: makeEntry({ id: 'voice', title: '   ', place: 'tile' }) },
    { path: '../../mobile/no-comp/entry.tsx', module: makeEntry({ id: 'projects', place: 'tile', Component: undefined }) },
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
  assert.equal(resolveInitialSlotId(empty), 'images');
  assert.equal(resolveInitialSlotId(empty, 'projects'), 'projects');
  assert.equal(resolveInitialSlotId(empty, 'nonexistent'), 'images');

  const partial = buildParitySlots([
    { path: '../../mobile/voice/entry.tsx', module: makeEntry({ id: 'voice', title: 'Voice', place: 'tile' }) },
  ]).slots;
  assert.equal(resolveInitialSlotId(partial), 'voice');
  assert.equal(resolveInitialSlotId(partial, 'library'), 'library');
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
  assert.equal(nextNavIndex(1, ' ', 4), null);
  assert.equal(nextNavIndex(0, 'ArrowDown', 0), null);
});

test('filterParitySlots matches by title or id case-insensitively and handles empty queries', () => {
  const { slots } = buildParitySlots([
    { path: '../../mobile/temp/entry.tsx', module: makeEntry({ id: 'temp-chat', title: 'Temporary chat', place: 'tile' }) },
  ]);

  assert.equal(filterParitySlots(slots, '').length, 8);
  assert.equal(filterParitySlots(slots, '   ').length, 8);
  assert.deepEqual(
    filterParitySlots(slots, 'TEMP').map((s) => s.id),
    ['temp-chat'],
  );
  assert.deepEqual(
    filterParitySlots(slots, 'artif').map((s) => s.id),
    ['artifacts'],
  );
  assert.equal(filterParitySlots(slots, 'zzzz-missing').length, 0);
});

test('summarizeAvailability reports honest available/total counts and label', () => {
  const empty = buildParitySlots([]).slots;
  assert.deepEqual(summarizeAvailability(empty), {
    available: 0,
    total: 8,
    label: '0 of 8 screens available',
  });

  const partial = buildParitySlots([
    { path: '../../mobile/images/entry.tsx', module: makeEntry({ id: 'images', title: 'Images', place: 'tab' }) },
    { path: '../../mobile/temp/entry.tsx', module: makeEntry({ id: 'temp-chat', title: 'Temporary chat', place: 'tile' }) },
  ]).slots;
  assert.deepEqual(summarizeAvailability(partial), {
    available: 2,
    total: 8,
    label: '2 of 8 screens available',
  });
});

test('discover.ts uses a bare import.meta.glob call with no typeof guard', () => {
  const source = readFileSync(join(here, 'discover.ts'), 'utf8');
  assert.match(source, /import\.meta\.glob\s*\(/);
  assert.doesNotMatch(source, /typeof\s+import\.meta\.glob/);
});
