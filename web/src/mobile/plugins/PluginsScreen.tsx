import { useCallback, useEffect, useMemo, useState } from 'react';
import { getJson, messageOf, postJson } from '../shell/reach';
import { Sheet } from '../shell/Sheet';
import { Icon } from '../shell/icons';
import { ICONS } from '../shell/iconPaths';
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
  statusLabel,
  validateImportForm,
} from './logic';
import type {
  AdapterItem,
  LockCheckResult,
  Lockfile,
  McpTool,
  PluginTab,
  SkillPack,
  SkillVersionDetail,
} from './logic';
import './plugins.css';

export default function PluginsScreen() {
  const [tab, setTab] = useState<PluginTab>('skills');
  const [query, setQuery] = useState('');

  const [skills, setSkills] = useState<SkillPack[] | null>(null);
  const [skillsEval, setSkillsEval] = useState<string | null>(null);
  const [skillsError, setSkillsError] = useState<string | null>(null);
  const [skillsLoading, setSkillsLoading] = useState(true);

  const [adapters, setAdapters] = useState<AdapterItem[] | null>(null);
  const [adaptersEval, setAdaptersEval] = useState<string | null>(null);
  const [adaptersError, setAdaptersError] = useState<string | null>(null);
  const [adaptersLoading, setAdaptersLoading] = useState(true);

  const [tools, setTools] = useState<McpTool[] | null>(null);
  const [toolsProtocol, setToolsProtocol] = useState<string | null>(null);
  const [toolsCount, setToolsCount] = useState<number | null>(null);
  const [toolsError, setToolsError] = useState<string | null>(null);
  const [toolsLoading, setToolsLoading] = useState(true);

  const [actionError, setActionError] = useState<string | null>(null);
  const [actionNotice, setActionNotice] = useState<string | null>(null);
  const [busyKey, setBusyKey] = useState<string | null>(null);

  const [detailVersionId, setDetailVersionId] = useState<string | null>(null);
  const [detail, setDetail] = useState<SkillVersionDetail | null>(null);
  const [detailError, setDetailError] = useState<string | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);

  const [lockOpen, setLockOpen] = useState(false);
  const [lockText, setLockText] = useState('');
  const [lockLoading, setLockLoading] = useState(false);
  const [lockError, setLockError] = useState<string | null>(null);
  const [lockResult, setLockResult] = useState<LockCheckResult | null>(null);

  const [importOpen, setImportOpen] = useState(false);
  const [repoPath, setRepoPath] = useState('');
  const [commit, setCommit] = useState('');
  const [folderPath, setFolderPath] = useState('');
  const [expectedHash, setExpectedHash] = useState('');
  const [ownWork, setOwnWork] = useState(false);
  const [importError, setImportError] = useState<string | null>(null);
  const [importBusy, setImportBusy] = useState(false);

  const loadSkills = useCallback(async () => {
    setSkillsLoading(true);
    setSkillsError(null);
    try {
      const raw = await getJson<unknown>('/api/skill-packs', 'Could not load skill packs.');
      const parsed = parseSkillPacks(raw);
      if (!parsed.ok) {
        setSkills(null);
        setSkillsError(parsed.error);
      } else {
        setSkills(parsed.value.packs);
        setSkillsEval(parsed.value.evalStatus);
      }
    } catch (e) {
      setSkills(null);
      setSkillsError(messageOf(e, 'Could not load skill packs.'));
    } finally {
      setSkillsLoading(false);
    }
  }, []);

  const loadAdapters = useCallback(async () => {
    setAdaptersLoading(true);
    setAdaptersError(null);
    try {
      const raw = await getJson<unknown>('/api/lora-adapters', 'Could not load LoRA adapters.');
      const parsed = parseAdapters(raw);
      if (!parsed.ok) {
        setAdapters(null);
        setAdaptersError(parsed.error);
      } else {
        setAdapters(parsed.value.adapters);
        setAdaptersEval(parsed.value.evalStatus);
      }
    } catch (e) {
      setAdapters(null);
      setAdaptersError(messageOf(e, 'Could not load LoRA adapters.'));
    } finally {
      setAdaptersLoading(false);
    }
  }, []);

  const loadTools = useCallback(async () => {
    setToolsLoading(true);
    setToolsError(null);
    try {
      const raw = await getJson<unknown>('/api/aop/tools', 'Could not load MCP tools.');
      const parsed = parseMcpTools(raw);
      if (!parsed.ok) {
        setTools(null);
        setToolsError(parsed.error);
      } else {
        setTools(parsed.value.tools);
        setToolsProtocol(parsed.value.protocol);
        setToolsCount(parsed.value.toolCount);
      }
    } catch (e) {
      setTools(null);
      setToolsError(messageOf(e, 'Could not load MCP tools.'));
    } finally {
      setToolsLoading(false);
    }
  }, []);

  useEffect(() => {
    let active = true;
    const init = async () => {
      const [skillsRes, adaptersRes, toolsRes] = await Promise.allSettled([
        getJson<unknown>('/api/skill-packs', 'Could not load skill packs.'),
        getJson<unknown>('/api/lora-adapters', 'Could not load LoRA adapters.'),
        getJson<unknown>('/api/aop/tools', 'Could not load MCP tools.'),
      ]);
      if (!active) return;

      if (skillsRes.status === 'fulfilled') {
        const parsed = parseSkillPacks(skillsRes.value);
        if (parsed.ok) {
          setSkills(parsed.value.packs);
          setSkillsEval(parsed.value.evalStatus);
          setSkillsError(null);
        } else {
          setSkills(null);
          setSkillsError(parsed.error);
        }
      } else {
        setSkills(null);
        setSkillsError(messageOf(skillsRes.reason, 'Could not load skill packs.'));
      }
      setSkillsLoading(false);

      if (adaptersRes.status === 'fulfilled') {
        const parsed = parseAdapters(adaptersRes.value);
        if (parsed.ok) {
          setAdapters(parsed.value.adapters);
          setAdaptersEval(parsed.value.evalStatus);
          setAdaptersError(null);
        } else {
          setAdapters(null);
          setAdaptersError(parsed.error);
        }
      } else {
        setAdapters(null);
        setAdaptersError(messageOf(adaptersRes.reason, 'Could not load LoRA adapters.'));
      }
      setAdaptersLoading(false);

      if (toolsRes.status === 'fulfilled') {
        const parsed = parseMcpTools(toolsRes.value);
        if (parsed.ok) {
          setTools(parsed.value.tools);
          setToolsProtocol(parsed.value.protocol);
          setToolsCount(parsed.value.toolCount);
          setToolsError(null);
        } else {
          setTools(null);
          setToolsError(parsed.error);
        }
      } else {
        setTools(null);
        setToolsError(messageOf(toolsRes.reason, 'Could not load MCP tools.'));
      }
      setToolsLoading(false);
    };
    void init();
    return () => {
      active = false;
    };
  }, []);

  const openVersionDetail = useCallback(async (versionId: string) => {
    setDetailVersionId(versionId);
    setDetail(null);
    setDetailError(null);
    setDetailLoading(true);
    try {
      const raw = await getJson<unknown>(
        `/api/skill-packs/versions/${encodeURIComponent(versionId)}`,
        'Could not load skill pack details.',
      );
      const parsed = parseSkillVersionDetail(raw);
      if (!parsed.ok) {
        setDetailError(parsed.error);
      } else {
        setDetail(parsed.value);
      }
    } catch (e) {
      setDetailError(messageOf(e, 'Could not load skill pack details.'));
    } finally {
      setDetailLoading(false);
    }
  }, []);

  const closeDetail = () => {
    setDetailVersionId(null);
    setDetail(null);
    setDetailError(null);
  };

  const refreshActiveTab = () => {
    setActionError(null);
    setActionNotice(null);
    if (tab === 'skills') void loadSkills();
    else if (tab === 'adapters') void loadAdapters();
    else void loadTools();
  };

  const runActivate = async (name: string, versionId: string) => {
    setBusyKey(`activate:${name}`);
    setActionError(null);
    setActionNotice(null);
    try {
      await getJson<unknown>(
        `/api/skill-packs/by-name/${encodeURIComponent(name)}/activate`,
        'Could not activate skill pack.',
        postJson({ version_id: versionId }),
      );
      setActionNotice(`Activated "${name}".`);
      await loadSkills();
      if (detailVersionId === versionId) await openVersionDetail(versionId);
    } catch (e) {
      setActionError(messageOf(e, 'Could not activate skill pack.'));
    } finally {
      setBusyKey(null);
    }
  };

  const runDisable = async (name: string) => {
    setBusyKey(`disable:${name}`);
    setActionError(null);
    setActionNotice(null);
    try {
      await getJson<unknown>(
        `/api/skill-packs/by-name/${encodeURIComponent(name)}/disable`,
        'Could not disable skill pack.',
        postJson({}),
      );
      setActionNotice(`Disabled "${name}".`);
      await loadSkills();
      if (detail && detail.name === name && detailVersionId) {
        await openVersionDetail(detailVersionId);
      }
    } catch (e) {
      setActionError(messageOf(e, 'Could not disable skill pack.'));
    } finally {
      setBusyKey(null);
    }
  };

  const runDecide = async (version: SkillVersionDetail, decision: 'approve' | 'reject') => {
    setBusyKey(`decide:${version.id}`);
    setActionError(null);
    setActionNotice(null);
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
      setActionNotice(
        decision === 'approve'
          ? `Approved "${version.name}". You can activate it now.`
          : `Rejected "${version.name}".`,
      );
      await loadSkills();
      await openVersionDetail(version.id);
    } catch (e) {
      setDetailError(messageOf(e, `Could not ${decision} skill pack.`));
    } finally {
      setBusyKey(null);
    }
  };

  const openLockCheck = async () => {
    setLockOpen(true);
    setLockError(null);
    setLockResult(null);
    setLockLoading(true);
    try {
      const raw = await getJson<unknown>('/api/skill-packs/lock', 'Could not read current lockfile.');
      const parsed = parseLockfile(raw);
      if (!parsed.ok) {
        setLockError(parsed.error);
      } else {
        setLockText(JSON.stringify(parsed.value, null, 2));
      }
    } catch (e) {
      setLockError(messageOf(e, 'Could not read current lockfile.'));
    } finally {
      setLockLoading(false);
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
    const lock: Lockfile = parsedLock.value;
    setLockLoading(true);
    try {
      const raw = await getJson<unknown>(
        '/api/skill-packs/lock/check',
        'Could not check lockfile integrity.',
        postJson({ lock }),
      );
      const parsedResult = parseLockCheckResult(raw);
      if (!parsedResult.ok) {
        setLockError(parsedResult.error);
      } else {
        setLockResult(parsedResult.value);
      }
    } catch (e) {
      setLockError(messageOf(e, 'Could not check lockfile integrity.'));
    } finally {
      setLockLoading(false);
    }
  };

  const submitImport = async (e: React.FormEvent) => {
    e.preventDefault();
    setImportError(null);
    const validated = validateImportForm({
      repo_path: repoPath,
      commit,
      path: folderPath,
      own_work: ownWork,
      expected_content_sha256: expectedHash,
    });
    if (!validated.ok) {
      setImportError(validated.error);
      return;
    }
    setImportBusy(true);
    try {
      const raw = await getJson<unknown>(
        '/api/skill-packs/import',
        'Could not import skill pack.',
        postJson(validated.value),
      );
      const parsed = parseImportResult(raw);
      if (!parsed.ok) {
        setImportError(parsed.error);
        return;
      }
      setImportOpen(false);
      setRepoPath('');
      setCommit('');
      setFolderPath('');
      setExpectedHash('');
      setOwnWork(false);
      setActionNotice(
        parsed.value.existing
          ? `"${parsed.value.name}" was already imported at this commit.`
          : `Imported "${parsed.value.name}" as pending approval. Review it before activating.`,
      );
      await loadSkills();
      await openVersionDetail(parsed.value.version_id);
    } catch (err) {
      setImportError(messageOf(err, 'Could not import skill pack.'));
    } finally {
      setImportBusy(false);
    }
  };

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

  return (
    <div className="pl-root">
      <div className="pl-toolbar">
        <input
          type="search"
          className="pl-search"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          placeholder="Search packs, adapters, or tools"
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
            MCP Tools
          </button>
        </div>
        <div className="pl-actions-row">
          {tab === 'skills' && (
            <>
              <button
                type="button"
                className="m-pill m-strong"
                onClick={() => {
                  setImportError(null);
                  setImportOpen(true);
                }}
              >
                <Icon path={ICONS.new} size={18} />
                <span>Import pack</span>
              </button>
              <button type="button" className="m-pill" onClick={() => void openLockCheck()}>
                Lock check
              </button>
            </>
          )}
          <button type="button" className="m-pill" onClick={refreshActiveTab}>
            Refresh
          </button>
        </div>
      </div>

      {actionError && (
        <p className="m-problem" role="alert">
          {actionError}
        </p>
      )}
      {actionNotice && (
        <p className="pl-notice" role="status">
          {actionNotice}
        </p>
      )}

      {tab === 'skills' && (
        <>
          <p className="pl-note">
            Local git skill packs only. Imports require owner review and never auto-activate.
            {skillsEval ? ` Evaluation: ${skillsEval}.` : ''}
          </p>
          {skillsLoading ? (
            <p className="pl-note">Loading skill packs…</p>
          ) : skillsError ? (
            <p className="m-problem" role="alert">
              {skillsError}
            </p>
          ) : filteredSkills.length === 0 ? (
            <div className="pl-empty">
              {query.trim() ? 'No skill packs match your search.' : 'No skill packs imported yet.'}
            </div>
          ) : (
            <ul className="pl-list">
              {filteredSkills.map((pack) => {
                const status = skillPackStatus(pack);
                const latest = pack.versions[0];
                const approved = pack.versions.find((v) => v.state === 'approved' && !v.blocked);
                const badgeClass =
                  status === 'active'
                    ? 'pl-badge pl-badge-ok'
                    : status === 'pending'
                      ? 'pl-badge pl-badge-warn'
                      : status === 'blocked'
                        ? 'pl-badge pl-badge-bad'
                        : 'pl-badge';
                return (
                  <li key={pack.name} className="pl-card">
                    <div className="pl-card-head">
                      <h2 className="pl-card-title">{pack.name}</h2>
                      <span className={badgeClass}>{statusLabel(status)}</span>
                    </div>
                    {latest?.description && <p className="pl-card-desc">{latest.description}</p>}
                    <div className="pl-meta">
                      <span>{pack.versions.length} version(s)</span>
                      <span>{formatTokens(pack.approx_tokens)}</span>
                      {latest?.license && <span>License: {latest.license}</span>}
                      {pack.eval_status && <span>{pack.eval_status}</span>}
                    </div>
                    <div className="pl-card-actions">
                      {latest && (
                        <button
                          type="button"
                          className="m-pill"
                          onClick={() => void openVersionDetail(latest.id)}
                        >
                          {latest.state === 'candidate' ? 'Review' : 'Details'}
                        </button>
                      )}
                      {pack.active_version_id ? (
                        <button
                          type="button"
                          className="m-pill"
                          disabled={busyKey === `disable:${pack.name}`}
                          onClick={() => void runDisable(pack.name)}
                        >
                          Disable
                        </button>
                      ) : approved ? (
                        <button
                          type="button"
                          className="m-pill m-strong"
                          disabled={busyKey === `activate:${pack.name}`}
                          onClick={() => void runActivate(pack.name, approved.id)}
                        >
                          Activate
                        </button>
                      ) : null}
                    </div>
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
          {adaptersLoading ? (
            <p className="pl-note">Loading LoRA adapters…</p>
          ) : adaptersError ? (
            <p className="m-problem" role="alert">
              {adaptersError}
            </p>
          ) : filteredAdapters.length === 0 ? (
            <div className="pl-empty">
              {query.trim() ? 'No adapters match your search.' : 'No LoRA adapters registered.'}
            </div>
          ) : (
            <ul className="pl-list">
              {filteredAdapters.map((adapter) => {
                const statusText = adapter.damaged
                  ? 'Damaged'
                  : adapter.blocked
                    ? 'Blocked'
                    : adapter.problem
                      ? 'Needs attention'
                      : 'Verified';
                const badgeClass =
                  adapter.damaged || adapter.blocked
                    ? 'pl-badge pl-badge-bad'
                    : adapter.problem
                      ? 'pl-badge pl-badge-warn'
                      : 'pl-badge pl-badge-ok';
                return (
                  <li key={`${adapter.name}-${adapter.row_id ?? 'x'}`} className="pl-card">
                    <div className="pl-card-head">
                      <h2 className="pl-card-title">{adapter.name}</h2>
                      <span className={badgeClass}>{statusText}</span>
                    </div>
                    {adapter.problem && <p className="m-problem">{adapter.problem}</p>}
                    <div className="pl-meta">
                      <span>Rank: {formatNumber(adapter.declared_rank)}</span>
                      <span>Detected: {formatNumber(adapter.detected_rank)}</span>
                      <span>SHA: {shortHash(adapter.adapter_sha256)}</span>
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
            Registered AOP/MCP tools
            {toolsProtocol ? ` (${toolsProtocol})` : ''}
            {toolsCount !== null
              ? ` · ${toolsCount} total.`
              : tools !== null
                ? ' · Count unreadable.'
                : '.'}
          </p>
          {toolsLoading ? (
            <p className="pl-note">Loading MCP tools…</p>
          ) : toolsError ? (
            <p className="m-problem" role="alert">
              {toolsError}
            </p>
          ) : filteredTools.length === 0 ? (
            <div className="pl-empty">
              {query.trim() ? 'No MCP tools match your search.' : 'No MCP tools registered.'}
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
            {detail && (
              <>
                <div className="pl-sheet-section">
                  <div className="pl-card-head">
                    <span className="pl-note">
                      Version {formatNumber(detail.version_no)} · {detail.state}
                    </span>
                    <span
                      className={
                        detail.active
                          ? 'pl-badge pl-badge-ok'
                          : detail.blocked
                            ? 'pl-badge pl-badge-bad'
                            : 'pl-badge'
                      }
                    >
                      {detail.active ? 'Active' : detail.blocked ? 'Blocked' : detail.state}
                    </span>
                  </div>
                  {detail.description && <p className="pl-card-desc">{detail.description}</p>}
                  <div className="pl-kv">
                    <span className="pl-kv-label">Source</span>
                    <span className="pl-mono">
                      {detail.source_repo} :: {detail.source_path}
                    </span>
                  </div>
                  <div className="pl-kv">
                    <span className="pl-kv-label">Commit</span>
                    <span className="pl-mono">{detail.commit || 'Unreadable'}</span>
                  </div>
                  <div className="pl-kv">
                    <span className="pl-kv-label">Content SHA-256</span>
                    <span className="pl-mono">{detail.content_sha256}</span>
                  </div>
                  <div className="pl-kv">
                    <span className="pl-kv-label">License / Origin</span>
                    <span>
                      {detail.license || 'Unreadable'} ({detail.origin})
                    </span>
                  </div>
                  <div className="pl-kv">
                    <span className="pl-kv-label">Tokens / Evaluation</span>
                    <span>
                      {formatTokens(detail.approx_tokens)} · {detail.eval_status ?? 'Not evaluated'}
                    </span>
                  </div>
                </div>

                <div className="pl-sheet-section">
                  <div className="pl-card-actions">
                    {detail.state === 'candidate' && (
                      <>
                        <button
                          type="button"
                          className="m-pill m-strong"
                          disabled={detail.blocked || busyKey === `decide:${detail.id}`}
                          onClick={() => void runDecide(detail, 'approve')}
                        >
                          Approve
                        </button>
                        <button
                          type="button"
                          className="m-pill"
                          disabled={busyKey === `decide:${detail.id}`}
                          onClick={() => void runDecide(detail, 'reject')}
                        >
                          Reject
                        </button>
                      </>
                    )}
                    {detail.state === 'approved' && !detail.active && !detail.blocked && (
                      <button
                        type="button"
                        className="m-pill m-strong"
                        disabled={busyKey === `activate:${detail.name}`}
                        onClick={() => void runActivate(detail.name, detail.id)}
                      >
                        Activate
                      </button>
                    )}
                    {detail.active && (
                      <button
                        type="button"
                        className="m-pill"
                        disabled={busyKey === `disable:${detail.name}`}
                        onClick={() => void runDisable(detail.name)}
                      >
                        Disable
                      </button>
                    )}
                    <button
                      type="button"
                      className="m-pill"
                      onClick={() => {
                        closeDetail();
                        void openLockCheck();
                      }}
                    >
                      Check lockfile
                    </button>
                  </div>
                </div>

                <div className="pl-sheet-section">
                  <h3>Static scan findings ({detail.findings.length})</h3>
                  <p className="pl-note">
                    The scan is a filter, not proof of safety. Read the files below before approving.
                  </p>
                  {detail.findings.length === 0 ? (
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
                  <h3>Files ({detail.files.length})</h3>
                  {detail.files.map((file) => (
                    <details key={file.path}>
                      <summary className="pl-file-summary">
                        <span>{file.path}</span>
                        <span>{shortHash(file.sha256, 8)}</span>
                      </summary>
                      <pre className="pl-pre">{file.body}</pre>
                    </details>
                  ))}
                </div>
              </>
            )}
          </div>
        </Sheet>
      )}

      {lockOpen && (
        <Sheet title="Lockfile integrity check" onClose={() => setLockOpen(false)}>
          <div className="m-scroll">
            <div className="pl-form">
              <p className="pl-notice">
                Checks active skill packs against the lockfile hashes below. Changes nothing on the
                gateway.
              </p>
              <div className="pl-field">
                <label htmlFor="pl-lock-json">Lockfile JSON</label>
                <textarea
                  id="pl-lock-json"
                  value={lockText}
                  onChange={(e) => setLockText(e.target.value)}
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
                      ? 'Integrity verified: active packs match the lockfile.'
                      : 'Mismatch detected.'}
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
              <button
                type="button"
                className="m-pill m-strong"
                disabled={lockLoading || !lockText.trim()}
                onClick={() => void runLockCheck()}
              >
                {lockLoading ? 'Checking…' : 'Verify lockfile'}
              </button>
            </div>
          </div>
        </Sheet>
      )}

      {importOpen && (
        <Sheet title="Import skill pack" onClose={() => setImportOpen(false)}>
          <div className="m-scroll">
            <form className="pl-form" onSubmit={(e) => void submitImport(e)}>
              <p className="pl-notice">
                Owner-gated import from a local git repository at an exact commit. The gateway never
                fetches from the network, never executes skill code, and never auto-activates
                untrusted imports.
              </p>
              <div className="pl-field">
                <label htmlFor="pl-repo-path">Local repository path</label>
                <input
                  id="pl-repo-path"
                  type="text"
                  value={repoPath}
                  onChange={(e) => setRepoPath(e.target.value)}
                  placeholder="my-skills-repo"
                  autoComplete="off"
                />
              </div>
              <div className="pl-field">
                <label htmlFor="pl-commit">Commit SHA (40 or 64 hex chars)</label>
                <input
                  id="pl-commit"
                  type="text"
                  value={commit}
                  onChange={(e) => setCommit(e.target.value)}
                  placeholder="0123456789abcdef..."
                  autoComplete="off"
                />
              </div>
              <div className="pl-field">
                <label htmlFor="pl-folder-path">Skill folder path</label>
                <input
                  id="pl-folder-path"
                  type="text"
                  value={folderPath}
                  onChange={(e) => setFolderPath(e.target.value)}
                  placeholder="skills/my-skill"
                  autoComplete="off"
                />
              </div>
              <div className="pl-field">
                <label htmlFor="pl-expected-sha">Expected content SHA-256 (optional)</label>
                <input
                  id="pl-expected-sha"
                  type="text"
                  value={expectedHash}
                  onChange={(e) => setExpectedHash(e.target.value)}
                  placeholder="Optional 64-char hash pin"
                  autoComplete="off"
                />
              </div>
              <label>
                <input
                  type="checkbox"
                  checked={ownWork}
                  onChange={(e) => setOwnWork(e.target.checked)}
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
