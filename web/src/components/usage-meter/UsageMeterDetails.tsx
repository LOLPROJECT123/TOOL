import { useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import type { RefObject } from 'react';
import { Icon } from '../../mobile/shell/icons';
import { ICONS } from '../../mobile/shell/iconPaths';
import { Sheet } from '../../mobile/shell/Sheet';
import { clearBalance, fetchUsageHistory, saveBalance } from './api';
import { ContextRing } from './ContextRing';
import {
  balanceCurrency,
  balanceDisplayValue,
  buildHistoryDays,
  effectiveContext,
  formatMeasuredAt,
  formatMoney,
  formatMoneyPeriodHeadline,
  formatPercent,
  formatResetAt,
  formatSince,
  formatSpeed,
  formatTokens,
  isKnown,
  KIND_LABEL,
  localDateString,
  moneyPeriodNote,
  providerLabel,
  remainingTokensValue,
  ringPercent,
  UNKNOWN_NOT_CONNECTED,
  unconfirmedText,
  CHAT_UNCONFIRMED_UNKNOWN,
  validateBalanceInput,
  balanceFailure,
  settleBalanceWrite,
  mayMoveFocus,
  balanceWarning,
  popoverBoxes,
  popoverBounds,
  popoverFit,
  type BalanceFailure,
} from './format';
import type {
  BalanceEntry,
  Kind,
  MeterValue,
  MoneyPeriod,
  UsageHistoryResponse,
  UsageMeterResponse,
} from './types';

export interface UsageMeterDetailsProps {
  mode: 'sheet' | 'popover';
  data: UsageMeterResponse | null;
  loading: boolean;
  error: string | null;
  errorStatus: number | null;
  selectedModel?: string;
  selectedProvider?: string;
  /** Why no speed of a last reply is given, when it is not that it was not measured. */
  speedNote?: string | null;
  triggerRef?: RefObject<HTMLButtonElement | null>;
  onRetry: () => void;
  /** A balance for this provider was saved or cleared. */
  onUpdated: (provider: string) => void;
  /** A save or clear that failed after its editor was closed or left. */
  writeFailure: BalanceFailure | null;
  onWriteFailed: (failure: BalanceFailure) => void;
  onDismissFailure: () => void;
  onClose: () => void;
}

export function WriteFailureNote({ failure, onDismiss }: { failure: BalanceFailure; onDismiss: () => void }) {
  return (
    <div className="um-warn-note">
      <p className="um-warn-text" role="alert">
        {failure.message}
      </p>
      <button type="button" className="um-btn" onClick={onDismiss}>
        Dismiss
      </button>
    </div>
  );
}

function KindBadge({ kind }: { kind: Kind }) {
  return <span className={`um-badge um-badge-${kind}`}>{KIND_LABEL[kind]}</span>;
}

function MetaLine({ value }: { value?: MeterValue | null }) {
  if (!value) return null;
  const parts: string[] = [];
  if (value.source) parts.push(value.source);
  if (value.measured_at) parts.push(formatMeasuredAt(value.measured_at));
  if (parts.length === 0) return null;
  return <span className="um-meta">{parts.join(' · ')}</span>;
}

function MoneyCard({
  label,
  period,
  currency,
  subtitle,
}: {
  label: string;
  period: MoneyPeriod;
  currency: string;
  subtitle?: string;
}) {
  const headline = formatMoneyPeriodHeadline(period, currency);
  const note = moneyPeriodNote(period);
  const showReserved = isKnown(period.reserved) && period.reserved.value > 0;
  const unconfirmed = unconfirmedText(period, currency);

  return (
    <div className="um-money-card">
      <div className="um-money-head">
        <span className="um-money-label">{label}</span>
        {subtitle && <span className="um-meta">{subtitle}</span>}
      </div>
      <div className="um-money-value-row">
        <span className="um-money-value">{headline.text}</span>
        {!headline.isNoCost && <KindBadge kind={headline.kind} />}
      </div>
      {!headline.isNoCost && <MetaLine value={period.spent} />}
      {note && <p className="um-meta">{note}</p>}
      {showReserved && period.reserved && (
        <div className="um-money-sub">
          <span>Reserved</span>
          <span className="um-row-right">
            <span className="um-mono">{formatMoney(period.reserved, currency)}</span>
            <KindBadge kind={period.reserved.kind} />
          </span>
        </div>
      )}
      {unconfirmed === CHAT_UNCONFIRMED_UNKNOWN ? (
        <p className="um-meta">{unconfirmed}</p>
      ) : (
        unconfirmed && (
          <div className="um-money-sub">
            <span>Unconfirmed</span>
            <span className="um-row-right">
              <span className="um-mono">{unconfirmed}</span>
              <KindBadge kind={period.unconfirmed?.kind ?? 'unknown'} />
            </span>
          </div>
        )
      )}
      {Array.isArray(period.providers) && period.providers.length > 0 && (
        <ul className="um-breakdown">
          {period.providers.map((row) => {
            const text = row.no_cost
              ? 'No cost'
              : row.spent
                ? formatMoney(row.spent, currency)
                : 'Unknown';
            const rowKind: Kind = row.no_cost ? 'exact' : row.spent ? row.spent.kind : 'unknown';
            return (
              <li key={row.provider} className="um-breakdown-row">
                <span>{providerLabel(row.provider)}</span>
                <span className="um-row-right">
                  <span className="um-mono">{text}</span>
                  {!row.no_cost && <KindBadge kind={rowKind} />}
                </span>
              </li>
            );
          })}
        </ul>
      )}
    </div>
  );
}

function BalanceEditor({
  provider,
  currency,
  initialAmount,
  hasEntered,
  onSaved,
  onFailedAway,
}: {
  provider: string;
  currency: string;
  initialAmount?: number;
  hasEntered: boolean;
  onSaved: () => void;
  onFailedAway: (failure: BalanceFailure) => void;
}) {
  const [editing, setEditing] = useState(false);
  const [confirmingClear, setConfirmingClear] = useState(false);
  const [amount, setAmount] = useState(initialAmount !== undefined ? String(initialAmount) : '');
  const [date, setDate] = useState(localDateString());
  const [unit, setUnit] = useState((currency || 'USD').toUpperCase());
  const [busy, setBusy] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);
  const amountId = useId();
  const dateId = useId();
  const currencyId = useId();
  const label = providerLabel(provider);

  const mountedRef = useRef(true);
  const openerBtnRef = useRef<HTMLButtonElement>(null);
  const amountInputRef = useRef<HTMLInputElement>(null);
  const confirmClearBtnRef = useRef<HTMLButtonElement>(null);
  const shouldRestoreFocusRef = useRef(false);
  const saveBtnRef = useRef<HTMLButtonElement>(null);
  const retryFocusRef = useRef(false);
  // Whether there was a press or a key since the last save or clear began.
  const actedRef = useRef(false);

  // The button was disabled while busy and lost the focus: put it back once
  // it can take it again.
  useEffect(() => {
    if (busy || !retryFocusRef.current) return;
    retryFocusRef.current = false;
    const button = (confirmingClear ? confirmClearBtnRef : saveBtnRef).current;
    if (mayMoveFocus<Element>(document.activeElement, document.body, button, actedRef.current)) button?.focus();
  }, [busy, confirmingClear]);

  useEffect(() => {
    const act = () => {
      actedRef.current = true;
    };
    document.addEventListener('pointerdown', act, true);
    document.addEventListener('keydown', act, true);
    return () => {
      document.removeEventListener('pointerdown', act, true);
      document.removeEventListener('keydown', act, true);
    };
  }, []);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    if (confirmingClear) {
      confirmClearBtnRef.current?.focus();
    } else if (editing) {
      amountInputRef.current?.focus();
    } else if (shouldRestoreFocusRef.current) {
      shouldRestoreFocusRef.current = false;
      // The button that was pressed is gone with the form, so only an idle
      // page takes the focus back.
      if (mayMoveFocus<Element>(document.activeElement, document.body, null, actedRef.current)) {
        openerBtnRef.current?.focus();
      }
    }
  }, [editing, confirmingClear]);

  const openEditor = () => {
    setAmount(initialAmount !== undefined ? String(initialAmount) : '');
    // Always start an update with today's local date.
    setDate(localDateString());
    setUnit((currency || 'USD').toUpperCase());
    setFormError(null);
    setConfirmingClear(false);
    setEditing(true);
  };

  const handleSave = async (event: React.FormEvent) => {
    event.preventDefault();
    const check = validateBalanceInput(amount, date, unit);
    if (!check.ok) {
      setFormError(check.error);
      return;
    }
    await write('save', () => saveBalance(provider, check.value));
  };

  const handleClear = () => write('clear', () => clearBalance(provider));

  const write = async (action: 'save' | 'clear', run: () => Promise<void>) => {
    actedRef.current = false;
    setBusy(true);
    setFormError(null);
    await settleBalanceWrite(
      run,
      {
        stillOpen: () => mountedRef.current,
        saved: onSaved,
        succeeded: () => {
          shouldRestoreFocusRef.current = true;
          setEditing(false);
          setConfirmingClear(false);
          setBusy(false);
        },
        failed: (reason) => {
          retryFocusRef.current = true;
          setFormError(reason);
          setBusy(false);
        },
        failedAway: (reason) => onFailedAway(balanceFailure(action, provider, reason)),
      },
      `Could not ${action} balance.`,
    );
  };

  if (confirmingClear) {
    return (
      <div className="um-confirm-box" role="group" aria-label={`Confirm clearing balance for ${label}`}>
        <p className="um-confirm-text">Clear the saved balance for {label}?</p>
        {formError && (
          <p className="um-inline-error" role="alert">
            {formError}
          </p>
        )}
        <div className="um-balance-actions">
          <button
            ref={confirmClearBtnRef}
            type="button"
            className="um-btn um-btn-danger"
            disabled={busy}
            aria-label={`Confirm clear balance for ${label}`}
            onClick={() => void handleClear()}
          >
            {busy ? 'Clearing…' : 'Confirm clear'}
          </button>
          <button
            type="button"
            className="um-btn um-btn-quiet"
            disabled={busy}
            aria-label={`Cancel clearing balance for ${label}`}
            onClick={() => {
              if (!editing) {
                shouldRestoreFocusRef.current = true;
              }
              setConfirmingClear(false);
            }}
          >
            Cancel
          </button>
        </div>
      </div>
    );
  }

  if (!editing) {
    return (
      <div className="um-balance-actions">
        <button
          ref={openerBtnRef}
          type="button"
          className="um-btn"
          aria-label={hasEntered ? `Update balance for ${label}` : `Set balance for ${label}`}
          onClick={openEditor}
        >
          {hasEntered ? 'Update balance' : 'Set balance'}
        </button>
        {hasEntered && (
          <button
            type="button"
            className="um-btn um-btn-quiet"
            disabled={busy}
            aria-label={`Clear balance for ${label}`}
            onClick={() => {
              setFormError(null);
              setConfirmingClear(true);
            }}
          >
            Clear
          </button>
        )}
        {formError && (
          <p className="um-inline-error" role="alert">
            {formError}
          </p>
        )}
      </div>
    );
  }

  return (
    <form className="um-balance-form" onSubmit={(e) => void handleSave(e)} noValidate>
      <div className="um-form-grid">
        <label className="um-field" htmlFor={amountId}>
          <span>Amount</span>
          <input
            ref={amountInputRef}
            id={amountId}
            type="number"
            inputMode="decimal"
            min="0"
            step="any"
            placeholder="0.00"
            value={amount}
            onChange={(e) => setAmount(e.target.value)}
            disabled={busy}
          />
        </label>
        <label className="um-field" htmlFor={currencyId}>
          <span>Currency</span>
          <input
            id={currencyId}
            type="text"
            maxLength={3}
            value={unit}
            onChange={(e) => setUnit(e.target.value.toUpperCase())}
            disabled={busy}
          />
        </label>
        <label className="um-field um-field-full" htmlFor={dateId}>
          <span>As of date</span>
          <input
            id={dateId}
            type="date"
            value={date}
            onChange={(e) => setDate(e.target.value)}
            disabled={busy}
          />
        </label>
      </div>
      {formError && (
        <p className="um-inline-error" role="alert">
          {formError}
        </p>
      )}
      <div className="um-balance-actions">
        <button
          ref={saveBtnRef}
          type="submit"
          className="um-btn um-btn-primary"
          disabled={busy}
          aria-label={`Save balance for ${label}`}
        >
          {busy ? 'Saving…' : 'Save balance'}
        </button>
        {hasEntered && (
          <button
            type="button"
            className="um-btn um-btn-danger"
            disabled={busy}
            aria-label={`Clear balance for ${label}`}
            onClick={() => setConfirmingClear(true)}
          >
            Clear
          </button>
        )}
        <button
          type="button"
          className="um-btn um-btn-quiet"
          disabled={busy}
          aria-label={`Cancel balance edit for ${label}`}
          onClick={() => {
            shouldRestoreFocusRef.current = true;
            setEditing(false);
          }}
        >
          Cancel
        </button>
      </div>
    </form>
  );
}

