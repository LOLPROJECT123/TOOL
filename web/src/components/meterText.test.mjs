import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { contextNotKnown, gpuBandwidth, gpuMemory, replyCost } from './meterText.ts';

const paid = (cost_source, est_cost_usd = 0.5) => replyCost({ cost_source, est_cost_usd, residency: 'Third-party API' });

describe('replyCost', () => {
  it('says estimated for every estimate', () => {
    for (const source of ['estimated', 'reported_tokens_official_rate', 'price_row', 'price_row_answering_model']) {
      assert.equal(paid(source), 'est. $0.50');
    }
  });

  it('names a billed figure and one that may not be billed', () => {
    assert.equal(paid('openrouter_billed'), '$0.50 billed by the provider');
    assert.equal(paid('declined_may_not_be_billed'), 'est. $0.50, may not be billed');
  });

  it('says so when the source is not known', () => {
    assert.equal(paid('something_new'), '$0.50 (source unknown)');
    assert.equal(paid(undefined), '$0.50 (source unknown)');
  });

  it('shows no figure when the cost is not known', () => {
    for (const source of [
      'reserved_upper_bound_usage_not_reported',
      'declined_usage_not_reported_may_not_be_billed',
      'price_row_other_model_unconfirmed',
    ]) {
      assert.equal(paid(source), 'Cost: Unknown');
    }
    for (const cost of [undefined, null, NaN, -1]) {
      assert.equal(replyCost({ cost_source: 'price_row', est_cost_usd: cost }), 'Cost: Unknown');
    }
  });

  it('says no cost for a free destination only', () => {
    assert.equal(replyCost({ cost_source: 'free_destination', est_cost_usd: 0 }), 'No cost');
    assert.equal(replyCost({ cost_source: 'estimated', est_cost_usd: 0, residency: 'Local' }), 'No cost');
    assert.equal(paid('price_row', 0), 'est. $0.00');
    assert.equal(replyCost({ cost_source: 'estimated', est_cost_usd: 0 }), 'est. $0.00');
  });

  it('never shows a small cost as zero', () => {
    assert.equal(paid('price_row', 0.00001), 'est. less than $0.0001');
  });
});

describe('GPU figures', () => {
  it('shows a size that was not read as unknown', () => {
    for (const vram_total_gb of [0, undefined, null, NaN]) {
      assert.equal(gpuMemory({ vram_total_gb, vram_free_gb: 0 }, 'nvidia-smi'), 'Unknown');
    }
    for (const vram_free_gb of [undefined, null, NaN]) {
      assert.equal(gpuMemory({ vram_total_gb: 8, vram_free_gb }, 'nvidia-smi'), 'Unknown / 8 GB');
    }
  });

  it('keeps a real reading, also nothing free', () => {
    assert.equal(gpuMemory({ vram_total_gb: 8, vram_free_gb: 6.25 }, 'nvidia-smi'), '6.25 / 8 GB');
    assert.equal(gpuMemory({ vram_total_gb: 8, vram_free_gb: 0 }, 'nvidia-smi'), '0 / 8 GB');
  });

  it('marks the guess of the Windows device list', () => {
    assert.equal(gpuMemory({ vram_total_gb: 4, vram_free_gb: 3.4 }, 'windows-cim'), 'est. 3.4 / 4 GB');
  });

  it('shows an unread bandwidth as unknown', () => {
    assert.equal(gpuBandwidth({ est_bandwidth_gbps: 256 }), '256 GB/s');
    for (const est_bandwidth_gbps of [0, undefined, null, NaN]) {
      assert.equal(gpuBandwidth({ est_bandwidth_gbps }), 'Unknown');
    }
  });
});

describe('contextNotKnown', () => {
  const message = (payload = {}) => ({ event_type: 'message', payload });

  it('says so for a copied chat, whose replies carry no figures', () => {
    assert.equal(contextNotKnown([message(), message({ text: 'a copied reply' })]), true);
  });

  it('leaves a new chat and a chat with figures to the strip', () => {
    assert.equal(contextNotKnown([]), false);
    assert.equal(contextNotKnown([message(), message({ metrics: { context_used: 1 } })]), false);
  });
});
