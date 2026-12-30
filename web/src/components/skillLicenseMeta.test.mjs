// Unit and panel rendering tests for per-version license tracking (#41).

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { button, gateway, mount, words } from '../mobile/shell/testing/screenStand.mjs';
import {
  formatLicenseBasisChangeNote,
  formatLicenseChangeNotice,
  hasVersionLicenseChanged,
  summarizeLicenseHistory,
} from './skillLicenseMeta.ts';

const { SkillPacksPanel } = await import('./SkillPacksPanel.tsx');

const entry = (version_no, license, overrides = {}) => ({
  version_no,
  id: `v${version_no}`,
  commit: `abcdef1234567890abcdef1234567890abcdef0${version_no}`,
  license,
  license_basis: 'repository license file LICENSE',
  state: 'approved',
  blocked: false,
  created_at: `2026-12-2${version_no}T10:00:00Z`,
  ...overrides,
});

describe('hasVersionLicenseChanged', () => {
  it('returns true only when license_changed is strictly true', () => {
    assert.equal(hasVersionLicenseChanged({ license_changed: true }), true);
    assert.equal(hasVersionLicenseChanged({ license_changed: false }), false);
    assert.equal(hasVersionLicenseChanged({}), false);
    assert.equal(hasVersionLicenseChanged(null), false);
    assert.equal(hasVersionLicenseChanged(undefined), false);
  });
});

describe('formatLicenseChangeNotice', () => {
  it('returns null when previous is missing or matches case-insensitively', () => {
    assert.equal(formatLicenseChangeNotice('MIT', null), null);
    assert.equal(formatLicenseChangeNotice('MIT', undefined), null);
    assert.equal(formatLicenseChangeNotice('MIT', ''), null);
    assert.equal(formatLicenseChangeNotice('MIT', '   '), null);
    assert.equal(formatLicenseChangeNotice('MIT', 'mit'), null);
    assert.equal(formatLicenseChangeNotice('  Apache-2.0 ', 'apache-2.0'), null);
  });

  it('formats a plain-English notice with previous license, basis, and current license', () => {
    const withBasis = formatLicenseChangeNotice('Apache-2.0', 'MIT', 'repository license file LICENSE');
    assert.equal(
      withBasis,
      'License changed from MIT (repository license file LICENSE) to Apache-2.0. Review the updated license before approving or using this version.',
    );

    const withoutBasis = formatLicenseChangeNotice('BSD-3-Clause', 'MIT');
    assert.equal(
      withoutBasis,
      'License changed from MIT to BSD-3-Clause. Review the updated license before approving or using this version.',
    );

    const blankBasis = formatLicenseChangeNotice('ISC', 'MIT', '   ');
    assert.equal(
      blankBasis,
      'License changed from MIT to ISC. Review the updated license before approving or using this version.',
    );
  });

  it('uses rollback wording when viewing an older version than the active baseline', () => {
    const rollback = formatLicenseChangeNotice('MIT', 'Apache-2.0', 'license file LICENSE', {
      currentVersionNo: 1,
      baselineVersionNo: 2,
    });
    assert.equal(
      rollback,
      'License differs from the active version (v2: Apache-2.0 (license file LICENSE) → this version: MIT).',
    );
  });
});

describe('formatLicenseBasisChangeNote', () => {
  it('reports basis change only when flag is true and bases differ case-insensitively', () => {
    assert.equal(formatLicenseBasisChangeNote('license file LICENSE', 'repository license file LICENSE', false), null);
    assert.equal(formatLicenseBasisChangeNote('license file LICENSE', 'repository license file LICENSE', undefined), null);
    assert.equal(formatLicenseBasisChangeNote('license file LICENSE', '  LICENSE FILE LICENSE ', true), null);
    assert.equal(formatLicenseBasisChangeNote('license file LICENSE', null, true), null);
    assert.equal(
      formatLicenseBasisChangeNote('license file LICENSE', 'repository license file LICENSE', true),
      'License source/basis changed from repository license file LICENSE to license file LICENSE.',
    );
  });
});

describe('summarizeLicenseHistory', () => {
  it('handles empty and single-version histories', () => {
    assert.deepEqual(summarizeLicenseHistory([]), {
      totalVersions: 0,
      distinctLicenses: [],
      transitions: [],
      hasChange: false,
    });

    assert.deepEqual(summarizeLicenseHistory([entry(1, 'MIT')]), {
      totalVersions: 1,
      distinctLicenses: ['MIT'],
      transitions: [],
      hasChange: false,
    });
  });

  it('preserves first casing and ignores case/whitespace differences', () => {
    const summary = summarizeLicenseHistory([
      entry(1, 'MIT'),
      entry(2, '  mit '),
      entry(3, 'Mit'),
    ]);
    assert.deepEqual(summary, {
      totalVersions: 3,
      distinctLicenses: ['MIT'],
      transitions: [],
      hasChange: false,
    });
  });

  it('sorts out-of-order entries and reports every transition without mutating input', () => {
    const input = [
      entry(3, 'MIT'),
      entry(1, 'MIT'),
      entry(2, 'Apache-2.0'),
    ];
    const summary = summarizeLicenseHistory(input);
    assert.deepEqual(summary, {
      totalVersions: 3,
      distinctLicenses: ['MIT', 'Apache-2.0'],
      transitions: [
        { fromVersion: 1, toVersion: 2, fromLicense: 'MIT', toLicense: 'Apache-2.0' },
        { fromVersion: 2, toVersion: 3, fromLicense: 'Apache-2.0', toLicense: 'MIT' },
      ],
      hasChange: true,
    });
    assert.equal(input[0].version_no, 3);
  });
});

