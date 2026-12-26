// Run: node --test "src/**/*.test.mjs"
// A page shows what the gateway answered, not a fixed figure.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { describe, it } from 'node:test';

const read = (name) => readFileSync(new URL(name, import.meta.url), 'utf8');

describe('the ticket board', () => {
  const panel = read('TeamWorkspacePanel.tsx');

  it('shows no money per ticket and sends no budget', () => {
    assert.match(panel, /Assignee: @\{t\.assignee_handle\}\s*<\/div>/);
    assert.doesNotMatch(panel, /t\.spent_usd|t\.budget_usd|[^_]budget_usd:/);
  });
});

describe('the red-team result', () => {
  const page = read('Phase3Views.tsx');

  it('counts the probes in the answer', () => {
    assert.match(page, /`ALL \$\{redTeam\.probes\.length\} PROBES PASSED`/);
    assert.doesNotMatch(page, /ALL \d+ PROBES/);
  });

  it('says in a sentence that there is no telemetry, not as a status', () => {
    assert.match(page, /<p[^>]*>TOOL has no telemetry\.<\/p>/);
    assert.doesNotMatch(page, /Telemetry: (OFF|ON)/i);
  });

  it('names the Airplane mode rule from the answer, not a count of connections', () => {
    assert.match(
      page,
      /Airplane mode rule: \{redTeam\.outbound_connections_in_airplane_test === 0 \? 'refused the test request' : "didn't refuse the test request"\}/,
    );
    assert.doesNotMatch(page, /Airplane outbound|outbound connections in Airplane|blocks outside connections/i);
  });

  it('calls the tool audit log by its name only', () => {
    assert.match(page, />Tool audit log<\/h3>/);
    assert.doesNotMatch(page, /immutable/i);
  });
});

describe('the settings screen on the phone', () => {
  const screen = read('../mobile/settings/SettingsScreen.tsx');

  it('says the same sentence about telemetry, with no on or off row', () => {
    assert.match(screen, />TOOL has no telemetry\.<\/span>/);
    assert.doesNotMatch(screen, />Telemetry<|data\.telemetry/);
  });
});
