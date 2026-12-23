import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import {
  CANONICAL_SLOTS,
  DESKTOP_ALLOWED_IDS,
  buildParitySlots,
  filterParitySlots,
  getAvailableSlots,
  getUnavailableSlots,
  loadParityRegistry,
  nextNavIndex,
  resolveInitialSlotId,
  summarizeAvailability,
} from './registry.ts';

const here = dirname(fileURLToPath(import.meta.url));
const StubComponent = () => null;

const makeEntry = (overrides = {}) => ({
  id: 'images',
  title: 'Images Screen',
  icon: 'M4 4h16v16H4z',
  place: 'tile',
  Component: StubComponent,
  ...overrides,
});

test('DESKTOP_ALLOWED_IDS and CANONICAL_SLOTS contain only the 6 desktop-appropriate screens', () => {
  assert.deepEqual(
    DESKTOP_ALLOWED_IDS,
    ['temp-chat', 'images', 'library', 'artifacts', 'scheduled', 'plugins'],
  );
  assert.deepEqual(
    CANONICAL_SLOTS.map((slot) => slot.id),
    DESKTOP_ALLOWED_IDS,
  );
  for (const excluded of ['agent', 'os-integration', 'voice', 'settings', 'projects', 'code']) {
    assert.equal(CANONICAL_SLOTS.some((slot) => slot.id === excluded), false);
    assert.equal(DESKTOP_ALLOWED_IDS.includes(excluded), false);
  }
});

test('buildParitySlots marks all canonical slots unavailable when nothing is discovered', () => {
  const { slots, problems } = buildParitySlots([]);
  assert.equal(problems.length, 0);
  assert.equal(slots.length, 6);
  assert.equal(getAvailableSlots(slots).length, 0);
  assert.equal(getUnavailableSlots(slots).length, 6);
  for (const slot of slots) {
    assert.equal(slot.available, false);
    assert.equal(slot.entry, null);
    assert.equal(slot.isExtra, false);
  }
});

test('buildParitySlots merges allowlisted entries and excludes phone-only and unknown screens', () => {
  const { slots, problems } = buildParitySlots([
    { path: '../../mobile/images/entry.tsx', module: makeEntry({ id: 'images', title: 'Images Hub', place: 'tab' }) },
    { path: '../../mobile/temp/entry.tsx', module: makeEntry({ id: 'temp-chat', title: 'Temporary chat', place: 'tile' }) },
    { path: '../../mobile/artifacts/entry.tsx', module: makeEntry({ id: 'artifacts', title: 'Artifacts', place: 'tile' }) },
    // Phone-only and future unknown screens must all be excluded.
    { path: '../../mobile/agent/entry.tsx', module: makeEntry({ id: 'agent', title: 'Agent', place: 'tab' }) },
    { path: '../../mobile/os/entry.tsx', module: makeEntry({ id: 'os-integration', title: 'OS Integration', place: 'tile' }) },
    { path: '../../mobile/voice/entry.tsx', module: makeEntry({ id: 'voice', title: 'Voice', place: 'tile' }) },
    { path: '../../mobile/settings/entry.tsx', module: makeEntry({ id: 'settings', title: 'Settings', place: 'tile' }) },
    { path: '../../mobile/projects/entry.tsx', module: makeEntry({ id: 'projects', title: 'Projects', place: 'tile' }) },
    { path: '../../mobile/future/entry.tsx', module: makeEntry({ id: 'future-phone-only', title: 'Future', place: 'tile' }) },
  ]);

  assert.equal(problems.length, 0);
  assert.equal(slots.length, 6);
  for (const excluded of ['agent', 'os-integration', 'voice', 'settings', 'projects', 'future-phone-only']) {
    assert.equal(slots.some((s) => s.id === excluded), false);
  }

  const images = slots.find((s) => s.id === 'images');
  assert.equal(images?.available, true);
  assert.equal(images?.title, 'Images Hub');
  assert.equal(images?.isExtra, false);

  const library = slots.find((s) => s.id === 'library');
  assert.equal(library?.available, false);
  assert.equal(library?.entry, null);

  assert.equal(getAvailableSlots(slots).length, 3);
  assert.equal(getUnavailableSlots(slots).length, 3);
});

