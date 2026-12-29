import React, { useState } from 'react';
import { CodexTerminalDrawer } from './CodexTerminalDrawer';
import { MarkdownRenderer } from './MarkdownRenderer';
import type { Level } from './privacyLevel';
import { speedLabel } from './cacheMetrics.ts';

interface CodexWorkspaceViewProps {
  activeSessionId?: string | null;
  /** The level of this page, as the lock leaves it. */
  privacyClass: Level;
}

interface CascadeResult {
  passed: boolean;
  /** "passed" | "failed" | "not_verified" (older gateways omit it). */
  verification?: string;
  escalated: boolean;
  draft_model: string;
  final_model: string;
  total_input_tokens: number;
  total_output_tokens: number;
  total_cost_usd: number;
  wall_ms: number;
  effective_tok_per_sec: number;
  verifier_output: string;
  code: string;
  /** Why the cascade stopped (#71), e.g. "verified", "paid_escalation_not_chosen". */
  stopped_reason?: string;
  /** The gateway's words, where a privacy level or a switch is why. */
  stopped_why?: string | null;
  escalation_error?: string | null;
  run?: { max_usd: number; max_steps: number };
}

/** Plain words for the gateway's stopped_reason codes. */
const STOP_TEXT: Record<string, string> = {
  verified: 'The tests passed.',
  not_verified: 'The code could not be run here, so it is not verified. No paid model was used.',
  failed_no_strong_model: 'The tests failed and no stronger model was chosen.',
  paid_escalation_not_chosen: 'The tests failed. A paid model was not used because "Allow paid escalation" is off.',
  local_only_blocks_paid_escalation: 'The tests failed. The privacy level in use does not allow paid models, so none was used.',
  spend_refused: 'The tests failed. The paid model was not used because of a spending cap.',
  escalation_failed: 'The tests failed and the stronger model returned an error.',
  escalated_verified: 'The stronger model fixed it and the tests passed.',
  escalated_still_failing: 'The stronger model tried, but the tests still fail.',
  escalated_not_verified: 'The stronger model answered, but the code could not be run here.',
  privacy_blocks_paid_escalation: 'The tests failed. The privacy level in use does not allow paid models, so none was used.',
  airplane_blocks_paid_escalation: 'The tests failed. Airplane Mode is on, so the paid model was not used. Turn it off in Settings → Airplane Mode to use it.',
};

