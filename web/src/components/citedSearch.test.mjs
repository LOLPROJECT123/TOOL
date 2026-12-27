import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  SEARCH_CHANNELS,
  buildCitedSearchPayload,
  parseSearchChannels,
  parseSearchChannelsEnvelope,
  parseSearchResponse,
} from './citedSearch.ts';

const ALLOWED_REQUEST_KEYS = new Set(['query', 'channel', 'max_results']);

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
});
