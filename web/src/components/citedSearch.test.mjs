import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  SEARCH_CHANNELS,
  buildCitedSearchPayload,
  formatCitation,
  parseSearchChannels,
  parseSearchChannelsEnvelope,
  parseSearchResponse,
} from './citedSearch.ts';
import { answer, button, elements, find, gateway, held, mount, words } from '../mobile/shell/testing/screenStand.mjs';

const { CitedSearchPanel } = await import('./CitedSearchPanel.tsx');

let shown = [];
globalThis.document.addEventListener = (type, run) => type === 'visibilitychange' && shown.push(run);

const LOCK = 'GET /api/settings/local-only';
const CHANNELS = 'GET /api/search/channels';
const SEARCH = 'POST /api/search/cited';
const OFF = { enabled: false, airplane: false };
const UNKNOWN = 'Unknown — treating as on';
const found = (hits) => ({ query: 'thing', channel_used: 'local_workspace', hits, elapsed_ms: 3, metric_source: 'measured' });
const HIT = { citation_id: '[1]', source: 'notes.md', line_number: 2, snippet: 'a thing', score: 1 };

async function panel(routes = {}) {
  shown = [];
  gateway({
    [LOCK]: () => OFF,
    [CHANNELS]: () => SAMPLE_CHANNELS_ENVELOPE,
    [SEARCH]: () => found([HIT]),
    ...routes,
  });
  const view = mount(CitedSearchPanel);
  await view.settle();
  const text = () => words(view.tree);
  const type = async (label, value) => {
    find(view.tree, (e) => e.props['aria-label'] === label).props.onChange({ target: { value } });
    await view.settle();
  };
  const search = async () => {
    await type('Cited search query', 'thing');
    find(view.tree, (e) => e.type === 'form').props.onSubmit({ preventDefault() {} });
    await view.settle();
  };
  const switches = () => words(find(view.tree, (e) => e.props.className === 'muted-sm switch-line'));
  return { view, text, type, search, switches };
}

