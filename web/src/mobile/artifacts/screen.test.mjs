import assert from 'node:assert/strict';
import { beforeEach, describe, it } from 'node:test';
import { button, elements, find, held, mount, words } from '../shell/testing/screenStand.mjs';
import { paired, signedOut } from '../shell/reach.ts';

let leaving = [];
globalThis.window.addEventListener = (type, run) => type === 'beforeunload' && leaving.push(run);
const { default: ArtifactsScreen } = await import('./ArtifactsScreen.tsx');
const { createDocument, forgetUnsaved, hasUnsavedWork, library } = await import('./library.ts');

let shown = [];
globalThis.document.addEventListener = (type, run) => type === 'visibilitychange' && shown.push(run);
let stored = [];
globalThis.localStorage.setItem = (key, value) => stored.push([key, value]);

const AT = '2026-12-27T10:00:00+00:00';
const json = (status, body) => new Response(status === 204 ? null : JSON.stringify(body), { status });

/** A stand-in for TOOL's document routes. `instead` answers a route otherwise, once set. */
function tool(seed = {}) {
  const docs = new Map();
  const t = { docs, calls: [], sent: [], instead: {} };
  const info = (d) => ({
    id: d.id,
    kind: d.kind,
    title: d.title,
    version: d.versions.length,
    created_at: AT,
    created_by: d.versions[0].by,
    updated_at: AT,
    updated_by: d.versions.at(-1).by,
  });
  const meta = (v, i) => ({ version: i + 1, note: v.note, made_at: AT, made_by: v.by });
  t.add = (id, title, ...texts) =>
    docs.set(id, { id, kind: 'doc', title, versions: texts.map((content) => ({ content, note: '', by: 'owner:11112222' })) });
  t.save = (id, content, note = '', by = 'owner:99998888') => docs.get(id).versions.push({ content, note, by });
  for (const [id, [title, ...texts]] of Object.entries(seed)) t.add(id, title, ...texts);

  const serve = (method, url, body) => {
    const [path, query] = url.split('?');
    const [id, , n] = path.split('/').slice(3);
    const d = docs.get(id);
    if (method === 'GET' && !id) return json(200, { documents: [...docs.values()].map(info) });
    if (method === 'POST' && !id) {
      const made = `new${docs.size}`;
      docs.set(made, { id: made, kind: body.kind, title: body.title, versions: [{ content: body.content, note: body.note, by: 'owner' }] });
      return json(201, { document: info(docs.get(made)) });
    }
    if (!d) return json(404, { error: 'That document does not exist.' });
    if (method === 'DELETE') {
      const decided = Number(new URLSearchParams(query).get('base_version'));
      if (decided !== d.versions.length) return json(409, { error: 'Not deleted: the document has a newer version.' });
      docs.delete(id);
      return json(204);
    }
    if (method === 'GET' && n) return json(200, { version: { ...meta(d.versions[n - 1], n - 1), content: d.versions[n - 1].content } });
    if (method === 'GET') return json(200, { document: info(d), content: d.versions.at(-1).content, versions: d.versions.map(meta) });
    if (body.base_version !== d.versions.length) return json(409, { error: 'Not saved: the document has a newer version.' });
    d.versions.push({ content: body.content, note: body.note, by: 'owner' });
    return json(201, { document: info(d) });
  };

  globalThis.fetch = async (url, init) => {
    const method = init?.method ?? 'GET';
    const key = `${method} ${url}`;
    const body = init?.body ? JSON.parse(init.body) : undefined;
    t.calls.push(key);
    if (method !== 'GET') t.sent.push([key, body]);
    if (t.instead[key]) return t.instead[key](() => serve(method, url, body));
    return serve(method, url, body);
  };
  return t;
}

async function open() {
  shown = [];
  const view = mount(ArtifactsScreen);
  await view.settle();
  const p = {
    view,
    text: () => words(view.tree),
    all: () => elements(view.tree),
    by: (id) => find(view.tree, (e) => e.props.id === id),
    sheet: () => elements(view.tree).find((e) => e.props.title !== undefined && e.props.onClose),
    async press(label) {
      const b = find(view.tree, (e) => e.type === 'button' && (e.props['aria-label'] === label || words(e).trim() === label));
      assert.ok(!b.props.disabled, `${label} is off`);
      b.props.onClick();
      await view.settle();
    },
    async type(id, value) {
      p.by(id).props.onChange({ target: { value } });
      await view.settle();
    },
    async yours() {
      find(view.tree, (e) => e.type === 'button' && words(e).startsWith('Yours')).props.onClick();
      await view.settle();
    },
    async openDoc(title) {
      await p.yours();
      await p.press(`Open ${title}`);
    },
    async edit(title, value) {
      await p.openDoc(title);
      await p.press('Edit');
      await p.type('m-art-body', value);
    },
    async submit() {
      find(view.tree, (e) => e.type === 'form').props.onSubmit({ preventDefault() {} });
      await view.settle();
    },
    async close() {
      p.sheet().props.onClose();
      await view.settle();
    },
  };
  return p;
}

const lost = () => Promise.reject(new TypeError('gone'));
const count = (t, key) => t.calls.filter((c) => c === key).length;
const posts = (t) => t.sent.map(([key]) => key);

beforeEach(() => {
  signedOut();
  forgetUnsaved();
  stored = [];
});

