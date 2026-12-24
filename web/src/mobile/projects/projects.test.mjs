import test from 'node:test';
import assert from 'node:assert/strict';
import {
  PINNED_KEY,
  aggregateProjects,
  buildProjects,
  chatSends,
  namedFailure,
  openRequestCount,
  filterProjects,
  formatCheckedTime,
  formatRelativeTime,
  loadPinnedIds,
  modelLabel,
  parseInboxNeedsYou,
  parseSessionsResponse,
  privacyLabel,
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

test('aggregateProjects counts open needs_you cards for listed and unlisted chats', () => {
  const sessions = [
    makeSession({ id: 's1', workspace_id: 'alpha', updated_at: '2026-12-23T08:00:00Z' }),
    makeSession({ id: 's2', workspace_id: 'alpha', updated_at: '2026-12-23T08:05:00Z' }),
    makeSession({ id: 's3', workspace_id: 'beta', updated_at: '2026-12-23T08:10:00Z' }),
  ];
  const needsYou = [
    { id: 'c1', session_id: 's1', bucket: 'needs_you', kind: 'approval', title: 'Run test', summary: '', status: 'open', created_at: '2026-12-23T08:01:00Z' },
    { id: 'c2', session_id: 's2', bucket: 'needs_you', kind: 'question', title: 'Pick mode', summary: '', status: 'resolved', created_at: '2026-12-23T08:02:00Z' },
    { id: 'c3', session_id: 's3', bucket: 'needs_you', kind: 'question', title: 'Confirm', summary: '', status: 'open', created_at: '2026-12-23T08:03:00Z' },
    { id: 'c4', session_id: 'missing-chat', bucket: 'needs_you', kind: 'approval', title: 'Orphan', summary: '', status: 'open', created_at: '2026-12-23T08:04:00Z' },
  ];

  const agg = aggregateProjects(sessions, needsYou, ['alpha']);
  assert.equal(agg.projects.length, 2);
  assert.equal(agg.projects[0].id, 'alpha');
  assert.equal(agg.projects[0].waitingCount, 1);
  assert.equal(agg.projects[1].id, 'beta');
  assert.equal(agg.projects[1].waitingCount, 1);
  assert.equal(agg.orphanWaitingCards.length, 1);
  assert.equal(agg.orphanWaitingCards[0].id, 'c4');
  assert.equal(agg.waitingTotal, 3);
});

test('parseSessionsResponse rejects malformed payloads', () => {
  assert.equal(parseSessionsResponse(null), null);
  assert.equal(parseSessionsResponse({ sessions: [] }), null);
  assert.equal(parseSessionsResponse([{ title: 'no id' }]), null);
  assert.equal(parseSessionsResponse([makeSession()]).length, 1);
});

test('parseInboxNeedsYou validates array and required card string fields', () => {
  assert.equal(parseInboxNeedsYou(null), null);
  assert.equal(parseInboxNeedsYou({}), null);
  assert.equal(parseInboxNeedsYou([null]), null);
  assert.equal(parseInboxNeedsYou(['bad']), null);
  assert.equal(parseInboxNeedsYou([{ id: 'c1', session_id: 's1', title: 'Missing status', kind: 'approval' }]), null);
  assert.equal(
    parseInboxNeedsYou([{ id: 'c1', session_id: 's1', title: 'Bad summary', status: 'open', kind: 'approval', summary: { nested: true } }]),
    null,
  );
  assert.equal(
    parseInboxNeedsYou([{ id: 'c1', session_id: 's1', title: 'Bad summary', status: 'open', kind: 'approval', summary: ['a'] }]),
    null,
  );

  const valid = [
    { id: 'c1', session_id: 's1', title: 'Approve', status: 'open', kind: 'approval', summary: '', bucket: 'needs_you', created_at: '2026-12-23T08:00:00Z' },
  ];
  assert.equal(parseInboxNeedsYou(valid)?.length, 1);
});

test('non-string workspace_id and model_id are handled safely', () => {
  const sessions = [makeSession({ id: 's1', workspace_id: 42 })];
  const agg = aggregateProjects(sessions, [], []);
  assert.equal(agg.projects[0].id, 'default');
  assert.equal(agg.projects[0].name, 'Default workspace');
  assert.equal(modelLabel(123), 'unknown');
  assert.equal(modelLabel({}), 'unknown');
});

test('buildProjects keeps waitingCount null when inbox could not be read', () => {
  const sessions = [makeSession({ id: 's1', workspace_id: 'default' })];
  const projects = buildProjects(sessions, null, []);
  assert.equal(projects[0].name, 'Default workspace');
  assert.equal(projects[0].waitingCount, null);
  assert.deepEqual(filterProjects(projects, 'waiting'), []);
});

test('privacyLabel matches Home names and modelLabel reports unknown when empty', () => {
  assert.equal(privacyLabel('local_only'), 'Local Only');
  assert.equal(privacyLabel('fleet'), 'Fleet only');
  assert.equal(privacyLabel('self_hosted'), 'Self-hosted only');
  assert.equal(privacyLabel('api_ok'), 'API allowed');
  assert.equal(privacyLabel(null), 'Unknown');
  assert.equal(privacyLabel(42), 'Unknown');
  assert.equal(modelLabel(''), 'unknown');
  assert.equal(modelLabel(null), 'unknown');
  assert.equal(modelLabel('qwen3-4b-local'), 'qwen3-4b-local');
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

test('formatRelativeTime and formatCheckedTime format plain-language times', () => {
  const now = Date.parse('2026-12-23T08:10:00Z');
  assert.equal(formatRelativeTime('2026-12-23T08:09:40Z', now), 'Just now');
  assert.equal(formatRelativeTime('2026-12-23T08:05:00Z', now), '5m ago');
  assert.equal(formatRelativeTime('2026-12-23T05:10:00Z', now), '3h ago');
  assert.equal(formatRelativeTime('2026-12-21T08:10:00Z', now), '2d ago');
  assert.equal(formatRelativeTime('not-a-date', now), 'Unknown time');
  assert.equal(formatCheckedTime(new Date(2026, 11, 23, 8, 5)), 'Checked 08:05');
});

test('openRequestCount counts open cards only', () => {
  assert.equal(openRequestCount([{ status: 'open' }, { status: 'done' }]), 1);
});

test('namedFailure names the thing once', () => {
  assert.equal(namedFailure('Could not create "A"', ''), 'Could not create "A".');
  assert.equal(namedFailure('Could not create "A"', 'Busy'), 'Could not create "A". Busy');
  assert.equal(namedFailure('Could not create "A"', 'Could not create "A" (500)'), 'Could not create "A" (500)');
});

// A request that the test ends by hand, and a guard so a fault cannot hang.
function held() {
  let end;
  const promise = new Promise((resolve, reject) => {
    end = { resolve, reject };
  });
  return { create: () => promise, ...end };
}

function within(promise) {
  let timer;
  const late = new Promise((_resolve, reject) => {
    timer = setTimeout(() => reject(new Error('still pending after 1000 ms')), 1000);
  });
  return Promise.race([promise, late]).finally(() => clearTimeout(timer));
}

const failure = () => 'Could not create "A".';

test('a chat request is not sent twice, also after its form was closed', async () => {
  const sends = chatSends();
  const first = held();
  let count = 0;
  const create = () => {
    count += 1;
    return first.create();
  };
  const running = sends.send('A', create, () => null, failure);
  sends.leave();
  assert.deepEqual(sends.get().sending, { title: 'A', left: true });
  assert.equal(await within(sends.send('A', create, () => null, failure)), false);
  assert.equal(count, 1);
  first.resolve();
  assert.equal(await within(running), true);
  assert.deepEqual(sends.get(), { sending: null, failed: [] });
});

test('a late failure is kept until dismissed, an open form takes its own', async () => {
  const sends = chatSends();
  const fail = async () => {
    throw new Error('no');
  };
  let said = '';
  await sends.send('A', fail, () => (m) => { said = m; }, failure);
  assert.equal(said, 'Could not create "A".');
  assert.deepEqual(sends.get().failed, []);

  let told = 0;
  const stop = sends.subscribe(() => { told += 1; });
  await sends.send('A', fail, () => null, failure);
  await sends.send('B', fail, () => null, () => 'B failed');
  await sends.send('C', async () => {}, () => null, failure);
  assert.deepEqual(sends.get().failed, ['Could not create "A".', 'B failed']);
  assert.ok(told > 0);
  stop();
  sends.dismiss(0);
  assert.deepEqual(sends.get().failed, ['B failed']);
});
