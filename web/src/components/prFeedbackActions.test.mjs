import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  agentChoice,
  agentProgress,
  workingAgents,
  buildFetchPayload,
  buildIngestPayload,
  isCommitSha,
  isValidBranch,
  isValidRepo,
  parseSnapshotJson,
} from './prFeedbackActions.ts';
import { answer, button, elements, find, gateway, mount, words } from '../mobile/shell/testing/screenStand.mjs';

const { PrFeedbackPanel } = await import('./PrFeedbackPanel.tsx');

const VALID_SHA_40 = 'a'.repeat(40);
const VALID_SHA_64 = '0123456789abcdef'.repeat(4);

const SNAPSHOT_KEYS = new Set([
  'repo',
  'pr_number',
  'head_sha',
  'branch',
  'mergeable',
  'check_runs',
  'comments',
  'local_git',
]);
const CHECK_KEYS = new Set(['name', 'conclusion']);
const COMMENT_KEYS = new Set(['kind', 'author_login', 'author_association', 'body']);
const LOCAL_GIT_KEYS = new Set(['repo_path', 'base_sha']);
const FETCH_KEYS = new Set(['repo', 'pr_number', 'session_id', 'manifest_id']);

describe('prFeedbackActions validators', () => {
  it('validates owner/name repos accurately', () => {
    assert.equal(isValidRepo('org/repo'), true);
    assert.equal(isValidRepo('my-org_1/my.repo-2'), true);
    assert.equal(isValidRepo('  org/repo  '), true);
    for (const bad of ['', 'repo', 'a/b/c', '/repo', 'org/', '../repo', 'org/..', 'org/bad repo']) {
      assert.equal(isValidRepo(bad), false, `expected invalid repo: ${bad}`);
    }
  });

  it('validates 40 and 64 char lowercase hex commit SHAs', () => {
    assert.equal(isCommitSha(VALID_SHA_40), true);
    assert.equal(isCommitSha(VALID_SHA_64), true);
    for (const bad of ['', 'abc123', 'A'.repeat(40), 'g'.repeat(40), 'a'.repeat(41), 'a'.repeat(63)]) {
      assert.equal(isCommitSha(bad), false, `expected invalid sha: ${bad}`);
    }
  });

  it('validates branch names accurately', () => {
    assert.equal(isValidBranch('main'), true);
    assert.equal(isValidBranch('feature/fix-38'), true);
    for (const bad of ['', '-lead', '/lead', 'trail/', 'a.lock', 'a..b', 'a//b', 'has space']) {
      assert.equal(isValidBranch(bad), false, `expected invalid branch: ${bad}`);
    }
  });
});

