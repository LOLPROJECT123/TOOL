import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  buildConfirmPayload,
  buildProposePayload,
  diffSettings,
  extractApiError,
  formatRemainingWindow,
  getPhoneAccessDisclosure,
  isLowerHexSha256,
  parseConfirmResponse,
  parsePhoneNetworksResponse,
  parsePhoneSettingsResponse,
  parseProposeResponse,
  parseRollbackResponse,
  sha256Prefix,
  TRANSPORT_ENCRYPTION_NOTE,
} from './phoneAccessLogic.ts';

const VALID_SHA = 'a'.repeat(64);
const BASE_SETTINGS = {
  enabled: false,
  interface_name: null,
  bind_address: null,
  prefix: null,
  port: null,
};
const ENABLED_SETTINGS = {
  enabled: true,
  interface_name: 'Tailscale',
  bind_address: '100.64.0.10',
  prefix: 32,
  port: 8443,
};

describe('parsePhoneNetworksResponse', () => {
  it('accepts a valid gateway networks payload', () => {
    const parsed = parsePhoneNetworksResponse({
      phone_access: 'not_built',
      message: "Phone access isn't built yet.",
      can_tell: true,
      reason: null,
      interfaces: [
        {
          name: 'Tailscale',
          kind: 'tunnel',
          addresses: ['100.64.0.10'],
          carries_other_traffic: false,
          accepted: true,
          reason: "A private network's tunnel.",
          accepted_addresses: ['100.64.0.10'],
        },
        {
          name: 'Wi-Fi',
          kind: 'wifi',
          addresses: ['192.168.1.5'],
          carries_other_traffic: null,
          accepted: false,
          reason: 'This is Wi-Fi.',
          accepted_addresses: [],
        },
      ],
    });
    assert.ok(parsed);
    assert.equal(parsed.interfaces.length, 2);
    assert.equal(parsed.interfaces[0].accepted, true);
    assert.equal(parsed.interfaces[1].carries_other_traffic, null);
  });

  it('rejects malformed or adversarial responses', () => {
    assert.equal(parsePhoneNetworksResponse(null), null);
    assert.equal(parsePhoneNetworksResponse([]), null);
    assert.equal(
      parsePhoneNetworksResponse({
        phone_access: 123,
        message: 'ok',
        can_tell: true,
        reason: null,
        interfaces: [],
      }),
      null,
    );
    assert.equal(
      parsePhoneNetworksResponse({
        phone_access: 'not_built',
        message: 'ok',
        can_tell: 'true',
        reason: null,
        interfaces: [],
      }),
      null,
    );
    assert.equal(
      parsePhoneNetworksResponse({
        phone_access: 'not_built',
        message: 'ok',
        can_tell: true,
        reason: null,
        interfaces: [
          {
            name: { bad: true },
            kind: 'tunnel',
            addresses: ['100.64.0.10'],
            carries_other_traffic: false,
            accepted: true,
            reason: 'ok',
            accepted_addresses: [],
          },
        ],
      }),
      null,
    );
    assert.equal(
      parsePhoneNetworksResponse({
        phone_access: 'not_built',
        message: 'ok',
        can_tell: true,
        reason: null,
        interfaces: [
          {
            name: 'tun0',
            kind: 'tunnel',
            addresses: ['100.64.0.10'],
            carries_other_traffic: 'no',
            accepted: true,
            reason: 'ok',
            accepted_addresses: [],
          },
        ],
      }),
      null,
    );
  });
});

