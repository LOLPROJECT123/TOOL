import { useCallback, useEffect, useRef, useState } from 'react';
import {
  buildIntegrityActionPayload,
  canAcceptFile,
  isBlockingStatus,
  onDiskHash,
  parseIntegrityList,
  parseIntegrityRecord,
  recordDetail,
  shortHash,
  statusBadgeClass,
  statusDescription,
  statusLabel,
  when,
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
  // What the gateway says about its own checks.
  const [gatewayNote, setGatewayNote] = useState<string | null>(null);
  // The record the owner is asked about before accepting it, as it was shown.
  const [asking, setAsking] = useState('');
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
      setGatewayNote(parsed.note);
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

    const name = rec.file_name || rec.path;
    // The request may have been carried out although no answer says so.
    const unconfirmed = `Could not confirm whether ${name} was ${
      action === 'accept' ? 'accepted' : action === 'expect' ? 'pinned' : 'hashed again'
    }. Check what is shown below, or press Refresh.`;
    busyRef.current = true;
    setAsking('');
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
        const msg = res.status >= 500 ? unconfirmed : await readErrorMessage(res);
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
          setActionError(unconfirmed);
        } else {
          const blocked = isBlockingStatus(updated.status);
          const done =
            action === 'verify'
              ? `Hashed ${name} again.`
              : action === 'expect'
                ? `You pinned a SHA-256 for ${name}.`
                : blocked
                  ? `${name} was not accepted.`
                  : `Accepted ${name}.`;
          const now = `${done} It is now: ${statusLabel(updated.status)}.`;
          if (blocked) setActionError(now);
          else setNotice(now);
          if (action === 'expect') {
            setPinOpen((prev) => ({ ...prev, [rec.path]: false }));
            setPinDrafts((prev) => ({ ...prev, [rec.path]: '' }));
          }
        }
      }
    } catch {
      if (mountedRef.current) {
        setActionError(unconfirmed);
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
        TOOL records a SHA-256 for the GGUF files it finds. Chat requests that name a file marked
        changed, mismatched, not GGUF or quarantined are refused. A request compares only the size and
        modified time of the file; the whole file is hashed again by a rescan or Verify now. There is no
        signature check, and TOOL does not load model weights itself: a separate engine does, and it
        may load files TOOL never saw.
      </p>
      {gatewayNote && (
        <p style={{ margin: '0 0 12px', fontSize: 13, color: 'var(--text-secondary)' }}>From the gateway: {gatewayNote}</p>
      )}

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
            const recorded = shortHash(rec.sha256);
            const onDisk = onDiskHash(rec) ?? 'not known';
            // A record that has changed since it was shown is asked about anew.
            const shown = JSON.stringify([rec.path, rec.status, rec.sha256, rec.detail]);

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
                    Recorded SHA-256: {recorded}
                  </span>
                  {rec.status === 'changed' && <span className="mono">On disk at the last check: {onDisk}</span>}
                  {rec.expected_sha256 && (
                    <span className="mono" title={rec.expected_sha256}>
                      Expected SHA-256: {shortHash(rec.expected_sha256)}
                    </span>
                  )}
                  <span>First recorded: {when(rec.first_seen)}</span>
                  <span>Checked: {when(rec.last_checked)}</span>
                </div>

                <p
                  style={{
                    margin: '0 0 8px',
                    fontSize: 12.5,
                    color: blocking ? 'var(--danger-text)' : 'var(--text-secondary)',
                  }}
                >
                  {recordDetail(rec)}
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
                      onClick={() => setAsking(shown)}
                    >
                      Accept updated file
                    </button>
                  )}
                </div>

                {showAccept && asking === shown && (
                  <div role="group" aria-label={`Accept ${rec.file_name || rec.path}`} style={{ marginTop: 8, fontSize: 12.5 }}>
                    <p style={{ margin: '0 0 6px' }}>
                      Accept this file? Recorded SHA-256: {recorded}. On disk at the last check: {onDisk}. The
                      gateway accepts the file as it is on disk when it reads it, which may be different again.
                    </p>
                    <div className="control-group" style={{ gap: 8 }}>
                      <button className="btn sm primary" disabled={anyBusy} onClick={() => void runAction(rec, 'accept')}>
                        Accept this file
                      </button>
                      <button className="btn sm" disabled={anyBusy} onClick={() => setAsking('')}>
                        Cancel
                      </button>
                    </div>
                  </div>
                )}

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
