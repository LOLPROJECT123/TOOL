import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  adapterStatus,
  canApproveVersion,
  canAutoOpenImported,
  filterByQuery,
  formatBudget,
  formatNumber,
  formatRank,
  formatTokens,
  isCurrentDetailRequest,
  needsFullLayoutHint,
  originLabel,
  parseAdapters,
  parseImportResult,
  parseLockCheckResult,
  parseLockfile,
  parseMcpTools,
  parseSkillPacks,
  parseSkillVersionDetail,
  pickActiveVersion,
  pickCardDisplayVersion,
  pickPendingVersion,
  pickRecommendedActivateVersion,
  pluralize,
  shortHash,
  skillPackStatus,
  updateImportField,
  validateImportForm,
  resultBelongsInSheet,
  importKey,
  importFailureText,
  withFailure,
  withoutRepoFailures,
  packSays,
  failedPackMessages,
  actionFailedText,
  newestRead,
  sayFailedSwitch,
  packChangeFailed,
  claim,
  packBusyKey,
} from './logic.ts';
import { answerLost } from '../shell/reach.ts';

describe('messages of a pack on the page', () => {
  const ok = (text) => ({ text, failed: false });
  const bad = (text) => ({ text, failed: true });

  it('replaces only that pack\'s message', () => {
    let all = packSays(packSays({}, 'docs', ok('Disabled "docs" in every chat.')), 'web', bad('w'));
    // A new action takes the old words away, a result replaces them.
    assert.deepEqual(Object.keys(packSays(all, 'docs', null)), ['web']);
    all = packSays(all, 'docs', bad(actionFailedText('Could not approve docs', 'disk full')));
    assert.equal(all.docs.text, 'Could not approve docs: disk full');
    assert.equal(all.web.text, 'w');
    all = packSays(all, 'docs', ok('Approved "docs".'));
    assert.deepEqual(all.docs, ok('Approved "docs".'));
  });

  it('keeps failures over a refresh', () => {
    assert.deepEqual(failedPackMessages({ a: ok('x'), b: bad('y') }), { b: bad('y') });
  });
});