describe('parsePhoneSettingsResponse', () => {
  it('accepts valid settings with no pending proposal', () => {
    const parsed = parsePhoneSettingsResponse({
      phone_access: 'not_built',
      listener_active: false,
      committed: BASE_SETTINGS,
      effective: BASE_SETTINGS,
      pending: null,
      last_rollback_reason: null,
    });
    assert.ok(parsed);
    assert.equal(parsed.listener_active, false);
    assert.equal(parsed.pending, null);
  });

  it('accepts valid settings with a pending proposal and rollback reason', () => {
    const parsed = parsePhoneSettingsResponse({
      phone_access: 'not_built',
      listener_active: false,
      committed: BASE_SETTINGS,
      effective: ENABLED_SETTINGS,
      pending: {
        change_id: 'chg-1',
        proposed_sha256: VALID_SHA,
        proposed_by: 'owner',
        started_at_unix: 1000,
        deadline_unix: 1060,
        attempts_remaining: 3,
      },
      last_rollback_reason: 'window_expired',
    });
    assert.ok(parsed);
    assert.equal(parsed.pending?.proposed_sha256, VALID_SHA);
    assert.equal(parsed.last_rollback_reason, 'window_expired');
  });

  it('rejects missing or invalid proposed_sha256 and bad booleans', () => {
    assert.equal(
      parsePhoneSettingsResponse({
        phone_access: 'not_built',
        listener_active: 'false',
        committed: BASE_SETTINGS,
        effective: BASE_SETTINGS,
        pending: null,
        last_rollback_reason: null,
      }),
      null,
    );
    assert.equal(
      parsePhoneSettingsResponse({
        phone_access: 'not_built',
        listener_active: false,
        committed: BASE_SETTINGS,
        effective: ENABLED_SETTINGS,
        pending: {
          change_id: 'chg-1',
          // missing proposed_sha256
          proposed_by: 'owner',
          started_at_unix: 1000,
          deadline_unix: 1060,
          attempts_remaining: 3,
        },
        last_rollback_reason: null,
      }),
      null,
    );
    assert.equal(
      parsePhoneSettingsResponse({
        phone_access: 'not_built',
        listener_active: false,
        committed: BASE_SETTINGS,
        effective: ENABLED_SETTINGS,
        pending: {
          change_id: 'chg-1',
          proposed_sha256: 'A'.repeat(64),
          proposed_by: 'owner',
          started_at_unix: 1000,
          deadline_unix: 1060,
          attempts_remaining: 3,
        },
        last_rollback_reason: null,
      }),
      null,
    );
    assert.equal(
      parsePhoneSettingsResponse({
        phone_access: 'not_built',
        listener_active: false,
        committed: BASE_SETTINGS,
        effective: BASE_SETTINGS,
        pending: null,
        last_rollback_reason: 'unexpected_reason',
      }),
      null,
    );
  });
});

describe('action response parsers', () => {
  it('validates propose, confirm, and rollback responses strictly', () => {
    assert.ok(
      parseProposeResponse({
        phone_access: 'not_built',
        listener_active: false,
        change_id: 'chg-1',
        confirm_token: 'tok-secret',
        proposed_sha256: VALID_SHA,
        deadline_unix: 1060,
        committed: BASE_SETTINGS,
        effective: ENABLED_SETTINGS,
      }),
    );
    assert.equal(
      parseProposeResponse({
        phone_access: 'not_built',
        listener_active: false,
        change_id: 'chg-1',
        confirm_token: '',
        proposed_sha256: VALID_SHA,
        deadline_unix: 1060,
        committed: BASE_SETTINGS,
        effective: ENABLED_SETTINGS,
      }),
      null,
    );
    assert.ok(
      parseConfirmResponse({
        phone_access: 'not_built',
        listener_active: false,
        confirmed: true,
        committed: ENABLED_SETTINGS,
        effective: ENABLED_SETTINGS,
      }),
    );
    assert.ok(
      parseRollbackResponse({
        phone_access: 'not_built',
        listener_active: false,
        rolled_back: true,
        committed: BASE_SETTINGS,
        effective: BASE_SETTINGS,
      }),
    );
  });
});

