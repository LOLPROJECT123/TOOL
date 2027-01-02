import { useEffect, useRef, useState } from 'react';
import {
  buildAsOfUrl,
  buildContradictionsUrl,
  buildExportUrl,
  buildSearchUrl,
  buildSupersedePayload,
  DEFAULT_QUERY_LIMIT,
  fetchAsOf,
  fetchContradictions,
  fetchExport,
  fetchSearch,
  MAX_QUERY_LIMIT,
  parseAsOfInput,
  postImport,
  postSupersede,
  scopeLabel,
  validateImportJson,
  type AsOfResponse,
  type ContradictionsResponse,
  type ExportResponse,
  type MemoryItemDto,
  type MemoryProvenance,
  type ScopeKind,
  type SearchResponse,
  type SupersedeResponse,
} from './memoryLedger';

type LedgerTab = 'search' | 'contradictions' | 'as-of' | 'supersede' | 'export-import';

function parseLimitInput(raw: string): number | null {
  const trimmed = raw.trim();
  if (!trimmed) return DEFAULT_QUERY_LIMIT;
  if (!/^\d+$/.test(trimmed)) return null;
  const n = Number(trimmed);
  if (!Number.isInteger(n) || n < 1 || n > MAX_QUERY_LIMIT) return null;
  return n;
}

function ItemMeta({ item }: { item: MemoryItemDto }) {
  const shaPrefix = item.content_sha256 ? item.content_sha256.slice(0, 12) : 'none';
  return (
    <div style={{ fontSize: 12, opacity: 0.85, display: 'flex', gap: 8, flexWrap: 'wrap' }}>
      <span>id: {item.id}</span>
      <span>provenance: {item.provenance}</span>
      <span>sha256: {shaPrefix}</span>
      <span>scope: {scopeLabel(item.scope)}</span>
      <span>created: {item.created_at}</span>
      {item.superseded_by && (
        <span style={{ color: 'var(--warning, #b54708)' }}>
          superseded by {item.superseded_by}
        </span>
      )}
    </div>
  );
}

