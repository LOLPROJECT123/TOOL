import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const src = fileURLToPath(new URL('../', import.meta.url));
const read = (path) => readFileSync(new URL(path, import.meta.url), 'utf8');
const sample = /Chief of Staff|Job Hunt Assistant|Message Drafter|agent_chief|agent_career|agent_comms/;

describe('no sample agents', () => {
  it('are named by no page', () => {
    const pages = readdirSync(src, { recursive: true }).filter((f) => /\.tsx?$/.test(f));
    assert.ok(pages.length > 10);
    for (const page of pages) assert.doesNotMatch(readFileSync(src + page, 'utf8'), sample, page);
  });

  it('are not built into the gateway', () => {
    assert.doesNotMatch(read('../../../gateway/src/agents/mod.rs'), sample);
  });

  it('have no view or count left that would show them', () => {
    assert.doesNotMatch(read('./Phases4to9Views.tsx'), /AgentsAndMessagingView|agents\/overview/);
    assert.doesNotMatch(read('../mobile/agent/logic.ts'), /normalizeOverview|rosterCount/);
  });
});