function BalanceRow({
  entry,
  ledgerCurrency,
  onSaved,
  onFailedAway,
}: {
  entry: BalanceEntry;
  ledgerCurrency: string;
  onSaved: (provider: string) => void;
  onFailedAway: (failure: BalanceFailure) => void;
}) {
  const entryCurrency = balanceCurrency(entry, ledgerCurrency);
  const main = balanceDisplayValue(entry);
  const enteredAmount = entry.entered && isKnown(entry.entered.amount) ? entry.entered.amount.value : undefined;
  const { warning, note } = balanceWarning(entry);

  return (
    <div className="um-row-card">
      <div className="um-row-top">
        <span className="um-row-title">{providerLabel(entry.provider)}</span>
        <div className="um-row-right">
          <span className="um-mono um-row-value">{formatMoney(main, entryCurrency)}</span>
          <KindBadge kind={main.kind} />
        </div>
      </div>
      {isKnown(entry.reported) && (
        <div className="um-detail-line">
          <span>Provider reported</span>
          <span className="um-row-right">
            <span className="um-mono">{formatMoney(entry.reported, entry.reported.unit || entryCurrency)}</span>
            <KindBadge kind={entry.reported.kind} />
          </span>
        </div>
      )}
      {entry.entered && (
        <div className="um-detail-line">
          <span>Entered ({entry.entered.date})</span>
          <span className="um-row-right">
            <span className="um-mono">{formatMoney(entry.entered.amount, entryCurrency)}</span>
            <KindBadge kind={entry.entered.amount.kind} />
          </span>
        </div>
      )}
      {!isKnown(entry.remaining) && !isKnown(entry.reported) && !entry.entered && (
        <p className="um-meta">Unknown — add your balance to track what is left.</p>
      )}
      {warning && (
        <p className="um-warn-note" role="status">
          {warning}
        </p>
      )}
      {note && <p className="um-meta">{note}</p>}
      <MetaLine value={main} />
      <BalanceEditor
        provider={entry.provider}
        currency={entryCurrency}
        initialAmount={enteredAmount}
        hasEntered={Boolean(entry.entered)}
        onSaved={() => onSaved(entry.provider)}
        onFailedAway={onFailedAway}
      />
    </div>
  );
}

