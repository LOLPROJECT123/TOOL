// Every order of up to five of the steps below, against a stand-in that counts.
import assert from 'node:assert/strict';
import { it } from 'node:test';
import '../shell/testing/screenStand.mjs';
import { signedOut } from '../shell/reach.ts';

const { createDocument, forgetUnsaved, library, readList, swapKeptForm } = await import('./library.ts');
const { getComposerDraft, newDocument, setComposerDraft } = await import('./artifacts.ts');

const form = (word) => ({ templateId: '', kind: 'doc', title: '', titleEdited: false, outline: word, alsoStartChat: false });
const flush = () => new Promise((done) => setImmediate(done));

/** One page and one gateway, for one order of steps. */
function world() {
  const docs = [];
  const pending = [];
  const told = new Set();
  const typed = new Set();
  const broken = [];
  let out = false;
  let made = 0;
  // While the person's "Make another one" is being sent.
  let asked = false;
  // A lost answer takes the list with it, until the next "list read".
  let blind = false;
  const json = (status, body) => new Response(JSON.stringify(body), { status });
  const info = (d) => ({ id: d.id, kind: d.kind, title: d.title, version: 1, created_at: 'a', created_by: 'owner', updated_at: 'a', updated_by: 'owner' });
  globalThis.fetch = async (url, init) => {
    if (out) return json(401, {});
    if (init?.method === 'POST') {
      const body = JSON.parse(init.body);
      const word = docs.find((d) => d.content === body.content);
      const wasTold = told.has(body.content);
      if (word && !wasTold && !asked) broken.push('a second document without a question');
      told.delete(body.content);
      const d = { ...body, id: `d${made++}` };
      docs.push(d);
      return new Promise((give, fail) =>
        pending.push({
          late: () => give(json(201, { document: info(d) })),
          lost: () => fail(new TypeError('gone')),
          refused: () => {
            docs.splice(docs.indexOf(d), 1);
            if (wasTold) told.add(body.content);
            give(json(400, { error: 'refused' }));
          },
        }),
      );
    }
    const [, id] = /artifacts\/(d\d+)\/versions\/1/.exec(url) ?? [];
    if (id) return json(200, { version: { content: docs.find((d) => d.id === id).content } });
    if (blind) throw new TypeError('gone');
    return json(200, { documents: docs.map(info) });
  };

  const send = (words, anotherOne = false) => {
    const sent = newDocument(words);
    asked = anotherOne;
    void createDocument(sent, words, anotherOne).then((doc) => doc && told.add(sent.content));
  };
  const create = (word) => {
    const before = getComposerDraft()?.outline;
    // Typing over words is the person's own doing.
    if (before && before !== word) typed.delete(before);
    typed.add(word);
    const words = form(word);
    setComposerDraft(words);
    send(words);
  };
  const steps = {
    'Create X': () => create('X words'),
    'Create Y': () => create('Y words'),
    'lost answer': () => {
      blind = true;
      pending.shift()?.lost();
    },
    'late answer': () => pending.shift()?.late(),
    'sign out': () => {
      out = true;
      signedOut();
    },
    'sign in': () => {
      out = false;
    },
    'list read': () => {
      blind = false;
      void readList();
    },
    'earlier words': () => swapKeptForm(),
    refused: () => pending.shift()?.refused(),
    // Only where the page has the button: the form holds what was asked about.
    'another one': () => {
      const words = getComposerDraft();
      if (words && library().createAsk === JSON.stringify(newDocument(words))) send(words, true);
    },
  };

  return {
    steps,
    async run(order) {
      for (const step of order) {
        steps[step]();
        await flush();
        await flush();
      }
      // The end of every order: answers arrive and the owner looks.
      while (pending.length) {
        pending.shift().lost();
        await flush();
      }
      out = false;
      blind = false;
      await readList();
      await flush();
      const here = [getComposerDraft(), ...library().keptForms].map((f) => f?.outline);
      for (const word of typed) {
        const stored = docs.some((d) => d.content === newDocument(form(word)).content);
        if (!stored && !here.includes(word)) broken.push(`${word} gone`);
      }
      // And presses Create once more for each: this finds what a longer order would.
      for (const word of typed) {
        create(word);
        await flush();
        await flush();
        pending.shift()?.late();
        await flush();
      }
      return broken;
    },
  };
}

/** Every order of `length` steps; each shorter order is the start of one of them. */
async function everyOrder(names, length) {
  let orders = [[]];
  for (let n = 0; n < length; n += 1) orders = orders.flatMap((order) => names.map((name) => [...order, name]));
  assert.equal(orders.length, names.length ** length);
  for (const order of orders) {
    signedOut();
    forgetUnsaved();
    const broken = await world().run(order);
    assert.deepEqual(broken, [], order.join(', '));
  }
}

const RULE = 'makes no unasked second document and loses no typed words';
it(`${RULE}, in every order of five of the first eight steps`, () => everyOrder(Object.keys(world().steps).slice(0, 8), 5));
it(`${RULE}, in every order of four of all the steps`, () => everyOrder(Object.keys(world().steps), 4));
