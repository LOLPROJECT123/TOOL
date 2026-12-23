import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import {
  filterByQuery,
  formatBudget,
  formatNumber,
  formatTokens,
  parseAdapters,
  parseImportResult,
  parseLockCheckResult,
  parseLockfile,
  parseMcpTools,
  parseSkillPacks,
  parseSkillVersionDetail,
  shortHash,
  skillPackStatus,
  validateImportForm,
} from './logic.ts';

describe('parseSkillPacks', () => {
  it('normalizes valid skill packs response', () => {
    const res = parseSkillPacks({
      eval_status: 'not evaluated',
      skills: [
        {
          name: 'code-review',
          active_version_id: 'v1',
          approx_tokens: 420,
          eval_status: 'not evaluated',
          versions: [
            {
              id: 'v1',
              version_no: 1,
              state: 'approved',
              blocked: false,
              block_count: 0,
              warn_count: 1,
              description: 'Helps review diffs',
              commit: 'a'.repeat(40),
              license: 'MIT',
              created_at: '2026-01-01T00:00:00Z',
            },
          ],
        },
      ],
    });
    assert.equal(res.ok, true);
    assert.equal(res.value.packs.length, 1);
    assert.equal(res.value.packs[0].name, 'code-review');
    assert.equal(res.value.packs[0].approx_tokens, 420);
    assert.equal(skillPackStatus(res.value.packs[0]), 'active');
  });

  it('rejects malformed payload without returning zero counts', () => {
    assert.equal(parseSkillPacks(null).ok, false);
    assert.equal(parseSkillPacks({ skills: 'nope' }).ok, false);
    assert.equal(parseSkillPacks({}).ok, false);
  });

  it('preserves unreadable approx_tokens as null instead of 0', () => {
    const res = parseSkillPacks({
      skills: [{ name: 'mystery', active_version_id: null, approx_tokens: 'bad', versions: [] }],
    });
    assert.equal(res.ok, true);
    assert.equal(res.value.packs[0].approx_tokens, null);
    assert.equal(formatTokens(res.value.packs[0].approx_tokens), 'Unreadable');
  });
});

describe('parseSkillVersionDetail', () => {
  it('parses full detail including findings and files', () => {
    const res = parseSkillVersionDetail({
      id: 'v2',
      name: 'docs',
      version_no: 2,
      description: 'Writes docs',
      source_repo: 'repo',
      source_path: 'skills/docs',
      commit: 'b'.repeat(40),
      license: 'Apache-2.0',
      license_basis: 'detected',
      content_sha256: 'c'.repeat(64),
      findings_sha256: 'd'.repeat(64),
      scan_version: 4,
      findings: [{ code: 'warn_x', severity: 'warn', path: 'SKILL.md', line: 3, message: 'Check' }],
      files: [{ path: 'SKILL.md', sha256: 'e'.repeat(64), size: 120, body: '# Skill' }],
      changes: { against_version_id: null, added: ['SKILL.md'], removed: [], changed: [] },
      blocked: false,
      state: 'candidate',
      active: false,
      origin: 'third_party',
      approx_tokens: 30,
      eval_status: 'not evaluated',
      imported_by: 'owner',
      decided_by: null,
      created_at: '2026-01-02T00:00:00Z',
      decided_at: null,
    });
    assert.equal(res.ok, true);
    assert.equal(res.value.findings.length, 1);
    assert.equal(res.value.files.length, 1);
    assert.equal(res.value.state, 'candidate');
  });

  it('rejects detail missing integrity hashes', () => {
    const res = parseSkillVersionDetail({ id: 'v1', name: 'x' });
    assert.equal(res.ok, false);
  });
});

describe('parseAdapters', () => {
  it('parses valid adapters and rejects malformed response', () => {
    const ok = parseAdapters({
      eval_status: 'Not evaluated on TOOL',
      adapters: [
        {
          row_id: 7,
          name: 'my-lora',
          version_no: 1,
          damaged: false,
          blocked: false,
          problem: null,
          declared_rank: 16,
          detected_rank: 16,
          served_as: ['llama-3-lora'],
          manifest_sha256: 'f'.repeat(64),
          adapter_sha256: '1'.repeat(64),
          base_sha256: '2'.repeat(64),
          created_at: '2026-01-01T00:00:00Z',
          eval_status: 'Not evaluated on TOOL',
        },
      ],
    });
    assert.equal(ok.ok, true);
    assert.equal(ok.value.adapters[0].declared_rank, 16);

    const unreadable = parseAdapters({
      adapters: [{ name: 'bad-rank', declared_rank: 'NaN', detected_rank: undefined }],
    });
    assert.equal(unreadable.ok, true);
    assert.equal(unreadable.value.adapters[0].declared_rank, null);
    assert.equal(formatNumber(unreadable.value.adapters[0].declared_rank), 'Unreadable');

    assert.equal(parseAdapters({ adapters: 123 }).ok, false);
  });
});