test('loadParityRegistry isolates rejected and throwing loaders with Promise.allSettled', async () => {
  const { slots, problems } = await loadParityRegistry({
    '../../mobile/broken-reject/entry.tsx': async () => {
      throw new Error('async load boom');
    },
    '../../mobile/broken-sync/entry.tsx': () => {
      throw new Error('sync load boom');
    },
    '../../mobile/library/entry.tsx': async () =>
      makeEntry({ id: 'library', title: 'Library', place: 'tile' }),
  });

  assert.equal(problems.length, 2);
  assert.match(problems[0], /async load boom/);
  assert.match(problems[1], /sync load boom/);
  const available = getAvailableSlots(slots);
  assert.equal(available.length, 1);
  assert.equal(available[0].id, 'library');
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
    { path: '../../mobile/plugins/entry.tsx', module: makeEntry({ id: 'plugins', title: 'Plugins', place: 'tile' }) },
  ]);

  assert.equal(problems.length, 1);
  assert.match(problems[0], /boom getter/);
  const available = getAvailableSlots(slots);
  assert.equal(available.length, 1);
  assert.equal(available[0].id, 'plugins');
});

test('buildParitySlots rejects malformed, reserved, unloaded, and duplicate entries', () => {
  const { slots, problems } = buildParitySlots([
    { path: '../../mobile/bad-id/entry.tsx', module: makeEntry({ id: 'Bad_Id', place: 'tile' }) },
    { path: '../../mobile/reserved/entry.tsx', module: makeEntry({ id: 'home', place: 'tile' }) },
    { path: '../../mobile/no-title/entry.tsx', module: makeEntry({ id: 'library', title: '   ', place: 'tile' }) },
    { path: '../../mobile/no-comp/entry.tsx', module: makeEntry({ id: 'artifacts', place: 'tile', Component: undefined }) },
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
  assert.equal(resolveInitialSlotId(empty), 'temp-chat');
  assert.equal(resolveInitialSlotId(empty, 'plugins'), 'plugins');
  assert.equal(resolveInitialSlotId(empty, 'nonexistent'), 'temp-chat');

  const partial = buildParitySlots([
    { path: '../../mobile/scheduled/entry.tsx', module: makeEntry({ id: 'scheduled', title: 'Scheduled', place: 'tile' }) },
  ]).slots;
  assert.equal(resolveInitialSlotId(partial), 'scheduled');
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

  assert.equal(filterParitySlots(slots, '').length, 6);
  assert.equal(filterParitySlots(slots, '   ').length, 6);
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
    total: 6,
    label: '0 of 6 screens available',
  });

  const partial = buildParitySlots([
    { path: '../../mobile/images/entry.tsx', module: makeEntry({ id: 'images', title: 'Images', place: 'tab' }) },
    { path: '../../mobile/temp/entry.tsx', module: makeEntry({ id: 'temp-chat', title: 'Temporary chat', place: 'tile' }) },
  ]).slots;
  assert.deepEqual(summarizeAvailability(partial), {
    available: 2,
    total: 6,
    label: '2 of 6 screens available',
  });
});

test('discover.ts uses a non-eager bare import.meta.glob call with no typeof guard', () => {
  const source = readFileSync(join(here, 'discover.ts'), 'utf8');
  assert.match(source, /import\.meta\.glob\s*\(\s*['"]\.\.\/\.\.\/mobile\/\*\/entry\.tsx['"]\s*,?\s*\)/);
  assert.doesNotMatch(source, /eager\s*:\s*true/);
  assert.doesNotMatch(source, /typeof\s+import\.meta\.glob/);
});
