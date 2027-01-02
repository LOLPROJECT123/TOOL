// What Settings > Voice says of each engine: a listed licence is not a checked
// one, and nothing here lets an engine run or stops it.

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { gateway, mount, words } from '../mobile/shell/testing/screenStand.mjs';

const { VoiceSettingsPanel } = await import('./VoiceSettingsPanel.tsx');

const verdict = (id, more) => ({
  id,
  display_name: id,
  license: 'MIT',
  allowed: true,
  license_status: 'allowed',
  blockers: [],
  flags_unchecked: false,
  ...more,
});

describe('the voice engines in Settings', () => {
  it('names the listed licence as unchecked, says which flags are, and never says Allowed', async () => {
    gateway({
      'GET /api/voice/providers': () => ({
        providers: [],
        settings: { enabled: true, stt_provider_id: 'a', tts_provider_id: 'b', offline_only: true },
      }),
      'GET /api/voice/gate': () => ({
        enabled: true,
        offline_only: true,
        local_only_lock: false,
        verdicts: [
          verdict('Listener'),
          verdict('Speaker', { allowed: false, blockers: ['not_installed'], flags_unchecked: true }),
          verdict('Nameless', { license: '', allowed: false, license_status: 'unknown' }),
        ],
      }),
    });
    const screen = mount(VoiceSettingsPanel);
    const said = words(await screen.settle()).replace(/\s+/g, ' ');
    assert.match(said, /Listener ?— Licence as listed by TOOL, not checked: ?MIT ?\.(?! ?Command)/);
    assert.match(said, /Speaker ?— [^—]*Not installed\. ?Command flags not checked against a real install\./);
    assert.match(said, /Nameless ?— Licence as listed by TOOL, not checked: ?unknown/);
    assert.doesNotMatch(said, /Allowed/i);
    screen.unmount();
  });
});
