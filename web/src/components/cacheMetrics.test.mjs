import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { describe, it } from 'node:test';
import { cacheLabel, firstTokenLabel, prefixLabel, speedLabel } from './cacheMetrics.ts';

describe('firstTokenLabel', () => {
  it('says a measured time is when the first words came', () => {
    assert.equal(firstTokenLabel(320, 'measured'), 'first words after 320 ms');
    assert.equal(firstTokenLabel(319.6, 'measured'), 'first words after 320 ms');
    assert.equal(firstTokenLabel(0, 'measured'), 'first words after 0 ms');
  });

  it('says a reply that came in one piece gives only the whole time', () => {
    assert.equal(firstTokenLabel(2100, 'upper_bound_full_response'), 'whole reply took 2,100 ms');
  });

  it('shows no number for an estimated time', () => {
    assert.equal(firstTokenLabel(2100, 'estimated'), 'first words: not measured');
  });

  it('says the method is not recorded when the source is missing or unknown', () => {
    for (const source of [undefined, null, '', 'reported', 'something_else', 7]) {
      assert.equal(firstTokenLabel(2100, source), '2,100 ms, timing method not recorded');
    }
  });

  it('says not measured for a missing, negative or non-number time', () => {
    for (const ms of [undefined, null, -1, NaN, Infinity, '320', {}]) {
      for (const source of ['measured', 'upper_bound_full_response', undefined]) {
        assert.equal(firstTokenLabel(ms, source), 'first words: not measured');
      }
    }
  });

  it('never gives the word "reported"', () => {
    const times = [undefined, null, -1, NaN, 0, 320, 2100, 'reported'];
    const sources = [undefined, null, '', 'measured', 'upper_bound_full_response', 'estimated', 'reported'];
    for (const ms of times) {
      for (const source of sources) assert.doesNotMatch(firstTokenLabel(ms, source), /reported/i);
    }
  });
});