describe('the cited search panel', () => {
  it('tells Airplane Mode and Local Only apart', async () => {
    for (const [given, lock, airplane] of [
      [OFF, 'Off', 'Off'],
      [{ enabled: true, airplane: true, source: 'airplane' }, 'Off', 'On'],
      [{ enabled: true, airplane: false, source: 'setting' }, 'On', 'Off'],
      [{}, UNKNOWN, UNKNOWN],
    ]) {
      const p = await panel({ [LOCK]: () => given });
      assert.equal(p.switches(), `Local Only lock: ${lock} · Airplane Mode: ${airplane}`);
      p.view.unmount();
    }
  });

  it('says unknown during a refresh, after a failed read, and reads again when shown', async () => {
    const slow = held();
    const open = { local_only: false, search_channels: SAMPLE_CHANNELS_ENVELOPE.search_channels.map((c) => ({ ...c, allowed_now: c.implemented })) };
    const p = await panel({
      [CHANNELS]: () => open,
      [LOCK]: (n) => (n === 0 ? OFF : n === 1 ? slow.promise : answer(500, OFF)),
    });
    const allowed = () => p.text().split('Allowed now').length - 1;
    assert.equal(allowed(), 3);
    button(p.view.tree, 'Refresh').props.onClick();
    await p.view.settle();
    assert.equal(p.switches(), `Local Only lock: ${UNKNOWN} · Airplane Mode: ${UNKNOWN}`);
    // Only the search of this computer's own files.
    assert.equal(allowed(), 1);
    slow.give(OFF);
    await p.view.settle();
    assert.equal(p.switches(), 'Local Only lock: Off · Airplane Mode: Off');
    assert.equal(allowed(), 3);
    shown.forEach((run) => run());
    await p.view.settle();
    assert.equal(p.switches(), `Local Only lock: ${UNKNOWN} · Airplane Mode: ${UNKNOWN}`);
    assert.equal(allowed(), 1);
    p.view.unmount();
  });

  it('keeps the newer read of the switches when an older one answers late', async () => {
    const slow = held();
    const p = await panel({ [LOCK]: (n) => (n === 0 ? slow.promise : { enabled: true, airplane: false }) });
    button(p.view.tree, 'Refresh').props.onClick();
    await p.view.settle();
    assert.equal(p.switches(), 'Local Only lock: On · Airplane Mode: Off');
    slow.give(OFF);
    await p.view.settle();
    assert.equal(p.switches(), 'Local Only lock: On · Airplane Mode: Off');
    p.view.unmount();
  });

  it('says only what was searched when nothing matched', async () => {
    const p = await panel({ [SEARCH]: () => found([]) });
    await p.search();
    assert.ok(
      p
        .text()
        .includes(
          'No matches for “thing” in the files searched. Not searched: files over 512 KB, any beyond the first 500, .env, key and password files, the .git, target, node_modules, dist and .harness-worktrees folders, links, files that aren’t text, and folders or files that could not be opened.',
        ),
      p.text(),
    );
    p.view.unmount();
  });

  it('tells a timeout from TOOL not being reachable', async () => {
    for (const [name, said] of [
      ['TimeoutError', /TOOL did not answer within 30 seconds/],
      ['TypeError', /Could not reach TOOL/],
    ]) {
      const fail = () => Promise.reject(Object.assign(new Error('x'), { name }));
      for (const route of [SEARCH, CHANNELS]) {
        const p = await panel({ [route]: fail });
        if (route === SEARCH) await p.search();
        assert.match(p.text(), said);
        p.view.unmount();
      }
    }
  });

  it('keeps the results when the maximum is mistyped', async () => {
    const p = await panel();
    await p.search();
    await p.type('Max results', 'lots');
    await p.search();
    assert.match(p.text(), /Max results must be a whole number/);
    assert.match(p.text(), /notes\.md:2/);
    p.view.unmount();
  });

  it('uses words, not ids', async () => {
    const p = await panel();
    await p.search();
    const seen = words(elements(p.view.tree).filter((e) => e.type !== 'option'));
    assert.doesNotMatch(seen, /local_workspace|local_searxng|rust_xng|web_research|local_cited_search|searxng_local_search|web_cited_search/);
    assert.match(seen, /1 match in Local Workspace \(files\)/);
    p.view.unmount();
  });

  it('shows measured coverage telemetry and file cap notice when present', async () => {
    const p = await panel({
      [SEARCH]: () => ({
        ...found([HIT]),
        files_searched: 500,
        skipped_files: 3,
        file_cap_reached: true,
      }),
    });
    await p.search();
    // The walk stopped at the cap, so not every skipped file was counted.
    assert.match(p.text(), /500 files searched · at least 3 skipped/);
    assert.match(p.text(), /File cap reached \(500 files max\)/);
    p.view.unmount();
  });

  it('says at least, and why, when a folder could not be listed', async () => {
    const answers = [
      [{ files_searched: 4, skipped_files: 3, file_cap_reached: false, unlisted_folders: 0 }, /4 files searched · 3 skipped/, null],
      [
        { files_searched: 4, skipped_files: 3, file_cap_reached: false, unlisted_folders: 2 },
        /4 files searched · at least 3 skipped/,
        /2 folders could not be listed in full, so some files may not have been searched/,
      ],
      [{ files_searched: 0, skipped_files: 0, file_cap_reached: false, unlisted_folders: 1 }, /0 files searched/, /1 folder could not/],
    ];
    for (const [more, counts, why] of answers) {
      const p = await panel({ [SEARCH]: () => ({ ...found([]), ...more }) });
      await p.search();
      assert.match(p.text(), counts);
      if (why) assert.match(p.text(), why);
      else assert.doesNotMatch(p.text(), /could not be listed|at least/);
      if (more.skipped_files === 0) assert.doesNotMatch(p.text(), /skipped ·|\d skipped/);
      p.view.unmount();
    }
  });

  it('copies a formatted citation and handles unavailable clipboard', async () => {
    const original = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
    let copied = null;
    Object.defineProperty(globalThis, 'navigator', {
      configurable: true,
      value: {
        clipboard: {
          writeText: async (text) => {
            copied = text;
          },
        },
      },
    });
    try {
      const p = await panel();
      await p.search();
      button(p.view.tree, 'Copy citation').props.onClick();
      await p.view.settle();
      assert.equal(copied, '[1] notes.md:2 — a thing');
      assert.match(p.text(), /Copied/);
      p.view.unmount();

      Object.defineProperty(globalThis, 'navigator', {
        configurable: true,
        value: {},
      });
      const p2 = await panel();
      await p2.search();
      button(p2.view.tree, 'Copy citation').props.onClick();
      await p2.view.settle();
      assert.match(p2.text(), /Clipboard is unavailable/);
      p2.view.unmount();
    } finally {
      if (original) {
        Object.defineProperty(globalThis, 'navigator', original);
      } else {
        delete globalThis.navigator;
      }
    }
  });
});