describe('buildIngestPayload', () => {
  it('builds a valid payload with check run and comment and zero unknown keys', () => {
    const res = buildIngestPayload({
      repo: '  acme/tool  ',
      pr_number: '42',
      head_sha: `  ${VALID_SHA_40}  `,
      branch: '  feat/pr-feedback  ',
      mergeable: 'conflicting',
      check_name: '  CI / tests  ',
      check_conclusion: 'failure',
      comment_kind: 'review',
      author_login: '  reviewer  ',
      author_association: '  MEMBER  ',
      comment_body: '  Please add a unit test.  ',
    });
    assert.equal(res.ok, true);
    assert.deepEqual(res.payload, {
      repo: 'acme/tool',
      pr_number: 42,
      head_sha: VALID_SHA_40,
      branch: 'feat/pr-feedback',
      mergeable: 'conflicting',
      check_runs: [{ name: 'CI / tests', conclusion: 'failure' }],
      comments: [
        {
          kind: 'review',
          author_login: 'reviewer',
          author_association: 'MEMBER',
          body: 'Please add a unit test.',
        },
      ],
    });
    for (const k of Object.keys(res.payload)) {
      assert.ok(SNAPSHOT_KEYS.has(k), `unexpected key: ${k}`);
    }
    for (const c of res.payload.check_runs ?? []) {
      for (const k of Object.keys(c)) assert.ok(CHECK_KEYS.has(k), `unexpected check key: ${k}`);
    }
    for (const c of res.payload.comments ?? []) {
      for (const k of Object.keys(c)) assert.ok(COMMENT_KEYS.has(k), `unexpected comment key: ${k}`);
    }
  });

  it('omits optional fields when blank', () => {
    const res = buildIngestPayload({
      repo: 'acme/tool',
      pr_number: 7,
      head_sha: VALID_SHA_64,
      branch: '   ',
      mergeable: '',
      check_name: '',
      check_conclusion: '',
      author_login: '',
      comment_body: '',
    });
    assert.equal(res.ok, true);
    assert.deepEqual(res.payload, {
      repo: 'acme/tool',
      pr_number: 7,
      head_sha: VALID_SHA_64,
    });
    assert.equal('branch' in res.payload, false);
    assert.equal('mergeable' in res.payload, false);
    assert.equal('check_runs' in res.payload, false);
    assert.equal('comments' in res.payload, false);
  });

  it('rejects bad repo, bad PR number, bad SHA, bad branch, and bad merge state', () => {
    const base = { repo: 'acme/tool', pr_number: '1', head_sha: VALID_SHA_40 };
    assert.equal(buildIngestPayload({ ...base, repo: 'bad' }).ok, false);
    for (const badPr of ['', '0', '-1', '1.5', 'abc', '1000000001']) {
      assert.equal(buildIngestPayload({ ...base, pr_number: badPr }).ok, false, `pr=${badPr}`);
    }
    assert.equal(buildIngestPayload({ ...base, head_sha: 'deadbeef' }).ok, false);
    assert.equal(buildIngestPayload({ ...base, branch: '../oops' }).ok, false);
    assert.equal(buildIngestPayload({ ...base, mergeable: 'broken' }).ok, false);
  });

  it('allows comment-only, merge-only, and branch-only payloads when check fields are blank', () => {
    const base = { repo: 'acme/tool', pr_number: '1', head_sha: VALID_SHA_40, check_name: '', check_conclusion: '' };

    const commentOnly = buildIngestPayload({ ...base, comment_body: 'Looks good, small nit.' });
    assert.equal(commentOnly.ok, true);
    assert.equal('check_runs' in commentOnly.payload, false);
    assert.equal(commentOnly.payload.comments?.length, 1);

    const mergeOnly = buildIngestPayload({ ...base, mergeable: 'conflicting' });
    assert.equal(mergeOnly.ok, true);
    assert.equal('check_runs' in mergeOnly.payload, false);
    assert.equal(mergeOnly.payload.mergeable, 'conflicting');

    const branchOnly = buildIngestPayload({ ...base, branch: 'feat/only-branch' });
    assert.equal(branchOnly.ok, true);
    assert.equal('check_runs' in branchOnly.payload, false);
    assert.equal(branchOnly.payload.branch, 'feat/only-branch');
  });

  it('rejects check conclusion without check name', () => {
    const res = buildIngestPayload({
      repo: 'acme/tool',
      pr_number: '1',
      head_sha: VALID_SHA_40,
      check_name: '   ',
      check_conclusion: 'failure',
    });
    assert.equal(res.ok, false);
    assert.match(res.error, /needs a name/i);
  });

  it('enforces multibyte UTF-8 byte-length caps matching backend', () => {
    const base = { repo: 'acme/tool', pr_number: '1', head_sha: VALID_SHA_40 };
    // 'é' is 2 bytes in UTF-8: 501 chars = 1002 bytes (> 1000), 21 chars = 42 bytes (> 40), 51 chars = 102 bytes (> 100)
    const nameTooLong = buildIngestPayload({ ...base, check_name: 'é'.repeat(501), check_conclusion: 'failure' });
    assert.equal(nameTooLong.ok, false);
    assert.match(nameTooLong.error, /bytes/i);

    const conclTooLong = buildIngestPayload({ ...base, check_name: 'ci', check_conclusion: 'é'.repeat(21) });
    assert.equal(conclTooLong.ok, false);
    assert.match(conclTooLong.error, /bytes/i);

    const loginTooLong = buildIngestPayload({ ...base, author_login: 'é'.repeat(51), comment_body: 'hi' });
    assert.equal(loginTooLong.ok, false);
    assert.match(loginTooLong.error, /bytes/i);

    const assocTooLong = buildIngestPayload({ ...base, author_association: 'é'.repeat(21), comment_body: 'hi' });
    assert.equal(assocTooLong.ok, false);
    assert.match(assocTooLong.error, /bytes/i);
  });

  it('rejects empty feedback text when comment fields are supplied or requested', () => {
    const base = { repo: 'acme/tool', pr_number: '1', head_sha: VALID_SHA_40 };
    const withAuthor = buildIngestPayload({ ...base, author_login: 'alice', comment_body: '   ' });
    assert.equal(withAuthor.ok, false);
    assert.match(withAuthor.error, /empty/i);

    const withFlag = buildIngestPayload({ ...base, include_comment: true, comment_body: '' });
    assert.equal(withFlag.ok, false);
    assert.match(withFlag.error, /empty/i);
  });
});

