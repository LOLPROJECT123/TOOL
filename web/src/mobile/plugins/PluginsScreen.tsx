import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { GatewayProblem, getJson, messageOf, postJson } from '../shell/reach';
import { Sheet } from '../shell/Sheet';
import { Icon } from '../shell/icons';
import { ICONS } from '../shell/iconPaths';
import {
  adapterStatus,
  canApproveVersion,
  canAutoOpenImported,
  filterByQuery,
  formatBudget,
  formatNumber,
  formatRank,
  actionFailedText,
  newestRead,
  sayFailedSwitch,
  claim,
  packBusyKey,
  failedPackMessages,
  formatTokens,
  importFailureText,
  packSays,
  importKey,
  isCurrentDetailRequest,
  resultBelongsInSheet,
  withFailure,
  withoutRepoFailures,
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
  statusLabel,
  updateImportField,
  validateImportForm,
  versionStateLabel,
} from './logic';
import type {
  AdapterItem,
  Failures,
  ImportFormInput,
  PackMessage,
  PackMessages,
  LockCheckResult,
  Lockfile,
  McpTool,
  PluginTab,
  SkillPack,
  SkillVersionDetail,
} from './logic';
import './plugins.css';

const EMPTY_IMPORT_FORM: ImportFormInput = {
  repo_path: '',
  commit: '',
  path: '',
  own_work: false,
  expected_content_sha256: '',
};