const ALLOWED_REQUEST_KEYS = new Set(['query', 'channel', 'max_results', 'path_prefix']);

const SAMPLE_CHANNELS_ENVELOPE = {
  local_only: true,
  search_channels: [
    {
      name: 'local_cited_search',
      channel: 'local_workspace',
      allowed_in_local_only: true,
      allowed_now: true,
      implemented: true,
      description: 'Cited search over local workspace files.',
    },
    {
      name: 'searxng_local_search',
      channel: 'local_searxng_loopback',
      allowed_in_local_only: false,
      allowed_now: false,
      implemented: true,
      description: 'Loopback SearXNG.',
    },
    {
      name: 'rustxng_sidecar_search',
      channel: 'rust_xng_sidecar',
      allowed_in_local_only: false,
      allowed_now: false,
      implemented: true,
      description: 'RustXNG sidecar.',
    },
    {
      name: 'web_cited_search',
      channel: 'web_research_mcp',
      allowed_in_local_only: false,
      allowed_now: false,
      implemented: false,
      description: 'External web research connector. Not built yet.',
    },
  ],
};

const SAMPLE_RESPONSE = {
  query: 'vane cited',
  channel_used: 'local_workspace',
  hits: [
    {
      citation_id: '[1]',
      source: 'architecture.md',
      line_number: 2,
      snippet: 'Vane cited search returns exact file and line citations.',
      score: 2,
    },
    {
      citation_id: '[2]',
      source: 'https://example.com',
      line_number: 0,
      snippet: 'External hit snippet.',
      score: 1,
    },
  ],
  elapsed_ms: 4.25,
  metric_source: 'measured',
};

describe('parseSearchChannels', () => {
  it('parses a valid backend envelope into typed SearchChannelInfo[]', () => {
    const channels = parseSearchChannels(SAMPLE_CHANNELS_ENVELOPE);
    assert.ok(Array.isArray(channels));
    assert.equal(channels.length, 4);
    assert.equal(channels[0].channel, 'local_workspace');
    assert.equal(channels[0].allowed_in_local_only, true);
    assert.equal(channels[3].channel, 'web_research_mcp');
    assert.equal(channels[3].implemented, false);

    const env = parseSearchChannelsEnvelope(SAMPLE_CHANNELS_ENVELOPE);
    assert.ok(env !== null);
    assert.equal(env.local_only, true);
    assert.equal(env.search_channels.length, 4);
  });

  it('returns null for malformed channel envelopes', () => {
    const badInputs = [
      null,
      undefined,
      'invalid',
      42,
      [],
      {},
      { search_channels: [] }, // missing local_only
      { local_only: 'true', search_channels: [] },
      { local_only: true, search_channels: 'not-an-array' },
      {
        local_only: true,
        search_channels: [{ ...SAMPLE_CHANNELS_ENVELOPE.search_channels[0], channel: 'unknown_channel' }],
      },
      {
        local_only: true,
        search_channels: [{ ...SAMPLE_CHANNELS_ENVELOPE.search_channels[0], implemented: 'yes' }],
      },
      {
        local_only: true,
        search_channels: [{ ...SAMPLE_CHANNELS_ENVELOPE.search_channels[0], name: 123 }],
      },
      {
        local_only: true,
        search_channels: [null],
      },
    ];
    for (const raw of badInputs) {
      assert.equal(parseSearchChannels(raw), null, `expected null for ${JSON.stringify(raw)}`);
      assert.equal(parseSearchChannelsEnvelope(raw), null);
    }
  });
});