describe('a lost answer to Use or Disable', () => {
  it('claims neither that it happened nor that it did not', () => {
    assert.equal(packChangeFailed('docs', 'version 2', true), 'Could not confirm that docs now uses version 2');
    assert.equal(packChangeFailed('docs', 'version 2', false), 'Could not use version 2 of docs');
    assert.equal(packChangeFailed('docs', null, true), 'Could not confirm that docs is disabled');
    assert.equal(packChangeFailed('docs', null, false), 'Could not disable docs');
  });

  it('takes only a proven refusal as one', () => {
    for (const [status, lost] of [
      [400, false], [401, false], [403, false], [404, false], [409, false], [413, false], [415, false], [422, false],
      [null, true], [0, true], [200, true], [204, true], [301, true], [302, true], [307, true], [308, true],
      [408, true], [429, true], [500, true], [501, true], [502, true], [503, true], [504, true],
    ]) {
      assert.equal(answerLost(status), lost, String(status));
    }
  });

  // The calls of the screen, each written down.
  const screenCalls = ({ list = async () => true, reopen = async () => {}, gone = () => false } = {}) => {
    const log = [];
    return {
      log,
      calls: {
        here: () => !gone(),
        readList: () => (log.push('list'), list()),
        reopen: () => (log.push('reopen'), reopen()),
        say: (text) => log.push(text),
      },
    };
  };
  const lostUse = { name: 'docs', version: 'version 2', status: 500, said: 'Broke (500)' };
  const tick = () => new Promise((r) => setImmediate(r));

  it('reads list and version again before it says that a change is not confirmed', async () => {
    let listRead;
    let detailRead;
    const { log, calls } = screenCalls({
      list: () => new Promise((r) => (listRead = r)),
      reopen: () => new Promise((r) => (detailRead = r)),
    });
    const done = sayFailedSwitch(lostUse, calls);
    assert.deepEqual(log, ['list']);
    listRead(true);
    await tick();
    assert.deepEqual(log, ['list', 'reopen']);
    detailRead();
    await done;
    assert.deepEqual(log, ['list', 'reopen', 'Could not confirm that docs now uses version 2: Broke (500)']);
  });

  it('says so when the list could not be read again either', async () => {
    const { log, calls } = screenCalls({ list: async () => false });
    await sayFailedSwitch({ name: 'docs', version: null, status: 0, said: "Can't reach Harness." }, calls);
    assert.equal(log.at(-1), "Could not confirm that docs is disabled: Can't reach Harness. The list could not be read again.");
  });

  it('reads nothing again after a refusal', async () => {
    const { log, calls } = screenCalls();
    await sayFailedSwitch({ name: 'docs', version: null, status: 409, said: 'No.' }, calls);
    assert.deepEqual(log, ['Could not disable docs: No.']);
  });

  it('says and reads nothing once the screen is gone', async () => {
    for (const leftDuring of ['before', 'list', 'reopen']) {
      let gone = leftDuring === 'before';
      const leave = (when) => async () => {
        if (when === leftDuring) gone = true;
        return true;
      };
      const { log, calls } = screenCalls({ list: leave('list'), reopen: leave('reopen'), gone: () => gone });
      await sayFailedSwitch(lostUse, calls);
      assert.deepEqual(log, { before: [], list: ['list'], reopen: ['list', 'reopen'] }[leftDuring]);
    }
  });

  it('answers a read that was overtaken with what the newer one found', async () => {
    for (const found of [true, false]) {
      const read = newestRead();
      const ends = [];
      const start = () => read(() => new Promise((r) => ends.push(r)));
      const older = start();
      const newer = start();
      let first;
      void older.then((ok) => (first = ok));
      ends[0](!found);
      await tick();
      assert.equal(first, undefined);
      ends[1](found);
      assert.deepEqual([await older, await newer], [found, found]);
    }
  });

  it('hands the screen reads and messages to that order', () => {
    const screen = readFileSync(new URL('./PluginsScreen.tsx', import.meta.url), 'utf8');
    assert.equal(screen.match(/await switchFailed\(e, name, versionId, (label|null)\);/g)?.length, 2);
    assert.match(screen, /readList: loadSkills,/);
    // Looked at in a browser: without it the focus falls behind the sheet.
    assert.match(screen, /sheet\.querySelector<HTMLElement>\('\.m-sheet-head button'\)\?\.focus\(\);/);
    assert.match(screen, /openVersionDetail\(versionId, \{ preserveNotice: true, preserveError: true \}\);/);
    assert.match(screen, /setDetailError\(\(before\) => \(before \?/);
  });
});

describe('one change of a pack at a time', () => {
  it('refuses a second Use or Disable of the same pack, not of another', () => {
    const busy = new Set();
    assert.equal(claim(busy, packBusyKey('docs')), true);
    assert.equal(claim(busy, packBusyKey('docs')), false);
    assert.equal(claim(busy, packBusyKey('web')), true);
    busy.delete(packBusyKey('docs'));
    assert.equal(claim(busy, packBusyKey('docs')), true);
  });

  it('is what Use and Disable and all their buttons go by', () => {
    const screen = readFileSync(new URL('./PluginsScreen.tsx', import.meta.url), 'utf8');
    assert.doesNotMatch(screen, /`(activate|disable):/);
    assert.equal(screen.match(/const key = packBusyKey\(name\);\s+if \(!claim\(busyKeysRef\.current, key\)\) return;/g)?.length, 2);
    assert.equal(screen.match(/disabled=\{Boolean\(busyKeys\[packBusyKey\(/g)?.length, 5);
    assert.equal(screen.match(/Still working on \{(pack|detail)\.name\}/g)?.length, 2);
  });
});

describe('results of actions', () => {
  it('belong in the sheet that shows the same version, also after reopening', () => {
    assert.equal(resultBelongsInSheet('v2', 'v2'), true);
    assert.equal(resultBelongsInSheet('v2', 'v3'), false);
    assert.equal(resultBelongsInSheet('v2', null), false);
    assert.equal(resultBelongsInSheet(null, null), false);
  });

  it('names the repository and clears only that repository after a later import', () => {
    const a = importKey({ repo_path: ' one ', commit: 'AB', path: 'x' });
    assert.equal(a, importKey({ repo_path: 'one', commit: 'ab', path: 'x' }));
    const text = importFailureText(' one ', 'Nope.');
    assert.equal(text, 'Could not import from one: Nope.');
    const failures = withFailure(withFailure({}, a, text), importKey({ repo_path: 'two', commit: 'ab', path: '' }), 'two');
    assert.deepEqual(Object.values(withoutRepoFailures(failures, 'one')), ['two']);
  });
});

const baseDetail = {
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
};

describe('parseSkillPacks', () => {
  it('normalizes valid skill packs response and counts unreadable entries', () => {
    const res = parseSkillPacks({
      eval_status: 'not evaluated',
      skills: [
        { bad: true },
        {
          name: 'code-review',
          active_version_id: 'v1',
          approx_tokens: 420,
          eval_status: 'not evaluated',
          versions: [
            {
              id: 'v2',
              version_no: 2,
              state: 'candidate',
              blocked: false,
              block_count: 0,
              warn_count: 0,
              description: 'Newer candidate',
              commit: 'b'.repeat(40),
              license: 'MIT',
              created_at: '2026-01-02T00:00:00Z',
            },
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
            { missing_id: true },
          ],
        },
      ],
    });
    assert.equal(res.ok, true);
    assert.equal(res.value.unreadableCount, 2);
    assert.equal(res.value.packs.length, 1);
    const pack = res.value.packs[0];
    assert.equal(skillPackStatus(pack), 'active');
    assert.equal(pickActiveVersion(pack)?.version_no, 1);
    assert.equal(pickPendingVersion(pack)?.version_no, 2);
    assert.equal(pickRecommendedActivateVersion(pack), null);
    assert.equal(formatTokens(pack.approx_tokens), 'about 420 tokens');
  });

  it('picks the approved unblocked version for Activate when none is active', () => {
    const pack = {
      name: 'helper',
      active_version_id: null,
      approx_tokens: 100,
      eval_status: null,
      versions: [
        { id: 'v3', version_no: 3, state: 'candidate', blocked: false, block_count: 0, warn_count: 0, description: '', commit: '', license: '', created_at: '' },
        { id: 'v2', version_no: 2, state: 'approved', blocked: true, block_count: 1, warn_count: 0, description: '', commit: '', license: '', created_at: '' },
        { id: 'v1', version_no: 1, state: 'approved', blocked: false, block_count: 0, warn_count: 0, description: '', commit: '', license: '', created_at: '' },
      ],
    };
    assert.equal(pickRecommendedActivateVersion(pack)?.id, 'v1');
    assert.equal(pickRecommendedActivateVersion(pack)?.version_no, 1);
    assert.equal(pickCardDisplayVersion(pack)?.id, 'v1');
  });

  it('does not treat a blocked candidate as waiting for the user', () => {
    const pack = {
      name: 'blocked-pack',
      active_version_id: null,
      approx_tokens: null,
      eval_status: null,
      versions: [
        { id: 'v2', version_no: 2, state: 'candidate', blocked: true, block_count: 1, warn_count: 0, description: 'Bad', commit: '', license: 'MIT', created_at: '' },
      ],
    };
    assert.equal(pickPendingVersion(pack), null);
    assert.equal(pickCardDisplayVersion(pack)?.id, 'v2');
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

describe('parseSkillVersionDetail and canApproveVersion', () => {
  it('allows approving a clean readable candidate', () => {
    const res = parseSkillVersionDetail(baseDetail);
    assert.equal(res.ok, true);
    assert.equal(res.value.findingsReadable, true);
    assert.equal(res.value.filesReadable, true);
    assert.equal(canApproveVersion(res.value).allowed, true);
  });

  it('blocks approval when blocked is missing, true, or finding is blocking', () => {
    const missingBlocked = parseSkillVersionDetail({ ...baseDetail, blocked: undefined });
    assert.equal(missingBlocked.ok, true);
    assert.equal(missingBlocked.value.blocked, null);
    assert.equal(canApproveVersion(missingBlocked.value).allowed, false);

    const isBlocked = parseSkillVersionDetail({ ...baseDetail, blocked: true });
    assert.equal(canApproveVersion(isBlocked.value).allowed, false);

    const blockFinding = parseSkillVersionDetail({
      ...baseDetail,
      blocked: false,
      findings: [{ code: 'danger', severity: 'block', path: 'SKILL.md', line: 1, message: 'No' }],
    });
    assert.equal(blockFinding.value.hasBlockingFinding, true);
    assert.equal(canApproveVersion(blockFinding.value).allowed, false);
  });

  it('blocks approval when findings or files cannot be read', () => {
    const badFindings = parseSkillVersionDetail({ ...baseDetail, findings: 'not-an-array' });
    assert.equal(badFindings.value.findingsReadable, false);
    assert.equal(canApproveVersion(badFindings.value).allowed, false);

    const badFindingEntry = parseSkillVersionDetail({ ...baseDetail, findings: [{ code: 123 }] });
    assert.equal(badFindingEntry.value.findingsReadable, false);
    assert.equal(canApproveVersion(badFindingEntry.value).allowed, false);

    const badFiles = parseSkillVersionDetail({ ...baseDetail, files: [{ path: 'SKILL.md', body: 42 }] });
    assert.equal(badFiles.value.filesReadable, false);
    assert.equal(canApproveVersion(badFiles.value).allowed, false);
  });

  it('rejects detail missing integrity hashes', () => {
    const res = parseSkillVersionDetail({ id: 'v1', name: 'x' });
    assert.equal(res.ok, false);
  });
});

describe('isCurrentDetailRequest and canAutoOpenImported', () => {
  it('accepts only the latest request for the still-open version', () => {
    assert.equal(isCurrentDetailRequest(3, 3, 'v2', 'v2'), true);
    assert.equal(isCurrentDetailRequest(2, 3, 'v2', 'v2'), false);
    assert.equal(isCurrentDetailRequest(3, 3, 'v1', 'v2'), false);
    assert.equal(isCurrentDetailRequest(3, 3, 'v2', null), false);
  });

  it('only auto-opens an imported pack when no other sheet is open', () => {
    assert.equal(canAutoOpenImported(null, false), true);
    assert.equal(canAutoOpenImported('v1', false), false);
    assert.equal(canAutoOpenImported(null, true), false);
  });
});

describe('parseAdapters and adapterStatus', () => {
  it('uses honest status labels and keeps unnamed damaged records', () => {
    const ok = parseAdapters({
      eval_status: 'Not evaluated on TOOL',
      adapters: [
        {
          row_id: 1,
          name: 'clean-lora',
          damaged: false,
          blocked: false,
          problem: null,
          declared_rank: 16,
          detected_rank: 16,
        },
        {
          row_id: 2,
          name: 'missing-problem-field',
          damaged: false,
          blocked: false,
        },
        {
          row_id: 3,
          name: 'has-problem',
          damaged: false,
          blocked: false,
          problem: 'File changed on disk. Press Re-check.',
        },
        {
          row_id: 4,
          damaged: true,
          blocked: true,
          problem: 'This record is damaged. Remove it.',
        },
      ],
    });
    assert.equal(ok.ok, true);
    assert.equal(ok.value.unreadableCount, 1);
    assert.equal(adapterStatus(ok.value.adapters[0]).label, 'No problem found');
    assert.equal(adapterStatus(ok.value.adapters[1]).label, 'Unknown');
    assert.equal(adapterStatus(ok.value.adapters[2]).label, 'Needs attention');
    assert.equal(needsFullLayoutHint(ok.value.adapters[2].problem), true);
    assert.equal(ok.value.adapters[3].name, 'Unnamed record');
    assert.equal(adapterStatus(ok.value.adapters[3]).label, 'Damaged');
    assert.equal(needsFullLayoutHint(ok.value.adapters[3].problem), true);
    assert.equal(formatRank(ok.value.adapters[1].detected_rank), 'Not detected');
    assert.equal(formatNumber(ok.value.adapters[1].declared_rank), 'Unreadable');
    assert.equal(parseAdapters({ adapters: 123 }).ok, false);
  });
});

describe('parseMcpTools', () => {
  it('parses agent descriptions, counts unreadable entries, and never coerces to 0', () => {
    const ok = parseMcpTools({
      protocol: 'swarms-aop/mcp-v1',
      tool_count: 'broken',
      tools: [
        { description: 'no name' },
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
    assert.equal(ok.value.unreadableCount, 1);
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
  it('preserves earlier_rejected and rejects missing fields', () => {
    const ok = parseImportResult({
      version_id: 'v-new',
      name: 'helper',
      content_sha256: 'a'.repeat(64),
      existing: false,
      earlier_rejected: true,
    });
    assert.equal(ok.ok, true);
    assert.equal(ok.value.earlier_rejected, true);
    assert.equal(parseImportResult({ version_id: 'v-new' }).ok, false);
  });
});

describe('updateImportField and validateImportForm', () => {
  it('resets own_work whenever repo, commit, or path changes', () => {
    const start = {
      repo_path: 'repo',
      commit: 'a'.repeat(40),
      path: 'skills/a',
      own_work: true,
      expected_content_sha256: '',
    };
    assert.equal(updateImportField(start, 'repo_path', 'other').own_work, false);
    assert.equal(updateImportField(start, 'commit', 'b'.repeat(40)).own_work, false);
    assert.equal(updateImportField(start, 'path', 'skills/b').own_work, false);
    assert.equal(updateImportField(start, 'expected_content_sha256', 'c'.repeat(64)).own_work, true);
  });

  it('allows empty skill folder (top folder of repo) and validates inputs', () => {
    const topFolder = validateImportForm({
      repo_path: 'local-skills',
      commit: 'A'.repeat(40),
      path: '',
      own_work: false,
      expected_content_sha256: 'b'.repeat(64),
    });
    assert.equal(topFolder.ok, true);
    assert.equal(topFolder.value.path, '');
    assert.equal(topFolder.value.commit, 'a'.repeat(40));
    assert.equal(topFolder.value.own_work, false);
    assert.equal(pluralize(1, 'entry', 'entries'), '1 entry');
    assert.equal(pluralize(2, 'entry', 'entries'), '2 entries');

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

describe('filterByQuery and formatting helpers', () => {
  it('filters case-insensitively across multiple fields and maps origin labels', () => {
    const items = [
      { name: 'Code Review', desc: 'Checks diffs' },
      { name: 'Release Notes', desc: null },
    ];
    assert.equal(filterByQuery(items, 'DIFF', (i) => [i.name, i.desc]).length, 1);
    assert.equal(filterByQuery(items, '  ', (i) => [i.name, i.desc]).length, 2);
    assert.equal(filterByQuery(items, 'nope', (i) => [i.name, i.desc]).length, 0);
    assert.equal(originLabel('own_work'), 'My own work');
    assert.equal(originLabel('third_party'), "Someone else's work");
    assert.equal(shortHash(null), 'Unreadable');
    assert.equal(shortHash('abcdef123456', 6), 'abcdef…');
  });
});
