import { useEffect, useRef, useState } from 'react';
import {
  buildConfirmPayload,
  buildProposePayload,
  DEFAULT_CONFIRM_WINDOW_SECS,
  diffSettings,
  extractApiError,
  formatRemainingWindow,
  getPhoneAccessDisclosure,
  INTERFACE_KIND_LABEL,
  MAX_CONFIRM_WINDOW_SECS,
  MIN_CONFIRM_WINDOW_SECS,
  parseConfirmResponse,
  parsePhoneNetworksResponse,
  parsePhoneSettingsResponse,
  parseProposeResponse,
  parseRollbackResponse,
  ROLLBACK_REASON_LABEL,
  sha256Prefix,
  type NetworkInterfaceInfo,
  type PhoneNetworksResponse,
  type PhoneSettingsResponse,
  type ProposeFormState,
} from './phoneAccessLogic';

const INITIAL_FORM: ProposeFormState = {
  enabled: false,
  interfaceName: '',
  bindAddress: '',
  prefix: '32',
  port: '8443',
  windowSecs: String(DEFAULT_CONFIRM_WINDOW_SECS),
};

export function PhoneAccessCard() {
  const [networks, setNetworks] = useState<PhoneNetworksResponse | null>(null);
  const [networksError, setNetworksError] = useState<string | null>(null);
  const [settings, setSettings] = useState<PhoneSettingsResponse | null>(null);
  const [settingsError, setSettingsError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);

  const [form, setForm] = useState<ProposeFormState>(INITIAL_FORM);
  const [actionBusy, setActionBusy] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);
  const [actionStatus, setActionStatus] = useState<string | null>(null);
  const [activeToken, setActiveToken] = useState<{ changeId: string; token: string } | null>(null);
  const [manualToken, setManualToken] = useState('');
  const [nowUnix, setNowUnix] = useState(() => Math.floor(Date.now() / 1000));

  const networksSeqRef = useRef(0);
  const settingsSeqRef = useRef(0);
  const actionSeqRef = useRef(0);
  const mountedRef = useRef(true);
  const prevPendingIdRef = useRef<string | null>(null);
  const networksAbortRef = useRef<AbortController | null>(null);
  const settingsAbortRef = useRef<AbortController | null>(null);
  const actionAbortRef = useRef<AbortController | null>(null);

  const loadNetworks = async () => {
    const seq = ++networksSeqRef.current;
    networksAbortRef.current?.abort();
    const controller = new AbortController();
    networksAbortRef.current = controller;
    setNetworksError(null);
    try {
      const res = await fetch('/api/phone-access/networks', {
        cache: 'no-store',
        signal: controller.signal,
      });
      if (seq !== networksSeqRef.current || !mountedRef.current) return;
      const body: unknown = await res.json().catch(() => null);
      if (seq !== networksSeqRef.current || !mountedRef.current) return;
      if (!res.ok) {
        setNetworks(null);
        setNetworksError(extractApiError(body, res.status));
        return;
      }
      const parsed = parsePhoneNetworksResponse(body);
      if (!parsed) {
        setNetworks(null);
        setNetworksError('Network interface list returned an unexpected response.');
        return;
      }
      setNetworks(parsed);
    } catch (err) {
      if (controller.signal.aborted || seq !== networksSeqRef.current || !mountedRef.current) return;
      setNetworks(null);
      setNetworksError(`Could not load network interfaces: ${String(err)}`);
    }
  };

  const loadSettings = async () => {
    const seq = ++settingsSeqRef.current;
    settingsAbortRef.current?.abort();
    const controller = new AbortController();
    settingsAbortRef.current = controller;
    setSettingsError(null);
    try {
      const res = await fetch('/api/phone-access/settings', {
        cache: 'no-store',
        signal: controller.signal,
      });
      if (seq !== settingsSeqRef.current || !mountedRef.current) return;
      const body: unknown = await res.json().catch(() => null);
      if (seq !== settingsSeqRef.current || !mountedRef.current) return;
      if (!res.ok) {
        setSettings(null);
        setSettingsError(extractApiError(body, res.status));
        return;
      }
      const parsed = parsePhoneSettingsResponse(body);
      if (!parsed) {
        setSettings(null);
        setSettingsError('Phone access settings returned an unexpected response.');
        return;
      }
      const nextPendingId = parsed.pending?.change_id ?? null;
      if (prevPendingIdRef.current !== nextPendingId) {
        setManualToken('');
      }
      prevPendingIdRef.current = nextPendingId;
      setActiveToken((prev) => (prev && prev.changeId === nextPendingId ? prev : null));
      setSettings(parsed);
      setNowUnix(Math.floor(Date.now() / 1000));
    } catch (err) {
      if (controller.signal.aborted || seq !== settingsSeqRef.current || !mountedRef.current) return;
      setSettings(null);
      setSettingsError(`Could not load phone access settings: ${String(err)}`);
    }
  };

  const refresh = async () => {
    setLoading(true);
    try {
      await Promise.all([loadNetworks(), loadSettings()]);
    } finally {
      if (mountedRef.current) setLoading(false);
    }
  };

  useEffect(() => {
    mountedRef.current = true;
    void refresh();
    return () => {
      mountedRef.current = false;
      networksAbortRef.current?.abort();
      settingsAbortRef.current?.abort();
      actionAbortRef.current?.abort();
    };
  }, []);

  useEffect(() => {
    const deadline = settings?.pending?.deadline_unix;
    if (deadline === undefined) return;
    if (Math.floor(Date.now() / 1000) >= deadline) return;
    const id = setInterval(() => {
      const current = Math.floor(Date.now() / 1000);
      setNowUnix(current);
      if (current >= deadline) clearInterval(id);
    }, 1000);
    return () => clearInterval(id);
  }, [settings?.pending?.change_id, settings?.pending?.deadline_unix]);

  const applyInterfaceChoice = (iface: NetworkInterfaceInfo) => {
    const firstAddr = iface.accepted_addresses[0] ?? iface.addresses[0] ?? '';
    setForm((prev) => ({
      ...prev,
      enabled: true,
      interfaceName: iface.name,
      bindAddress: firstAddr,
      prefix: firstAddr.includes(':') ? '128' : '32',
    }));
  };

  const handlePropose = async () => {
    setActionError(null);
    setActionStatus(null);
    const built = buildProposePayload(form);
    if (!built.ok) {
      setActionError(built.error);
      return;
    }

    const seq = ++actionSeqRef.current;
    actionAbortRef.current?.abort();
    const controller = new AbortController();
    actionAbortRef.current = controller;
    setActionBusy(true);
    try {
      const res = await fetch('/api/phone-access/settings/propose', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(built.payload),
        signal: controller.signal,
      });
      const body: unknown = await res.json().catch(() => null);
      if (seq !== actionSeqRef.current || !mountedRef.current) return;
      if (!res.ok) {
        setActionError(extractApiError(body, res.status));
        await loadSettings();
        return;
      }
      const parsed = parseProposeResponse(body);
      if (!parsed) {
        setActionError('Propose response was malformed; refreshing settings.');
        await loadSettings();
        return;
      }
      setActiveToken({ changeId: parsed.change_id, token: parsed.confirm_token });
      setManualToken('');
      setActionStatus(
        `Proposed change ${parsed.change_id}. Confirm before it reverts automatically.`,
      );
      await loadSettings();
    } catch (err) {
      if (controller.signal.aborted || seq !== actionSeqRef.current || !mountedRef.current) return;
      setActionError(`Could not propose phone access change: ${String(err)}`);
    } finally {
      if (seq === actionSeqRef.current && mountedRef.current) setActionBusy(false);
    }
  };

  const handleConfirm = async () => {
    const pending = settings?.pending;
    if (!pending) return;
    setActionError(null);
    setActionStatus(null);

    const confirmToken = activeToken?.changeId === pending.change_id ? activeToken.token : manualToken;
    const built = buildConfirmPayload({
      change_id: pending.change_id,
      confirm_token: confirmToken,
      proposed_sha256: pending.proposed_sha256,
    });
    if (!built.ok) {
      setActionError(built.error);
      return;
    }

    const seq = ++actionSeqRef.current;
    actionAbortRef.current?.abort();
    const controller = new AbortController();
    actionAbortRef.current = controller;
    setActionBusy(true);
    try {
      const res = await fetch('/api/phone-access/settings/confirm', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(built.payload),
        signal: controller.signal,
      });
      const body: unknown = await res.json().catch(() => null);
      if (seq !== actionSeqRef.current || !mountedRef.current) return;
      if (!res.ok) {
        setActionError(extractApiError(body, res.status));
        await loadSettings();
        return;
      }
      const parsed = parseConfirmResponse(body);
      if (!parsed) {
        setActionError('Confirm response was malformed; refreshing settings.');
        await loadSettings();
        return;
      }
      setActiveToken(null);
      setManualToken('');
      if (!parsed.confirmed) {
        setActionStatus('Phone access settings change was not confirmed.');
      } else if (parsed.listener_active && parsed.phone_access !== 'not_built') {
        setActionStatus('Phone access settings confirmed and saved. Listener reports active.');
      } else {
        setActionStatus('Phone access settings confirmed and saved. No listener socket is active.');
      }
      await loadSettings();
    } catch (err) {
      if (controller.signal.aborted || seq !== actionSeqRef.current || !mountedRef.current) return;
      setActionError(`Could not confirm phone access change: ${String(err)}`);
    } finally {
      if (seq === actionSeqRef.current && mountedRef.current) setActionBusy(false);
    }
  };

  const handleRollback = async () => {
    setActionError(null);
    setActionStatus(null);

    const seq = ++actionSeqRef.current;
    actionAbortRef.current?.abort();
    const controller = new AbortController();
    actionAbortRef.current = controller;
    setActionBusy(true);
    try {
      const res = await fetch('/api/phone-access/settings/rollback', {
        method: 'POST',
        signal: controller.signal,
      });
      const body: unknown = await res.json().catch(() => null);
      if (seq !== actionSeqRef.current || !mountedRef.current) return;
      if (!res.ok) {
        setActionError(extractApiError(body, res.status));
        await loadSettings();
        return;
      }
      const parsed = parseRollbackResponse(body);
      if (!parsed) {
        setActionError('Rollback response was malformed; refreshing settings.');
        await loadSettings();
        return;
      }
      setActiveToken(null);
      setManualToken('');
      setActionStatus(
        parsed.rolled_back
          ? 'Pending phone access change rolled back.'
          : 'No pending change to roll back.',
      );
      await loadSettings();
    } catch (err) {
      if (controller.signal.aborted || seq !== actionSeqRef.current || !mountedRef.current) return;
      setActionError(`Could not roll back phone access change: ${String(err)}`);
    } finally {
      if (seq === actionSeqRef.current && mountedRef.current) setActionBusy(false);
    }
  };

  const disclosure = getPhoneAccessDisclosure(
    settings?.phone_access ?? networks?.phone_access ?? null,
    settings ? settings.listener_active : null,
  );
  const pending = settings?.pending ?? null;
  const diffs = settings ? diffSettings(settings.committed, settings.effective) : [];
  const remaining = pending ? formatRemainingWindow(pending.deadline_unix, nowUnix) : null;
  const acceptedInterfaces = (networks?.interfaces ?? []).filter((iface) => iface.accepted);
  const hasStoredToken = pending ? activeToken?.changeId === pending.change_id : false;

  return (
    <div className="card" style={{ marginBottom: 20 }}>
      <div className="card-header">
        <div className="control-group">
          <h3 className="card-title">Phone access settings</h3>
          <span className={`badge ${disclosure.badgeTone}`}>{disclosure.badgeText}</span>
        </div>
        <button className="btn sm" onClick={() => void refresh()} disabled={loading || actionBusy}>
          {loading ? 'Refreshing…' : 'Refresh'}
        </button>
      </div>

      <div
        role="status"
        style={{
          padding: '10px 12px',
          borderRadius: 8,
          background: 'var(--bg-surface-subtle)',
          border: '1px solid var(--border)',
          marginBottom: 12,
          fontSize: 13,
        }}
      >
        <p style={{ margin: '0 0 4px', fontWeight: 500 }}>{disclosure.headline}</p>
        <p style={{ margin: '0 0 4px', color: 'var(--text-secondary)', fontSize: 12.5 }}>
          {disclosure.listenerLine}
        </p>
        <p style={{ margin: 0, color: 'var(--text-secondary)', fontSize: 12.5 }}>
          {disclosure.encryptionLine}
        </p>
      </div>

      {(networksError || settingsError || actionError) && (
        <div role="alert" style={{ marginBottom: 10, fontSize: 13, color: 'var(--danger-text)' }}>
          {networksError && <div>{networksError}</div>}
          {settingsError && <div>{settingsError}</div>}
          {actionError && <div>{actionError}</div>}
        </div>
      )}

      {actionStatus && (
        <p role="status" style={{ margin: '0 0 10px', fontSize: 13 }}>
          {actionStatus}
        </p>
      )}

      {settings?.last_rollback_reason && !pending && (
        <p style={{ margin: '0 0 10px', fontSize: 12.5, color: 'var(--text-secondary)' }}>
          Last rollback: {ROLLBACK_REASON_LABEL[settings.last_rollback_reason]}
        </p>
      )}

      {settings && (
        <div style={{ marginBottom: 14 }}>
          <h4 style={{ margin: '0 0 6px', fontSize: 13, fontWeight: 600 }}>Committed settings</h4>
          <div style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>
            <span>Status: {settings.committed.enabled ? 'Enabled' : 'Disabled'}</span>
            {settings.committed.interface_name && (
              <>
                {' · '}
                <span className="mono">{settings.committed.interface_name}</span>
              </>
            )}
            {settings.committed.bind_address && (
              <>
                {' · '}
                <span className="mono">
                  {settings.committed.bind_address}
                  {settings.committed.prefix !== null ? `/${settings.committed.prefix}` : ''}
                  {settings.committed.port !== null ? `:${settings.committed.port}` : ''}
                </span>
              </>
            )}
          </div>
        </div>
      )}

      {pending && settings && (
        <div
          style={{
            padding: '12px 14px',
            borderRadius: 8,
            background: 'var(--bg-surface-subtle)',
            border: '1px solid var(--border)',
            marginBottom: 14,
          }}
        >
          <div className="control-group" style={{ marginBottom: 8 }}>
            <span className="badge warn">Pending confirmation</span>
            <span className="mono" style={{ fontSize: 12 }}>
              sha256: {sha256Prefix(pending.proposed_sha256)}…
            </span>
            {remaining && <span className="badge">{remaining.label}</span>}
            <span style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
              {pending.attempts_remaining} attempts left
            </span>
          </div>

          <div style={{ fontSize: 12.5, marginBottom: 8 }}>
            <span className="mono">change_id={pending.change_id}</span>
            {' · '}
            <span>proposed by {pending.proposed_by}</span>
          </div>

          {diffs.length > 0 && (
            <div style={{ marginBottom: 10 }}>
              {diffs.map((entry) => (
                <div className="kv-row" key={entry.field} style={{ padding: '4px 0', fontSize: 12.5 }}>
                  <span>{entry.field}</span>
                  <span className="mono">
                    {entry.from} → {entry.to}
                  </span>
                </div>
              ))}
            </div>
          )}

          {!hasStoredToken && (
            <div style={{ marginBottom: 10 }}>
              <input
                className="text-input mono"
                value={manualToken}
                onChange={(e) => setManualToken(e.target.value)}
                placeholder="Paste one-time confirm token"
                aria-label="One-time confirm token"
              />
            </div>
          )}

          <div className="control-group">
            <button
              className="btn sm primary"
              onClick={() => void handleConfirm()}
              disabled={actionBusy || Boolean(remaining?.expired)}
            >
              Confirm change
            </button>
            <button className="btn sm" onClick={() => void handleRollback()} disabled={actionBusy}>
              Roll back
            </button>
          </div>
        </div>
      )}

      <div style={{ marginBottom: 14, paddingTop: 10, borderTop: '1px solid var(--border)' }}>
        <h4 style={{ margin: '0 0 8px', fontSize: 13, fontWeight: 600 }}>Propose change</h4>
        <div className="control-group" style={{ marginBottom: 8 }}>
          <label style={{ display: 'inline-flex', alignItems: 'center', gap: 6, fontSize: 13 }}>
            <input
              type="checkbox"
              checked={form.enabled}
              onChange={(e) => setForm((prev) => ({ ...prev, enabled: e.target.checked }))}
            />
            Enable phone access config
          </label>
          {acceptedInterfaces.length > 0 && (
            <select
              className="select-pill"
              value=""
              onChange={(e) => {
                const chosen = acceptedInterfaces.find((i) => i.name === e.target.value);
                if (chosen) applyInterfaceChoice(chosen);
              }}
              aria-label="Use accepted private network interface"
            >
              <option value="">Use accepted interface…</option>
              {acceptedInterfaces.map((iface) => (
                <option key={iface.name} value={iface.name}>
                  {iface.name} ({iface.accepted_addresses[0] ?? 'no addr'})
                </option>
              ))}
            </select>
          )}
        </div>

        <div className="input-row" style={{ flexWrap: 'wrap', gap: 8, marginBottom: 8 }}>
          <input
            className="text-input mono"
            style={{ minWidth: 130, flex: '1 1 130px' }}
            value={form.interfaceName}
            onChange={(e) => setForm((prev) => ({ ...prev, interfaceName: e.target.value }))}
            placeholder="Interface name"
            disabled={!form.enabled}
            aria-label="Interface name"
          />
          <input
            className="text-input mono"
            style={{ minWidth: 130, flex: '1 1 130px' }}
            value={form.bindAddress}
            onChange={(e) => setForm((prev) => ({ ...prev, bindAddress: e.target.value }))}
            placeholder="Private bind IP"
            disabled={!form.enabled}
            aria-label="Bind address"
          />
          <input
            className="text-input mono"
            style={{ maxWidth: 80 }}
            value={form.prefix}
            onChange={(e) => setForm((prev) => ({ ...prev, prefix: e.target.value }))}
            placeholder="Prefix"
            disabled={!form.enabled}
            aria-label="Prefix length"
          />
          <input
            className="text-input mono"
            style={{ maxWidth: 90 }}
            value={form.port}
            onChange={(e) => setForm((prev) => ({ ...prev, port: e.target.value }))}
            placeholder="Port"
            disabled={!form.enabled}
            aria-label="Port"
          />
          <input
            className="text-input mono"
            style={{ maxWidth: 100 }}
            value={form.windowSecs}
            onChange={(e) => setForm((prev) => ({ ...prev, windowSecs: e.target.value }))}
            placeholder={`${MIN_CONFIRM_WINDOW_SECS}-${MAX_CONFIRM_WINDOW_SECS}s`}
            aria-label="Confirmation window seconds"
          />
          <button
            className="btn sm primary"
            onClick={() => void handlePropose()}
            disabled={actionBusy || Boolean(pending)}
          >
            {actionBusy ? 'Working…' : 'Propose change'}
          </button>
        </div>
      </div>

      <div style={{ paddingTop: 10, borderTop: '1px solid var(--border)' }}>
        <h4 style={{ margin: '0 0 6px', fontSize: 13, fontWeight: 600 }}>Network interfaces</h4>
        {!networks && !networksError && (
          <p style={{ margin: 0, fontSize: 12.5, color: 'var(--text-secondary)' }}>Loading…</p>
        )}
        {networks && !networks.can_tell && (
          <p style={{ margin: 0, fontSize: 12.5, color: 'var(--text-secondary)' }}>
            {networks.reason ?? 'TOOL could not inspect network interfaces.'}
          </p>
        )}
        {networks && networks.can_tell && networks.interfaces.length === 0 && (
          <p style={{ margin: 0, fontSize: 12.5, color: 'var(--text-secondary)' }}>
            No network interfaces reported.
          </p>
        )}
        {networks && networks.interfaces.length > 0 && (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
            {networks.interfaces.map((iface) => (
              <div
                key={iface.name}
                style={{
                  display: 'flex',
                  justifyContent: 'space-between',
                  alignItems: 'flex-start',
                  gap: 10,
                  padding: '6px 0',
                  borderBottom: '1px solid var(--border)',
                  fontSize: 12.5,
                }}
              >
                <div style={{ minWidth: 0, overflowWrap: 'anywhere' }}>
                  <div>
                    <span className="mono" style={{ fontWeight: 600 }}>
                      {iface.name}
                    </span>{' '}
                    <span style={{ color: 'var(--text-secondary)' }}>
                      ({Object.hasOwn(INTERFACE_KIND_LABEL, iface.kind) ? INTERFACE_KIND_LABEL[iface.kind] : iface.kind})
                    </span>
                  </div>
                  {iface.addresses.length > 0 && (
                    <div className="mono" style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
                      {iface.addresses.join(', ')}
                    </div>
                  )}
                  <div style={{ color: 'var(--text-secondary)' }}>
                    {iface.reason}
                    {iface.carries_other_traffic === true && ' · carries other traffic'}
                    {iface.carries_other_traffic === null && ' · routing unknown'}
                  </div>
                </div>
                <div style={{ flexShrink: 0, display: 'flex', alignItems: 'center', gap: 6 }}>
                  <span className={`badge ${iface.accepted ? 'local' : 'warn'}`}>
                    {iface.accepted ? 'Accepted private' : 'Rejected'}
                  </span>
                  {iface.accepted && (
                    <button
                      className="btn sm"
                      onClick={() => applyInterfaceChoice(iface)}
                      disabled={Boolean(pending)}
                    >
                      Use
                    </button>
                  )}
                </div>
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}