export const CodexWorkspaceView: React.FC<CodexWorkspaceViewProps> = ({ activeSessionId, privacyClass }) => {
  const [prompt, setPrompt] = useState(
    'Write a Python function `dfs(graph, start)` that returns nodes in depth-first traversal order. Return ONLY a single ```python code block.'
  );
  const [testCode, setTestCode] = useState(
    "g = {'A':['B','C'],'B':['D'],'C':['E'],'D':[],'E':[]}\nassert dfs(g, 'A') == ['A','B','D','C','E']"
  );
  const [running, setRunning] = useState(false);
  const [result, setResult] = useState<CascadeResult | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [permMode, setPermMode] = useState<string>('supervised');
  const [searchQuery, setSearchQuery] = useState('');
  const [searchHits, setSearchHits] = useState<Array<{ hashline_ref: string }>>([]);
  const [checkpointNotice, setCheckpointNotice] = useState<string | null>(null);
  // Draft model comes from Settings > Utility models. The stronger model is
  // optional and empty by default; paid escalation is off by default.
  const [strongProvider, setStrongProvider] = useState('');
  const [strongModel, setStrongModel] = useState('');
  const [allowPaid, setAllowPaid] = useState(false);

  const threadId = activeSessionId || 'codex-default';

  const updatePermission = async (mode: string) => {
    setPermMode(mode);
    try {
      await fetch(`/api/threads/${encodeURIComponent(threadId)}/permission`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ mode }),
      });
    } catch {
      // ignore offline
    }
  };

  const createCheckpoint = async () => {
    setCheckpointNotice('Saving synchronized code + chat checkpoint…');
    try {
      const res = await fetch('/api/checkpoints', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          session_id: threadId,
          label: `Codex Snapshot ${new Date().toLocaleTimeString()}`,
        }),
      });
      const data = await res.json();
      setCheckpointNotice(
        res.ok
          ? `Checkpoint saved (${data.git_head || 'workspace'} · ${data.event_count} events)`
          : data.error || 'Checkpoint failed'
      );
    } catch (e) {
      setCheckpointNotice(String(e));
    }
  };

  const runFastSearch = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!searchQuery.trim()) return;
    try {
      const res = await fetch('/api/tools/search', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ query: searchQuery, max_matches: 8 }),
      });
      const data = await res.json();
      if (res.ok) setSearchHits(data.matches || []);
    } catch {
      // ignore
    }
  };

  const runCascade = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!prompt.trim() || running) return;
    setRunning(true);
    setError(null);
    try {
      const res = await fetch('/api/cascade/solve', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          prompt,
          test_code: testCode,
          ...(strongProvider.trim() && strongModel.trim()
            ? { strong_provider: strongProvider.trim(), strong_model: strongModel.trim() }
            : {}),
          allow_paid_escalation: allowPaid,
          privacy_class: privacyClass,
        }),
      });
      const data = await res.json();
      if (!res.ok) {
        setError(data.error || `HTTP ${res.status}`);
      } else {
        setResult(data);
      }
    } catch (err) {
      setError(String(err));
    } finally {
      setRunning(false);
    }
  };

  return (
    <div className="workspace-body codex-split" style={{ height: '100%' }}>
      <div className="content-scroll" style={{ flex: 1 }}>
        <div className="container-wide" style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
          {/* T3 Code Permission Mode + Pi Kit Rewind + OMP Hashline Search Toolbar */}
          <div className="card" style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: 10, justifyContent: 'space-between' }}>
            <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
              <span style={{ fontSize: 12.5, fontWeight: 600 }}>Permission Mode:</span>
              <select
                aria-label="Thread Permission Mode"
                value={permMode}
                onChange={(e) => updatePermission(e.target.value)}
                style={{ padding: '6px 10px', borderRadius: 999, border: '1px solid var(--border)', background: 'var(--bg-surface-subtle)', fontSize: 12.5 }}
              >
                <option value="supervised">Supervised (Ask All)</option>
                <option value="auto_accept_edits">Auto-Accept Edits</option>
                <option value="auto">Auto (Guard Risky Ops)</option>
                <option value="full_access">Full Access (Worktree)</option>
              </select>
              <button type="button" className="btn" onClick={createCheckpoint} style={{ fontSize: 12.5 }}>
                Save Rewind Checkpoint
              </button>
              {checkpointNotice && (
                <span style={{ fontSize: 12, color: 'var(--text-secondary)' }}>{checkpointNotice}</span>
              )}
            </div>
            <form onSubmit={runFastSearch} style={{ display: 'flex', gap: 6, alignItems: 'center' }}>
              <input
                type="text"
                value={searchQuery}
                onChange={(e) => setSearchQuery(e.target.value)}
                placeholder="Fast Hashline search..."
                style={{ padding: '6px 10px', borderRadius: 999, border: '1px solid var(--border)', background: 'var(--bg-surface-subtle)', fontSize: 12.5, width: 180 }}
              />
              <button type="submit" className="btn" style={{ fontSize: 12.5 }}>Search</button>
            </form>
            {searchHits.length > 0 && (
              <div className="mono" style={{ width: '100%', fontSize: 11.5, background: 'var(--bg-surface-subtle)', padding: 8, borderRadius: 8, overflowX: 'auto' }}>
                {searchHits.map((h, i) => (
                  <div key={i}>{h.hashline_ref}</div>
                ))}
              </div>
            )}
          </div>

          <div className="card">
            <div className="card-header">
              <div>
                <h2 className="card-title" style={{ fontSize: 17 }}>Codex Workspace — Verifier-Gated Cascade</h2>
                <p style={{ margin: '4px 0 0', fontSize: 13, color: 'var(--text-secondary)' }}>
                  Your draft model (Settings › Utility models) writes the code, the local sandbox runs your tests, and only a
                  failed test can send it to the stronger model. A paid model is used only if you allow it below.
                </p>
              </div>
            </div>

            <form onSubmit={runCascade} style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
              <label style={{ fontSize: 12.5, fontWeight: 500 }}>
                Coding Task Specification
                <textarea
                  value={prompt}
                  onChange={(e) => setPrompt(e.target.value)}
                  rows={3}
                  style={{
                    width: '100%',
                    marginTop: 4,
                    padding: 10,
                    borderRadius: 10,
                    border: '1px solid var(--border)',
                    background: 'var(--bg-surface-subtle)',
                    fontSize: 13,
                  }}
                />
              </label>
              <label style={{ fontSize: 12.5, fontWeight: 500 }}>
                Local Sandbox Verification Tests (Python)
                <textarea
                  value={testCode}
                  onChange={(e) => setTestCode(e.target.value)}
                  rows={2}
                  style={{
                    width: '100%',
                    marginTop: 4,
                    padding: 10,
                    borderRadius: 10,
                    border: '1px solid var(--border)',
                    background: 'var(--bg-surface-subtle)',
                    fontFamily: 'var(--font-mono)',
                    fontSize: 12,
                  }}
                />
              </label>
              <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8, alignItems: 'center', fontSize: 12.5 }}>
                <span style={{ fontWeight: 500 }}>Stronger model (optional):</span>
                <input
                  aria-label="Stronger model provider"
                  placeholder="provider, e.g. ollama"
                  value={strongProvider}
                  onChange={(e) => setStrongProvider(e.target.value)}
                  style={{ padding: '6px 10px', borderRadius: 8, border: '1px solid var(--border)', background: 'var(--bg-surface-subtle)', fontSize: 12.5, width: 160 }}
                />
                <input
                  aria-label="Stronger model name"
                  placeholder="model"
                  value={strongModel}
                  onChange={(e) => setStrongModel(e.target.value)}
                  style={{ padding: '6px 10px', borderRadius: 8, border: '1px solid var(--border)', background: 'var(--bg-surface-subtle)', fontSize: 12.5, width: 200 }}
                />
                <label style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                  <input type="checkbox" checked={allowPaid} onChange={(e) => setAllowPaid(e.target.checked)} />
                  Allow paid escalation (costs money; this run is capped at $0.50 and 8 calls unless the owner set other limits)
                </label>
              </div>
              <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8 }}>
                <button type="submit" className="btn primary" disabled={running}>
                  {running ? 'Drafting & Verifying…' : 'Solve & Verify in Sandbox'}
                </button>
              </div>
            </form>
          </div>

          {/* Both places are here before their words are, so that they are read out. */}
          <div role="alert">
            {error && (
              <div className="card" style={{ borderColor: 'var(--danger-text)', color: 'var(--danger-text)' }}>
                {error}
              </div>
            )}
          </div>
          <div role="status">{result?.stopped_why && <div className="card">{result.stopped_why}</div>}</div>

          {result && (
            <div className="card" style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
              <div className="card-header">
                <h3 className="card-title">
                  {result.passed
                    ? 'Verified PASS'
                    : result.verification === 'not_verified'
                      ? 'Not verified (code was not run)'
                      : 'Verification Failed'}{' '}
                  · {result.final_model}
                </h3>
                <span className={`badge ${result.passed ? 'local' : 'api'}`}>
                  {result.passed
                    ? result.escalated
                      ? 'Escalated & Repaired'
                      : 'Solved on Tier 1'
                    : result.verification === 'not_verified'
                      ? result.escalated
                        ? 'Escalated · not verified'
                        : 'Tier 1 · not verified'
                      : result.escalated
                        ? 'Escalated · still failing'
                        : 'Tier 1 · failing'}
                </span>
              </div>
              {result.stopped_reason && !result.stopped_why && (
                <div style={{ fontSize: 13 }}>{STOP_TEXT[result.stopped_reason] || result.stopped_reason}</div>
              )}
              {result.escalation_error && (
                <div style={{ fontSize: 12.5, color: 'var(--danger-text)' }}>{result.escalation_error}</div>
              )}
              {!result.passed && result.verifier_output && (
                <div style={{ fontSize: 12, color: 'var(--text-secondary)', whiteSpace: 'pre-wrap' }}>
                  {result.verifier_output}
                </div>
              )}
              <div className="mono" style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
                {speedLabel(result.effective_tok_per_sec, undefined, result.total_output_tokens)} · {result.wall_ms}ms · {result.total_input_tokens} in / {result.total_output_tokens} out · ${result.total_cost_usd.toFixed(5)}
              </div>
              <MarkdownRenderer content={'```python\n' + result.code + '\n```'} />
            </div>
          )}
        </div>
      </div>

      {/* Always-open Codex Terminal right beside the editor */}
      <CodexTerminalDrawer open={true} onClose={() => {}} sessionId={activeSessionId} />
    </div>
  );
};