describe('the documents page', () => {
  it('shows what TOOL holds, on any sign-in, without fetching every document', async () => {
    const t = tool({ a: ['Plan', 'first text'], b: ['Deck', 'other text'] });
    const p = await open();
    await p.yours();
    assert.match(p.text(), /Yours \(2\)/);
    assert.match(p.text(), /Plan/);
    assert.match(p.text(), /Saved by You/);
    assert.deepEqual(t.calls, ['GET /api/artifacts']);
    assert.doesNotMatch(p.text(), /first text|Not saved by TOOL|Gone when/);
    // A preview only of what was opened.
    await p.press('Open Plan');
    await p.close();
    assert.match(p.text(), /first text/);
    assert.doesNotMatch(p.text(), /other text/);
    assert.equal(count(t, 'GET /api/artifacts/b'), 0);
    // Saved elsewhere since: what was read is not shown as the text now.
    t.save('a', 'newer text');
    shown.forEach((run) => run());
    await p.view.settle();
    assert.doesNotMatch(p.text(), /first text/);
    p.view.unmount();
  });

  it('keeps the version the words were typed over, also when a newer one is read', async () => {
    const t = tool({ a: ['Plan', 'first'] });
    const p = await open();
    await p.edit('Plan', 'mine');
    // The button as it was drawn before the newer version was known.
    const early = button(p.view.tree, 'Save as v2');
    t.save('a', 'theirs');
    shown.forEach((run) => run());
    await p.view.settle();
    early.props.onClick();
    await p.view.settle();
    assert.equal(t.sent.at(-1)[1].base_version, 1);
    assert.equal(t.docs.get('a').versions.length, 2);
    await p.type('m-art-body', 'mine, more');
    assert.ok(button(p.view.tree, 'Save mine as v3'));
    assert.equal(t.docs.get('a').versions.length, 2);
    p.view.unmount();
  });

  it('makes one document for two calls', async () => {
    const t = tool();
    const sent = { kind: 'doc', title: 'One', content: 'x', note: '' };
    await Promise.all([createDocument(sent, {}), createDocument(sent, {})]);
    assert.equal(count(t, 'POST /api/artifacts'), 1);
  });

  it('never says there are no documents before TOOL said so', async () => {
    for (const [instead, expected] of [
      [() => json(500, { error: 'Documents could not be read or saved.' }), /Documents could not be read or saved\./],
      [() => json(403, { error: 'Phone tokens can only see and decide approvals.' }), /This device may not do this\./],
      [() => json(200, { documents: [{ id: 'a' }] }), /Could not read your documents/],
      [lost, /Can't reach Harness\./],
    ]) {
      const t = tool();
      t.instead['GET /api/artifacts'] = instead;
      const p = await open();
      await p.yours();
      assert.match(p.text(), expected);
      assert.doesNotMatch(p.text(), /No documents yet|Yours \(0\)/);
      delete t.instead['GET /api/artifacts'];
      await p.press('Try again');
      assert.match(p.text(), /No documents yet/);
      p.view.unmount();
      signedOut();
    }
  });

  it('asks before the page is left only while there are unsaved words', async () => {
    tool({ a: ['Plan', 'first'] });
    const warns = () => {
      let asked = false;
      leaving.forEach((run) => run({ preventDefault: () => (asked = true) }));
      return asked;
    };
    const p = await open();
    assert.equal(warns(), false);
    await p.edit('Plan', 'second');
    assert.equal(warns(), true);
    await p.type('m-art-body', 'first');
    assert.equal(warns(), false);
    p.view.unmount();
  });

  it('says saved only once TOOL confirmed it, and sends one save for one press', async () => {
    const t = tool({ a: ['Plan', 'first'] });
    const slow = held();
    t.instead['POST /api/artifacts/a/versions'] = async (serve) => {
      await slow.promise;
      return serve();
    };
    const p = await open();
    await p.edit('Plan', 'second');
    assert.equal(hasUnsavedWork(), true);
    const save = button(p.view.tree, 'Save as v2');
    save.props.onClick();
    save.props.onClick();
    await p.view.settle();
    assert.deepEqual(t.sent, [['POST /api/artifacts/a/versions', { base_version: 1, content: 'second', note: '' }]]);
    assert.doesNotMatch(p.text(), /Saved as version/);
    assert.ok(button(p.view.tree, 'Saving…').props.disabled);
    assert.equal(hasUnsavedWork(), true);
    slow.give();
    await p.view.settle();
    assert.match(p.text(), /Saved as version 2\./);
    assert.equal(hasUnsavedWork(), false);
    assert.deepEqual(stored, []);
    p.view.unmount();
  });

  it('keeps the words after a lost answer, says so, and reads again', async () => {
    const doc = (id, version) => ({
      id,
      kind: 'doc',
      title: 'Plan',
      version,
      created_at: AT,
      created_by: 'owner',
      updated_at: AT,
      updated_by: 'owner',
    });
    for (const instead of [
      lost,
      () => json(500, {}),
      () => json(201, {}),
      () => json(201, { document: doc('other', 2) }),
      () => json(201, { document: doc('a', 7) }),
    ]) {
      const t = tool({ a: ['Plan', 'first'] });
      t.instead['POST /api/artifacts/a/versions'] = instead;
      const p = await open();
      await p.edit('Plan', 'second');
      const reads = count(t, 'GET /api/artifacts/a');
      await p.press('Save as v2');
      assert.match(p.text(), /Could not confirm that “Plan” was saved\. Your words are kept\./);
      assert.equal(p.by('m-art-body').props.value, 'second');
      assert.equal(count(t, 'GET /api/artifacts/a'), reads + 1);
      assert.equal(hasUnsavedWork(), true);
      p.view.unmount();
      signedOut();
    }
  });

  it('takes the read as the confirmation when TOOL has the words after all', async () => {
    const t = tool({ a: ['Plan', 'first'] });
    t.instead['POST /api/artifacts/a/versions'] = (serve) => {
      serve();
      return lost();
    };
    const p = await open();
    await p.edit('Plan', 'second');
    await p.type('m-art-note', 'why');
    await p.press('Save as v2');
    assert.match(p.text(), /TOOL has your words as version 2\./);
    assert.doesNotMatch(p.text(), /Could not confirm|newer version/);
    assert.equal(hasUnsavedWork(), false);
    p.view.unmount();
  });

  it('overwrites nothing that was saved meanwhile: both texts, and the person decides', async () => {
    for (const choice of ['Save mine as v3', 'Keep the saved version']) {
      const t = tool({ a: ['Plan', 'first'] });
      const p = await open();
      await p.edit('Plan', 'mine');
      t.save('a', 'theirs');
      await p.press('Save as v2');
      assert.match(p.text(), /Not saved: a newer version was saved meanwhile\. Your words are kept\./);
      assert.equal(p.by('m-art-body').props.value, 'mine');
      assert.match(p.text(), /Saved as version 2 by You:theirs/);
      assert.equal(t.docs.get('a').versions.length, 2);
      assert.ok(!p.all().some((e) => e.type === 'button' && words(e).trim() === 'Save as v3'));
      await p.press(choice);
      if (choice === 'Save mine as v3') {
        assert.deepEqual(t.sent.at(-1)[1], { base_version: 2, content: 'mine', note: '' });
        assert.equal(t.docs.get('a').versions.at(-1).content, 'mine');
      } else {
        assert.equal(t.sent.length, 1);
        assert.equal(p.by('m-art-body').props.value, 'theirs');
        assert.equal(hasUnsavedWork(), false);
      }
      p.view.unmount();
      signedOut();
    }
  });

  it('shows the gateway’s sentence for a refused text, keeps the words and stores them nowhere', async () => {
    const t = tool({ a: ['Plan', 'first'] });
    const said = 'Not saved: the text holds something that looks like a key or password. Take it out, then save again.';
    t.instead['POST /api/artifacts/a/versions'] = () => json(400, { error: said });
    const p = await open();
    await p.edit('Plan', 'key inside');
    await p.press('Save as v2');
    assert.ok(p.text().includes(said));
    assert.equal(p.by('m-art-body').props.value, 'key inside');
    assert.deepEqual(stored, []);
    p.view.unmount();
  });

  it('never lets a late answer land on another document', async () => {
    const t = tool({ a: ['Plan', 'first'], b: ['Other', 'b text'] });
    const slowSave = held();
    const slowRead = held();
    t.instead['POST /api/artifacts/a/versions'] = () => slowSave.promise.then(() => json(500, {}));
    const p = await open();
    await p.edit('Plan', 'second');
    await p.press('Save as v2');
    await p.close();
    t.instead['GET /api/artifacts/b'] = (serve) => slowRead.promise.then(serve);
    await p.press('Open Other');
    await p.close();
    await p.press('Open Plan');
    slowRead.give();
    slowSave.give();
    await p.view.settle();
    assert.equal(p.sheet().props.title, 'Plan');
    assert.doesNotMatch(words(p.sheet()), /b text|Saved as version/);
    await p.close();
    await p.press('Open Other');
    assert.doesNotMatch(words(p.sheet()), /Could not confirm/);
    p.view.unmount();
  });

  it('keeps the newer read of a document when an older one answers late', async () => {
    const t = tool({ a: ['Plan', 'first'] });
    const slow = held();
    const p = await open();
    let n = 0;
    t.instead['GET /api/artifacts/a'] = (serve) => {
      if (n++) return serve();
      const early = serve();
      return slow.promise.then(() => early);
    };
    await p.openDoc('Plan');
    t.save('a', 'newer');
    shown.forEach((run) => run());
    await p.view.settle();
    await p.press('Edit');
    slow.give();
    await p.view.settle();
    assert.equal(p.by('m-art-body').props.value, 'newer');
    p.view.unmount();
  });

  it('fetches an old version’s text only when it is opened, and restores it as a new version', async () => {
    const t = tool({ a: ['Plan', 'one', 'two'] });
    const p = await open();
    await p.openDoc('Plan');
    await p.press('History (2)');
    assert.equal(count(t, 'GET /api/artifacts/a/versions/1'), 0);
    await p.press('Diff v1 vs current');
    assert.equal(count(t, 'GET /api/artifacts/a/versions/1'), 1);
    assert.match(p.text(), /- one\+ two/);
    await p.press('Restore v1 as v3');
    assert.equal(count(t, 'GET /api/artifacts/a/versions/1'), 1);
    assert.deepEqual(t.sent, [['POST /api/artifacts/a/versions', { base_version: 2, content: 'one', note: 'Restored from v1' }]]);
    assert.match(p.text(), /Saved as version 3\./);
    p.view.unmount();
  });

  it('restores nothing while the old text cannot be read', async () => {
    const t = tool({ a: ['Plan', 'one', 'two'] });
    t.instead['GET /api/artifacts/a/versions/1'] = lost;
    const p = await open();
    await p.openDoc('Plan');
    await p.press('History (2)');
    await p.press('Restore v1 as v3');
    assert.deepEqual(t.sent, []);
    assert.match(p.text(), /Could not read version 1\./);
    p.view.unmount();
  });

  it('asks before it deletes, and names the document', async () => {
    const t = tool({ a: ['Plan', 'first'] });
    const p = await open();
    await p.openDoc('Plan');
    await p.press('Delete');
    assert.deepEqual(t.sent, []);
    assert.match(p.text(), /Delete “Plan” and all its versions\?/);
    await p.press('Cancel');
    assert.deepEqual(t.sent, []);
    await p.press('Delete');
    await p.press('Delete “Plan”');
    assert.deepEqual(posts(t), ['DELETE /api/artifacts/a?base_version=1']);
    assert.equal(p.sheet(), undefined);
    assert.match(p.text(), /Deleted “Plan”\./);
    assert.match(p.text(), /No documents yet/);
    p.view.unmount();
  });

  it('says a delete could not be confirmed when its answer is lost', async () => {
    const t = tool({ a: ['Plan', 'first'] });
    t.instead['DELETE /api/artifacts/a?base_version=1'] = lost;
    const p = await open();
    await p.openDoc('Plan');
    await p.press('Delete');
    const reads = count(t, 'GET /api/artifacts');
    await p.press('Delete “Plan”');
    assert.match(p.text(), /Could not confirm that “Plan” was deleted\./);
    assert.doesNotMatch(p.text(), /Deleted “Plan”/);
    assert.equal(count(t, 'GET /api/artifacts'), reads + 1);
    p.view.unmount();
  });

  it('makes a document in TOOL once, and keeps the words until TOOL confirmed it', async () => {
    const t = tool();
    t.instead['POST /api/artifacts'] = lost;
    const p = await open();
    await p.press('Make doc / deck');
    await p.type('m-art-outline', 'my outline');
    await p.submit();
    assert.match(p.text(), /TOOL does not list “Project Brief”\. Your words are kept\./);
    assert.equal(p.by('m-art-outline').props.value, 'my outline');
    assert.equal(hasUnsavedWork(), true);

    const slow = held();
    t.instead['POST /api/artifacts'] = (serve) => slow.promise.then(serve);
    await p.submit();
    assert.equal(count(t, 'POST /api/artifacts'), 1);
    await p.press('Make another one');
    await p.submit();
    await p.close();
    await p.press('Make doc / deck');
    await p.submit();
    assert.equal(count(t, 'POST /api/artifacts'), 2);
    slow.give();
    await p.view.settle();
    assert.equal(hasUnsavedWork(), false);
    assert.equal(t.docs.size, 1);
    const [, body] = t.sent.at(-1);
    assert.deepEqual(Object.keys(body).sort(), ['content', 'kind', 'note', 'title']);
    assert.match(body.content, /my outline/);
    p.view.unmount();
  });

  it('takes no answer to a question that was not asked', async () => {
    const t = tool();
    t.instead['POST /api/artifacts'] = lost;
    const sent = { kind: 'doc', title: 'One', content: 'x', note: '' };
    await createDocument(sent, {});
    await createDocument(sent, {}, true);
    assert.equal(count(t, 'POST /api/artifacts'), 1);
    await createDocument(sent, {}, true);
    assert.equal(count(t, 'POST /api/artifacts'), 2);
  });

  it('refuses a create at twenty unconfirmed ones, and forgets none', async () => {
    const t = tool();
    t.instead['POST /api/artifacts'] = lost;
    const make = (n) => createDocument({ kind: 'doc', title: `T${n}`, content: 'x', note: '' }, {});
    for (let n = 0; n <= 20; n += 1) await make(n);
    assert.equal(count(t, 'POST /api/artifacts'), 20);
    assert.match(library().createSaid.text, /20 earlier documents are not confirmed as saved\./);
    assert.match(library().createSaid.text, /Forget one you have checked in the list “Not confirmed as saved”/);
    await make(0);
    assert.equal(library().createAsk, JSON.stringify({ kind: 'doc', title: 'T0', content: 'x', note: '' }));
    assert.equal(count(t, 'POST /api/artifacts'), 20);
  });

  it('says nothing is unconfirmed about the create that is still on its way', async () => {
    for (const during of [false, true]) {
      const t = tool();
      const slow = held();
      t.instead['POST /api/artifacts'] = (serve) => slow.promise.then(serve);
      const p = await open();
      if (!during) {
        // A session expired earlier, with nothing held.
        signedOut();
        await signInElsewhere(p);
      }
      await p.press('Make doc / deck');
      await p.type('m-art-outline', outline);
      await p.submit();
      if (during) signedOut();
      await signInElsewhere(p);
      assert.doesNotMatch(p.text(), /Could not confirm|Not confirmed as saved/);
      slow.give();
      await p.view.settle();
      p.view.unmount();
      forgetUnsaved();
      signedOut();
    }
  });

  /** A create that was sent, stored or not, while the list cannot be read. */
  async function unconfirmedCreate() {
    const t = tool();
    t.instead['POST /api/artifacts'] = () => {
      t.instead['GET /api/artifacts'] = lost;
      return lost();
    };
    const p = await composing();
    await p.submit();
    delete t.instead['POST /api/artifacts'];
    return { t, p };
  }
  const ask = /Press Make another one to send it anyway\./;

  it('keeps the earlier unconfirmed create when another one is refused', async () => {
    const { t, p } = await unconfirmedCreate();
    await p.submit();
    t.instead['POST /api/artifacts'] = () => json(400, { error: 'Not saved: refused.' });
    await p.press('Make another one');
    assert.match(p.text(), /Not saved: refused\./);
    delete t.instead['POST /api/artifacts'];
    await p.submit();
    assert.equal(count(t, 'POST /api/artifacts'), 2);
    assert.match(p.text(), ask);
    p.view.unmount();
  });

  it('lists the unconfirmed creates by title, each to forget', async () => {
    const { t, p } = await unconfirmedCreate();
    assert.match(p.text(), /Not confirmed as saved:Project Brief Forget/);
    signedOut();
    await p.view.settle();
    assert.doesNotMatch(p.text(), /Project Brief|Not confirmed as saved:/);
    delete t.instead['GET /api/artifacts'];
    await signInElsewhere(p);
    assert.match(p.text(), /It is in the list “Not confirmed as saved”\./);
    // Said once: a later read does not bring the sentence back.
    await p.press(`Dismiss: ${library().createSaid.text}`);
    await signInElsewhere(p);
    assert.doesNotMatch(p.text(), /Could not confirm/);
    await p.press('Forget Project Brief');
    assert.doesNotMatch(p.text(), /Not confirmed as saved:/);
    await p.press('Make doc / deck');
    await p.submit();
    assert.equal(count(t, 'POST /api/artifacts'), 2);
    p.view.unmount();
  });

  it('names Make another one only beside its button, and keeps the focus in the form', async () => {
    const { p } = await unconfirmedCreate();
    await p.submit();
    assert.match(p.text(), ask);
    await p.type('m-art-outline', 'other words');
    assert.doesNotMatch(p.text(), /Make another one/);
    await p.type('m-art-outline', outline);
    await p.close();
    assert.match(p.text(), /Could not check whether/);
    assert.doesNotMatch(p.text(), /Make another one/);
    await p.press('Make doc / deck');
    let focused = 0;
    find(p.view.tree, (e) => e.type === 'form').props.ref.current = { focus: () => (focused += 1) };
    await p.press('Make another one');
    assert.equal(focused, 1);
    p.view.unmount();
  });

  it('shows a refused new document in the gateway’s words and keeps them', async () => {
    const t = tool();
    t.instead['POST /api/artifacts'] = () => json(400, { error: 'Not saved: the text holds something that looks like a key.' });
    const p = await open();
    await p.press('Make doc / deck');
    await p.type('m-art-outline', 'my outline');
    await p.submit();
    assert.match(p.text(), /Not saved: the text holds something that looks like a key\./);
    assert.equal(p.by('m-art-outline').props.value, 'my outline');
    assert.deepEqual(stored, []);
    p.view.unmount();
  });

  const KEPT = /Your unsaved words are kept on this page and show again after you sign in\./;
  const outline = 'composer words';

  it('keeps unsaved words over an expired session, and shows them only after an owner read', async () => {
    for (const leave of [signedOut, paired]) {
      const t = tool({ a: ['Plan', 'first secret words'] });
      const p = await open();
      await p.press('Make doc / deck');
      await p.type('m-art-outline', outline);
      await p.close();
      await p.edit('Plan', 'typed words');
      t.instead['GET /api/artifacts'] = () => json(401, {});
      leave();
      await p.view.settle();
      assert.equal(p.sheet(), undefined);
      assert.equal(hasUnsavedWork(), true);
      assert.match(p.text(), KEPT);
      assert.doesNotMatch(p.text(), /Plan|typed words|first secret words/);
      assert.deepEqual([library().drafts, library().opened], [{}, {}]);
      await p.press('Make doc / deck');
      assert.equal(p.by('m-art-outline').props.value, '');
      await p.close();
      // A device that is not the owner is refused, and is shown nothing.
      t.instead['GET /api/artifacts'] = () => json(403, {});
      shown.forEach((run) => run());
      await p.view.settle();
      assert.doesNotMatch(p.text(), /typed words|composer words/);
      assert.match(p.text(), KEPT);
      // The owner signed in, here or in another tab.
      delete t.instead['GET /api/artifacts'];
      shown.forEach((run) => run());
      await p.view.settle();
      assert.doesNotMatch(p.text(), KEPT);
      await p.openDoc('Plan');
      assert.equal(p.by('m-art-body').props.value, 'typed words');
      await p.close();
      await p.press('Make doc / deck');
      assert.equal(p.by('m-art-outline').props.value, outline);
      p.view.unmount();
      forgetUnsaved();
      signedOut();
    }
  });

  it('keeps the words when the session expired on Save', async () => {
    const t = tool({ a: ['Plan', 'first'] });
    t.instead['POST /api/artifacts/a/versions'] = () => {
      signedOut();
      return json(401, {});
    };
    const p = await open();
    await p.edit('Plan', 'typed words');
    await p.press('Save as v2');
    assert.equal(hasUnsavedWork(), true);
    shown.forEach((run) => run());
    await p.view.settle();
    await p.openDoc('Plan');
    assert.equal(p.by('m-art-body').props.value, 'typed words');
    p.view.unmount();
  });

  it('shows the words of a document TOOL no longer lists, until they are discarded', async () => {
    const t = tool({ a: ['Plan', 'first'] });
    const p = await open();
    await p.edit('Plan', 'typed words');
    signedOut();
    t.docs.delete('a');
    shown.forEach((run) => run());
    await p.view.settle();
    await p.yours();
    assert.match(p.text(), /Unsaved words of a document TOOL no longer lists/);
    assert.match(p.text(), /typed words/);
    await p.press('Discard these words');
    assert.doesNotMatch(p.text(), /typed words/);
    assert.equal(hasUnsavedWork(), false);
    p.view.unmount();
  });

  const storedThenLost = (serve) => {
    serve();
    return lost();
  };
  async function composing() {
    const p = await open();
    await p.press('Make doc / deck');
    await p.type('m-art-outline', outline);
    return p;
  }

  it('takes a stored document as the confirmation when the answer to a create was lost', async () => {
    const t = tool({ old: ['Project Brief', 'another text'] });
    t.instead['POST /api/artifacts'] = storedThenLost;
    const p = await composing(t);
    await p.submit();
    assert.equal(count(t, 'POST /api/artifacts'), 1);
    assert.equal(t.docs.size, 2);
    assert.equal(hasUnsavedWork(), false);
    assert.doesNotMatch(p.text(), /Could not confirm/);
    assert.equal(p.sheet().props.title, 'Project Brief');
    p.view.unmount();
  });

  it('does not take a document with another text for the one it sent', async () => {
    const t = tool();
    t.instead['POST /api/artifacts'] = () => {
      t.add('x', 'Project Brief', 'another text');
      return lost();
    };
    const p = await composing(t);
    await p.submit();
    assert.match(p.text(), /TOOL does not list “Project Brief”\. Your words are kept\./);
    assert.equal(p.by('m-art-outline').props.value, outline);
    delete t.instead['POST /api/artifacts'];
    await p.submit();
    assert.equal(count(t, 'POST /api/artifacts'), 1);
    await p.press('Make another one');
    assert.equal(count(t, 'POST /api/artifacts'), 2);
    p.view.unmount();
  });

  it('asks before a second create while the list cannot be read', async () => {
    const t = tool();
    t.instead['POST /api/artifacts'] = (serve) => {
      serve();
      t.instead['GET /api/artifacts'] = lost;
      return lost();
    };
    const p = await composing(t);
    await p.submit();
    assert.match(p.text(), /Could not confirm that “Project Brief” was saved\. Check Yours before you try again\./);
    delete t.instead['POST /api/artifacts'];
    await p.submit();
    assert.equal(count(t, 'POST /api/artifacts'), 1);
    assert.match(p.text(), /Press Make another one to send it anyway\./);
    // Once the list can be read, the first one is found and nothing is sent.
    delete t.instead['GET /api/artifacts'];
    await p.submit();
    assert.equal(count(t, 'POST /api/artifacts'), 1);
    assert.equal(t.docs.size, 1);
    assert.equal(hasUnsavedWork(), false);
    p.view.unmount();
  });

  /** The owner signed in again from another tab, and this one is looked at. */
  async function signInElsewhere(p) {
    shown.forEach((run) => run());
    await p.view.settle();
  }

  it('makes no second document when the session expired around a create', async () => {
    const orders = {
      'lost after another request was refused': (serve) => {
        serve();
        signedOut();
        return lost();
      },
      'answered after another request was refused': (serve) => {
        const answered = serve();
        signedOut();
        return answered;
      },
      'lost before': storedThenLost,
    };
    for (const [name, instead] of Object.entries(orders)) {
      const t = tool();
      t.instead['POST /api/artifacts'] = instead;
      // The read for the lost document fails, so the doubt is what is left.
      if (name === 'lost before') {
        t.instead['POST /api/artifacts'] = (serve) => {
          serve();
          t.instead['GET /api/artifacts'] = lost;
          return lost();
        };
      }
      const p = await composing(t);
      await p.submit();
      if (name === 'lost before') {
        signedOut();
        delete t.instead['GET /api/artifacts'];
      }
      delete t.instead['POST /api/artifacts'];
      await p.view.settle();
      await signInElsewhere(p);
      assert.match(p.text(), /Could not confirm that “Project Brief” was saved\./, name);
      await p.press('Make doc / deck');
      assert.equal(p.by('m-art-outline').props.value, outline, name);
      await p.submit();
      assert.equal(count(t, 'POST /api/artifacts'), 1, name);
      assert.equal(t.docs.size, 1, name);
      assert.equal(hasUnsavedWork(), false, name);
      p.view.unmount();
      forgetUnsaved();
      signedOut();
    }
  });

  it('keeps no doubt about a create that was refused for want of a sign-in', async () => {
    const t = tool();
    t.instead['POST /api/artifacts'] = () => {
      signedOut();
      return json(401, {});
    };
    const p = await composing(t);
    await p.submit();
    delete t.instead['POST /api/artifacts'];
    await signInElsewhere(p);
    assert.doesNotMatch(p.text(), /Could not confirm/);
    p.view.unmount();
  });

  it('finds the lost document also after it has a second version', async () => {
    const t = tool();
    t.instead['POST /api/artifacts'] = (serve) => {
      serve();
      t.save('new0', 'saved on the computer since');
      return lost();
    };
    const p = await composing(t);
    await p.submit();
    assert.equal(count(t, 'POST /api/artifacts'), 1);
    assert.doesNotMatch(p.text(), /does not list|Could not confirm/);
    assert.equal(hasUnsavedWork(), false);
    assert.match(p.text(), /saved on the computer since/);
    p.view.unmount();
  });

  it('names earlier words that did not fit back into the form, to use or discard', async () => {
    const t = tool();
    const p = await composing(t);
    await p.close();
    signedOut();
    await p.press('Make doc / deck');
    await p.type('m-art-outline', 'typed while signed out');
    await p.close();
    await signInElsewhere(p);
    assert.match(p.text(), /Earlier words for a new document are still kept:/);
    assert.match(p.text(), /composer words/);
    await p.press('Use the earlier words');
    // The two change places: nothing is lost by it.
    assert.match(p.text(), /typed while signed out/);
    await p.press('Make doc / deck');
    assert.equal(p.by('m-art-outline').props.value, outline);
    assert.match(p.text(), /typed while signed out/);
    await p.press('Discard the earlier words');
    assert.doesNotMatch(p.text(), /Earlier words|typed while signed out/);
    assert.equal(p.by('m-art-outline').props.value, outline);
    p.view.unmount();
  });

  it('warns that unsaved words go with the page, not with a sign-out', async () => {
    tool({ a: ['Plan', 'first'] });
    const p = await open();
    await p.edit('Plan', 'mine');
    assert.match(p.text(), /They are gone when the page reloads or the phone closes it\./);
    assert.doesNotMatch(p.text(), /or you are signed out/);
    p.view.unmount();
  });

  it('moves the words onto the owner’s own save when its answer and the read were lost', async () => {
    const t = tool({ a: ['Plan', 'first'] });
    const p = await open();
    await p.edit('Plan', 'second');
    t.instead['POST /api/artifacts/a/versions'] = (serve) => {
      t.instead['GET /api/artifacts/a'] = lost;
      return storedThenLost(serve);
    };
    await p.press('Save as v2');
    await p.type('m-art-body', 'second, more');
    delete t.instead['POST /api/artifacts/a/versions'];
    delete t.instead['GET /api/artifacts/a'];
    await p.press('Save as v2');
    assert.match(p.text(), /Your earlier save arrived as version 2\. What you typed since is not saved yet\./);
    assert.doesNotMatch(p.text(), /newer version/);
    await p.press('Save as v3');
    assert.deepEqual(t.sent.at(-1)[1], { base_version: 2, content: 'second, more', note: '' });
    assert.match(p.text(), /Saved as version 3\./);
    p.view.unmount();
  });

  async function history() {
    const p = await open();
    await p.openDoc('Plan');
    await p.press('History (2)');
    return p;
  }

  it('confirms a restore from the read, and makes no second version of the same text', async () => {
    const t = tool({ a: ['Plan', 'one', 'two'] });
    t.instead['POST /api/artifacts/a/versions'] = storedThenLost;
    const p = await history(t);
    await p.press('Restore v1 as v3');
    assert.match(p.text(), /TOOL has it as version 3\./);
    assert.doesNotMatch(p.text(), /Could not confirm|Your words/);
    await p.press('Restore v1 as v4');
    assert.equal(t.sent.length, 1);
    assert.match(p.text(), /That is already the text of the newest version\. Nothing new was saved\./);
    p.view.unmount();
  });

  it('speaks of kept words after a lost restore only when there are some', async () => {
    const t = tool({ a: ['Plan', 'one', 'two'] });
    t.instead['POST /api/artifacts/a/versions'] = lost;
    const p = await history(t);
    await p.press('Restore v1 as v3');
    assert.match(p.text(), /Could not confirm that “Plan” was saved\./);
    assert.doesNotMatch(p.text(), /Your words/);
    p.view.unmount();
  });

  it('drops reads that were on their way when a save or delete succeeded', async () => {
    const t = tool({ a: ['Plan', 'first'] });
    const slow = held();
    const p = await open();
    await p.edit('Plan', 'second');
    const late = (serve) => {
      const early = serve();
      return slow.promise.then(() => early);
    };
    t.instead['GET /api/artifacts/a'] = late;
    t.instead['GET /api/artifacts'] = late;
    shown.forEach((run) => run());
    await p.view.settle();
    delete t.instead['GET /api/artifacts/a'];
    delete t.instead['GET /api/artifacts'];
    await p.press('Save as v2');
    slow.give();
    await p.view.settle();
    assert.equal(p.by('m-art-body').props.value, 'second');
    await p.close();
    await p.yours();
    assert.match(p.text(), /v2/);

    const slowDelete = held();
    t.instead['GET /api/artifacts/a'] = (serve) => {
      const early = serve();
      return slowDelete.promise.then(() => early);
    };
    await p.press('Open Plan');
    await p.press('Delete');
    await p.press('Delete “Plan”');
    slowDelete.give();
    await p.view.settle();
    assert.equal(library().opened.a, undefined);
    p.view.unmount();
  });

  it('names the version the words were typed over in a copy made during a conflict', async () => {
    const t = tool({ a: ['Plan', 'first'] });
    const copied = [];
    Object.defineProperty(globalThis.navigator, 'clipboard', {
      value: { writeText: async (words) => copied.push(words) },
      configurable: true,
    });
    const p = await open();
    await p.edit('Plan', 'mine');
    await p.press('Copy draft Markdown');
    t.save('a', 'theirs', '', 'agent:helper');
    shown.forEach((run) => run());
    await p.view.settle();
    await p.press('Copied');
    assert.match(copied[0], /v1 \+ unsaved edits \| Last saved by: You/);
    assert.match(copied[1], /\| v1 \+ unsaved edits -->/);
    assert.doesNotMatch(copied[1], /helper|v2/);
    p.view.unmount();
  });

  it('says that unsaved words go too, before a delete and before a restore', async () => {
    const t = tool({ a: ['Plan', 'one', 'two'] });
    const p = await open();
    await p.edit('Plan', 'mine');
    await p.press('History (2)');
    await p.press('Restore v1 as v3');
    assert.match(p.text(), /Your unsaved words are thrown away\. Restore anyway\?/);
    await p.press('Delete');
    assert.match(p.text(), /Delete “Plan” and all its versions\? Your unsaved words are deleted too\./);
    assert.deepEqual(t.sent, []);
    p.view.unmount();
  });

  it('drops words that TOOL already holds', async () => {
    const t = tool({ a: ['Plan', 'first'] });
    const p = await open();
    await p.edit('Plan', 'the same words');
    t.save('a', 'the same words');
    shown.forEach((run) => run());
    await p.view.settle();
    assert.equal(hasUnsavedWork(), false);
    p.view.unmount();
  });

  it('reads the newer version after a delete was refused', async () => {
    const t = tool({ a: ['Plan', 'first'] });
    const p = await open();
    await p.openDoc('Plan');
    await p.press('Delete');
    t.save('a', 'theirs');
    await p.press('Delete “Plan”');
    assert.equal(t.docs.size, 1);
    assert.equal(library().opened.a.doc.version, 2);
    p.view.unmount();
  });

  it('deletes nothing when a newer version was saved after the delete was asked for', async () => {
    const t = tool({ a: ['Plan', 'first'] });
    const p = await open();
    await p.openDoc('Plan');
    await p.press('Delete');
    t.save('a', 'theirs');
    shown.forEach((run) => run());
    await p.view.settle();
    await p.press('Delete “Plan”');
    assert.deepEqual(posts(t), ['DELETE /api/artifacts/a?base_version=1']);
    assert.equal(t.docs.size, 1);
    assert.match(p.text(), /Not deleted: “Plan” has a newer version\. It is shown here now; decide again\./);
    assert.match(p.sheet().props.title, /Plan/);
    assert.doesNotMatch(p.text(), /and all its versions/);
    await p.press('Delete');
    await p.press('Delete “Plan”');
    assert.equal(posts(t).at(-1), 'DELETE /api/artifacts/a?base_version=2');
    assert.equal(t.docs.size, 0);
    p.view.unmount();
  });

  it('shows the gateway’s sentence for a text too large and a full store, and keeps the words', async () => {
    for (const [status, said] of [
      [413, "Not saved: that is too large. A document's text can be at most 100000 characters."],
      [400, 'Not saved: TOOL keeps at most 200 MB of documents. Delete one you no longer need first.'],
    ]) {
      const t = tool({ a: ['Plan', 'first'] });
      t.instead['POST /api/artifacts/a/versions'] = () => json(status, { error: said });
      t.instead['POST /api/artifacts'] = () => json(status, { error: said });
      const p = await composing(t);
      await p.submit();
      assert.ok(p.text().includes(said));
      assert.equal(p.by('m-art-outline').props.value, outline);
      await p.close();
      await p.edit('Plan', 'long words');
      await p.press('Save as v2');
      assert.ok(p.text().includes(said));
      assert.equal(p.by('m-art-body').props.value, 'long words');
      p.view.unmount();
      forgetUnsaved();
      signedOut();
    }
  });

  it('empties what was read on sign-out and new pairing, also against late answers', async () => {
    for (const leave of [signedOut, paired]) {
      const t = tool({ a: ['Plan', 'first secret words'] });
      const slow = held();
      t.instead['POST /api/artifacts/a/versions'] = () => slow.promise.then(() => json(500, {}));
      const p = await open();
      await p.edit('Plan', 'typed words');
      await p.press('Save as v2');
      t.instead['GET /api/artifacts'] = () => json(401, {});
      leave();
      await p.view.settle();
      assert.doesNotMatch(p.text(), /Plan|typed words|first secret words/);
      slow.give();
      await p.view.settle();
      assert.doesNotMatch(p.text(), /Plan|typed words|first secret words/);
      assert.match(p.text(), /Not signed in\./);
      p.view.unmount();
      forgetUnsaved();
      signedOut();
    }
  });
});