function HistoryTab({ fallbackCurrency }: { fallbackCurrency: string }) {
  const [attempt, setAttempt] = useState(0);
  const [result, setResult] = useState<{
    attempt: number;
    history: UsageHistoryResponse | null;
    error: string | null;
  } | null>(null);

  useEffect(() => {
    let stale = false;
    fetchUsageHistory(30)
      .then((res) => {
        if (!stale) setResult({ attempt, history: res, error: null });
      })
      .catch((err) => {
        if (!stale) {
          setResult({
            attempt,
            history: null,
            error: err instanceof Error ? err.message : 'Could not load usage history.',
          });
        }
      });
    return () => {
      stale = true;
    };
  }, [attempt]);

  const loading = result === null || result.attempt !== attempt;
  const error = loading ? null : result.error;
  const history = loading ? null : result.history;

  if (loading) {
    return <p className="um-empty">Loading 30-day history…</p>;
  }

  if (error) {
    return (
      <div className="um-state-card">
        <p role="alert">{error}</p>
        <button type="button" className="um-btn" onClick={() => setAttempt((n) => n + 1)}>
          Try again
        </button>
      </div>
    );
  }

  if (!history) {
    return <p className="um-empty">No usage recorded in the last 30 days.</p>;
  }

  const currency = history.currency || fallbackCurrency || 'USD';
  const items = buildHistoryDays(history);

  if (items.length === 0) {
    return <p className="um-empty">No usage recorded in the last 30 days.</p>;
  }

  return (
    <div className="um-history-wrap">
      <p className="um-meta um-history-range">
        {history.from} to {history.to} ({currency})
      </p>
      <ul className="um-history-list">
        {items.map((item, index) => {
          if (item.kind === 'empty') {
            return (
              <li key={`empty-${item.date}`} className="um-history-item um-history-empty">
                <span className="um-mono">{item.date}</span>
                <span className="um-meta">no paid calls</span>
              </li>
            );
          }
          const { row } = item;
          const spentKind: Kind = row.no_cost ? 'exact' : row.spent ? row.spent.kind : 'unknown';
          const spentText = row.no_cost ? 'No cost' : row.spent ? formatMoney(row.spent, currency) : 'Unknown';
          const hasReserved = !row.no_cost && isKnown(row.reserved) && row.reserved.value > 0;
          const unconfirmed = row.no_cost ? null : unconfirmedText(row, currency);
          return (
            <li key={`${row.date}-${row.provider}-${index}`} className="um-history-item">
              <div className="um-row-top">
                <span className="um-history-date">
                  <span className="um-mono">{row.date}</span> · {providerLabel(row.provider)}
                </span>
                <span className="um-row-right">
                  <span className="um-mono um-row-value">{spentText}</span>
                  {!row.no_cost && <KindBadge kind={spentKind} />}
                </span>
              </div>
              {hasReserved && row.reserved && (
                <div className="um-detail-line">
                  <span>Reserved</span>
                  <span className="um-row-right">
                    <span className="um-mono">{formatMoney(row.reserved, currency)}</span>
                    <KindBadge kind={row.reserved.kind} />
                  </span>
                </div>
              )}
              {unconfirmed && (
                <div className="um-detail-line">
                  <span>Unconfirmed</span>
                  <span className="um-row-right">
                    <span className="um-mono">{unconfirmed}</span>
                    <KindBadge kind={row.unconfirmed?.kind ?? 'unknown'} />
                  </span>
                </div>
              )}
            </li>
          );
        })}
      </ul>
    </div>
  );
}