describe('SkillPacksPanel license alerts and history', () => {
  it('shows list badge, detail alert banner, and collapsible history', async () => {
    const v1 = {
      id: 'v1',
      version_no: 1,
      state: 'approved',
      blocked: false,
      block_count: 0,
      warn_count: 0,
      description: 'First',
      commit: '1111111111abcdef',
      license: 'MIT',
      license_changed_from_active: false,
    };
    const v2 = {
      id: 'v2',
      version_no: 2,
      state: 'candidate',
      blocked: false,
      block_count: 0,
      warn_count: 0,
      description: 'Second',
      commit: '2222222222abcdef',
      license: 'Apache-2.0',
      license_changed_from_active: true,
    };
    const detail = {
      ...v2,
      name: 'tidy',
      active: false,
      source_repo: 'repo',
      source_path: 'skill',
      license_basis: 'license file LICENSE',
      content_sha256: 'aaa',
      findings_sha256: 'bbb',
      findings: [],
      origin: 'third_party',
      approx_tokens: 10,
      files: [],
      changes: {
        against_version_id: 'v1',
        added: [],
        removed: [],
        changed: ['SKILL.md'],
        license_changed: true,
        previous_license: 'MIT',
        previous_license_basis: 'repository license file LICENSE',
      },
      license_history: [
        entry(1, 'MIT', { id: 'v1', commit: '1111111111abcdef', license_basis: 'repository license file LICENSE', state: 'approved' }),
        entry(2, 'Apache-2.0', { id: 'v2', commit: '2222222222abcdef', license_basis: 'license file LICENSE', state: 'candidate', blocked: true }),
      ],
    };

    gateway({
      'GET /api/skill-packs': () => ({ skills: [{ name: 'tidy', approx_tokens: 10, active_version_id: 'v1', versions: [v2, v1] }] }),
      'GET /api/skill-packs/versions/v2': () => detail,
      'GET /api/skill-packs/versions/v2/benchmark-runs': () => ({ runs: [], unreadable: 0, more: false }),
    });

    const screen = mount(SkillPacksPanel, { activeSessionId: null });
    const listText = words(await screen.settle());
    assert.match(listText, /License changed/);

    button(await screen.settle(), 'Version 2').props.onClick();
    const detailText = words(await screen.settle());
    screen.unmount();

    assert.match(detailText, /License changed from MIT \(repository license file LICENSE\) to Apache-2\.0\./);
    assert.match(detailText, /Per-version license history \(2\)/);
    assert.match(detailText, /Licenses seen across versions: MIT → Apache-2\.0/);
    assert.match(detailText, /v1 · 1111111111 · MIT \(repository license file LICENSE\) · Approved/);
    assert.match(detailText, /v2 · 2222222222 · Apache-2\.0 \(license file LICENSE\) · Waiting for you · Blocked/);
  });

  it('stays backwards-compatible when license fields are omitted', async () => {
    const version = {
      id: 'v1',
      version_no: 1,
      state: 'approved',
      blocked: false,
      block_count: 0,
      warn_count: 0,
      description: 'Legacy',
      commit: 'abc1234567890',
      license: 'MIT',
    };
    const detail = {
      ...version,
      name: 'legacy',
      active: true,
      source_repo: 'repo',
      source_path: 'skill',
      license_basis: 'repository license file LICENSE',
      content_sha256: 'aaa',
      findings_sha256: 'bbb',
      findings: [],
      origin: 'third_party',
      approx_tokens: 5,
      files: [],
      changes: { against_version_id: null, added: [], removed: [], changed: [] },
    };

    gateway({
      'GET /api/skill-packs': () => ({ skills: [{ name: 'legacy', approx_tokens: 5, active_version_id: 'v1', versions: [version] }] }),
      'GET /api/skill-packs/versions/v1': () => detail,
      'GET /api/skill-packs/versions/v1/benchmark-runs': () => ({ runs: [], unreadable: 0, more: false }),
    });

    const screen = mount(SkillPacksPanel, { activeSessionId: null });
    button(await screen.settle(), 'Version 1').props.onClick();
    const text = words(await screen.settle());
    screen.unmount();

    assert.doesNotMatch(text, /License changed/);
    assert.doesNotMatch(text, /Per-version license history/);
  });

  it('suppresses alert banner when active and shows rollback/basis wording when inactive', async () => {
    const v1 = {
      id: 'v1',
      version_no: 1,
      state: 'approved',
      blocked: false,
      block_count: 0,
      warn_count: 0,
      description: 'Older',
      commit: '1111111111abcdef',
      license: 'MIT',
      license_changed_from_active: true,
    };
    const v2 = {
      id: 'v2',
      version_no: 2,
      state: 'approved',
      blocked: false,
      block_count: 0,
      warn_count: 0,
      description: 'Active',
      commit: '2222222222abcdef',
      license: 'Apache-2.0',
      license_changed_from_active: false,
    };
    const v3 = {
      id: 'v3',
      version_no: 3,
      state: 'candidate',
      blocked: false,
      block_count: 0,
      warn_count: 0,
      description: 'Basis shifted',
      commit: '3333333333abcdef',
      license: 'Apache-2.0',
      license_changed_from_active: false,
      license_basis_changed: true,
    };

    gateway({
      'GET /api/skill-packs': () => ({ skills: [{ name: 'tidy', approx_tokens: 10, active_version_id: 'v2', versions: [v3, v2, v1] }] }),
      'GET /api/skill-packs/versions/v2': () => ({
        ...v2,
        name: 'tidy',
        active: true,
        source_repo: 'repo',
        source_path: 'skill',
        license_basis: 'license file LICENSE',
        content_sha256: 'aaa',
        findings_sha256: 'bbb',
        findings: [],
        origin: 'third_party',
        approx_tokens: 10,
        files: [],
        changes: {
          against_version_id: 'v2',
          baseline_version_no: 1,
          added: [],
          removed: [],
          changed: [],
          license_changed: true,
          previous_license: 'MIT',
          previous_license_basis: 'repository license file LICENSE',
        },
        license_history: [
          entry(1, 'MIT', { id: 'v1', commit: '1111111111abcdef', license_basis: 'repository license file LICENSE' }),
          entry(2, 'Apache-2.0', { id: 'v2', commit: '2222222222abcdef', license_basis: 'license file LICENSE' }),
        ],
      }),
      'GET /api/skill-packs/versions/v1': () => ({
        ...v1,
        name: 'tidy',
        active: false,
        source_repo: 'repo',
        source_path: 'skill',
        license_basis: 'repository license file LICENSE',
        content_sha256: 'aaa',
        findings_sha256: 'bbb',
        findings: [],
        origin: 'third_party',
        approx_tokens: 10,
        files: [],
        changes: {
          against_version_id: 'v2',
          baseline_version_no: 2,
          added: [],
          removed: [],
          changed: [],
          license_changed: true,
          previous_license: 'Apache-2.0',
          previous_license_basis: 'license file LICENSE',
        },
        license_history: [],
      }),
      'GET /api/skill-packs/versions/v3': () => ({
        ...v3,
        name: 'tidy',
        active: false,
        source_repo: 'repo',
        source_path: 'skill',
        license_basis: 'license file LICENSE',
        content_sha256: 'aaa',
        findings_sha256: 'bbb',
        findings: [],
        origin: 'third_party',
        approx_tokens: 10,
        files: [],
        changes: {
          against_version_id: 'v2',
          baseline_version_no: 2,
          added: [],
          removed: [],
          changed: [],
          license_changed: false,
          license_basis_changed: true,
          previous_license: 'Apache-2.0',
          previous_license_basis: 'repository license file LICENSE',
        },
        license_history: [],
      }),
      'GET /api/skill-packs/versions/v2/benchmark-runs': () => ({ runs: [], unreadable: 0, more: false }),
      'GET /api/skill-packs/versions/v1/benchmark-runs': () => ({ runs: [], unreadable: 0, more: false }),
      'GET /api/skill-packs/versions/v3/benchmark-runs': () => ({ runs: [], unreadable: 0, more: false }),
    });

    const screen = mount(SkillPacksPanel, { activeSessionId: null });
    button(await screen.settle(), 'Version 2').props.onClick();
    const activeText = words(await screen.settle());
    assert.doesNotMatch(activeText, /Review the updated license before approving/);
    assert.doesNotMatch(activeText, /License differs from the active version/);
    assert.match(activeText, /Per-version license history \(2\)/);

    button(await screen.settle(), 'Version 1').props.onClick();
    const rollbackText = words(await screen.settle());
    assert.match(rollbackText, /License differs from the active version \(v2: Apache-2\.0 \(license file LICENSE\) → this version: MIT\)\./);

    button(await screen.settle(), 'Version 3').props.onClick();
    const basisText = words(await screen.settle());
    screen.unmount();
    assert.match(basisText, /License source\/basis changed from repository license file LICENSE to license file LICENSE\./);
    assert.doesNotMatch(basisText, /Review the updated license before approving/);
  });
});
