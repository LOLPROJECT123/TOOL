import test from 'node:test';
import assert from 'node:assert/strict';
import {
  PINNED_KEY,
  buildProjects,
  filterProjects,
  formatRelativeTime,
  loadPinnedIds,
  savePinnedIds,
  togglePinnedId,
} from './projects.ts';

function makeSession(overrides = {}) {
  return {
    id: 's1',
    title: 'First thread',
    workspace_id: 'alpha',
    privacy_class: 'local_only',
    model_id: 'qwen3-4b-local',
    provider: 'local_builtin',
    efficiency_mode: 'Auto',
    explanation_level: 'Simple',
    runtime_adapter: 'native',
    status: 'idle',
    created_at: '2026-12-23T07:00:00Z',
    updated_at: '2026-12-23T08:00:00Z',
    ...overrides,
  };
}

function makeMemoryStorage() {
  const map = new Map();
  return {
    getItem: (k) => (map.has(k) ? map.get(k) : null),
    setItem: (k, v) => {
      map.set(k, v);
    },
    raw: map,
  };
}

test('pin storage stores only safe project IDs under the dedicated key', () => {
  const store = makeMemoryStorage();
  assert.equal(savePinnedIds(['alpha', 'bad id with spaces', 'beta', 'alpha'], store), true);
  assert.deepEqual(JSON.parse(store.raw.get(PINNED_KEY)), ['alpha', 'beta']);

  const loaded = loadPinnedIds(store);
  assert.equal(loaded.storageOk, true);
  assert.deepEqual(loaded.ids, ['alpha', 'beta']);

  assert.deepEqual(togglePinnedId(['alpha', 'beta'], 'alpha'), ['beta']);
  assert.deepEqual(togglePinnedId(['beta'], 'gamma'), ['beta', 'gamma']);
});

test('loadPinnedIds reports storageOk=false when storage throws', () => {
  const broken = {
    getItem() {
      throw new Error('blocked');
    },
    setItem() {
      throw new Error('blocked');
    },
  };
  assert.deepEqual(loadPinnedIds(broken), { ids: [], storageOk: false });
  assert.equal(savePinnedIds(['alpha'], broken), false);
});

test('buildProjects aggregates open needs_you cards honestly', () => {
  const sessions = [
    makeSession({ id: 's1', workspace_id: 'alpha', updated_at: '2026-12-23T08:00:00Z' }),
    makeSession({ id: 's2', workspace_id: 'alpha', updated_at: '2026-12-23T08:05:00Z' }),
    makeSession({ id: 's3', workspace_id: 'beta', updated_at: '2026-12-23T08:10:00Z' }),
  ];
  const needsYou = [
    { id: 'c1', session_id: 's1', bucket: 'needs_you', kind: 'approval', title: 'Run test', summary: '', status: 'open', created_at: '2026-12-23T08:01:00Z' },
    { id: 'c2', session_id: 's2', bucket: 'needs_you', kind: 'question', title: 'Pick mode', summary: '', status: 'resolved', created_at: '2026-12-23T08:02:00Z' },
    { id: 'c3', session_id: 's3', bucket: 'needs_you', kind: 'question', title: 'Confirm', summary: '', status: 'open', created_at: '2026-12-23T08:03:00Z' },
    { id: 'c4', session_id: 's3', bucket: 'needs_you', kind: 'approval', title: 'Deploy', summary: '', status: 'open', created_at: '2026-12-23T08:04:00Z' },
  ];

  const projects = buildProjects(sessions, needsYou, ['alpha']);
  assert.equal(projects.length, 2);
  // Pinned project comes first even though beta has more waiting cards.
  assert.equal(projects[0].id, 'alpha');
  assert.equal(projects[0].pinned, true);
  assert.equal(projects[0].threadCount, 2);
  assert.equal(projects[0].waitingCount, 1);
  assert.equal(projects[0].lastActive, '2026-12-23T08:05:00Z');

  assert.equal(projects[1].id, 'beta');
  assert.equal(projects[1].pinned, false);
  assert.equal(projects[1].waitingCount, 2);
});

test('buildProjects keeps waitingCount null when inbox could not be read', () => {
  const sessions = [makeSession({ id: 's1', workspace_id: 'default' })];
  const projects = buildProjects(sessions, null, []);
  assert.equal(projects[0].name, 'Default workspace');
  assert.equal(projects[0].waitingCount, null);
  assert.deepEqual(filterProjects(projects, 'waiting'), []);
});

test('filterProjects supports all, waiting, and pinned', () => {
  const sessions = [
    makeSession({ id: 's1', workspace_id: 'alpha' }),
    makeSession({ id: 's2', workspace_id: 'beta' }),
    makeSession({ id: 's3', workspace_id: 'gamma' }),
  ];
  const needsYou = [
    { id: 'c1', session_id: 's2', bucket: 'needs_you', kind: 'approval', title: 'Approve', summary: '', status: 'open', created_at: '2026-12-23T08:00:00Z' },
  ];
  const projects = buildProjects(sessions, needsYou, ['gamma']);
  assert.equal(filterProjects(projects, 'all').length, 3);
  assert.deepEqual(filterProjects(projects, 'waiting').map((p) => p.id), ['beta']);
  assert.deepEqual(filterProjects(projects, 'pinned').map((p) => p.id), ['gamma']);
});

test('formatRelativeTime formats plain-language durations', () => {
  const now = Date.parse('2026-12-23T08:10:00Z');
  assert.equal(formatRelativeTime('2026-12-23T08:09:40Z', now), 'Just now');
  assert.equal(formatRelativeTime('2026-12-23T08:05:00Z', now), '5m ago');
  assert.equal(formatRelativeTime('2026-12-23T05:10:00Z', now), '3h ago');
  assert.equal(formatRelativeTime('2026-12-21T08:10:00Z', now), '2d ago');
  assert.equal(formatRelativeTime('not-a-date', now), 'Unknown time');
});