function MeterContent({
  data,
  loading,
  error,
  errorStatus,
  selectedModel,
  selectedProvider,
  speedNote,
  onRetry,
  onUpdated,
  writeFailure,
  onWriteFailed,
  onDismissFailure,
}: Omit<UsageMeterDetailsProps, 'mode' | 'onClose' | 'triggerRef'>) {
  const [tab, setTab] = useState<'overview' | 'history'>('overview');
  const tabsId = useId();
  const overviewTabRef = useRef<HTMLButtonElement>(null);
  const historyTabRef = useRef<HTMLButtonElement>(null);
  const overviewTabId = `${tabsId}-tab-overview`;
  const historyTabId = `${tabsId}-tab-history`;
  const overviewPanelId = `${tabsId}-panel-overview`;
  const historyPanelId = `${tabsId}-panel-history`;

  const activateTab = (next: 'overview' | 'history', moveFocus = false) => {
    setTab(next);
    if (moveFocus) {
      (next === 'overview' ? overviewTabRef : historyTabRef).current?.focus();
    }
  };

  const handleTabKeyDown = (event: React.KeyboardEvent<HTMLButtonElement>) => {
    const isRtl =
      typeof document !== 'undefined' && document.documentElement.dir === 'rtl';
    const nextKey = isRtl ? 'ArrowLeft' : 'ArrowRight';
    const prevKey = isRtl ? 'ArrowRight' : 'ArrowLeft';
    if (event.key === nextKey || event.key === prevKey) {
      event.preventDefault();
      activateTab(tab === 'overview' ? 'history' : 'overview', true);
    } else if (event.key === 'Home') {
      event.preventDefault();
      activateTab('overview', true);
    } else if (event.key === 'End') {
      event.preventDefault();
      activateTab('history', true);
    }
  };

  if (loading && !data) {
    return <p className="um-empty">Loading usage details…</p>;
  }

  if (error && !data) {
    return (
      <div className="um-state-card">
        <div className="um-alert-copy" role="alert">
          <p className="um-state-title">
            {errorStatus === 404 ? 'Usage meter unavailable' : 'Could not load usage details'}
          </p>
          <p className="um-meta">{error}</p>
        </div>
        <button type="button" className="um-btn" onClick={onRetry}>
          Try again
        </button>
      </div>
    );
  }

  if (!data) {
    return (
      <div className="um-state-card">
        <p className="um-state-title">No usage data yet</p>
        <p className="um-meta">Send a message to see measured context, speed, and spend for this chat.</p>
      </div>
    );
  }

  const currency = data.money.currency || 'USD';
  const since = formatSince(data.money.all_time.since);
  const ctx = effectiveContext(data.context, selectedModel, selectedProvider);
  const ctxRing = ringPercent(ctx.percent);
  const remaining = remainingTokensValue(ctx.used, ctx.total);
  const speed = data.speed.last_reply;
  const fallbackProvider = selectedProvider || ctx.provider;

  return (
    <div className="um-details-content">
      <div className="um-tabs" role="tablist" aria-label="Usage sections">
        <button
          ref={overviewTabRef}
          id={overviewTabId}
          type="button"
          role="tab"
          aria-selected={tab === 'overview'}
          aria-controls={overviewPanelId}
          tabIndex={tab === 'overview' ? 0 : -1}
          className={tab === 'overview' ? 'um-tab um-tab-active' : 'um-tab'}
          onClick={() => activateTab('overview')}
          onKeyDown={handleTabKeyDown}
        >
          Overview
        </button>
        <button
          ref={historyTabRef}
          id={historyTabId}
          type="button"
          role="tab"
          aria-selected={tab === 'history'}
          aria-controls={historyPanelId}
          tabIndex={tab === 'history' ? 0 : -1}
          className={tab === 'history' ? 'um-tab um-tab-active' : 'um-tab'}
          onClick={() => activateTab('history')}
          onKeyDown={handleTabKeyDown}
        >
          History (30d)
        </button>
      </div>

      {error && (
        <div className="um-warn-note">
          <div className="um-alert-copy" role="alert">
            <p className="um-warn-text">{error}</p>
            <p className="um-meta">
              Showing last answer from {formatMeasuredAt(data.generated_at)}.
            </p>
          </div>
          <button type="button" className="um-btn" onClick={onRetry}>
            Try again
          </button>
        </div>
      )}

      {writeFailure && <WriteFailureNote failure={writeFailure} onDismiss={onDismissFailure} />}

      {tab === 'history' ? (
        <div id={historyPanelId} role="tabpanel" aria-labelledby={historyTabId}>
          <HistoryTab fallbackCurrency={currency} />
        </div>
      ) : (
        <div id={overviewPanelId} role="tabpanel" aria-labelledby={overviewTabId} className="um-sections">
          <section className="um-section" aria-label="Context window">
            <div className="um-section-head">
              <h3>Context</h3>
              <KindBadge kind={ctx.percent.kind} />
            </div>
            <div className="um-context-hero">
              <ContextRing percent={ctxRing} size={52} strokeWidth={5} />
              <div className="um-context-summary">
                <div className="um-context-percent">{formatPercent(ctx.percent)}</div>
                <div className="um-meta">
                  {providerLabel(ctx.provider)}
                  {ctx.model ? ` · ${ctx.model}` : ''}
                </div>
              </div>
            </div>
            {ctx.staleForSelectedModel && (
              <p className="um-warn-note" role="status">
                Context is unknown for {ctx.model}
                {ctx.previousModel ? ` (last reply used ${ctx.previousModel})` : ''}.
              </p>
            )}
            <div className="um-kv-grid">
              <div className="um-kv">
                <span className="um-kv-label">Used</span>
                <span className="um-kv-value um-mono">{formatTokens(ctx.used)}</span>
                <KindBadge kind={ctx.used.kind} />
              </div>
              <div className="um-kv">
                <span className="um-kv-label">Remaining</span>
                <span className="um-kv-value um-mono">{remaining.text}</span>
                <KindBadge kind={remaining.kind} />
              </div>
              <div className="um-kv">
                <span className="um-kv-label">Total</span>
                <span className="um-kv-value um-mono">{formatTokens(ctx.total)}</span>
                <KindBadge kind={ctx.total.kind} />
              </div>
            </div>
            <MetaLine value={ctx.used.source || ctx.used.measured_at ? ctx.used : ctx.percent} />
          </section>

          <section className="um-section" aria-label="Speed">
            <div className="um-section-head">
              <h3>Speed</h3>
              <KindBadge kind={speed.kind} />
            </div>
            <div className="um-row-card">
              <div className="um-row-top">
                <span className="um-row-title">Last reply</span>
                <span className="um-mono um-row-value">{speedNote ?? (isKnown(speed) ? formatSpeed(speed) : 'Not measured')}</span>
              </div>
              <MetaLine value={speed} />
            </div>
          </section>

          <section className="um-section" aria-label="Spend">
            <div className="um-section-head">
              <h3>Money</h3>
              <span className="um-meta">{currency}</span>
            </div>
            <div className="um-money-list">
              <MoneyCard label="This chat" period={data.money.chat} currency={currency} />
              <MoneyCard
                label="Today"
                period={data.money.today}
                currency={currency}
                subtitle={data.money.today.date}
              />
              <MoneyCard
                label="All time"
                period={data.money.all_time}
                currency={currency}
                subtitle={since ? `Since ${since}` : undefined}
              />
            </div>
          </section>

          <section className="um-section" aria-label="Balances">
            <div className="um-section-head">
              <h3>Balances</h3>
            </div>
            {data.balances.length > 0 ? (
              <div className="um-card-stack">
                {data.balances.map((entry) => (
                  <BalanceRow
                    key={entry.provider}
                    entry={entry}
                    ledgerCurrency={currency}
                    onSaved={onUpdated}
                    onFailedAway={onWriteFailed}
                  />
                ))}
              </div>
            ) : fallbackProvider ? (
              <div className="um-row-card">
                <div className="um-row-top">
                  <span className="um-row-title">{providerLabel(fallbackProvider)}</span>
                  <KindBadge kind="unknown" />
                </div>
                <p className="um-meta">Unknown — add a balance to track what is left.</p>
                <BalanceEditor
                  provider={fallbackProvider}
                  currency={currency}
                  hasEntered={false}
                  onSaved={() => onUpdated(fallbackProvider)}
                  onFailedAway={onWriteFailed}
                />
              </div>
            ) : (
              <p className="um-meta">No provider balances available.</p>
            )}
          </section>

          <section className="um-section" aria-label="Subscription plans">
            <div className="um-section-head">
              <h3>Plans</h3>
            </div>
            {data.plans.length > 0 ? (
              <div className="um-card-stack">
                {data.plans.map((plan) => {
                  const known = isKnown(plan.used);
                  return (
                    <div key={plan.provider} className="um-row-card">
                      <div className="um-row-top">
                        <span className="um-row-title">{providerLabel(plan.provider)}</span>
                        <div className="um-row-right">
                          <span className="um-mono um-row-value">
                            {known ? formatPercent(plan.used) : UNKNOWN_NOT_CONNECTED}
                          </span>
                          <KindBadge kind={plan.used.kind} />
                        </div>
                      </div>
                      {known && isKnown(plan.resets_at) && (
                        <div className="um-detail-line">
                          <span>Resets</span>
                          <span className="um-row-right">
                            <span>{formatResetAt(plan.resets_at)}</span>
                            <KindBadge kind={plan.resets_at.kind} />
                          </span>
                        </div>
                      )}
                      <MetaLine value={plan.used} />
                    </div>
                  );
                })}
              </div>
            ) : (
              <div className="um-row-card">
                <div className="um-row-top">
                  <span className="um-row-title">Subscription quota</span>
                  <KindBadge kind="unknown" />
                </div>
                <p className="um-meta">{UNKNOWN_NOT_CONNECTED}</p>
              </div>
            )}
          </section>
        </div>
      )}
    </div>
  );
}