describe('a check name with no result chosen', () => {
  it('asks for the result and builds nothing', () => {
    const res = buildIngestPayload({ repo: 'acme/tool', pr_number: '1', head_sha: VALID_SHA_40, check_name: 'build', check_conclusion: '' });
    assert.equal(res.ok, false);
    assert.match(res.error, /Choose the result of the check/);
  });
});

/** The panel with its add form open, and every body it posted. */
async function panel(post) {
  const posted = [];
  gateway({
    'GET /api/pr-feedback/items': () => ({ items: [] }),
    'POST /api/pr-feedback/ingest': () => post(),
    'POST /api/pr-feedback/fetch': () => post(),
  });
  const inner = globalThis.fetch;
  globalThis.fetch = (url, init) => {
    if (init?.body) posted.push({ url, body: JSON.parse(init.body) });
    return inner(url, init);
  };
  const view = mount(PrFeedbackPanel, { activeSessionId: 'chat-1' });
  await view.settle();
  const press = async (label) => {
    button(view.tree, label).props.onClick();
    await view.settle();
  };
  const field = (label) => find(view.tree, (e) => e.props['aria-label'] === label);
  const type = async (label, value) => {
    field(label).props.onChange({ target: { value } });
    await view.settle();
  };
  const submit = async () => {
    find(view.tree, (e) => e.type === 'form').props.onSubmit({ preventDefault() {} });
    await view.settle();
  };
  const text = () => words(view.tree);
  const role = (name) => words(elements(view.tree).filter((e) => e.props.role === name));
  await press('Add or fetch PR');
  return { view, posted, press, field, type, submit, text, role };
}

const REPO = 'Repository';
const NUMBER = 'Pull request number';
const COMMIT = 'Latest commit of the pull request (full id)';
const CHECK = 'Check name';
const RESULT = 'Check result';
const LOGIN = 'Author login';
const BODY = 'Comment text';
const JSON_BOX = 'Snapshot JSON';
const GOOD = JSON.stringify({ repo: 'acme/tool', pr_number: 1, head_sha: VALID_SHA_40 });
const lost = () => Promise.reject(new TypeError('Failed to fetch'));

const fill = async (p) => {
  await p.type(REPO, 'acme/tool');
  await p.type(NUMBER, '1');
  await p.type(COMMIT, VALID_SHA_40);
  await p.type(CHECK, 'build');
  await p.type(RESULT, 'failure');
  await p.type(LOGIN, 'someone');
  await p.type(BODY, 'Please look');
};
const kept = (p) => [p.field(CHECK).props.value, p.field(LOGIN).props.value, p.field(BODY).props.value];
const TYPED = ['build', 'someone', 'Please look'];