describe('parseSearchResponse', () => {
  it('parses a valid CitedSearchResponse including empty hits', () => {
    const parsed = parseSearchResponse(SAMPLE_RESPONSE);
    assert.ok(parsed !== null);
    assert.equal(parsed.query, 'vane cited');
    assert.equal(parsed.channel_used, 'local_workspace');
    assert.equal(parsed.hits.length, 2);
    assert.equal(parsed.hits[0].citation_id, '[1]');
    assert.equal(parsed.hits[0].line_number, 2);
    assert.equal(parsed.hits[1].line_number, 0);
    assert.equal(parsed.elapsed_ms, 4.25);
    assert.equal(parsed.metric_source, 'measured');

    const empty = parseSearchResponse({ ...SAMPLE_RESPONSE, hits: [] });
    assert.ok(empty !== null);
    assert.deepEqual(empty.hits, []);
  });

  it('returns null for malformed responses', () => {
    const badInputs = [
      null,
      undefined,
      'bad',
      [],
      {},
      { ...SAMPLE_RESPONSE, query: 123 },
      { ...SAMPLE_RESPONSE, channel_used: 'bogus_channel' },
      { ...SAMPLE_RESPONSE, hits: 'nope' },
      { ...SAMPLE_RESPONSE, hits: [{ ...SAMPLE_RESPONSE.hits[0], line_number: -1 }] },
      { ...SAMPLE_RESPONSE, hits: [{ ...SAMPLE_RESPONSE.hits[0], line_number: 1.5 }] },
      { ...SAMPLE_RESPONSE, hits: [{ ...SAMPLE_RESPONSE.hits[0], score: Number.NaN }] },
      { ...SAMPLE_RESPONSE, hits: [{ ...SAMPLE_RESPONSE.hits[0], citation_id: null }] },
      { ...SAMPLE_RESPONSE, elapsed_ms: -0.1 },
      { ...SAMPLE_RESPONSE, elapsed_ms: Number.POSITIVE_INFINITY },
      { ...SAMPLE_RESPONSE, elapsed_ms: '4.25' },
      { ...SAMPLE_RESPONSE, metric_source: null },
    ];
    for (const raw of badInputs) {
      assert.equal(parseSearchResponse(raw), null, `expected null for ${JSON.stringify(raw)}`);
    }
  });
});

