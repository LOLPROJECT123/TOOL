import { useCallback, useEffect, useRef, useState } from 'react';
import {
  buildIntegrityActionPayload,
  canAcceptFile,
  isBlockingStatus,
  parseIntegrityList,
  parseIntegrityRecord,
  shortHash,
  statusBadgeClass,
  statusDescription,
  statusLabel,
  type ModelFileRecord,
  type ModelIntegrityAction,
} from './modelIntegrity';

async function readErrorMessage(res: Response): Promise<string> {
  try {
    const body = await res.json();
    if (body && typeof body.error === 'string' && body.error.trim() !== '') {
      return body.error;
    }
  } catch {
    /* non-JSON error body */
  }
  return `Request failed (HTTP ${res.status}).`;
}

export function ModelIntegrityPanel() {
  const [files, setFiles] = useState<ModelFileRecord[] | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [busyPath, setBusyPath] = useState<string | null>(null);
  const [pinDrafts, setPinDrafts] = useState<Record<string, string>>({});
  const [pinOpen, setPinOpen] = useState<Record<string, boolean>>({});

  const busyRef = useRef(false);
  const mountedRef = useRef(true);
  const loadSeqRef = useRef(0);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const load = useCallback(async () => {
    const seq = ++loadSeqRef.current;
    if (mountedRef.current) {
      setLoading(true);
      setLoadError(null);
    }
    try {
      const res = await fetch('/api/models/integrity');
      if (!res.ok) {
        const msg = await readErrorMessage(res);
        if (!mountedRef.current || seq !== loadSeqRef.current) return;
        setFiles(null);
        setLoadError(msg);
        return;
      }
      const raw: unknown = await res.json().catch(() => null);
      const parsed = parseIntegrityList(raw);
      if (!mountedRef.current || seq !== loadSeqRef.current) return;
      if (!parsed) {
        setFiles(null);
        setLoadError('Model integrity response was malformed and could not be read.');
        return;
      }
      setFiles(parsed.files);
      setLoadError(null);
    } catch (e) {
      if (!mountedRef.current || seq !== loadSeqRef.current) return;
      setFiles(null);
      setLoadError(`Could not reach the gateway: ${String(e)}`);
    } finally {
      if (mountedRef.current && seq === loadSeqRef.current) {
        setLoading(false);
      }
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const runAction = async (rec: ModelFileRecord, action: ModelIntegrityAction, expectedSha256?: string) => {
    if (busyRef.current) return;
    const built = buildIntegrityActionPayload(rec.path, action, expectedSha256);
    if (!built.ok) {
      setActionError(built.error);
      setNotice(null);
      return;
    }

    busyRef.current = true;
    if (mountedRef.current) {
      setBusyPath(rec.path);
      setActionError(null);
      setNotice(null);
    }

    try {
      const res = await fetch('/api/models/integrity', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(built.payload),
      });
      if (!res.ok) {
        const msg = await readErrorMessage(res);
        if (mountedRef.current) {
          setActionError(msg);
        }
      } else {
        const raw: unknown = await res.json().catch(() => null);
        const updated = parseIntegrityRecord(raw);
        if (!mountedRef.current) {
          return;
        }
        if (!updated) {
          setActionError('The gateway returned an unreadable model integrity record.');
        } else if (action === 'accept' && isBlockingStatus(updated.status)) {
          setActionError(updated.detail || 'File was not accepted.');
        } else {
          const doneLabel =
            action === 'verify'
              ? `Re-hashed ${updated.file_name || rec.file_name}.`
              : action === 'expect'
                ? `Pinned expected SHA-256 for ${updated.file_name || rec.file_name}.`
                : `Accepted updated file ${updated.file_name || rec.file_name}.`;
          setNotice(doneLabel);
          if (action === 'expect') {
            setPinOpen((prev) => ({ ...prev, [rec.path]: false }));
            setPinDrafts((prev) => ({ ...prev, [rec.path]: '' }));
          }
        }
      }
    } catch (e) {
      if (mountedRef.current) {
        setActionError(`Could not reach the gateway: ${String(e)}`);
      }
    } finally {
      if (mountedRef.current) {
        await load();
      }
      busyRef.current = false;
      if (mountedRef.current) {
        setBusyPath(null);
      }
    }
  };

  return (
    <div className="card" style={{ marginBottom: 20 }}>
      <div className="card-header">
        <h3 className="card-title">Local Model File Integrity</h3>
        <div className="control-group">
          {files !== null && <span className="badge">{files.length} tracked</span>}
          <button
            className="btn sm"
            onClick={() => void load()}
            disabled={loading || busyPath !== null}
          >
            {loading ? 'Refreshing…' : 'Refresh'}
          </button>
        </div>
      </div>

      <p style={{ margin: '0 0 12px', fontSize: 13, color: 'var(--text-secondary)' }}>
        TOOL hashes local GGUF files on disk and blocks changed, mismatched, non-GGUF, or quarantined
        files from chat calls. There is no cryptographic signature checking, and TOOL does not load
        model weights itself (a separate engine loads them).
      </p>

      {loadError && (
        <p role="alert" style={{ margin: '0 0 10px', fontSize: 13, color: 'var(--danger-text)' }}>
          {loadError}
        </p>
      )}

      {actionError && (
        <p role="alert" style={{ margin: '0 0 10px', fontSize: 13, color: 'var(--danger-text)' }}>
          {actionError}
        </p>
      )}

      {notice && (
        <p style={{ margin: '0 0 10px', fontSize: 13, color: 'var(--text-secondary)' }}>
          {notice}
        </p>
      )}

      {loading && files === null && !loadError && (
        <p style={{ margin: 0, fontSize: 13, color: 'var(--text-muted)' }}>
          Loading tracked model files…
        </p>
      )}

      {!loading && files !== null && files.length === 0 && !loadError && (
        <p style={{ margin: 0, fontSize: 13, color: 'var(--text-muted)' }}>
          No local GGUF files have been hashed yet. Run a discovery scan to populate this list.
        </p>
      )}

      {files !== null && files.length > 0 && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
          {files.map((rec) => {
            const isBusy = busyPath === rec.path;
            const anyBusy = busyPath !== null;
            const blocking = isBlockingStatus(rec.status);
            const showAccept = canAcceptFile(rec.status);
            const isPinOpen = Boolean(pinOpen[rec.path]);
            const draft = pinDrafts[rec.path] ?? '';

            return (
              <div
                key={rec.path}
                style={{
                  padding: '10px 12px',
                  borderRadius: 8,
                  background: 'var(--bg-surface-subtle)',
                  border: '1px solid var(--border)',
                }}
              >
                <div
                  className="control-group"
                  style={{ justifyContent: 'space-between', alignItems: 'flex-start', marginBottom: 4 }}
                >
                  <div style={{ minWidth: 0 }}>
                    <div style={{ fontSize: 13.5, fontWeight: 600, overflowWrap: 'anywhere' }}>
                      {rec.file_name || rec.path}
                    </div>
                    <div
                      className="mono"
                      style={{ fontSize: 11.5, color: 'var(--text-muted)', overflowWrap: 'anywhere' }}
                    >
                      {rec.path}
                    </div>
                  </div>
                  <span className={`badge ${statusBadgeClass(rec.status)}`} title={statusDescription(rec.status)}>
                    {statusLabel(rec.status)}
                  </span>
                </div>

                <div
                  className="control-group"
                  style={{ gap: 12, fontSize: 12, color: 'var(--text-secondary)', marginBottom: 6 }}
                >
                  <span className="mono" title={rec.sha256}>
                    Current SHA-256: {shortHash(rec.sha256)}
                  </span>
                  {rec.expected_sha256 && (
                    <span className="mono" title={rec.expected_sha256}>
                      Expected SHA-256: {shortHash(rec.expected_sha256)}
                    </span>
                  )}
                </div>

                <p
                  style={{
                    margin: '0 0 8px',
                    fontSize: 12.5,
                    color: blocking ? 'var(--danger-text)' : 'var(--text-secondary)',
                  }}
                >
                  {rec.detail || statusDescription(rec.status)}
                </p>

                <div className="control-group" style={{ flexWrap: 'wrap', gap: 8 }}>
                  <button
                    className="btn sm"
                    disabled={anyBusy}
                    onClick={() => void runAction(rec, 'verify')}
                  >
                    {isBusy ? 'Working…' : 'Verify now'}
                  </button>

                  <button
                    className="btn sm"
                    disabled={anyBusy}
                    onClick={() => {
                      setActionError(null);
                      setPinOpen((prev) => ({ ...prev, [rec.path]: !prev[rec.path] }));
                    }}
                  >
                    Pin SHA-256
                  </button>

                  {showAccept && (
                    <button
                      className="btn sm"
                      disabled={anyBusy}
                      onClick={() => void runAction(rec, 'accept')}
                    >
                      Accept updated file
                    </button>
                  )}
                </div>

                {showAccept && (
                  <p style={{ margin: '6px 0 0', fontSize: 11.5, color: 'var(--text-muted)' }}>
                    Accepting re-scans the file first; malformed or flagged GGUFs remain quarantined.
                  </p>
                )}

                {isPinOpen && (
                  <div className="input-row" style={{ marginTop: 8 }}>
                    <input
                      className="text-input mono"
                      value={draft}
                      onChange={(e) => setPinDrafts((prev) => ({ ...prev, [rec.path]: e.target.value }))}
                      placeholder="64-character hex SHA-256…"
                      aria-label={`Expected SHA-256 for ${rec.file_name || rec.path}`}
                      disabled={anyBusy}
                    />
                    <button
                      className="btn sm primary"
                      disabled={anyBusy}
                      onClick={() => void runAction(rec, 'expect', draft)}
                    >
                      Save pin
                    </button>
                  </div>
                )}
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}