describe('where first-token times are shown', () => {
  const src = new URL('../', import.meta.url);
  const files = readdirSync(src, { recursive: true })
    .map((name) => String(name).replaceAll('\\', '/'))
    .filter((name) => /\.tsx?$/.test(name) && name !== 'components/cacheMetrics.ts');
  const read = (name) => readFileSync(new URL(name, src), 'utf8');

  it('desktop and phone both use firstTokenLabel', () => {
    assert.equal(read('App.tsx').match(/firstTokenLabel\(/g)?.length, 3);
    assert.equal(read('mobile/home/Messages.tsx').match(/firstTokenLabel\(/g)?.length, 2);
  });

  it('a saved reply passes its source', () => {
    assert.match(read('App.tsx'), /firstTokenLabel\(ev\.payload\.metrics\.ttft_ms, ev\.payload\.metrics\.ttft_source\)/);
    assert.match(read('mobile/home/Messages.tsx'), /firstTokenLabel\(metrics\.ttft_ms, metrics\.ttft_source\)/);
  });

  it('a live reply passes the source the gateway sent', () => {
    const reader = /const ttftSource = typeof payload\.ttft_source === 'string' \? payload\.ttft_source : undefined;/;
    assert.match(read('App.tsx'), reader);
    assert.match(read('mobile/home/useChat.ts'), reader);
    assert.match(read('App.tsx'), /firstTokenLabel\(streamMetrics\.ttftMs, streamMetrics\.ttftSource\)/);
    assert.match(read('mobile/home/Messages.tsx'), /firstTokenLabel\(metrics\.ttftMs, metrics\.ttftSource\)/);
  });

  it('the usage table passes each row its source, under a plain heading', () => {
    assert.match(read('App.tsx'), /firstTokenLabel\(u\.ttft_ms, u\.ttft_source\)/);
    assert.match(read('App.tsx'), /<th>Time to first token<\/th>/);
    assert.match(read('types.ts'), /interface UsageRecord \{[^}]*ttft_source\?: string \| null;/);
  });

  it('no other place builds the text or renames the source', () => {
    assert.ok(files.includes('App.tsx') && files.includes('mobile/home/useChat.ts'));
    for (const name of files) {
      assert.doesNotMatch(
        read(name),
        /TTFT \$?\{|ttft(_ms|Ms)\}\s*ms|first words after|whole reply took|timing method not recorded|first words: not measured|upper_bound_full_response/,
        name,
      );
    }
  });
});

describe('speedLabel', () => {
  it('shows the number and says how it is known', () => {
    assert.equal(speedLabel(42.5, 'estimated'), '42.5 tok/s (estimated)');
    assert.equal(speedLabel(42.5, 'whole_reply'), '42.5 tok/s (reported)');
    assert.equal(speedLabel(50, 'engine_reported'), '50 tok/s (reported)');
  });

  it('gives no label when the source is missing or unknown', () => {
    assert.equal(speedLabel(42.5), '42.5 tok/s');
    assert.equal(speedLabel(42.5, ''), '42.5 tok/s');
    assert.equal(speedLabel(42.5, 'something_else'), '42.5 tok/s');
  });

  it('says not measured for a speed of 0 or none, and for a reply with no output', () => {
    for (const speed of [0, -1, NaN, Infinity, undefined, null]) {
      assert.equal(speedLabel(speed, 'whole_reply', 12), 'speed: not measured');
    }
    assert.equal(speedLabel(42.5, 'estimated', 0), 'speed: not measured');
    assert.equal(speedLabel(42.5, null, 12), '42.5 tok/s');
  });

  it('every saved speed goes through it, with the output tokens', () => {
    const read = (name) => readFileSync(new URL(name, import.meta.url), 'utf8');
    const app = read('../App.tsx');
    assert.match(app, /speedLabel\(u\.tok_per_sec, u\.tok_per_sec_source, u\.output_tokens\)/);
    assert.match(app, /speedLabel\(ev\.payload\.metrics\.tok_per_sec, ev\.payload\.metrics\.tok_per_sec_source, ev\.payload\.metrics\.output_tokens\)\} · \{firstTokenLabel\(/);
    assert.match(read('../mobile/home/Messages.tsx'), /speedLabel\(metrics\.tok_per_sec, metrics\.tok_per_sec_source, metrics\.output_tokens\)/);
    assert.match(read('CodexWorkspaceView.tsx'), /speedLabel\(result\.effective_tok_per_sec, undefined, result\.total_output_tokens\)/);
  });
});

describe('cacheLabel', () => {
  it('returns "cache not reported" when cache_reported is false or omitted', () => {
    assert.equal(
      cacheLabel({ cached_tokens: 0, cache_hit_rate: 0, cache_reported: false }),
      'cache not reported',
    );
    assert.equal(
      cacheLabel({ cached_tokens: 0, cache_hit_rate: 0 }),
      'cache not reported',
    );
    assert.equal(
      cacheLabel({ cached_tokens: 500, cache_hit_rate: 0.8, cache_write_tokens: 100, cache_reported: false }),
      'cache not reported',
    );
    assert.equal(
      cacheLabel({ cached_tokens: 500, cache_hit_rate: 0.8 }),
      'cache not reported',
    );
  });

  it('formats hit rate and read tokens when cache_reported is true without writes', () => {
    assert.equal(
      cacheLabel({ cached_tokens: 1200, cache_hit_rate: 0.75, cache_reported: true }),
      'cache 75% (1200 read)',
    );
    assert.equal(
      cacheLabel({ cached_tokens: 1200, cache_hit_rate: 0.754, cache_reported: true }),
      'cache 75% (1200 read)',
    );
    assert.equal(
      cacheLabel({ cached_tokens: 1200, cache_hit_rate: 0.756, cache_reported: true }),
      'cache 76% (1200 read)',
    );
    assert.equal(
      cacheLabel({ cached_tokens: 0, cache_hit_rate: 0, cache_reported: true }),
      'cache 0% (0 read)',
    );
  });

  it('includes cache_write_tokens only when positive and omits ", 0 written"', () => {
    assert.equal(
      cacheLabel({
        cached_tokens: 400,
        cache_hit_rate: 0.5,
        cache_write_tokens: 150,
        cache_reported: true,
      }),
      'cache 50% (400 read, 150 written)',
    );
    assert.equal(
      cacheLabel({
        cached_tokens: 400,
        cache_hit_rate: 0.5,
        cache_write_tokens: 0,
        cache_reported: true,
      }),
      'cache 50% (400 read)',
    );
  });
});

describe('prefixLabel', () => {
  it('returns null for undefined, null, or missing status', () => {
    assert.equal(prefixLabel(undefined), null);
    assert.equal(prefixLabel(null), null);
    assert.equal(prefixLabel({}), null);
    assert.equal(prefixLabel({ status: null }), null);
    assert.equal(prefixLabel({ status: undefined }), null);
  });

  it('formats first_request and stable statuses', () => {
    assert.equal(prefixLabel({ status: 'first_request' }), 'prefix: first request');
    assert.equal(prefixLabel({ status: 'stable' }), 'prefix: reused');
  });

  it('formats diverged status with each known reason and 1-based message index', () => {
    const cases = [
      ['model_changed', 'model changed'],
      ['system_changed', 'instructions changed'],
      ['message_changed', 'an earlier message changed'],
      ['history_shortened', 'earlier messages were removed'],
    ];
    for (const [reason, text] of cases) {
      assert.equal(
        prefixLabel({ status: 'diverged', divergence_index: 2, reason }),
        `prefix changed at message 3 (${text})`,
      );
    }
  });

  it('formats divergence_index 0 as message 1 and omits index when absent', () => {
    assert.equal(
      prefixLabel({ status: 'diverged', divergence_index: 0, reason: 'system_changed' }),
      'prefix changed at message 1 (instructions changed)',
    );
    assert.equal(
      prefixLabel({ status: 'diverged', reason: 'model_changed' }),
      'prefix changed (model changed)',
    );
    assert.equal(
      prefixLabel({ status: 'diverged', divergence_index: null, reason: 'history_shortened' }),
      'prefix changed (earlier messages were removed)',
    );
  });

  it('uses (unknown) for unknown, missing, or null reasons', () => {
    assert.equal(
      prefixLabel({ status: 'diverged', divergence_index: 1, reason: 'something_else' }),
      'prefix changed at message 2 (unknown)',
    );
    assert.equal(
      prefixLabel({ status: 'diverged', divergence_index: 1 }),
      'prefix changed at message 2 (unknown)',
    );
    assert.equal(
      prefixLabel({ status: 'diverged', reason: null }),
      'prefix changed (unknown)',
    );
  });
});