describe('buildCitedSearchPayload', () => {
  it('builds valid payloads for all 4 channels with zero unknown keys', () => {
    for (const channel of SEARCH_CHANNELS) {
      const res = buildCitedSearchPayload('  vane cited  ', channel, '10');
      assert.equal(res.ok, true, channel);
      assert.deepEqual(res.payload, {
        query: 'vane cited',
        channel,
        max_results: 10,
      });
      for (const key of Object.keys(res.payload)) {
        assert.ok(ALLOWED_REQUEST_KEYS.has(key), `unexpected key: ${key}`);
      }
      assert.equal('searxng_endpoint' in res.payload, false);
      assert.equal('endpoint' in res.payload, false);
    }
  });

  it('omits max_results when blank, null, or undefined', () => {
    for (const blank of [undefined, null, '', '   ']) {
      const res = buildCitedSearchPayload('local search', 'local_workspace', blank);
      assert.equal(res.ok, true);
      assert.deepEqual(res.payload, {
        query: 'local search',
        channel: 'local_workspace',
      });
      assert.equal('max_results' in res.payload, false);
    }
  });

  it('accepts max_results boundary values 1 and 50 (string or number)', () => {
    assert.deepEqual(buildCitedSearchPayload('q', 'local_workspace', '1'), {
      ok: true,
      payload: { query: 'q', channel: 'local_workspace', max_results: 1 },
    });
    assert.deepEqual(buildCitedSearchPayload('q', 'local_workspace', 50), {
      ok: true,
      payload: { query: 'q', channel: 'local_workspace', max_results: 50 },
    });
  });

  it('rejects empty/whitespace query, invalid channel, and out-of-range/non-integer max_results', () => {
    for (const badQuery of ['', '   ', '\n\t']) {
      const res = buildCitedSearchPayload(badQuery, 'local_workspace', '5');
      assert.equal(res.ok, false);
    }

    for (const badChannel of ['', 'mcp', 'local', 'LocalWorkspace', 'web', 'rustxng_sidecar']) {
      const res = buildCitedSearchPayload('query', badChannel, '5');
      assert.equal(res.ok, false);
    }

    for (const badMax of [0, -1, 51, 100, 1.5, '0', '-5', '51', '3.14', '10abc', 'NaN']) {
      const res = buildCitedSearchPayload('query', 'local_workspace', badMax);
      assert.equal(res.ok, false, `expected failure for max_results=${String(badMax)}`);
    }
  });

  it('validates optional path_prefix and rejects it on non-local channels', () => {
    assert.deepEqual(buildCitedSearchPayload('q', 'local_workspace', '5', '  src/search  '), {
      ok: true,
      payload: {
        query: 'q',
        channel: 'local_workspace',
        max_results: 5,
        path_prefix: 'src/search',
      },
    });
    const blank = buildCitedSearchPayload('q', 'local_workspace', null, '   ');
    assert.equal(blank.ok, true);
    assert.equal('path_prefix' in blank.payload, false);

    for (const bad of ['../secret', 'a/../b', '.', 'a/./b', '/etc', 'src/', 'a\\b', 'C:foo', 'a//b', 'a/\0b', 'a/\u0085b', 'a'.repeat(257)]) {
      assert.equal(buildCitedSearchPayload('q', 'local_workspace', null, bad).ok, false, `expected failure for ${JSON.stringify(bad)}`);
    }
    assert.equal(buildCitedSearchPayload('q', 'local_searxng_loopback', null, 'src').ok, false);
    assert.equal(buildCitedSearchPayload('q', 'web_research_mcp', null, 'src').ok, false);
  });
});

describe('coverage parsing and formatCitation', () => {
  it('parses optional coverage fields and rejects malformed ones', () => {
    const withCoverage = parseSearchResponse({
      ...SAMPLE_RESPONSE,
      files_searched: 12,
      skipped_files: 2,
      file_cap_reached: true,
    });
    assert.equal(withCoverage.files_searched, 12);
    assert.equal(withCoverage.skipped_files, 2);
    assert.equal(withCoverage.file_cap_reached, true);

    const legacy = parseSearchResponse(SAMPLE_RESPONSE);
    assert.equal('files_searched' in legacy, false);
    assert.equal('skipped_files' in legacy, false);
    assert.equal('file_cap_reached' in legacy, false);

    for (const bad of [
      { ...SAMPLE_RESPONSE, files_searched: -1 },
      { ...SAMPLE_RESPONSE, files_searched: 1.5 },
      { ...SAMPLE_RESPONSE, skipped_files: '2' },
      { ...SAMPLE_RESPONSE, file_cap_reached: 'true' },
    ]) {
      assert.equal(parseSearchResponse(bad), null);
    }
  });

  it('formats local and URL citations', () => {
    assert.equal(formatCitation(SAMPLE_RESPONSE.hits[0]), '[1] architecture.md:2 — Vane cited search returns exact file and line citations.');
    assert.equal(formatCitation(SAMPLE_RESPONSE.hits[1]), '[2] https://example.com — External hit snippet.');
  });
});