describe('the PR feedback forms', () => {
  it('send nothing for a check with no result', async () => {
    const p = await panel(() => ({ created: 1, duplicates: 0 }));
    await fill(p);
    await p.type(RESULT, '');
    await p.submit();
    assert.equal(p.posted.length, 0);
    assert.match(p.role('alert'), /Choose the result of the check/);
    p.view.unmount();
  });

  it('keep the other form’s words after pasted JSON was added', async () => {
    const p = await panel(() => ({ created: 1, duplicates: 0 }));
    await fill(p);
    await p.press('Paste JSON');
    await p.type(JSON_BOX, GOOD);
    await p.submit();
    assert.equal(p.field(JSON_BOX).props.value, '');
    await p.press('Add snapshot');
    assert.deepEqual(kept(p), TYPED);
    p.view.unmount();
  });

  it('say a lost answer is unconfirmed, and keep the words', async () => {
    for (const given of [lost, () => null]) {
      const p = await panel(given);
      await fill(p);
      await p.submit();
      assert.match(p.role('alert'), /Could not confirm that it was added: it may have been\./);
      assert.doesNotMatch(p.role('alert'), /Failed to fetch/);
      assert.deepEqual(kept(p), TYPED);
      p.view.unmount();
    }
  });

  it('keep the words when the answer has no counts', async () => {
    for (const mode of ['form', 'json']) {
      const p = await panel(() => ({}));
      await fill(p);
      if (mode === 'json') {
        await p.press('Paste JSON');
        await p.type(JSON_BOX, GOOD);
      }
      await p.submit();
      assert.match(p.role('alert'), /it may have been\. The answer was lost or did not say what was added\./);
      if (mode === 'json') assert.equal(p.field(JSON_BOX).props.value, GOOD);
      else assert.deepEqual(kept(p), TYPED);
      p.view.unmount();
    }
  });

  it('keep a refusal as the gateway said it', async () => {
    const p = await panel(() => answer(403, { error: 'Refused for a made-up reason.' }));
    await fill(p);
    await p.submit();
    assert.equal(p.role('alert'), 'Refused for a made-up reason.');
    p.view.unmount();
  });

  it('say after a fetch what is not read', async () => {
    const p = await panel(() => ({ created: 2, duplicates: 0, unread: { comments_left_out: 0, checks_left_out: 0, lists_cut_off: [] } }));
    await p.press('Fetch from GitHub');
    const summary = 'A review without text is not added.';
    assert.ok(words(p.view.tree).includes(summary), 'before the fetch');
    await p.type(REPO, 'acme/tool');
    await p.type(NUMBER, '1');
    await p.type('Approved network entry for api.github.com (its ID)', 'entry-1');
    await p.submit();
    assert.match(p.role('status'), /Fetched from GitHub: 2 new, 0 duplicates\. Only finished checks are read, at most 200 of them\./);
    assert.ok(p.role('status').includes(summary), 'after the fetch');
    p.view.unmount();
  });

  it('say after a fetch what was left out, and when the answer does not tell', async () => {
    const cases = [
      [
        { comments_left_out: 12, checks_left_out: 3, lists_cut_off: ['reviews'] },
        /At least 12 older comments or reviews were left out\. Check runs not read: 3\. Only the first 500 reviews were read; newer ones may be missing\./,
      ],
      [undefined, /The gateway did not say whether anything was left out\./],
    ];
    for (const [unread, said] of cases) {
      const p = await panel(() => ({ created: 1, duplicates: 0, unread }));
      await p.press('Fetch from GitHub');
      await p.type(REPO, 'acme/tool');
      await p.type(NUMBER, '1');
      await p.type('Approved network entry for api.github.com (its ID)', 'entry-1');
      await p.submit();
      assert.match(p.role('status'), said);
      p.view.unmount();
    }
  });

  it('announce a success, and name every field', async () => {
    const p = await panel(() => ({ created: 1, duplicates: 0 }));
    await fill(p);
    await p.submit();
    assert.match(p.role('status'), /Snapshot added: 1 new/);
    for (const mode of ['Add snapshot', 'Paste JSON', 'Fetch from GitHub']) {
      await p.press(mode);
      for (const e of elements(p.view.tree).filter((e) => ['input', 'select', 'textarea'].includes(e.type))) {
        assert.ok(e.props['aria-label'], `${mode}: ${e.props.placeholder ?? e.type} has no label`);
      }
      // Pasted JSON names the fields of its format.
      if (mode !== 'Paste JSON') assert.doesNotMatch(p.text(), /SHA|manifest/i);
    }
    p.view.unmount();
  });
});

