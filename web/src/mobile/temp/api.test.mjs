import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { afterEach, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

// api.ts imports '../shell/reach' without an extension; resolve local .ts files
// so Node's native test runner can load it without altering production code.
registerHooks({
  resolve(specifier, context, nextResolve) {
    if (
      specifier.startsWith('.') &&
      !/\.[a-z]+$/i.test(specifier) &&
      context.parentURL?.startsWith('file:')
    ) {
      const candidate = new URL(`${specifier}.ts`, context.parentURL);
      if (existsSync(fileURLToPath(candidate))) {
        return nextResolve(candidate.href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

const { askLeaves, askTemporary, buildAsk, checkSavedText, localOnlyLock, parseSavedTextReport, problemAfterSending, savedTextLine } = await import('./api.ts');

const originalFetch = globalThis.fetch;

afterEach(() => {
  globalThis.fetch = originalFetch;
});

const sampleAsk = {
  provider: 'ollama',
  model_id: 'qwen3:4b',
  privacy_class: 'local_only',
  messages: [{ role: 'user', content: 'hello' }],
  allow_paid: false,
};

const sampleReply = {
  text: 'hi',
  cut: false,
  cut_off: false,
  provider: 'ollama',
  model: 'qwen3:4b',
  residency: 'local',
  input_tokens: 10,
  output_tokens: 5,
  tokens_reported: true,
  response_ms: 120,
  cost_usd: 0,
  cost_source: 'local',
  usage_recorded: false,
};

describe('askTemporary', () => {
  it('posts to /api/temp-chat/reply with no-store cache, JSON body, and AbortSignal', async () => {
    const controller = new AbortController();
    let seenUrl;
    let seenInit;
    globalThis.fetch = async (url, init) => {
      seenUrl = url;
      seenInit = init;
      return new Response(JSON.stringify(sampleReply), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      });
    };

    const result = await askTemporary(sampleAsk, controller.signal);

    assert.equal(seenUrl, '/api/temp-chat/reply');
    assert.equal(seenInit.method, 'POST');
    assert.equal(seenInit.cache, 'no-store');
    assert.equal(seenInit.headers['Content-Type'], 'application/json');
    assert.deepEqual(JSON.parse(seenInit.body), sampleAsk);
    assert.equal(seenInit.signal, controller.signal);
    assert.deepEqual(result, { reply: sampleReply });
  });

  it('returns unreachable problem with sent: true on network error', async () => {
    globalThis.fetch = async () => {
      throw new TypeError('fetch failed');
    };

    const result = await askTemporary(sampleAsk, new AbortController().signal);
    assert.deepEqual(result, { problem: "Can't reach Harness.", sent: true });
  });

  it('returns lost-reply problem with sent: true on broken JSON for 200, 422, and 502', async () => {
    for (const status of [200, 422, 502]) {
      globalThis.fetch = async () => new Response('{not-json', { status });
      const result = await askTemporary(sampleAsk, new AbortController().signal);
      assert.deepEqual(
        result,
        { problem: 'The reply was lost on the way.', sent: true },
        `expected lost-reply error for status ${status}`,
      );
    }
  });

  it('returns forbidden message with sent: false on 403', async () => {
    globalThis.fetch = async () =>
      new Response(JSON.stringify({ error: 'some gateway text' }), { status: 403 });

    const result = await askTemporary(sampleAsk, new AbortController().signal);
    assert.deepEqual(result, { problem: 'This device may not do this.', sent: false });
  });

  it('preserves gateway error and sent flag on 502 and 409', async () => {
    globalThis.fetch = async () =>
      new Response(JSON.stringify({ error: 'upstream failed', sent: true }), { status: 502 });
    assert.deepEqual(
      await askTemporary(sampleAsk, new AbortController().signal),
      { problem: 'upstream failed', sent: true },
    );

    globalThis.fetch = async () =>
      new Response(JSON.stringify({ error: 'Local Only', sent: false }), { status: 409 });
    assert.deepEqual(
      await askTemporary(sampleAsk, new AbortController().signal),
      { problem: 'Local Only', sent: false },
    );
  });

  it('falls back to status text when a non-ok response has no error message', async () => {
    globalThis.fetch = async () => new Response('boom', { status: 500 });
    assert.deepEqual(
      await askTemporary(sampleAsk, new AbortController().signal),
      { problem: 'No reply. (500)', sent: false },
    );
  });

  it('normalizes missing, null, and string telemetry fields to null instead of 0', async () => {
    globalThis.fetch = async () =>
      new Response(
        JSON.stringify({
          text: 'hello',
          provider: 123,
          model: null,
          residency: false,
          input_tokens: '12',
          output_tokens: null,
          response_ms: 'fast',
          // cost_usd intentionally omitted to exercise undefined -> null
          cost_source: 42,
          cut: 'yes',
          cut_off: 1,
          tokens_reported: 'true',
          usage_recorded: 1,
        }),
        { status: 200, headers: { 'Content-Type': 'application/json' } },
      );

    const result = await askTemporary(sampleAsk, new AbortController().signal);
    assert.deepEqual(result, {
      reply: {
        text: 'hello',
        cut: false,
        cut_off: false,
        provider: 'unknown',
        model: 'unknown',
        residency: 'unknown',
        input_tokens: null,
        output_tokens: null,
        tokens_reported: false,
        response_ms: null,
        cost_usd: null,
        cost_source: '',
        usage_recorded: false,
      },
    });
  });
});

describe('temporary chat decisions', () => {
  it('builds every field of the request, paid only for a picked model', () => {
    const model = { provider: 'openai', model_id: 'm1', endpoint: 'http://h:1' };
    const turns = [{ role: 'assistant', content: 'a', reply: { model: 'x' } }];
    assert.deepEqual(buildAsk(model, 'api_ok', turns, 'next', true), {
      provider: 'openai',
      model_id: 'm1',
      endpoint: 'http://h:1',
      privacy_class: 'api_ok',
      messages: [
        { role: 'assistant', content: 'a' },
        { role: 'user', content: 'next' },
      ],
      allow_paid: true,
    });
    const locked = buildAsk(model, 'local_only', [], 'x', false);
    assert.equal(locked.allow_paid, false);
    assert.equal(locked.privacy_class, 'local_only');
  });

  it('mentions a paid provider only for words that were sent out', () => {
    assert.equal(problemAfterSending('No.', true, true), 'No. A paid provider may still count it.');
    assert.equal(problemAfterSending('No.', false, true), 'No.');
    assert.equal(problemAfterSending('No.', true, false), 'No.');
  });

  it('stays locked unless the gateway plainly says off', () => {
    assert.equal(localOnlyLock({ enabled: false }), false);
    for (const odd of [{ enabled: true }, {}, { enabled: 'false' }, { enabled: 0 }]) {
      assert.equal(localOnlyLock(odd), true, JSON.stringify(odd));
    }
    // The words reach the screen, which shows only a GatewayProblem's own.
    for (const none of [null, [], 'off']) {
      assert.throws(() => localOnlyLock(none), { name: 'Error', status: 200, message: 'Could not read the privacy level.' });
    }
  });

  it('reads a negative figure as unavailable', async () => {
    globalThis.fetch = async () =>
      new Response(
        JSON.stringify({ text: 'x', input_tokens: -1, output_tokens: -5, response_ms: -2, cost_usd: -0.1 }),
        { status: 200 },
      );
    const { reply } = await askTemporary(sampleAsk, new AbortController().signal);
    assert.deepEqual(
      [reply.input_tokens, reply.output_tokens, reply.response_ms, reply.cost_usd],
      [null, null, null, null],
    );
  });
});

describe('askLeaves', () => {
  it('posts provider and endpoint and returns false only when res.ok and leaves === false', async () => {
    let seenUrl;
    let seenInit;
    globalThis.fetch = async (url, init) => {
      seenUrl = url;
      seenInit = init;
      return new Response(JSON.stringify({ leaves: false }), { status: 200 });
    };

    const result = await askLeaves('ollama', 'http://127.0.0.1:11434');

    assert.equal(result, false);
    assert.equal(seenUrl, '/api/temp-chat/destination');
    assert.equal(seenInit.method, 'POST');
    assert.equal(seenInit.headers['Content-Type'], 'application/json');
    assert.deepEqual(JSON.parse(seenInit.body), {
      provider: 'ollama',
      endpoint: 'http://127.0.0.1:11434',
    });
    assert.ok(seenInit.signal instanceof AbortSignal);
  });

  it('fails closed (true) when leaves is true, omitted, or null', async () => {
    for (const payload of [{ leaves: true }, {}, { leaves: null }]) {
      globalThis.fetch = async () => new Response(JSON.stringify(payload), { status: 200 });
      assert.equal(await askLeaves('openai'), true, `expected true for ${JSON.stringify(payload)}`);
    }
  });

  it('fails closed (true) on non-200 HTTP status even if leaves is false', async () => {
    globalThis.fetch = async () => new Response(JSON.stringify({ leaves: false }), { status: 500 });
    assert.equal(await askLeaves('ollama'), true);
  });

  it('fails closed (true) on invalid JSON or network error', async () => {
    globalThis.fetch = async () => new Response('not json', { status: 200 });
    assert.equal(await askLeaves('ollama'), true);

    globalThis.fetch = async () => {
      throw new TypeError('network down');
    };
    assert.equal(await askLeaves('ollama'), true);
  });
});

describe('a privacy refusal', () => {
  const refused = { class: 'local_only', destination: 'your_network' };
  const answerWith = async (status, type) => {
    const real = globalThis.fetch;
    globalThis.fetch = async () => new Response(JSON.stringify({ error: 'No.', type, sent: false, privacy_refused: refused }), { status });
    try {
      return await askTemporary({ provider: 'ollama', model_id: 'm', privacy_class: 'local_only', messages: [], allow_paid: false }, new AbortController().signal);
    } finally {
      globalThis.fetch = real;
    }
  };

  it('is passed on for a way on, but not for the refusal of a paid or outside model', async () => {
    assert.deepEqual((await answerWith(502, 'model_refused')).refused, refused);
    assert.equal((await answerWith(409, 'local_only')).refused, undefined);
  });
});

const report = (more = {}) => ({
  checked_tables: ['events', 'sessions'],
  unread_tables: [],
  found: [],
  searched: 2,
  not_searched: 0,
  ...more,
});

describe('the words of the check for saved text', () => {
  it('names how far it looked and what is kept', () => {
    const { text, isError } = savedTextLine(report());
    assert.equal(isError, false);
    assert.equal(
      text,
      "The start of 2 messages of this chat was not found in 2 tables of TOOL's database. " +
        'The cost and an audit line of each reply are kept, without the text. Files and log lines were not looked at.',
    );
  });

  it("says it can't tell where nothing was looked for or looked at, and never 0", () => {
    for (const more of [{ searched: 0, checked_tables: [] }, { checked_tables: [] }, { unread_tables: ['ghost'] }]) {
      const { text } = savedTextLine(report(more));
      assert.match(text, /Can't tell/, JSON.stringify(more));
      assert.doesNotMatch(text, /\b0\b/, text);
    }
  });

  it('says why nothing was looked for when no message is long enough', () => {
    const { text } = savedTextLine(report({ searched: 0, checked_tables: [] }));
    assert.match(text, /no message of 16 characters or more/);
  });

  it('names where words were found, and counts what was left out', () => {
    const { text, isError } = savedTextLine(report({ found: [{ table: 'events', rows: 1 }], not_searched: 3 }));
    assert.equal(isError, true);
    assert.match(text, /Words of this chat are in: events \(1 row\)\./);
    assert.match(text, /3 messages were not looked for/);
    assert.doesNotMatch(text, /not found/);
  });

  it('reads no report that is not whole', () => {
    assert.deepEqual(parseSavedTextReport(report()), report());
    const bad = [
      null,
      [],
      {},
      report({ checked_tables: 'events' }),
      report({ unread_tables: [1] }),
      report({ searched: -1 }),
      report({ not_searched: '0' }),
      report({ found: [{ table: 'events', rows: 0 }] }),
      report({ found: [null] }),
    ];
    for (const sample of bad) assert.equal(parseSavedTextReport(sample), null, JSON.stringify(sample));
  });
});

describe('checkSavedText', () => {
  it('sends only the start of each message, in whole characters, and stores nothing on the way', async () => {
    let seen;
    globalThis.fetch = async (url, init) => {
      seen = { url, init };
      return new Response(JSON.stringify(report()), { status: 200 });
    };
    const long = `${'a'.repeat(63)}😀 and more`;
    assert.deepEqual(await checkSavedText([long, '  ', 'short']), { report: report() });
    assert.equal(seen.url, '/api/temp-chat/saved-text');
    assert.equal(seen.init.cache, 'no-store');
    assert.deepEqual(JSON.parse(seen.init.body).messages, [`${'a'.repeat(63)}😀`, 'short']);
  });

  it('says what went wrong instead of a result', async () => {
    globalThis.fetch = async () => {
      throw new TypeError('offline');
    };
    assert.deepEqual(await checkSavedText([]), { problem: "Can't reach Harness." });
    globalThis.fetch = async () => new Response(JSON.stringify({ error: 'Could not look for saved text.' }), { status: 500 });
    assert.deepEqual(await checkSavedText([]), { problem: 'Could not look for saved text.' });
    globalThis.fetch = async () => new Response(JSON.stringify({ found: [] }), { status: 200 });
    assert.deepEqual(await checkSavedText([]), { problem: 'Could not read the result of the check.' });
  });
});