export function MemoryLedgerSection({ activeSessionId }: { activeSessionId: string | null }) {
  const [tab, setTab] = useState<LedgerTab>('contradictions');
  const [scopeKind, setScopeKind] = useState<ScopeKind>('global');
  const [scopeId, setScopeId] = useState(activeSessionId ?? '');
  const mountedRef = useRef(true);
  const searchSeqRef = useRef(0);
  const contradictionsSeqRef = useRef(0);
  const asOfSeqRef = useRef(0);
  const supersedeSeqRef = useRef(0);
  const exportSeqRef = useRef(0);
  const importSeqRef = useRef(0);
  const searchAbortRef = useRef<AbortController | null>(null);
  const contradictionsAbortRef = useRef<AbortController | null>(null);
  const asOfAbortRef = useRef<AbortController | null>(null);
  const exportAbortRef = useRef<AbortController | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      searchAbortRef.current?.abort();
      contradictionsAbortRef.current?.abort();
      asOfAbortRef.current?.abort();
      exportAbortRef.current?.abort();
    };
  }, []);

  // Search (FTS5) state
  const [searchQuery, setSearchQuery] = useState('');
  const [searchIncludeGlobal, setSearchIncludeGlobal] = useState(false);
  const [searchLimit, setSearchLimit] = useState(String(DEFAULT_QUERY_LIMIT));
  const [searchBusy, setSearchBusy] = useState(false);
  const [searchError, setSearchError] = useState('');
  const [searchData, setSearchData] = useState<SearchResponse | null>(null);

  // Contradictions state
  const [contradictionsLimit, setContradictionsLimit] = useState(String(DEFAULT_QUERY_LIMIT));
  const [contradictionsCategory, setContradictionsCategory] = useState('');
  const [contradictionsBusy, setContradictionsBusy] = useState(false);
  const [contradictionsError, setContradictionsError] = useState('');
  const [contradictionsData, setContradictionsData] = useState<ContradictionsResponse | null>(null);

  // As-of state
  const [asOfQuery, setAsOfQuery] = useState('');
  const [asOfWhen, setAsOfWhen] = useState('');
  const [asOfLimit, setAsOfLimit] = useState(String(DEFAULT_QUERY_LIMIT));
  const [asOfBusy, setAsOfBusy] = useState(false);
  const [asOfError, setAsOfError] = useState('');
  const [asOfData, setAsOfData] = useState<AsOfResponse | null>(null);

  // Supersede state
  const [oldId, setOldId] = useState('');
  const [supTitle, setSupTitle] = useState('');
  const [supCategory, setSupCategory] = useState('note');
  const [supProvenance, setSupProvenance] = useState<MemoryProvenance>('asserted');
  const [supContent, setSupContent] = useState('');
  const [supBusy, setSupBusy] = useState(false);
  const [supError, setSupError] = useState('');
  const [supResult, setSupResult] = useState<SupersedeResponse | null>(null);

  // Export / Import state
  const [includeSuperseded, setIncludeSuperseded] = useState(false);
  const [exportBusy, setExportBusy] = useState(false);
  const [exportError, setExportError] = useState('');
  const [exportNotice, setExportNotice] = useState('');
  const [exportData, setExportData] = useState<ExportResponse | null>(null);
  const [importText, setImportText] = useState('');
  const [importBusy, setImportBusy] = useState(false);
  const [importError, setImportError] = useState('');
  const [importNotice, setImportNotice] = useState('');

  const resetReadsForScopeChange = () => {
    searchAbortRef.current?.abort();
    searchAbortRef.current = null;
    searchSeqRef.current += 1;
    setSearchBusy(false);
    setSearchData(null);
    setSearchError('');

    contradictionsAbortRef.current?.abort();
    contradictionsAbortRef.current = null;
    contradictionsSeqRef.current += 1;
    setContradictionsBusy(false);
    setContradictionsData(null);
    setContradictionsError('');

    asOfAbortRef.current?.abort();
    asOfAbortRef.current = null;
    asOfSeqRef.current += 1;
    setAsOfBusy(false);
    setAsOfData(null);
    setAsOfError('');

    exportAbortRef.current?.abort();
    exportAbortRef.current = null;
    exportSeqRef.current += 1;
    setExportBusy(false);
    setExportData(null);
    setExportError('');
    setExportNotice('');
  };

  const handleScopeKindChange = (nextKind: ScopeKind) => {
    if (nextKind === scopeKind) return;
    resetReadsForScopeChange();
    setScopeKind(nextKind);
  };

  const handleScopeIdChange = (nextId: string) => {
    if (nextId === scopeId) return;
    resetReadsForScopeChange();
    setScopeId(nextId);
  };

  const handleSearch = async () => {
    const limit = parseLimitInput(searchLimit);
    if (limit === null) {
      setSearchError(`Limit must be an integer between 1 and ${MAX_QUERY_LIMIT}.`);
      setSearchData(null);
      return;
    }
    const urlRes = buildSearchUrl(
      scopeKind,
      scopeKind === 'global' ? undefined : scopeId,
      searchQuery,
      limit,
      searchIncludeGlobal,
    );
    if (!urlRes.ok) {
      setSearchError(urlRes.error);
      setSearchData(null);
      return;
    }
    searchAbortRef.current?.abort();
    const controller = new AbortController();
    searchAbortRef.current = controller;
    const seq = ++searchSeqRef.current;
    setSearchBusy(true);
    setSearchError('');
    setSearchData(null);
    try {
      const res = await fetchSearch(urlRes.value, controller.signal);
      if (!mountedRef.current || seq !== searchSeqRef.current) return;
      if (!res.ok) {
        setSearchError(res.error);
      } else {
        setSearchData(res.value);
      }
    } finally {
      if (mountedRef.current && seq === searchSeqRef.current) {
        searchAbortRef.current = null;
        setSearchBusy(false);
      }
    }
  };

  const handleLoadContradictions = async () => {
    const limit = parseLimitInput(contradictionsLimit);
    if (limit === null) {
      setContradictionsError(`Limit must be an integer between 1 and ${MAX_QUERY_LIMIT}.`);
      setContradictionsData(null);
      return;
    }
    const urlRes = buildContradictionsUrl(
      scopeKind,
      scopeKind === 'global' ? undefined : scopeId,
      limit,
      contradictionsCategory || undefined,
    );
    if (!urlRes.ok) {
      setContradictionsError(urlRes.error);
      setContradictionsData(null);
      return;
    }
    contradictionsAbortRef.current?.abort();
    const controller = new AbortController();
    contradictionsAbortRef.current = controller;
    const seq = ++contradictionsSeqRef.current;
    setContradictionsBusy(true);
    setContradictionsError('');
    setContradictionsData(null);
    try {
      const res = await fetchContradictions(urlRes.value, controller.signal);
      if (!mountedRef.current || seq !== contradictionsSeqRef.current) return;
      if (!res.ok) {
        setContradictionsError(res.error);
      } else {
        setContradictionsData(res.value);
      }
    } finally {
      if (mountedRef.current && seq === contradictionsSeqRef.current) {
        contradictionsAbortRef.current = null;
        setContradictionsBusy(false);
      }
    }
  };

  const handleAsOfRecall = async () => {
    const asOfUnix = parseAsOfInput(asOfWhen);
    if (asOfUnix === null) {
      setAsOfError('Enter a valid positive Unix timestamp (seconds) or date/time.');
      setAsOfData(null);
      return;
    }
    const limit = parseLimitInput(asOfLimit);
    if (limit === null) {
      setAsOfError(`Limit must be an integer between 1 and ${MAX_QUERY_LIMIT}.`);
      setAsOfData(null);
      return;
    }
    const urlRes = buildAsOfUrl(
      scopeKind,
      scopeKind === 'global' ? undefined : scopeId,
      asOfQuery,
      asOfUnix,
      limit,
    );
    if (!urlRes.ok) {
      setAsOfError(urlRes.error);
      setAsOfData(null);
      return;
    }
    asOfAbortRef.current?.abort();
    const controller = new AbortController();
    asOfAbortRef.current = controller;
    const seq = ++asOfSeqRef.current;
    setAsOfBusy(true);
    setAsOfError('');
    setAsOfData(null);
    try {
      const res = await fetchAsOf(urlRes.value, controller.signal);
      if (!mountedRef.current || seq !== asOfSeqRef.current) return;
      if (!res.ok) {
        setAsOfError(res.error);
      } else {
        setAsOfData(res.value);
      }
    } finally {
      if (mountedRef.current && seq === asOfSeqRef.current) {
        asOfAbortRef.current = null;
        setAsOfBusy(false);
      }
    }
  };

  const handleSupersede = async () => {
    const payloadRes = buildSupersedePayload({
      scopeKind,
      scopeId: scopeKind === 'global' ? undefined : scopeId,
      oldId,
      title: supTitle,
      category: supCategory,
      content: supContent,
      provenance: supProvenance,
    });
    if (!payloadRes.ok) {
      setSupError(payloadRes.error);
      setSupResult(null);
      return;
    }
    const seq = ++supersedeSeqRef.current;
    setSupBusy(true);
    setSupError('');
    setSupResult(null);
    try {
      const res = await postSupersede(payloadRes.payload);
      if (!mountedRef.current || seq !== supersedeSeqRef.current) return;
      if (!res.ok) {
        setSupError(res.error);
      } else {
        setSupResult(res.value);
      }
    } finally {
      if (mountedRef.current && seq === supersedeSeqRef.current) {
        setSupBusy(false);
      }
    }
  };

  const handleExport = async () => {
    const urlRes = buildExportUrl(
      scopeKind,
      scopeKind === 'global' ? undefined : scopeId,
      includeSuperseded,
    );
    if (!urlRes.ok) {
      setExportError(urlRes.error);
      setExportData(null);
      return;
    }
    exportAbortRef.current?.abort();
    const controller = new AbortController();
    exportAbortRef.current = controller;
    const seq = ++exportSeqRef.current;
    setExportBusy(true);
    setExportError('');
    setExportNotice('');
    setExportData(null);
    try {
      const res = await fetchExport(urlRes.value, controller.signal);
      if (!mountedRef.current || seq !== exportSeqRef.current) return;
      if (!res.ok) {
        setExportError(res.error);
      } else {
        setExportData(res.value);
        setExportNotice(`Exported ${res.value.count} item(s).`);
      }
    } finally {
      if (mountedRef.current && seq === exportSeqRef.current) {
        exportAbortRef.current = null;
        setExportBusy(false);
      }
    }
  };

  const handleCopyExport = async () => {
    if (!exportData) return;
    try {
      await navigator.clipboard.writeText(JSON.stringify(exportData, null, 2));
      setExportNotice('Copied export JSON to clipboard.');
    } catch {
      setExportError('Could not copy to clipboard.');
    }
  };

  const handleDownloadExport = () => {
    if (!exportData) return;
    const blob = new Blob([JSON.stringify(exportData, null, 2)], { type: 'application/json' });
    const url = URL.createObjectURL(blob);
    try {
      const a = document.createElement('a');
      a.href = url;
      const suffix = exportData.scope.kind === 'global' ? 'global' : `${exportData.scope.kind}-${exportData.scope.id}`;
      const safeSuffix = suffix.replace(/[^A-Za-z0-9_.-]/g, '_');
      a.download = `memory-export-${safeSuffix}.json`;
      a.click();
    } finally {
      URL.revokeObjectURL(url);
    }
  };

  const handleImport = async () => {
    const validated = validateImportJson(
      importText,
      scopeKind,
      scopeKind === 'global' ? undefined : scopeId,
    );
    if (!validated.ok) {
      setImportError(validated.error);
      setImportNotice('');
      return;
    }
    const seq = ++importSeqRef.current;
    setImportBusy(true);
    setImportError('');
    setImportNotice('');
    try {
      const res = await postImport(validated.payload);
      if (!mountedRef.current || seq !== importSeqRef.current) return;
      if (!res.ok) {
        setImportError(res.error);
      } else {
        setImportNotice(`Imported ${res.value.imported} item(s) into ${scopeLabel(res.value.scope)}.`);
      }
    } finally {
      if (mountedRef.current && seq === importSeqRef.current) {
        setImportBusy(false);
      }
    }
  };

  return (
    <details style={{ borderTop: '1px solid var(--border)', marginTop: 12, paddingTop: 10 }}>
      <summary style={{ cursor: 'pointer', fontWeight: 600 }}>
        Memory Ledger (contradictions, as-of recall, supersede, export/import)
      </summary>

      <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', alignItems: 'center', margin: '10px 0' }}>
        <label style={{ display: 'flex', gap: 6, alignItems: 'center' }}>
          Scope
          <select
            value={scopeKind}
            onChange={(e) => handleScopeKindChange(e.target.value as ScopeKind)}
          >
            <option value="global">global</option>
            <option value="bot">bot</option>
            <option value="session">session</option>
          </select>
        </label>
        {scopeKind !== 'global' && (
          <input
            placeholder={`${scopeKind} scope ID`}
            value={scopeId}
            onChange={(e) => handleScopeIdChange(e.target.value)}
            style={{ minWidth: 200 }}
          />
        )}
      </div>

      <div className="control-group" role="tablist" aria-label="Memory ledger tools" style={{ marginBottom: 10 }}>
        <button
          type="button"
          className="btn sm"
          role="tab"
          aria-selected={tab === 'search'}
          onClick={() => setTab('search')}
        >
          Search (FTS5)
        </button>
        <button
          type="button"
          className="btn sm"
          role="tab"
          aria-selected={tab === 'contradictions'}
          onClick={() => setTab('contradictions')}
        >
          Contradictions
        </button>
        <button
          type="button"
          className="btn sm"
          role="tab"
          aria-selected={tab === 'as-of'}
          onClick={() => setTab('as-of')}
        >
          As-of Recall
        </button>
        <button
          type="button"
          className="btn sm"
          role="tab"
          aria-selected={tab === 'supersede'}
          onClick={() => setTab('supersede')}
        >
          Supersede
        </button>
        <button
          type="button"
          className="btn sm"
          role="tab"
          aria-selected={tab === 'export-import'}
          onClick={() => setTab('export-import')}
        >
          Export / Import
        </button>
      </div>

      {tab === 'search' && (
        <div role="tabpanel">
          <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', alignItems: 'center', marginBottom: 8 }}>
            <input
              placeholder="Search query"
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && !searchBusy) {
                  void handleSearch();
                }
              }}
              style={{ minWidth: 220 }}
            />
            <label style={{ display: 'flex', gap: 6, alignItems: 'center' }}>
              <input
                type="checkbox"
                checked={searchIncludeGlobal}
                onChange={(e) => setSearchIncludeGlobal(e.target.checked)}
              />
              include global
            </label>
            <label style={{ display: 'flex', gap: 4, alignItems: 'center' }}>
              Limit (1-{MAX_QUERY_LIMIT})
              <input
                type="number"
                min={1}
                max={MAX_QUERY_LIMIT}
                value={searchLimit}
                onChange={(e) => setSearchLimit(e.target.value)}
                style={{ width: 64 }}
              />
            </label>
            <button
              type="button"
              className="btn sm"
              disabled={searchBusy}
              onClick={() => void handleSearch()}
            >
              {searchBusy ? 'Searching...' : 'Search'}
            </button>
          </div>
          {searchError && (
            <div role="alert" style={{ color: 'var(--danger, #b42318)', marginBottom: 6 }}>
              {searchError}
            </div>
          )}
          {!searchError && searchData && searchData.items.length === 0 && (
            <p>
              No matching memories found in {scopeLabel(searchData.scope)}
              {searchData.include_global && searchData.scope.kind !== 'global' ? ' (including global)' : ''}.
            </p>
          )}
          {searchData && searchData.items.length > 0 && (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
              {searchData.items.map((entry) => (
                <div key={entry.item.id} style={{ border: '1px solid var(--border)', padding: 8 }}>
                  <div style={{ display: 'flex', justifyContent: 'space-between', gap: 8 }}>
                    <strong>{entry.item.title || entry.item.category}</strong>
                    <span style={{ fontSize: 12, opacity: 0.8 }}>score: {entry.score.toFixed(3)}</span>
                  </div>
                  <div style={{ whiteSpace: 'pre-wrap', margin: '4px 0' }}>{entry.snippet || entry.item.content}</div>
                  <ItemMeta item={entry.item} />
                </div>
              ))}
            </div>
          )}
        </div>
      )}

      {tab === 'contradictions' && (
        <div role="tabpanel">
          <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', alignItems: 'center', marginBottom: 8 }}>
            <input
              placeholder="Category filter (optional)"
              value={contradictionsCategory}
              onChange={(e) => setContradictionsCategory(e.target.value)}
            />
            <label style={{ display: 'flex', gap: 4, alignItems: 'center' }}>
              Limit (1-{MAX_QUERY_LIMIT})
              <input
                type="number"
                min={1}
                max={MAX_QUERY_LIMIT}
                value={contradictionsLimit}
                onChange={(e) => setContradictionsLimit(e.target.value)}
                style={{ width: 64 }}
              />
            </label>
            <button
              type="button"
              className="btn sm"
              disabled={contradictionsBusy}
              onClick={() => void handleLoadContradictions()}
            >
              {contradictionsBusy ? 'Loading...' : 'Check contradictions'}
            </button>
          </div>
          {contradictionsError && (
            <div role="alert" style={{ color: 'var(--danger, #b42318)', marginBottom: 6 }}>
              {contradictionsError}
            </div>
          )}
          {!contradictionsError && contradictionsData && contradictionsData.contradictions.length === 0 && (
            <p>No contradictions found in {scopeLabel(contradictionsData.scope)}.</p>
          )}
          {contradictionsData && contradictionsData.contradictions.length > 0 && (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
              {contradictionsData.contradictions.map((pair, idx) => (
                <div key={`${pair.title}-${pair.first.id}-${pair.second.id}-${idx}`} style={{ border: '1px solid var(--border)', padding: 8 }}>
                  <strong>{pair.title}</strong>
                  <div style={{ marginTop: 6 }}>
                    <div style={{ whiteSpace: 'pre-wrap' }}>{pair.first.content}</div>
                    <ItemMeta item={pair.first} />
                  </div>
                  <div style={{ marginTop: 6, borderTop: '1px solid var(--border)', paddingTop: 6 }}>
                    <div style={{ whiteSpace: 'pre-wrap' }}>{pair.second.content}</div>
                    <ItemMeta item={pair.second} />
                  </div>
                </div>
              ))}
            </div>
          )}
        </div>
      )}

      {tab === 'as-of' && (
        <div role="tabpanel">
          <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', alignItems: 'center', marginBottom: 8 }}>
            <input
              placeholder="Recall query"
              value={asOfQuery}
              onChange={(e) => setAsOfQuery(e.target.value)}
              style={{ minWidth: 180 }}
            />
            <input
              placeholder="Unix seconds or ISO date-time"
              value={asOfWhen}
              onChange={(e) => setAsOfWhen(e.target.value)}
              style={{ minWidth: 200 }}
            />
            <input
              type="datetime-local"
              aria-label="Pick as-of date and time"
              onChange={(e) => {
                if (e.target.value) setAsOfWhen(e.target.value);
              }}
            />
            <label style={{ display: 'flex', gap: 4, alignItems: 'center' }}>
              Limit (1-{MAX_QUERY_LIMIT})
              <input
                type="number"
                min={1}
                max={MAX_QUERY_LIMIT}
                value={asOfLimit}
                onChange={(e) => setAsOfLimit(e.target.value)}
                style={{ width: 64 }}
              />
            </label>
            <button
              type="button"
              className="btn sm"
              disabled={asOfBusy}
              onClick={() => void handleAsOfRecall()}
            >
              {asOfBusy ? 'Loading...' : 'Recall as of'}
            </button>
          </div>
          {asOfError && (
            <div role="alert" style={{ color: 'var(--danger, #b42318)', marginBottom: 6 }}>
              {asOfError}
            </div>
          )}
          {!asOfError && asOfData && asOfData.results.length === 0 && (
            <p>No matching memories found in {scopeLabel(asOfData.scope)} at {asOfData.as_of_unix}.</p>
          )}
          {asOfData && asOfData.results.length > 0 && (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
              {asOfData.results.map((entry) => (
                <div key={entry.item.id} style={{ border: '1px solid var(--border)', padding: 8 }}>
                  <div style={{ display: 'flex', justifyContent: 'space-between', gap: 8 }}>
                    <strong>{entry.item.title || entry.item.category}</strong>
                    <span style={{ fontSize: 12, opacity: 0.8 }}>score: {entry.score.toFixed(3)}</span>
                  </div>
                  <div style={{ whiteSpace: 'pre-wrap', margin: '4px 0' }}>{entry.snippet || entry.item.content}</div>
                  <ItemMeta item={entry.item} />
                </div>
              ))}
            </div>
          )}
        </div>
      )}

      {tab === 'supersede' && (
        <div role="tabpanel" style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
          <input
            placeholder="Existing memory ID (old_id)"
            value={oldId}
            onChange={(e) => setOldId(e.target.value)}
          />
          <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
            <input
              placeholder="Title (optional)"
              value={supTitle}
              onChange={(e) => setSupTitle(e.target.value)}
            />
            <input
              placeholder="Category"
              value={supCategory}
              onChange={(e) => setSupCategory(e.target.value)}
            />
            <label style={{ display: 'flex', gap: 6, alignItems: 'center' }}>
              Provenance
              <select
                value={supProvenance}
                onChange={(e) => setSupProvenance(e.target.value as MemoryProvenance)}
              >
                <option value="asserted">asserted</option>
                <option value="inferred">inferred</option>
              </select>
            </label>
          </div>
          <textarea
            placeholder="Replacement content"
            rows={3}
            value={supContent}
            onChange={(e) => setSupContent(e.target.value)}
          />
          <div className="control-group">
            <button
              type="button"
              className="btn sm"
              disabled={supBusy}
              onClick={() => void handleSupersede()}
            >
              {supBusy ? 'Superseding...' : 'Supersede memory'}
            </button>
          </div>
          {supError && (
            <div role="alert" style={{ color: 'var(--danger, #b42318)' }}>
              {supError}
            </div>
          )}
          {supResult && (
            <div role="status" style={{ border: '1px solid var(--border)', padding: 8 }}>
              <div>Created memory <strong>{supResult.id}</strong> replacing {supResult.old_id}.</div>
              <div style={{ fontSize: 12, opacity: 0.85 }}>content_sha256: {supResult.content_sha256}</div>
            </div>
          )}
        </div>
      )}

      {tab === 'export-import' && (
        <div role="tabpanel" style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
          <div>
            <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', alignItems: 'center', marginBottom: 6 }}>
              <label style={{ display: 'flex', gap: 6, alignItems: 'center' }}>
                <input
                  type="checkbox"
                  checked={includeSuperseded}
                  onChange={(e) => setIncludeSuperseded(e.target.checked)}
                />
                Include superseded items
              </label>
              <button
                type="button"
                className="btn sm"
                disabled={exportBusy}
                onClick={() => void handleExport()}
              >
                {exportBusy ? 'Exporting...' : 'Export scope'}
              </button>
              {exportData && (
                <>
                  <button type="button" className="btn sm" onClick={() => void handleCopyExport()}>
                    Copy JSON
                  </button>
                  <button type="button" className="btn sm" onClick={handleDownloadExport}>
                    Download JSON
                  </button>
                </>
              )}
            </div>
            {exportError && (
              <div role="alert" style={{ color: 'var(--danger, #b42318)' }}>
                {exportError}
              </div>
            )}
            {exportNotice && <div role="status">{exportNotice}</div>}
            {exportData && (
              <pre style={{ maxHeight: 220, overflow: 'auto', fontSize: 12, border: '1px solid var(--border)', padding: 8 }}>
                {JSON.stringify(exportData, null, 2)}
              </pre>
            )}
          </div>

          <div style={{ borderTop: '1px solid var(--border)', paddingTop: 8 }}>
            <div style={{ fontSize: 12, color: 'var(--warning, #b54708)', marginBottom: 6 }}>
              Superseded/retired items cannot be imported as active memories. Export with &ldquo;Include superseded items&rdquo; unchecked to produce an importable bundle.
            </div>
            <textarea
              placeholder='Paste JSON export bundle ({"items": [...]}) or array ([...])'
              rows={5}
              value={importText}
              onChange={(e) => setImportText(e.target.value)}
              style={{ width: '100%' }}
            />
            <div className="control-group" style={{ marginTop: 6 }}>
              <button
                type="button"
                className="btn sm"
                disabled={importBusy || !importText.trim()}
                onClick={() => void handleImport()}
              >
                {importBusy ? 'Importing...' : 'Validate & import'}
              </button>
            </div>
            {importError && (
              <div role="alert" style={{ color: 'var(--danger, #b42318)', marginTop: 6 }}>
                {importError}
              </div>
            )}
            {importNotice && (
              <div role="status" style={{ marginTop: 6 }}>
                {importNotice}
              </div>
            )}
          </div>
        </div>
      )}
    </details>
  );
}