describe('merge readiness', () => {
  it('is read from the gateway when opened, says what is not known and asks for nothing typed', async () => {
    const asked = [];
    const pr = (fetched_at) => ({ repo: 'acme/tool', pr_number: 3, head_sha: VALID_SHA_40, fetched_at, ready: false, reasons: ['Your approval in TOOL: not known.'] });
    gateway({
      'GET /api/pr-feedback/items': () => ({ items: [] }),
      'GET /api/pr-feedback/readiness': () => ({
        prs: [pr(null), { ...pr('2026-12-01T10:00:00Z'), pr_number: 4, as_of: ['Check runs read: 2.'] }],
      }),
    });
    const inner = globalThis.fetch;
    globalThis.fetch = (url, init) => {
      asked.push(`${init?.method ?? 'GET'} ${url}`);
      return inner(url, init);
    };
    const view = mount(PrFeedbackPanel);
    await view.settle();
    assert.deepEqual(asked, ['GET /api/pr-feedback/items']);
    button(view.tree, 'Merge readiness check (advisory)').props.onClick();
    await view.settle();
    assert.deepEqual(asked, ['GET /api/pr-feedback/items', 'GET /api/pr-feedback/readiness']);
    const text = words(view.tree);
    assert.match(text, /acme\/tool #3 · Not ready \(advisory only\)/);
    assert.match(text, /Last fetch from GitHub: not known/);
    assert.match(text, /As of the last fetch, .*Check runs read: 2\./);
    assert.match(text, /Your approval in TOOL: not known\./);
    assert.equal(elements(view.tree).filter((e) => ['textarea', 'form'].includes(e.type)).length, 0);
    view.unmount();
  });
});

const AT = '2026-12-01T10:00:00Z';
const ASKED = { action: 'ask_agent_to_fix', status: 'approved', route_to: 'agent:p1', agent_read_at: null, agent_state: null, agent_state_at: null, agent_commit: null };
const SAID = new Date(AT).toLocaleString();

describe('agentProgress', () => {
  it('says what is known about a request, with its time', () => {
    const cases = [
      [{}, 'Waiting for the agent to read it'],
      [{ agent_read_at: AT }, `The agent has read it (${SAID})`],
      [{ agent_read_at: AT, agent_state: 'working', agent_state_at: AT }, `The agent says it is working on it (${SAID})`],
      [{ agent_state: 'done', agent_state_at: AT }, `The agent says it is done (not checked by TOOL) (${SAID})`],
      [{ agent_state: 'done', agent_state_at: AT, agent_commit: 'b'.repeat(40) }, `The agent says it is done (not checked by TOOL), commit ${'b'.repeat(12)} (${SAID})`],
      [{ agent_state: 'could_not', agent_state_at: AT }, `The agent says it could not do it (${SAID})`],
      [{ agent_state: 'could_not' }, 'The agent says it could not do it (time not known)'],
    ];
    for (const [change, words] of cases) assert.equal(agentProgress({ ...ASKED, ...change }), words);
  });

  it('says not known for what it does not understand, never done', () => {
    for (const change of [{ agent_state: 'finished' }, { agent_state: '' }, { agent_state: undefined }, { agent_read_at: undefined }]) {
      assert.equal(agentProgress({ ...ASKED, ...change }), 'What the agent has done with this is not known', JSON.stringify(change));
    }
  });

  it('is only for an approved request that went to an agent', () => {
    for (const change of [{ action: 'rerun_checks' }, { status: 'awaiting_approval' }, { status: 'dismissed' }, { route_to: 'owner' }]) {
      assert.equal(agentProgress({ ...ASKED, ...change }), null, JSON.stringify(change));
    }
  });
});

describe('the list of PR feedback', () => {
  it('shows the request’s progress in place of “not run yet”, and keeps it for other actions', async () => {
    const item = (id, change) => ({ id, repo: 'acme/tool', pr_number: 1, head_sha: VALID_SHA_40, author_login: '', body_redacted: 'x', flags: [], class: 'ci_failure', classified_by: 'structured', ...ASKED, ...change });
    gateway({ 'GET /api/pr-feedback/items': () => ({ items: [item('a', {}), item('b', { action: 'rerun_checks' })] }) });
    const view = mount(PrFeedbackPanel);
    await view.settle();
    const text = words(view.tree);
    assert.match(text, /Waiting for the agent to read it/);
    assert.equal(text.split('Approved (not run yet)').length - 1, 1);
    view.unmount();
  });

  it('says after Confirm what the gateway says', async () => {
    const note = 'Agent coder can read this request now.';
    const waiting = { id: 'a', repo: 'acme/tool', pr_number: 1, head_sha: VALID_SHA_40, author_login: '', body_redacted: 'x', flags: [], class: 'ci_failure', classified_by: 'structured', ...ASKED, status: 'awaiting_approval', approval_id: 'ap' };
    gateway({
      'GET /api/pr-feedback/items': () => ({ items: [waiting] }),
      'POST /api/pr-feedback/items/a/decide': () => ({ note }),
    });
    const view = mount(PrFeedbackPanel);
    await view.settle();
    button(view.tree, 'Confirm approval').props.onClick();
    await view.settle();
    assert.equal(words(elements(view.tree).filter((e) => e.props.role === 'status')), note);
    view.unmount();
  });
});

const token = (id, change) => ({ id, kind: 'agent', agent_id: 'coder', active: true, revoked_at: null, caps: ['pr.requests'], ...change });

describe('the agents an item can be sent to', () => {
  it('are the agent tokens that still work', () => {
    const rows = [
      token('a', {}),
      token('revoked', { active: false, revoked_at: 5 }),
      token('expired', { active: false }),
      token('owner', { kind: 'owner_session' }),
      token('phone', { kind: 'device' }),
      token('b', { agent_id: 'other', caps: ['tools.call'] }),
    ];
    assert.deepEqual(workingAgents(rows), [
      { id: 'a', agent_id: 'coder', mayRead: true },
      { id: 'b', agent_id: 'other', mayRead: false },
    ]);
  });

  it('are named with the permission, and by id too where a name is shared', () => {
    const all = workingAgents([token('11111111-a', {}), token('22222222-b', { caps: [] }), token('c', { agent_id: 'solo', caps: null })]);
    assert.deepEqual(
      all.map((a) => agentChoice(a, all)),
      [
        'coder (11111111): may read fix requests',
        'coder (22222222): may not read fix requests (needs the Pull request fixes permission)',
        'solo: not known whether it may read fix requests',
      ],
    );
  });
});

/** The panel with one item in the owner's inbox, the agents answered by `principals`. */
async function sending(principals, route = () => ({ status: 'open' })) {
  const asked = [];
  const posted = [];
  const mineItem = { id: 'a', repo: 'acme/tool', pr_number: 1, head_sha: VALID_SHA_40, author_login: '', body_redacted: 'x', flags: [], class: 'ci_failure', classified_by: 'structured', route_to: 'owner', status: 'open' };
  let sent = false;
  gateway({
    'GET /api/pr-feedback/items': () => ({ items: [sent ? { ...mineItem, route_to: 'agent:p1' } : mineItem] }),
    'GET /api/principals?with_counts=true': () => principals(),
    'POST /api/pr-feedback/items/a/route': () => route(),
  });
  const inner = globalThis.fetch;
  globalThis.fetch = (url, init) => {
    asked.push(url);
    if (init?.body) {
      posted.push(JSON.parse(init.body));
      sent = true;
    }
    return inner(url, init);
  };
  const view = mount(PrFeedbackPanel);
  await view.settle();
  const press = async (label) => {
    button(view.tree, label).props.onClick();
    await view.settle();
  };
  const select = () => find(view.tree, (e) => e.props['aria-label'] === 'Agent');
  const choose = async (value) => {
    select().props.onChange({ target: { value } });
    await view.settle();
  };
  const said = () => words(elements(view.tree).filter((e) => ['status', 'alert'].includes(e.props.role)));
  return { view, asked, posted, press, select, choose, said, text: () => words(view.tree) };
}

const two = () => ({ principals: [token('p1', {}), token('p2', { agent_id: 'other' })] });

describe('sending an item to an agent', () => {
  it('reads the agents only when opened, chooses none and posts the one chosen', async () => {
    const p = await sending(two);
    assert.equal(p.asked.some((url) => url.startsWith('/api/principals')), false);
    await p.press('Send to an agent');
    assert.equal(p.select().props.value, '');
    assert.equal(button(p.view.tree, 'Send').props.disabled, true);
    await p.choose('p1');
    await p.press('Send');
    assert.deepEqual(p.posted, [{ to: 'agent', principal_id: 'p1' }]);
    assert.match(p.said(), /Sent to agent coder\. It is open in the agent’s inbox\./);
    assert.match(p.text(), /sent to agent coder/);
    p.view.unmount();
  });

  it('says held apart from open, and a lost or unclear answer as unconfirmed', async () => {
    for (const [route, said] of [
      [() => ({ status: 'held' }), /It is held: that agent’s inbox is full\./],
      [() => ({}), /Could not confirm that it was sent: it may have been\./],
      [() => Promise.reject(new TypeError('Failed to fetch')), /Could not confirm that it was sent: it may have been\./],
    ]) {
      const p = await sending(two, route);
      await p.press('Send to an agent');
      await p.choose('p1');
      await p.press('Send');
      assert.match(p.said(), said);
      p.view.unmount();
    }
  });

  it('tells reading, failed and no agent apart', async () => {
    const waiting = await sending(() => new Promise(() => {}));
    await waiting.press('Send to an agent');
    assert.match(waiting.said(), /Reading the agents…/);
    waiting.view.unmount();

    let answers = false;
    const failed = await sending(() => (answers ? two() : answer(500, { error: 'Broken.' })));
    await failed.press('Send to an agent');
    assert.match(failed.said(), /Could not read the agents\. Broken\./);
    assert.doesNotMatch(failed.said(), /No agent has a working token/);
    answers = true;
    await failed.press('Try again');
    assert.ok(failed.select());
    failed.view.unmount();

    const none = await sending(() => ({ principals: [] }));
    await none.press('Send to an agent');
    assert.match(none.said(), /No agent has a working token\. Issue one on the Terminal page/);
    none.view.unmount();
  });
});

describe('parseSnapshotJson', () => {
  it('parses a full valid snapshot JSON with local_git and zero unknown keys', () => {
    const res = parseSnapshotJson(
      JSON.stringify({
        repo: 'acme/tool',
        pr_number: 12,
        head_sha: VALID_SHA_40,
        branch: 'fix/one',
        mergeable: 'clean',
        check_runs: [{ name: 'build', conclusion: 'failure' }],
        comments: [{ kind: 'issue', author_login: 'bob', author_association: 'OWNER', body: 'Check logs' }],
        local_git: { repo_path: 'tool', base_sha: VALID_SHA_64 },
      }),
    );
    assert.equal(res.ok, true);
    for (const k of Object.keys(res.payload)) {
      assert.ok(SNAPSHOT_KEYS.has(k), `unexpected key: ${k}`);
    }
    if (res.payload.local_git) {
      for (const k of Object.keys(res.payload.local_git)) {
        assert.ok(LOCAL_GIT_KEYS.has(k), `unexpected local_git key: ${k}`);
      }
    }
  });

  it('rejects invalid JSON, empty input, unknown fields, and empty comment body', () => {
    assert.equal(parseSnapshotJson('   ').ok, false);
    assert.equal(parseSnapshotJson('{bad').ok, false);
    assert.equal(parseSnapshotJson('[]').ok, false);

    const unknownTop = parseSnapshotJson(
      JSON.stringify({ repo: 'a/b', pr_number: 1, head_sha: VALID_SHA_40, extra: true }),
    );
    assert.equal(unknownTop.ok, false);
    assert.match(unknownTop.error, /unknown field/i);

    const unknownComment = parseSnapshotJson(
      JSON.stringify({
        repo: 'a/b',
        pr_number: 1,
        head_sha: VALID_SHA_40,
        comments: [{ kind: 'review', author_login: 'x', body: 'hi', foo: 1 }],
      }),
    );
    assert.equal(unknownComment.ok, false);
    assert.match(unknownComment.error, /unknown field/i);

    const emptyComment = parseSnapshotJson(
      JSON.stringify({
        repo: 'a/b',
        pr_number: 1,
        head_sha: VALID_SHA_40,
        comments: [{ kind: 'review', author_login: 'x', body: '   ' }],
      }),
    );
    assert.equal(emptyComment.ok, false);
    assert.match(emptyComment.error, /empty/i);
  });
});

describe('buildFetchPayload', () => {
  it('builds a valid strict FetchReq payload with zero unknown keys', () => {
    const res = buildFetchPayload({
      repo: '  acme/tool  ',
      pr_number: '99',
      session_id: '  sess-1  ',
      manifest_id: '  eg_github  ',
    });
    assert.equal(res.ok, true);
    assert.deepEqual(res.payload, {
      repo: 'acme/tool',
      pr_number: 99,
      session_id: 'sess-1',
      manifest_id: 'eg_github',
    });
    for (const k of Object.keys(res.payload)) {
      assert.ok(FETCH_KEYS.has(k), `unexpected fetch key: ${k}`);
    }
  });

  it('rejects missing or invalid fields', () => {
    const base = { repo: 'acme/tool', pr_number: '1', session_id: 's1', manifest_id: 'm1' };
    assert.equal(buildFetchPayload({ ...base, repo: '' }).ok, false);
    assert.equal(buildFetchPayload({ ...base, pr_number: '0' }).ok, false);
    assert.equal(buildFetchPayload({ ...base, session_id: '   ' }).ok, false);
    assert.equal(buildFetchPayload({ ...base, manifest_id: '' }).ok, false);
  });
});