export default function PluginsScreen() {
  const [tab, setTab] = useState<PluginTab>('skills');
  const [query, setQuery] = useState('');

  const [skills, setSkills] = useState<SkillPack[] | null>(null);
  const [skillsEval, setSkillsEval] = useState<string | null>(null);
  const [skillsUnreadable, setSkillsUnreadable] = useState(0);
  const [skillsError, setSkillsError] = useState<string | null>(null);
  const [skillsLoading, setSkillsLoading] = useState(true);

  const [adapters, setAdapters] = useState<AdapterItem[] | null>(null);
  const [adaptersEval, setAdaptersEval] = useState<string | null>(null);
  const [adaptersUnreadable, setAdaptersUnreadable] = useState(0);
  const [adaptersError, setAdaptersError] = useState<string | null>(null);
  const [adaptersLoading, setAdaptersLoading] = useState(true);

  const [tools, setTools] = useState<McpTool[] | null>(null);
  const [toolsProtocol, setToolsProtocol] = useState<string | null>(null);
  const [toolsCount, setToolsCount] = useState<number | null>(null);
  const [toolsUnreadable, setToolsUnreadable] = useState(0);
  const [toolsError, setToolsError] = useState<string | null>(null);
  const [toolsLoading, setToolsLoading] = useState(true);

  // One message per pack on the page, so no pack speaks with old words.
  const [packMessages, setPackMessages] = useState<PackMessages>({});
  const [busyKeys, setBusyKeys] = useState<Record<string, boolean>>({});
  const busyKeysRef = useRef<Set<string>>(new Set());

  const [earlierRejectedIds, setEarlierRejectedIds] = useState<Record<string, boolean>>({});

  const [detailVersionId, setDetailVersionId] = useState<string | null>(null);
  const [detail, setDetail] = useState<SkillVersionDetail | null>(null);
  const [detailError, setDetailError] = useState<string | null>(null);
  const [detailNotice, setDetailNotice] = useState<string | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);

  // Track open sheets and latest request sequences so late answers never swap, reopen, or leak into sheets.
  const mountedRef = useRef(true);
  const skillsSeqRef = useRef(0);
  const adaptersSeqRef = useRef(0);
  const toolsSeqRef = useRef(0);
  const openVersionRef = useRef<string | null>(null);
  const lockOpenRef = useRef(false);
  const importOpenRef = useRef(false);
  const detailSeqRef = useRef(0);
  const lockSeqRef = useRef(0);
  const importSeqRef = useRef(0);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      skillsSeqRef.current += 1;
      adaptersSeqRef.current += 1;
      toolsSeqRef.current += 1;
      detailSeqRef.current += 1;
      lockSeqRef.current += 1;
      importSeqRef.current += 1;
    };
  }, []);

  // A busy button and a reread take the focused control away. In a sheet the
  // focus then goes to its Close button, not to the page behind it.
  useEffect(() => {
    const sheet = document.querySelector('dialog[open]');
    const at = document.activeElement;
    if (sheet && (!sheet.contains(at) || at?.matches(':disabled'))) {
      sheet.querySelector<HTMLElement>('.m-sheet-head button')?.focus();
    }
  }, [busyKeys, detailLoading]);

  const [lockOpen, setLockOpen] = useState(false);
  const [lockText, setLockText] = useState('');
  const [lockLoading, setLockLoading] = useState(false);
  const [lockError, setLockError] = useState<string | null>(null);
  const [lockResult, setLockResult] = useState<LockCheckResult | null>(null);

  const [importOpen, setImportOpen] = useState(false);
  const [importForm, setImportForm] = useState<ImportFormInput>(EMPTY_IMPORT_FORM);
  const [importError, setImportError] = useState<string | null>(null);
  // Busy belongs to the import itself, so reopening the sheet keeps it.
  const [importingKeys, setImportingKeys] = useState<Record<string, boolean>>({});
  const [importFailures, setImportFailures] = useState<Failures>({});
  const importingRef = useRef<Set<string>>(new Set());
  const importFormRef = useRef(importForm);
  useEffect(() => {
    importFormRef.current = importForm;
  }, [importForm]);

  const [skillsRead] = useState(newestRead);
  /** True once the list on the screen is the one just read. */
  const loadSkills = useCallback(() => skillsRead(async () => {
    const seq = ++skillsSeqRef.current;
    setSkillsLoading(true);
    setSkillsError(null);
    try {
      const raw = await getJson<unknown>('/api/skill-packs', 'Could not load skill packs.');
      if (!mountedRef.current || skillsSeqRef.current !== seq) return false;
      const parsed = parseSkillPacks(raw);
      if (!parsed.ok) {
        setSkills(null);
        setSkillsUnreadable(0);
        setSkillsError(parsed.error);
      } else {
        setSkills(parsed.value.packs);
        setSkillsEval(parsed.value.evalStatus);
        setSkillsUnreadable(parsed.value.unreadableCount);
      }
      return parsed.ok;
    } catch (e) {
      if (!mountedRef.current || skillsSeqRef.current !== seq) return false;
      setSkills(null);
      setSkillsUnreadable(0);
      setSkillsError(messageOf(e, 'Could not load skill packs.'));
      return false;
    } finally {
      if (mountedRef.current && skillsSeqRef.current === seq) {
        setSkillsLoading(false);
      }
    }
  }), [skillsRead]);

  const loadAdapters = useCallback(async () => {
    const seq = ++adaptersSeqRef.current;
    setAdaptersLoading(true);
    setAdaptersError(null);
    try {
      const raw = await getJson<unknown>('/api/lora-adapters', 'Could not load LoRA adapters.');
      if (!mountedRef.current || adaptersSeqRef.current !== seq) return;
      const parsed = parseAdapters(raw);
      if (!parsed.ok) {
        setAdapters(null);
        setAdaptersUnreadable(0);
        setAdaptersError(parsed.error);
      } else {
        setAdapters(parsed.value.adapters);
        setAdaptersEval(parsed.value.evalStatus);
        setAdaptersUnreadable(parsed.value.unreadableCount);
      }
    } catch (e) {
      if (!mountedRef.current || adaptersSeqRef.current !== seq) return;
      setAdapters(null);
      setAdaptersUnreadable(0);
      setAdaptersError(messageOf(e, 'Could not load LoRA adapters.'));
    } finally {
      if (mountedRef.current && adaptersSeqRef.current === seq) {
        setAdaptersLoading(false);
      }
    }
  }, []);

  const loadTools = useCallback(async () => {
    const seq = ++toolsSeqRef.current;
    setToolsLoading(true);
    setToolsError(null);
    try {
      const raw = await getJson<unknown>('/api/aop/tools', 'Could not load agent descriptions.');
      if (!mountedRef.current || toolsSeqRef.current !== seq) return;
      const parsed = parseMcpTools(raw);
      if (!parsed.ok) {
        setTools(null);
        setToolsUnreadable(0);
        setToolsError(parsed.error);
      } else {
        setTools(parsed.value.tools);
        setToolsProtocol(parsed.value.protocol);
        setToolsCount(parsed.value.toolCount);
        setToolsUnreadable(parsed.value.unreadableCount);
      }
    } catch (e) {
      if (!mountedRef.current || toolsSeqRef.current !== seq) return;
      setTools(null);
      setToolsUnreadable(0);
      setToolsError(messageOf(e, 'Could not load agent descriptions.'));
    } finally {
      if (mountedRef.current && toolsSeqRef.current === seq) {
        setToolsLoading(false);
      }
    }
  }, []);

  useEffect(() => {
    let cancelled = false;
    queueMicrotask(() => {
      if (cancelled || !mountedRef.current) return;
      void loadSkills();
      void loadAdapters();
      void loadTools();
    });
    return () => {
      cancelled = true;
    };
  }, [loadSkills, loadAdapters, loadTools]);

  const openVersionDetail = useCallback(async (versionId: string, opts?: { preserveNotice?: boolean; preserveError?: boolean }) => {
    const seq = ++detailSeqRef.current;
    openVersionRef.current = versionId;
    setDetailVersionId(versionId);
    setDetail(null);
    if (!opts?.preserveError) {
      setDetailError(null);
    }
    if (!opts?.preserveNotice) {
      setDetailNotice(null);
    }
    setDetailLoading(true);
    try {
      const raw = await getJson<unknown>(
        `/api/skill-packs/versions/${encodeURIComponent(versionId)}`,
        'Could not load skill pack details.',
      );
      if (!mountedRef.current || !isCurrentDetailRequest(seq, detailSeqRef.current, versionId, openVersionRef.current)) {
        return;
      }
      const parsed = parseSkillVersionDetail(raw);
      if (!parsed.ok) {
        setDetailError(parsed.error);
      } else {
        setDetail(parsed.value);
      }
    } catch (e) {
      if (!mountedRef.current || !isCurrentDetailRequest(seq, detailSeqRef.current, versionId, openVersionRef.current)) {
        return;
      }
      setDetailError(messageOf(e, 'Could not load skill pack details.'));
    } finally {
      if (mountedRef.current && isCurrentDetailRequest(seq, detailSeqRef.current, versionId, openVersionRef.current)) {
        setDetailLoading(false);
      }
    }
  }, []);

  const closeDetail = () => {
    detailSeqRef.current += 1;
    openVersionRef.current = null;
    setDetailVersionId(null);
    setDetail(null);
    setDetailError(null);
    setDetailNotice(null);
    setDetailLoading(false);
  };

  const refreshActiveTab = () => {
    setPackMessages(failedPackMessages);
    if (tab === 'skills') void loadSkills();
    else if (tab === 'adapters') void loadAdapters();
    else void loadTools();
  };

  // Results of actions go by the open version's id only: closing and reopening
  // a version keeps it the same thing.
  const inSheet = (versionId: string | null) => resultBelongsInSheet(versionId, openVersionRef.current);

  const sayOnPage = (packName: string, message: PackMessage | null) =>
    setPackMessages((prev) => packSays(prev, packName, message));

  // A result goes to the open sheet of its version, else to the page. Either
  // way it replaces what the page said about that pack before.
  const reportDone = (text: string, versionId: string, packName: string) => {
    if (inSheet(versionId)) {
      sayOnPage(packName, null);
      setDetailNotice(text);
    } else {
      sayOnPage(packName, { text, failed: false });
    }
  };

  const reportError = (text: string, versionId: string, packName: string) => {
    if (inSheet(versionId)) {
      sayOnPage(packName, null);
      // What stands there came after the action began: it stays.
      setDetailError((before) => (before ? `${before} ${text}` : text));
    } else {
      sayOnPage(packName, { text, failed: true });
    }
  };

  const switchFailed = (e: unknown, name: string, versionId: string, version: string | null) =>
    sayFailedSwitch(
      {
        name,
        version,
        status: e instanceof GatewayProblem ? e.status : null,
        said: messageOf(e, 'Please try again.'),
      },
      {
        here: () => mountedRef.current,
        readList: loadSkills,
        // Whatever was said in the sheet meanwhile stays.
        reopen: async () => {
          if (inSheet(versionId)) await openVersionDetail(versionId, { preserveNotice: true, preserveError: true });
        },
        say: (text) => reportError(text, versionId, name),
      },
    );

  const runActivate = async (name: string, versionId: string, versionNo: number | null) => {
    const key = packBusyKey(name);
    if (!claim(busyKeysRef.current, key)) return;
    setBusyKeys((prev) => ({ ...prev, [key]: true }));
    sayOnPage(name, null);
    if (inSheet(versionId)) {
      setDetailError(null);
      setDetailNotice(null);
    }
    try {
      await getJson<unknown>(
        `/api/skill-packs/by-name/${encodeURIComponent(name)}/activate`,
        'Could not use this skill pack version.',
        postJson({ version_id: versionId }),
      );
      if (!mountedRef.current) return;
      const label = versionNo !== null ? `version ${versionNo}` : 'the selected version';
      const msg = `Now using ${label} of "${name}". You still need to switch it on in each chat where you want it.`;
      reportDone(msg, versionId, name);
      await loadSkills();
      if (mountedRef.current && inSheet(versionId)) {
        await openVersionDetail(versionId, { preserveNotice: true });
      }
    } catch (e) {
      const label = versionNo !== null ? `version ${versionNo}` : 'the selected version';
      await switchFailed(e, name, versionId, label);
    } finally {
      busyKeysRef.current.delete(key);
      if (mountedRef.current) {
        setBusyKeys((prev) => {
          if (!prev[key]) return prev;
          const next = { ...prev };
          delete next[key];
          return next;
        });
      }
    }
  };

  // `versionId` is the version being switched off (the one in use).
  const runDisable = async (name: string, versionId: string) => {
    const key = packBusyKey(name);
    if (!claim(busyKeysRef.current, key)) return;
    setBusyKeys((prev) => ({ ...prev, [key]: true }));
    sayOnPage(name, null);
    if (inSheet(versionId)) {
      setDetailError(null);
      setDetailNotice(null);
    }
    try {
      await getJson<unknown>(
        `/api/skill-packs/by-name/${encodeURIComponent(name)}/disable`,
        'Could not disable skill pack.',
        postJson({}),
      );
      if (!mountedRef.current) return;
      const msg = `Disabled "${name}" in every chat.`;
      reportDone(msg, versionId, name);
      await loadSkills();
      if (mountedRef.current && inSheet(versionId)) {
        await openVersionDetail(versionId, { preserveNotice: true });
      }
    } catch (e) {
      await switchFailed(e, name, versionId, null);
    } finally {
      busyKeysRef.current.delete(key);
      if (mountedRef.current) {
        setBusyKeys((prev) => {
          if (!prev[key]) return prev;
          const next = { ...prev };
          delete next[key];
          return next;
        });
      }
    }
  };

  const runDecide = async (version: SkillVersionDetail, decision: 'approve' | 'reject') => {
    // Guard against stale sheet state.
    if (openVersionRef.current !== version.id) return;
    const key = `decide:${version.id}`;
    if (busyKeysRef.current.has(key)) return;
    busyKeysRef.current.add(key);
    setBusyKeys((prev) => ({ ...prev, [key]: true }));
    sayOnPage(version.name, null);
    setDetailError(null);
    setDetailNotice(null);
    try {
      await getJson<unknown>(
        `/api/skill-packs/versions/${encodeURIComponent(version.id)}/decide`,
        `Could not ${decision} skill pack.`,
        postJson({
          decision,
          content_sha256: version.content_sha256,
          findings_sha256: version.findings_sha256,
        }),
      );
      if (!mountedRef.current) return;
      const msg =
        decision === 'approve'
          ? `Approved "${version.name}". You can choose to use this version now.`
          : `Rejected "${version.name}".`;
      reportDone(msg, version.id, version.name);
      await loadSkills();
      if (mountedRef.current && inSheet(version.id)) {
        await openVersionDetail(version.id, { preserveNotice: true });
      }
    } catch (e) {
      if (!mountedRef.current) return;
      const what = `Could not ${decision} ${version.name}`;
      reportError(actionFailedText(what, messageOf(e, 'Please try again.')), version.id, version.name);
    } finally {
      busyKeysRef.current.delete(key);
      if (mountedRef.current) {
        setBusyKeys((prev) => {
          if (!prev[key]) return prev;
          const next = { ...prev };
          delete next[key];
          return next;
        });
      }
    }
  };

  const openLockCheck = () => {
    lockSeqRef.current += 1;
    lockOpenRef.current = true;
    setLockOpen(true);
    setLockLoading(false);
    setLockError(null);
    setLockResult(null);
    setLockText('');
  };

  const closeLockCheck = () => {
    lockSeqRef.current += 1;
    lockOpenRef.current = false;
    setLockLoading(false);
    setLockOpen(false);
  };

  const openImport = () => {
    importSeqRef.current += 1;
    importOpenRef.current = true;
    setImportError(null);
    setImportForm((prev) => ({ ...prev, own_work: false }));
    setImportOpen(true);
  };

  const closeImport = () => {
    importSeqRef.current += 1;
    importOpenRef.current = false;
    setImportForm((prev) => ({ ...prev, own_work: false }));
    setImportOpen(false);
  };

  const loadCurrentLockfile = async () => {
    const seq = ++lockSeqRef.current;
    setLockError(null);
    setLockResult(null);
    setLockLoading(true);
    try {
      const raw = await getJson<unknown>('/api/skill-packs/lock', 'Could not read current lockfile.');
      if (!mountedRef.current || !lockOpenRef.current || lockSeqRef.current !== seq) return;
      const parsed = parseLockfile(raw);
      if (!parsed.ok) {
        setLockError(parsed.error);
      } else {
        setLockText(JSON.stringify(parsed.value, null, 2));
      }
    } catch (e) {
      if (!mountedRef.current || !lockOpenRef.current || lockSeqRef.current !== seq) return;
      setLockError(messageOf(e, 'Could not read current lockfile.'));
    } finally {
      if (mountedRef.current && lockOpenRef.current && lockSeqRef.current === seq) {
        setLockLoading(false);
      }
    }
  };

  const runLockCheck = async () => {
    setLockError(null);
    setLockResult(null);
    let rawObj: unknown;
    try {
      rawObj = JSON.parse(lockText);
    } catch {
      setLockError('The lockfile text is not valid JSON.');
      return;
    }
    const parsedLock = parseLockfile(rawObj);
    if (!parsedLock.ok) {
      setLockError(parsedLock.error);
      return;
    }
    const seq = ++lockSeqRef.current;
    const lock: Lockfile = parsedLock.value;
    setLockLoading(true);
    try {
      const raw = await getJson<unknown>(
        '/api/skill-packs/lock/check',
        'Could not check lockfile.',
        postJson({ lock }),
      );
      if (!mountedRef.current || !lockOpenRef.current || lockSeqRef.current !== seq) return;
      const parsedResult = parseLockCheckResult(raw);
      if (!parsedResult.ok) {
        setLockError(parsedResult.error);
      } else {
        setLockResult(parsedResult.value);
      }
    } catch (e) {
      if (!mountedRef.current || !lockOpenRef.current || lockSeqRef.current !== seq) return;
      setLockError(messageOf(e, 'Could not check lockfile.'));
    } finally {
      if (mountedRef.current && lockOpenRef.current && lockSeqRef.current === seq) {
        setLockLoading(false);
      }
    }
  };

  const submitImport = async (e: React.FormEvent) => {
    e.preventDefault();
    const key = importKey(importForm);
    if (importingRef.current.has(key)) return;
    setImportError(null);
    const validated = validateImportForm(importForm);
    if (!validated.ok) {
      setImportError(validated.error);
      return;
    }
    const seq = importSeqRef.current;
    const repoPath = importForm.repo_path;
    const showsThisImport = () => importOpenRef.current && importKey(importFormRef.current) === key;
    const reportImportError = (msg: string) => {
      if (showsThisImport()) {
        setImportError(msg);
      } else {
        setImportFailures((prev) => withFailure(prev, key, importFailureText(repoPath, msg)));
      }
    };
    importingRef.current.add(key);
    setImportingKeys((prev) => ({ ...prev, [key]: true }));
    try {
      const raw = await getJson<unknown>(
        '/api/skill-packs/import',
        'Could not import skill pack.',
        postJson(validated.value),
      );
      if (!mountedRef.current) return;
      const parsed = parseImportResult(raw);
      if (!parsed.ok) {
        reportImportError(parsed.error);
        return;
      }
      if (parsed.value.earlier_rejected) {
        setEarlierRejectedIds((prev) => ({ ...prev, [parsed.value.version_id]: true }));
      }
      setImportFailures((prev) => withoutRepoFailures(prev, repoPath));
      const isCurrentImportSheet = showsThisImport() && importSeqRef.current === seq;
      if (showsThisImport()) {
        importOpenRef.current = false;
        setImportOpen(false);
      }
      // Clear only the draft that was imported.
      setImportForm((prev) => (importKey(prev) === key ? EMPTY_IMPORT_FORM : prev));
      sayOnPage(parsed.value.name, {
        failed: false,
        text: parsed.value.existing
          ? `"${parsed.value.name}" was already imported at this commit.`
          : `Imported "${parsed.value.name}" waiting for review. Read it before approving.`,
      });
      await loadSkills();
      if (
        isCurrentImportSheet &&
        importSeqRef.current === seq &&
        mountedRef.current &&
        !importOpenRef.current &&
        !lockOpenRef.current &&
        canAutoOpenImported(openVersionRef.current, lockOpenRef.current)
      ) {
        await openVersionDetail(parsed.value.version_id);
      }
    } catch (err) {
      if (!mountedRef.current) return;
      reportImportError(messageOf(err, 'Could not import skill pack.'));
    } finally {
      importingRef.current.delete(key);
      if (mountedRef.current) {
        setImportingKeys((prev) => {
          const next = { ...prev };
          delete next[key];
          return next;
        });
        // Clear own-work confirmation after every import attempt.
        setImportForm((prev) => (importKey(prev) === key ? { ...prev, own_work: false } : prev));
      }
    }
  };

  const importBusy = Boolean(importingKeys[importKey(importForm)]);

  const filteredSkills = useMemo(() => {
    if (!skills) return [];
    return filterByQuery(skills, query, (p) => [
      p.name,
      p.versions[0]?.description,
      p.versions[0]?.license,
      p.versions[0]?.state,
    ]);
  }, [skills, query]);

  const filteredAdapters = useMemo(() => {
    if (!adapters) return [];
    return filterByQuery(adapters, query, (a) => [a.name, a.problem, ...a.served_as]);
  }, [adapters, query]);

  const filteredTools = useMemo(() => {
    if (!tools) return [];
    return filterByQuery(tools, query, (t) => [t.name, t.description, t.protocol, t.model]);
  }, [tools, query]);

  const approvalGate = detail ? canApproveVersion(detail) : { allowed: false, reason: null };

  return (
    <div className="pl-root">
      <div className="pl-toolbar">
        <input
          type="search"
          className="pl-search"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          placeholder="Search packs, adapters, or agent descriptions"
          aria-label="Search plugins directory"
        />
        <div className="m-switch pl-tabs" role="group" aria-label="Directory section">
          <button
            type="button"
            aria-pressed={tab === 'skills'}
            onClick={() => setTab('skills')}
          >
            Skill Packs
          </button>
          <button
            type="button"
            aria-pressed={tab === 'adapters'}
            onClick={() => setTab('adapters')}
          >
            Adapters
          </button>
          <button
            type="button"
            aria-pressed={tab === 'tools'}
            onClick={() => setTab('tools')}
          >
            Agent descriptions
          </button>
        </div>
        <div className="pl-actions-row">
          {tab === 'skills' && (
            <>
              <button type="button" className="m-pill m-strong" onClick={openImport}>
                <Icon path={ICONS.new} size={18} />
                <span>Import pack</span>
              </button>
              <button type="button" className="m-pill" onClick={openLockCheck}>
                Lock check
              </button>
            </>
          )}
          <button type="button" className="m-pill" onClick={refreshActiveTab}>
            Refresh
          </button>
        </div>
      </div>

      {!detailVersionId &&
        !lockOpen &&
        !importOpen &&
        Object.entries(packMessages).map(([name, message]) =>
          message.failed ? (
            <p key={name} className="m-problem" role="alert">
              {message.text}{' '}
              <button type="button" className="m-text-button" onClick={() => sayOnPage(name, null)}>
                Dismiss
              </button>
            </p>
          ) : (
            <p key={name} className="pl-notice" role="status">
              {message.text}
            </p>
          ),
        )}
      {!detailVersionId && !lockOpen && !importOpen &&
        Object.entries(importFailures).map(([key, text]) => (
          <p key={key} className="m-problem" role="alert">
            {text}{' '}
            <button
              type="button"
              className="m-text-button"
              onClick={() =>
                setImportFailures((prev) => Object.fromEntries(Object.entries(prev).filter(([k]) => k !== key)))
              }
            >
              Dismiss
            </button>
          </p>
        ))}

      {tab === 'skills' && (
        <>
          <p className="pl-note">
            Local git skill packs only. Imports wait for your review and never turn on automatically.
            Turning a version on here still requires switching it on per chat. Disable switches it
            off in every chat. In a chat with an online provider, the skill&apos;s text is sent to
            that provider.
            {skillsEval ? ` Evaluation: ${skillsEval}.` : ''}
          </p>
          {skillsUnreadable > 0 && (
            <p className="m-problem" role="alert">
              {pluralize(skillsUnreadable, 'skill pack or version entry', 'skill pack or version entries')} could not be read and could not be shown.
            </p>
          )}
          {skillsLoading ? (
            <p className="pl-note">Loading skill packs…</p>
          ) : skillsError ? (
            <p className="m-problem" role="alert">
              {skillsError}
            </p>
          ) : filteredSkills.length === 0 ? (
            <div className="pl-empty">
              {query.trim()
                ? 'No skill packs match your search.'
                : skillsUnreadable > 0
                  ? 'No readable skill packs could be shown.'
                  : 'No skill packs imported yet.'}
            </div>
          ) : (
            <ul className="pl-list">
              {filteredSkills.map((pack) => {
                const status = skillPackStatus(pack);
                const activeVersion = pickActiveVersion(pack);
                const pendingVersion = pickPendingVersion(pack);
                const recommendedActivate = pickRecommendedActivateVersion(pack);
                const displayVersion = pickCardDisplayVersion(pack);
                const badgeClass =
                  status === 'active'
                    ? 'pl-badge pl-badge-ok'
                    : status === 'pending'
                      ? 'pl-badge pl-badge-warn'
                      : status === 'blocked'
                        ? 'pl-badge pl-badge-bad'
                        : 'pl-badge';
                const cardDesc = displayVersion?.description ?? '';
                const cardLicense = displayVersion?.license ?? '';
                const useLabel =
                  recommendedActivate && recommendedActivate.version_no !== null
                    ? `Use version ${recommendedActivate.version_no}`
                    : 'Use version';
                return (
                  <li key={pack.name} className="pl-card">
                    <div className="pl-card-head">
                      <h2 className="pl-card-title">{pack.name}</h2>
                      <span className={badgeClass}>{statusLabel(status)}</span>
                    </div>
                    {activeVersion && (
                      <p className="pl-note">
                        In use: version {formatNumber(activeVersion.version_no)}
                      </p>
                    )}
                    {pendingVersion && (
                      <p className="pl-pending-note">
                        {pendingVersion.version_no !== null
                          ? `Version ${pendingVersion.version_no} is waiting for you.`
                          : 'A new version is waiting for you.'}
                      </p>
                    )}
                    {cardDesc && <p className="pl-card-desc">{cardDesc}</p>}
                    <div className="pl-meta">
                      <span>{formatTokens(pack.approx_tokens)}</span>
                      {cardLicense && <span>License: {cardLicense}</span>}
                      {pack.eval_status && <span>{pack.eval_status}</span>}
                    </div>
                    {busyKeys[packBusyKey(pack.name)] && (
                      <p className="pl-note" role="status">
                        Still working on {pack.name}
                      </p>
                    )}
                    <div className="pl-card-actions">
                      {pack.active_version_id ? (
                        <button
                          type="button"
                          className="m-pill"
                          aria-label={`Disable ${pack.name} in every chat`}
                          disabled={Boolean(busyKeys[packBusyKey(pack.name)])}
                          onClick={() => void runDisable(pack.name, pack.active_version_id as string)}
                        >
                          Disable
                        </button>
                      ) : recommendedActivate ? (
                        <button
                          type="button"
                          className="m-pill m-strong"
                          aria-label={`${useLabel} of ${pack.name}`}
                          disabled={Boolean(busyKeys[packBusyKey(pack.name)])}
                          onClick={() =>
                            void runActivate(
                              pack.name,
                              recommendedActivate.id,
                              recommendedActivate.version_no,
                            )
                          }
                        >
                          {useLabel}
                        </button>
                      ) : null}
                    </div>

                    {pack.versions.length > 0 && (
                      <ul className="pl-versions" aria-label={`Versions of ${pack.name}`}>
                        {pack.versions.map((ver) => {
                          const isCurrent = pack.active_version_id === ver.id;
                          const verLabel =
                            ver.version_no !== null ? `Version ${ver.version_no}` : 'Version (unreadable)';
                          const verState = versionStateLabel(ver.state, ver.blocked, isCurrent);
                          return (
                            <li key={ver.id} className="pl-version-row">
                              <div className="pl-version-head">
                                <span>
                                  <strong>{verLabel}</strong> · {verState}
                                </span>
                                {ver.license && <span className="pl-note">{ver.license}</span>}
                              </div>
                              <div className="pl-card-actions">
                                <button
                                  type="button"
                                  className="m-pill"
                                  aria-label={
                                    ver.state === 'candidate'
                                      ? `Review ${verLabel} of ${pack.name}`
                                      : `Details for ${verLabel} of ${pack.name}`
                                  }
                                  onClick={() => void openVersionDetail(ver.id)}
                                >
                                  {ver.state === 'candidate' ? 'Review' : 'Details'}
                                </button>
                                {!isCurrent && ver.state === 'approved' && ver.blocked === false && (
                                  <button
                                    type="button"
                                    className="m-pill"
                                    aria-label={`Use ${verLabel} of ${pack.name}`}
                                    disabled={Boolean(busyKeys[packBusyKey(pack.name)])}
                                    onClick={() =>
                                      void runActivate(pack.name, ver.id, ver.version_no)
                                    }
                                  >
                                    {ver.version_no !== null
                                      ? `Use version ${ver.version_no}`
                                      : 'Use version'}
                                  </button>
                                )}
                              </div>
                            </li>
                          );
                        })}
                      </ul>
                    )}
                  </li>
                );
              })}
            </ul>
          )}
        </>
      )}

      {tab === 'adapters' && (
        <>
          <p className="pl-note">
            Registered LoRA adapters on this gateway.
            {adaptersEval ? ` ${adaptersEval}.` : ''}
          </p>
          {adaptersUnreadable > 0 && (
            <p className="m-problem" role="alert">
              {pluralize(adaptersUnreadable, 'adapter record', 'adapter records')} had missing or unreadable fields.
            </p>
          )}
          {adaptersLoading ? (
            <p className="pl-note">Loading LoRA adapters…</p>
          ) : adaptersError ? (
            <p className="m-problem" role="alert">
              {adaptersError}
            </p>
          ) : filteredAdapters.length === 0 ? (
            <div className="pl-empty">
              {query.trim()
                ? 'No adapters match your search.'
                : adaptersUnreadable > 0
                  ? 'No readable adapter records could be shown.'
                  : 'No LoRA adapters registered.'}
            </div>
          ) : (
            <ul className="pl-list">
              {filteredAdapters.map((adapter, idx) => {
                const st = adapterStatus(adapter);
                const badgeClass =
                  st.kind === 'damaged' || st.kind === 'blocked'
                    ? 'pl-badge pl-badge-bad'
                    : st.kind === 'problem' || st.kind === 'unknown'
                      ? 'pl-badge pl-badge-warn'
                      : 'pl-badge pl-badge-ok';
                return (
                  <li key={`${adapter.name}-${adapter.row_id ?? idx}`} className="pl-card">
                    <div className="pl-card-head">
                      <h2 className="pl-card-title">{adapter.name}</h2>
                      <span className={badgeClass}>{st.label}</span>
                    </div>
                    {adapter.problem && <p className="m-problem">{adapter.problem}</p>}
                    {needsFullLayoutHint(adapter.problem) && (
                      <p className="pl-note">
                        Open the full layout under More to manage or re-check this adapter.
                      </p>
                    )}
                    <div className="pl-meta">
                      <span>Rank: {formatNumber(adapter.declared_rank)}</span>
                      <span>Detected rank: {formatRank(adapter.detected_rank)}</span>
                      <span>Hash: {shortHash(adapter.adapter_sha256)}</span>
                      {adapter.eval_status && <span>{adapter.eval_status}</span>}
                    </div>
                    {adapter.served_as.length > 0 && (
                      <div className="pl-meta">
                        <span>Served as: {adapter.served_as.join(', ')}</span>
                      </div>
                    )}
                  </li>
                );
              })}
            </ul>
          )}
        </>
      )}

      {tab === 'tools' && (
        <>
          <p className="pl-note">
            Agent descriptions registered on this gateway
            {toolsProtocol ? ` (${toolsProtocol})` : ''}
            {toolsCount !== null
              ? ` · ${toolsCount} total.`
              : tools !== null
                ? ' · Count unreadable.'
                : '.'}{' '}
            These can&apos;t be run from here.
          </p>
          {toolsUnreadable > 0 && (
            <p className="m-problem" role="alert">
              {pluralize(toolsUnreadable, 'agent description entry', 'agent description entries')} could not be read and could not be shown.
            </p>
          )}
          {toolsLoading ? (
            <p className="pl-note">Loading agent descriptions…</p>
          ) : toolsError ? (
            <p className="m-problem" role="alert">
              {toolsError}
            </p>
          ) : filteredTools.length === 0 ? (
            <div className="pl-empty">
              {query.trim()
                ? 'No agent descriptions match your search.'
                : toolsUnreadable > 0
                  ? 'No readable agent descriptions could be shown.'
                  : 'No agent descriptions registered.'}
            </div>
          ) : (
            <ul className="pl-list">
              {filteredTools.map((tool) => (
                <li key={tool.name} className="pl-card">
                  <div className="pl-card-head">
                    <h2 className="pl-card-title">{tool.name}</h2>
                    {tool.protocol && <span className="pl-badge">{tool.protocol}</span>}
                  </div>
                  {tool.description && <p className="pl-card-desc">{tool.description}</p>}
                  <div className="pl-meta">
                    {tool.model && <span>Model: {tool.model}</span>}
                    {tool.permission_mode && <span>Mode: {tool.permission_mode}</span>}
                    <span>Budget: {formatBudget(tool.max_budget_usd)}</span>
                  </div>
                </li>
              ))}
            </ul>
          )}
        </>
      )}

      {detailVersionId && (
        <Sheet title={detail ? detail.name : 'Skill pack details'} onClose={closeDetail}>
          <div className="m-scroll">
            {detailLoading && <p className="pl-note">Loading version details…</p>}
            {detailError && (
              <p className="m-problem" role="alert">
                {detailError}
              </p>
            )}
            {detailNotice && (
              <p className="pl-notice" role="status">
                {detailNotice}
              </p>
            )}
            {detail && (
              <>
                {earlierRejectedIds[detail.id] && (
                  <p className="m-problem" role="alert">
                    A copy with this exact content was rejected earlier. Review carefully.
                  </p>
                )}

                <div className="pl-sheet-section">
                  <div className="pl-card-head">
                    <span className="pl-note">
                      Version {formatNumber(detail.version_no)} ·{' '}
                      {versionStateLabel(detail.state, detail.blocked, detail.active)}
                    </span>
                    <span
                      className={
                        detail.active
                          ? 'pl-badge pl-badge-ok'
                          : detail.blocked === true || detail.blocked === null
                            ? 'pl-badge pl-badge-bad'
                            : 'pl-badge'
                      }
                    >
                      {detail.blocked === null
                        ? 'Block status unknown'
                        : versionStateLabel(detail.state, detail.blocked, detail.active)}
                    </span>
                  </div>
                  {detail.description && <p className="pl-card-desc">{detail.description}</p>}
                  <p className="pl-note">
                    Using a version here still requires switching it on per chat. Disable switches
                    it off in every chat. In a chat with an online provider, the skill&apos;s text
                    is sent to that provider.
                  </p>
                  <div className="pl-kv">
                    <span className="pl-kv-label">Source</span>
                    <span className="pl-mono">
                      {detail.source_repo}
                      {detail.source_path ? ` :: ${detail.source_path}` : ' (top folder)'}
                    </span>
                  </div>
                  <div className="pl-kv">
                    <span className="pl-kv-label">Commit</span>
                    <span className="pl-mono">{detail.commit || 'Unreadable'}</span>
                  </div>
                  <div className="pl-kv">
                    <span className="pl-kv-label">Content hash</span>
                    <span className="pl-mono">{detail.content_sha256}</span>
                  </div>
                  <div className="pl-kv">
                    <span className="pl-kv-label">License / Source basis / Origin</span>
                    <span>
                      {detail.license || 'Unreadable'}
                      {detail.license_basis ? ` · ${detail.license_basis}` : ''}
                      {` · ${originLabel(detail.origin)}`}
                    </span>
                  </div>
                  <div className="pl-kv">
                    <span className="pl-kv-label">Tokens / Evaluation</span>
                    <span>
                      {formatTokens(detail.approx_tokens)} · {detail.eval_status ?? 'Not evaluated'}
                    </span>
                  </div>
                </div>

                {detail.changes.against_version_id &&
                  (detail.changes.added.length > 0 ||
                    detail.changes.removed.length > 0 ||
                    detail.changes.changed.length > 0) && (
                  <div className="pl-sheet-section">
                    <h3>Changes against the version in use</h3>
                    {detail.changes.added.length > 0 && (
                      <p className="pl-note">
                        <strong>Added:</strong> {detail.changes.added.join(', ')}
                      </p>
                    )}
                    {detail.changes.removed.length > 0 && (
                      <p className="pl-note">
                        <strong>Removed:</strong> {detail.changes.removed.join(', ')}
                      </p>
                    )}
                    {detail.changes.changed.length > 0 && (
                      <p className="pl-note">
                        <strong>Changed:</strong> {detail.changes.changed.join(', ')}
                      </p>
                    )}
                  </div>
                )}

                <div className="pl-sheet-section">
                  <h3>Static scan findings ({detail.findingsReadable ? detail.findings.length : 'unreadable'})</h3>
                  <p className="pl-note">
                    The scan is a filter, not proof of safety. Read the files below before approving.
                  </p>
                  {!detail.findingsReadable ? (
                    <p className="m-problem" role="alert">
                      Could not read the scan findings for this version. Approval is disabled.
                    </p>
                  ) : detail.findings.length === 0 ? (
                    <p className="pl-note">No automated findings reported.</p>
                  ) : (
                    detail.findings.map((f, idx) => (
                      <div
                        key={`${f.code}-${f.path}-${idx}`}
                        className={f.severity === 'block' ? 'pl-finding pl-finding-block' : 'pl-finding'}
                      >
                        <strong>{f.severity.toUpperCase()}</strong> · {f.code} ({f.path}
                        {f.line !== null && f.line > 0 ? `:${f.line}` : ''})
                        <div>{f.message}</div>
                      </div>
                    ))
                  )}
                </div>

                <div className="pl-sheet-section">
                  <h3>Files ({detail.filesReadable ? detail.files.length : 'unreadable'})</h3>
                  {!detail.filesReadable ? (
                    <p className="m-problem" role="alert">
                      Could not read the files for this version. Approval is disabled.
                    </p>
                  ) : detail.files.length === 0 ? (
                    <p className="pl-note">No files were listed for this version.</p>
                  ) : (
                    detail.files.map((file) => (
                      <details key={file.path}>
                        <summary className="pl-file-summary">
                          <span>{file.path}</span>
                          <span>{shortHash(file.sha256, 8)}</span>
                        </summary>
                        <pre className="pl-pre">{file.body}</pre>
                      </details>
                    ))
                  )}
                </div>

                <div className="pl-sheet-section">
                  {detail.state === 'candidate' && approvalGate.reason && (
                    <p className="m-problem" role="alert">
                      {approvalGate.reason}
                    </p>
                  )}
                  {busyKeys[packBusyKey(detail.name)] && (
                    <p className="pl-note" role="status">
                      Still working on {detail.name}
                    </p>
                  )}
                  <div className="pl-card-actions">
                    {detail.state === 'candidate' && (
                      <>
                        {approvalGate.allowed && (
                          <button
                            type="button"
                            className="m-pill m-strong"
                            aria-label={`Approve version ${formatNumber(detail.version_no)} of ${detail.name}`}
                            disabled={Boolean(busyKeys[`decide:${detail.id}`])}
                            onClick={() => void runDecide(detail, 'approve')}
                          >
                            Approve
                          </button>
                        )}
                        <button
                          type="button"
                          className="m-pill"
                          aria-label={`Reject version ${formatNumber(detail.version_no)} of ${detail.name}`}
                          disabled={Boolean(busyKeys[`decide:${detail.id}`])}
                          onClick={() => void runDecide(detail, 'reject')}
                        >
                          Reject
                        </button>
                      </>
                    )}
                    {detail.state === 'approved' && !detail.active && detail.blocked === false && (
                      <button
                        type="button"
                        className="m-pill m-strong"
                        aria-label={`Use version ${formatNumber(detail.version_no)} of ${detail.name}`}
                        disabled={Boolean(busyKeys[packBusyKey(detail.name)])}
                        onClick={() =>
                          void runActivate(detail.name, detail.id, detail.version_no)
                        }
                      >
                        {detail.version_no !== null
                          ? `Use version ${detail.version_no}`
                          : 'Use version'}
                      </button>
                    )}
                    {detail.active && (
                      <button
                        type="button"
                        className="m-pill"
                        aria-label={`Disable ${detail.name} in every chat`}
                        disabled={Boolean(busyKeys[packBusyKey(detail.name)])}
                        onClick={() => void runDisable(detail.name, detail.id)}
                      >
                        Disable
                      </button>
                    )}
                    <button
                      type="button"
                      className="m-pill"
                      onClick={() => {
                        closeDetail();
                        openLockCheck();
                      }}
                    >
                      Check lockfile
                    </button>
                  </div>
                </div>
              </>
            )}
          </div>
        </Sheet>
      )}

      {lockOpen && (
        <Sheet title="Lockfile check" onClose={closeLockCheck}>
          <div className="m-scroll">
            <div className="pl-form">
              <p className="pl-notice">
                Paste a lockfile you saved earlier to check whether the packs in use match it.
                Changes nothing on the gateway.
              </p>
              <div className="pl-field">
                <label htmlFor="pl-lock-json">Lockfile JSON</label>
                <textarea
                  id="pl-lock-json"
                  value={lockText}
                  onChange={(e) => setLockText(e.target.value)}
                  placeholder="Paste a lockfile you saved earlier"
                  spellCheck={false}
                />
              </div>
              {lockError && (
                <p className="m-problem" role="alert">
                  {lockError}
                </p>
              )}
              {lockResult && (
                <div className="pl-notice" role="status">
                  <strong>
                    {lockResult.matches
                      ? 'The packs in use match this lockfile.'
                      : 'The packs in use do not match this lockfile.'}
                  </strong>
                  {lockResult.missing.length > 0 && (
                    <div>Missing: {lockResult.missing.join(', ')}</div>
                  )}
                  {lockResult.extra.length > 0 && <div>Extra: {lockResult.extra.join(', ')}</div>}
                  {lockResult.changed.length > 0 && (
                    <div>Changed: {lockResult.changed.join(', ')}</div>
                  )}
                </div>
              )}
              <div className="pl-card-actions">
                <button
                  type="button"
                  className="m-pill m-strong"
                  disabled={lockLoading || !lockText.trim()}
                  onClick={() => void runLockCheck()}
                >
                  {lockLoading ? 'Checking…' : 'Check lockfile'}
                </button>
                <button
                  type="button"
                  className="m-pill"
                  disabled={lockLoading}
                  onClick={() => void loadCurrentLockfile()}
                >
                  Load current lockfile
                </button>
              </div>
            </div>
          </div>
        </Sheet>
      )}

      {importOpen && (
        <Sheet title="Import skill pack" onClose={closeImport}>
          <div className="m-scroll">
            <form className="pl-form" onSubmit={(e) => void submitImport(e)}>
              <p className="pl-notice">
                Owner-gated import from a local git repository at an exact commit. The gateway never
                fetches from the network, never executes skill code, and never turns on untrusted
                imports automatically.
              </p>
              <div className="pl-field">
                <label htmlFor="pl-repo-path">Local repository path</label>
                <input
                  id="pl-repo-path"
                  type="text"
                  value={importForm.repo_path}
                  onChange={(e) =>
                    setImportForm((prev) => updateImportField(prev, 'repo_path', e.target.value))
                  }
                  placeholder="my-skills-repo"
                  autoComplete="off"
                />
              </div>
              <div className="pl-field">
                <label htmlFor="pl-commit">Commit id (40 or 64 hex chars)</label>
                <input
                  id="pl-commit"
                  type="text"
                  value={importForm.commit}
                  onChange={(e) =>
                    setImportForm((prev) => updateImportField(prev, 'commit', e.target.value))
                  }
                  placeholder="0123456789abcdef..."
                  autoComplete="off"
                />
              </div>
              <div className="pl-field">
                <label htmlFor="pl-folder-path">Skill folder path (leave empty for top folder)</label>
                <input
                  id="pl-folder-path"
                  type="text"
                  value={importForm.path}
                  onChange={(e) =>
                    setImportForm((prev) => updateImportField(prev, 'path', e.target.value))
                  }
                  placeholder="skills/my-skill (optional)"
                  autoComplete="off"
                />
              </div>
              <div className="pl-field">
                <label htmlFor="pl-expected-sha">Expected content hash (optional)</label>
                <input
                  id="pl-expected-sha"
                  type="text"
                  value={importForm.expected_content_sha256}
                  onChange={(e) =>
                    setImportForm((prev) =>
                      updateImportField(prev, 'expected_content_sha256', e.target.value),
                    )
                  }
                  placeholder="Optional 64-char hash pin"
                  autoComplete="off"
                />
              </div>
              <label>
                <input
                  type="checkbox"
                  checked={importForm.own_work}
                  onChange={(e) =>
                    setImportForm((prev) => updateImportField(prev, 'own_work', e.target.checked))
                  }
                />
                <span>This skill is my own work</span>
              </label>
              {importError && (
                <p className="m-problem" role="alert">
                  {importError}
                </p>
              )}
              <button type="submit" className="m-pill m-strong" disabled={importBusy}>
                {importBusy ? 'Importing…' : 'Import for review'}
              </button>
            </form>
          </div>
        </Sheet>
      )}
    </div>
  );
}