describe('request builders', () => {
  it('clears optional fields when disabling phone access', () => {
    const res = buildProposePayload({
      enabled: false,
      interfaceName: 'Tailscale',
      bindAddress: '100.64.0.10',
      prefix: '32',
      port: '8443',
      windowSecs: '60',
    });
    assert.equal(res.ok, true);
    assert.deepEqual(res.payload, {
      enabled: false,
      interface_name: null,
      bind_address: null,
      prefix: null,
      port: null,
      window_secs: 60,
    });
  });

  it('builds a valid enabled payload and rejects invalid bounds', () => {
    const ok = buildProposePayload({
      enabled: true,
      interfaceName: 'Tailscale',
      bindAddress: '100.64.0.10',
      prefix: '32',
      port: '8443',
      windowSecs: '120',
    });
    assert.equal(ok.ok, true);
    assert.deepEqual(ok.payload, {
      enabled: true,
      interface_name: 'Tailscale',
      bind_address: '100.64.0.10',
      prefix: 32,
      port: 8443,
      window_secs: 120,
    });

    assert.equal(
      buildProposePayload({
        enabled: true,
        interfaceName: 'Tailscale',
        bindAddress: '100.64.0.10',
        prefix: '33',
        port: '8443',
        windowSecs: '60',
      }).ok,
      false,
    );
    assert.equal(
      buildProposePayload({
        enabled: true,
        interfaceName: 'Tailscale',
        bindAddress: '100.64.0.10',
        prefix: '32',
        port: '80',
        windowSecs: '60',
      }).ok,
      false,
    );
    assert.equal(
      buildProposePayload({
        enabled: false,
        interfaceName: '',
        bindAddress: '',
        prefix: '',
        port: '',
        windowSecs: '10',
      }).ok,
      false,
    );
  });

  it('builds confirm payload with exact proposed_sha256 and rejects invalid tickets', () => {
    const ok = buildConfirmPayload({
      change_id: 'chg-9',
      confirm_token: 'tok-abc',
      proposed_sha256: VALID_SHA,
    });
    assert.equal(ok.ok, true);
    assert.deepEqual(ok.payload, {
      change_id: 'chg-9',
      confirm_token: 'tok-abc',
      proposed_sha256: VALID_SHA,
    });
    assert.equal(isLowerHexSha256(VALID_SHA), true);
    assert.equal(isLowerHexSha256('b'.repeat(63)), false);
    assert.equal(
      buildConfirmPayload({ change_id: 'chg-9', confirm_token: 'tok', proposed_sha256: '' }).ok,
      false,
    );
    assert.equal(
      buildConfirmPayload({ change_id: 'chg-9', confirm_token: '', proposed_sha256: VALID_SHA }).ok,
      false,
    );
  });
});

describe('honest disclosures and formatting helpers', () => {
  it('never implies a listener is active when not_built or listener_active is false', () => {
    const notBuilt = getPhoneAccessDisclosure('not_built', false);
    assert.equal(notBuilt.badgeTone, 'warn');
    assert.match(notBuilt.headline, /not built/i);
    assert.match(notBuilt.headline, /no phone listener socket/i);
    assert.equal(notBuilt.encryptionLine, TRANSPORT_ENCRYPTION_NOTE);

    const unknown = getPhoneAccessDisclosure(null, null);
    assert.equal(unknown.badgeTone, 'warn');
    assert.match(unknown.headline, /unknown|could not be verified/i);
    assert.equal(unknown.encryptionLine, TRANSPORT_ENCRYPTION_NOTE);

    // Even if listener_active were unexpectedly true while phone_access === 'not_built', stay honest.
    const conflicting = getPhoneAccessDisclosure('not_built', true);
    assert.equal(conflicting.badgeTone, 'warn');

    // Missing phoneAccess with listener_active true must NOT claim Listener active.
    const missingAccess = getPhoneAccessDisclosure(null, true);
    assert.equal(missingAccess.badgeTone, 'warn');
    assert.equal(missingAccess.badgeText, 'Status unknown — treating as inactive');

    // Ready phoneAccess with listener_active false reports inactive distinctly from not_built.
    const readyInactive = getPhoneAccessDisclosure('ready', false);
    assert.equal(readyInactive.badgeTone, 'warn');
    assert.equal(readyInactive.badgeText, 'Listener inactive');
    assert.equal(readyInactive.encryptionLine, TRANSPORT_ENCRYPTION_NOTE);
  });

  it('formats remaining confirmation window cleanly', () => {
    assert.deepEqual(formatRemainingWindow(1045, 1000), {
      label: '45s remaining',
      expired: false,
      remainingSecs: 45,
    });
    assert.deepEqual(formatRemainingWindow(1125, 1000), {
      label: '2m 5s remaining',
      expired: false,
      remainingSecs: 125,
    });
    assert.deepEqual(formatRemainingWindow(1000, 1000), {
      label: 'Expired (reverts on next check)',
      expired: true,
      remainingSecs: 0,
    });
  });

  it('diffs committed and effective settings and extracts safe errors', () => {
    assert.deepEqual(diffSettings(BASE_SETTINGS, BASE_SETTINGS), []);
    const diffs = diffSettings(BASE_SETTINGS, ENABLED_SETTINGS);
    assert.equal(diffs.length, 5);
    assert.deepEqual(diffs[0], { field: 'Enabled', from: 'Disabled', to: 'Enabled' });
    assert.equal(sha256Prefix(VALID_SHA), 'aaaaaaaaaaaa');
    assert.equal(extractApiError({ error: 'Blocked by Airplane Mode.' }, 403), 'Blocked by Airplane Mode.');
    assert.equal(extractApiError(null, 502), 'Request failed (error 502).');
  });
});