describe('parseMcpTools', () => {
  it('parses tools and never coerces unreadable counts or budgets to 0', () => {
    const ok = parseMcpTools({
      protocol: 'swarms-aop/mcp-v1',
      tool_count: 'broken',
      tools: [
        {
          name: 'harness_agent_reviewer',
          description: 'Reviews PRs',
          protocol: 'mcp/aop-v1',
          model: 'local',
          permission_mode: 'read_only',
          max_budget_usd: null,
        },
      ],
    });
    assert.equal(ok.ok, true);
    assert.equal(ok.value.toolCount, null);
    assert.equal(formatBudget(ok.value.tools[0].max_budget_usd), 'Unreadable');
    assert.equal(parseMcpTools({}).ok, false);
  });
});

describe('lockfile helpers', () => {
  it('validates lockfile and lock check results', () => {
    const lockRes = parseLockfile({
      lockfile_version: 1,
      skills: [
        {
          name: 'alpha',
          source_repo: 'repo',
          source_path: 'skills/alpha',
          commit: 'a'.repeat(40),
          license: 'MIT',
          content_sha256: 'b'.repeat(64),
          files: [{ path: 'SKILL.md', sha256: 'c'.repeat(64) }],
        },
      ],
    });
    assert.equal(lockRes.ok, true);
    assert.equal(parseLockfile({ lockfile_version: 2, skills: [] }).ok, false);

    const checkRes = parseLockCheckResult({
      matches: false,
      missing: ['alpha'],
      extra: [],
      changed: ['beta'],
    });
    assert.equal(checkRes.ok, true);
    assert.equal(checkRes.value.matches, false);
    assert.deepEqual(checkRes.value.changed, ['beta']);
    assert.equal(parseLockCheckResult({ matches: 'yes' }).ok, false);
  });
});

describe('parseImportResult', () => {
  it('parses valid result and rejects missing fields', () => {
    const ok = parseImportResult({
      version_id: 'v-new',
      name: 'helper',
      content_sha256: 'a'.repeat(64),
      existing: false,
      earlier_rejected: false,
    });
    assert.equal(ok.ok, true);
    assert.equal(parseImportResult({ version_id: 'v-new' }).ok, false);
  });
});

describe('filterByQuery and status helpers', () => {
  it('filters case-insensitively across multiple fields', () => {
    const items = [
      { name: 'Code Review', desc: 'Checks diffs' },
      { name: 'Release Notes', desc: null },
    ];
    assert.equal(filterByQuery(items, 'DIFF', (i) => [i.name, i.desc]).length, 1);
    assert.equal(filterByQuery(items, '  ', (i) => [i.name, i.desc]).length, 2);
    assert.equal(filterByQuery(items, 'nope', (i) => [i.name, i.desc]).length, 0);
  });

  it('distinguishes active, pending, blocked, and disabled packs', () => {
    const base = {
      name: 'x',
      active_version_id: null,
      approx_tokens: null,
      eval_status: null,
      versions: [],
    };
    assert.equal(skillPackStatus(base), 'disabled');
    assert.equal(
      skillPackStatus({
        ...base,
        versions: [
          {
            id: '1',
            version_no: 1,
            state: 'candidate',
            blocked: false,
            block_count: 0,
            warn_count: 0,
            description: '',
            commit: '',
            license: '',
            created_at: '',
          },
        ],
      }),
      'pending',
    );
    assert.equal(
      skillPackStatus({
        ...base,
        versions: [
          {
            id: '1',
            version_no: 1,
            state: 'candidate',
            blocked: true,
            block_count: 1,
            warn_count: 0,
            description: '',
            commit: '',
            license: '',
            created_at: '',
          },
        ],
      }),
      'blocked',
    );
  });

  it('truncates hashes cleanly and reports unreadable hashes', () => {
    assert.equal(shortHash(null), 'Unreadable');
    assert.equal(shortHash('abcdef123456', 6), 'abcdef…');
  });
});

describe('validateImportForm', () => {
  it('accepts valid import fields', () => {
    const res = validateImportForm({
      repo_path: 'local-skills',
      commit: 'A'.repeat(40),
      path: 'skills/helper',
      own_work: true,
      expected_content_sha256: 'b'.repeat(64),
    });
    assert.equal(res.ok, true);
    assert.equal(res.value.commit, 'a'.repeat(40));
    assert.equal(res.value.expected_content_sha256, 'b'.repeat(64));
  });

  it('rejects missing fields, bad commit SHA, traversal, and malformed hash pin', () => {
    assert.equal(
      validateImportForm({ repo_path: '', commit: 'a'.repeat(40), path: 'x', own_work: false, expected_content_sha256: '' }).ok,
      false,
    );
    assert.equal(
      validateImportForm({ repo_path: 'repo', commit: 'short', path: 'x', own_work: false, expected_content_sha256: '' }).ok,
      false,
    );
    assert.equal(
      validateImportForm({ repo_path: '../repo', commit: 'a'.repeat(40), path: 'x', own_work: false, expected_content_sha256: '' }).ok,
      false,
    );
    assert.equal(
      validateImportForm({ repo_path: 'repo', commit: 'a'.repeat(40), path: '../x', own_work: false, expected_content_sha256: '' }).ok,
      false,
    );
    assert.equal(
      validateImportForm({ repo_path: 'repo', commit: 'a'.repeat(40), path: 'skills/x', own_work: false, expected_content_sha256: 'xyz' }).ok,
      false,
    );
  });
});