export function UsageMeterDetails(props: UsageMeterDetailsProps) {
  const { mode, onClose, triggerRef, ...contentProps } = props;
  const popoverRef = useRef<HTMLDivElement>(null);
  const closeButtonRef = useRef<HTMLButtonElement>(null);
  const shouldRestoreFocusRef = useRef(true);
  const headingId = useId();
  // A new function on every render of the caller, so it is not a dependency
  // below: that would move the focus again each time the numbers reload.
  const onCloseRef = useRef(onClose);
  useEffect(() => {
    onCloseRef.current = onClose;
  });

  // The popover hangs above the strip and may be no taller than the room there.
  useLayoutEffect(() => {
    if (mode !== 'popover') return;
    const popover = popoverRef.current;
    const anchor = popover?.parentElement;
    if (!popover || !anchor) return;
    const root = popoverBounds<Element>(popover);
    let written = '';
    const fit = () => {
      const page = root?.getBoundingClientRect() ?? { top: 0, height: window.innerHeight };
      const next = popoverFit(anchor.getBoundingClientRect().top, page);
      // Written only when it changes, so that nothing here can set itself off.
      const text = `${next.maxHeight}|${next.bottom}`;
      if (text === written) return;
      written = text;
      popover.style.maxHeight = next.maxHeight;
      popover.style.bottom = next.bottom;
    };
    fit();
    // The phone layout takes its new height a moment after the window does, and
    // what is in it moves the strip, so its boxes are watched.
    const resized = new ResizeObserver(fit);
    for (const box of popoverBoxes(popover)) resized.observe(box);
    window.addEventListener('resize', fit);
    window.visualViewport?.addEventListener('resize', fit);
    window.visualViewport?.addEventListener('scroll', fit);
    return () => {
      resized.disconnect();
      window.removeEventListener('resize', fit);
      window.visualViewport?.removeEventListener('resize', fit);
      window.visualViewport?.removeEventListener('scroll', fit);
    };
  }, [mode]);

  useEffect(() => {
    if (mode !== 'popover') return;
    shouldRestoreFocusRef.current = true;
    // Move focus into the popover on open; restore focus to trigger only on Escape/Close button.
    const triggerEl = triggerRef?.current ?? null;
    closeButtonRef.current?.focus();

    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        shouldRestoreFocusRef.current = true;
        onCloseRef.current();
      }
    };
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as Node | null;
      if (!target) return;
      if (popoverRef.current?.contains(target)) return;
      // Ignore presses on the toggle button so its click handler closes cleanly instead of re-opening.
      if (triggerRef?.current?.contains(target)) return;
      shouldRestoreFocusRef.current = false;
      onCloseRef.current();
    };
    document.addEventListener('keydown', onKeyDown);
    document.addEventListener('pointerdown', onPointerDown);
    return () => {
      document.removeEventListener('keydown', onKeyDown);
      document.removeEventListener('pointerdown', onPointerDown);
      if (shouldRestoreFocusRef.current) {
        triggerEl?.focus();
      }
    };
  }, [mode, triggerRef]);

  if (mode === 'sheet') {
    return (
      <Sheet title="Usage and context" onClose={onClose}>
        <div className="m-scroll um-sheet-scroll">
          <MeterContent {...contentProps} />
        </div>
      </Sheet>
    );
  }

  return (
    <div
      ref={popoverRef}
      className="um-popover"
      role="dialog"
      aria-modal="false"
      aria-labelledby={headingId}
      tabIndex={-1}
    >
      <header className="um-popover-head">
        <h2 id={headingId}>Usage and context</h2>
        <button
          ref={closeButtonRef}
          type="button"
          className="um-close-btn"
          onClick={() => {
            shouldRestoreFocusRef.current = true;
            onClose();
          }}
          aria-label="Close"
        >
          <Icon path={ICONS.close} />
        </button>
      </header>
      <div className="um-popover-scroll">
        <MeterContent {...contentProps} />
      </div>
    </div>
  );
}
