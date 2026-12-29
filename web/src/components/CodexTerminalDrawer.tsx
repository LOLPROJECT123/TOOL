import React, { useState, useRef, useEffect } from 'react';

interface TerminalEntry {
  id: string;
  command: string;
  status: 'ok' | 'blocked' | 'approval_required' | 'error';
  stdout: string;
  stderr?: string;
  approvalCode?: string;
  approvalId?: string;
  bindingNote?: string;
  summary: string;
  ts: string;
}

interface CodexTerminalDrawerProps {
  open: boolean;
  onClose: () => void;
  sessionId?: string | null;
}

const QUICK_CMDS = [
  { label: 'List files', cmd: 'ls -la' },
  { label: 'Git status', cmd: 'git status -s' },
  { label: 'System info', cmd: 'uname -a' },
  { label: 'Disk free', cmd: 'df -h .' },
];

/// The labelled approval code field of one waiting command, with the
/// gateway's note about what the approval is tied to, when it sent one.
export const TerminalApprovalRow: React.FC<{
  entryId: string;
  note?: string;
  code: string;
  onCode: (code: string) => void;
  onApprove: () => void;
}> = ({ entryId, note, code, onCode, onApprove }) => {
  const inputId = `term-code-${entryId}`;
  const noteId = note ? `term-note-${entryId}` : undefined;
  return (
    <div className="term-approval-row">
      <label htmlFor={inputId}>Enter the single-use code (Terminal tab, under Needs you, in “Requests and codes”: Show code):</label>
      {note ? (
        <span id={noteId} style={{ flexBasis: '100%', color: '#94a3b8' }}>
          {note}
        </span>
      ) : null}
      <input
        id={inputId}
        type="text"
        className="term-approval-input"
        placeholder="approval code"
        aria-describedby={noteId}
        value={code}
        onChange={(e) => onCode(e.target.value)}
      />
      <button type="button" className="btn-primary-sm" onClick={onApprove}>
        Approve
      </button>
    </div>
  );
};

export const CodexTerminalDrawer: React.FC<CodexTerminalDrawerProps> = ({
  open,
  onClose,
  sessionId,
}) => {
  const [command, setCommand] = useState('');
  const [sandboxMode, setSandboxMode] = useState<'read_only' | 'workspace_write' | 'full_access'>('workspace_write');
  const [approvalPolicy, setApprovalPolicy] = useState<'untrusted' | 'on_request' | 'never'>('on_request');
  const [running, setRunning] = useState(false);
  const [entries, setEntries] = useState<TerminalEntry[]>([
    {
      id: 'welcome',
      command: 'harness terminal --ready',
      status: 'ok',
      stdout: 'Integrated Codex-style sandboxed terminal ready.\nCommands execute inside harnessd with credential env stripping & immutable audit logging.',
      summary: 'Sandbox ready (Workspace Write · On Request)',
      ts: new Date().toLocaleTimeString(),
    },
  ]);
  const [approvalInput, setApprovalInput] = useState<Record<string, string>>({});
  const scrollRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (scrollRef.current) {
      scrollRef.current.scrollTop = scrollRef.current.scrollHeight;
    }
  }, [entries, open]);

  if (!open) return null;

  const runCommand = async (cmdText?: string) => {
    const cmd = (cmdText ?? command).trim();
    if (!cmd || running) return;
    if (!cmdText) setCommand('');
    setRunning(true);

    try {
      const res = await fetch('/api/sandbox/exec', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          command: cmd,
          tool_name: 'shell_exec',
          actor: 'owner',
          source_trust: 'user',
          sandbox_mode: sandboxMode,
          approval_policy: approvalPolicy,
          session_id: sessionId || 'terminal',
        }),
      });
      const data = await res.json();
      const id = `${Date.now()}-${Math.random().toString(36).slice(2, 6)}`;

      if (data.status === 'approval_required' || data.approval_required) {
        setEntries((prev) => [
          ...prev,
          {
            id,
            command: cmd,
            status: 'approval_required',
            stdout: data.reason || 'This command needs your one-time 8-character approval code before running.',
            approvalId: data.approval?.id,
            bindingNote: typeof data.approval?.binding_note === 'string' ? data.approval.binding_note : undefined,
            summary: 'Waiting for owner approval code (see “Requests and codes” under Needs you)',
            ts: new Date().toLocaleTimeString(),
          },
        ]);
      } else if (!res.ok || data.blocked || data.status === 'blocked') {
        setEntries((prev) => [
          ...prev,
          {
            id,
            command: cmd,
            status: 'blocked',
            stdout: data.error || data.reason || data.stderr || 'Blocked by sandbox safety policy.',
            summary: 'Blocked by sandbox policy',
            ts: new Date().toLocaleTimeString(),
          },
        ]);
      } else {
        setEntries((prev) => [
          ...prev,
          {
            id,
            command: cmd,
            status: 'ok',
            stdout: data.stdout || '(command completed with no output)',
            stderr: data.stderr || '',
            summary: `Exit ${data.exit_code ?? 0} · ${data.duration_ms ?? 0}ms`,
            ts: new Date().toLocaleTimeString(),
          },
        ]);
      }
    } catch (err) {
      setEntries((prev) => [
        ...prev,
        {
          id: `${Date.now()}`,
          command: cmd,
          status: 'error',
          stdout: `Could not reach harnessd sandbox: ${String(err)}`,
          summary: 'Connection error',
          ts: new Date().toLocaleTimeString(),
        },
      ]);
    } finally {
      setRunning(false);
    }
  };

  const submitApproval = async (entry: TerminalEntry) => {
    const code = (approvalInput[entry.id] || '').trim();
    if (!code) return;
    try {
      // Approval separation: the code comes from the owner's list of waiting
      // requests (never from the exec response). Re-run the
      // original command presenting the single-use code.
      const res = await fetch('/api/sandbox/exec', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          command: entry.command,
          tool_name: 'shell_exec',
          actor: 'owner',
          source_trust: 'user',
          sandbox_mode: sandboxMode,
          approval_policy: approvalPolicy,
          approval_code: code,
          approver: 'owner',
          session_id: sessionId || 'terminal',
        }),
      });
      const data = await res.json();
      setEntries((prev) => [
        ...prev,
        {
          id: `${Date.now()}-approved`,
          command: `approve ${code}`,
          status: res.ok ? 'ok' : 'blocked',
          stdout: res.ok && data.status === 'executed'
            ? (data.stdout || data.message || 'Approved and executed cleanly.')
            : (data.error || 'Approval rejected (bare "yes" is never accepted).'),
          summary: res.ok && data.status === 'executed' ? 'Approved' : 'Rejected',
          ts: new Date().toLocaleTimeString(),
        },
      ]);
    } catch (e) {
      setEntries((prev) => [
        ...prev,
        {
          id: `${Date.now()}-err`,
          command: `approve ${code}`,
          status: 'error',
          stdout: String(e),
          summary: 'Error',
          ts: new Date().toLocaleTimeString(),
        },
      ]);
    }
  };

  return (
    <section className="codex-terminal" aria-label="Integrated Terminal">
      <div className="codex-terminal-header">
        <div className="codex-terminal-title">
          <span className="status-dot ok" />
          <strong>Codex Terminal</strong>
          <span className="pill-subtle">Sandboxed</span>
        </div>
        <div className="codex-terminal-controls">
          <select
            aria-label="Sandbox mode"
            value={sandboxMode}
            onChange={(e) => setSandboxMode(e.target.value as 'read_only' | 'workspace_write' | 'full_access')}
            className="mini-select"
          >
            <option value="read_only">Read Only</option>
            <option value="workspace_write">Workspace Write</option>
            <option value="full_access">Full Access</option>
          </select>
          <select
            aria-label="Approval policy"
            value={approvalPolicy}
            onChange={(e) => setApprovalPolicy(e.target.value as 'untrusted' | 'on_request' | 'never')}
            className="mini-select"
          >
            <option value="untrusted">Ask Always</option>
            <option value="on_request">Ask on Risk</option>
            <option value="never">Auto (Sandbox)</option>
          </select>
          <button type="button" className="btn-ghost-sm" onClick={() => setEntries([])}>
            Clear
          </button>
          <button type="button" className="btn-ghost-sm" onClick={onClose}>
            Hide ✕
          </button>
        </div>
      </div>

      <div className="codex-quick-bar">
        {QUICK_CMDS.map((q) => (
          <button
            key={q.cmd}
            type="button"
            className="quick-chip"
            onClick={() => runCommand(q.cmd)}
            disabled={running}
          >
            {q.label}
          </button>
        ))}
      </div>

      <div className="codex-terminal-log" ref={scrollRef}>
        {entries.map((entry) => (
          <div key={entry.id} className={`term-entry term-${entry.status}`}>
            <div className="term-cmd-line">
              <span className="term-prompt">$</span>
              <code className="term-cmd">{entry.command}</code>
              <span className="term-meta">{entry.summary} · {entry.ts}</span>
            </div>
            <pre className="term-out">{entry.stdout}</pre>
            {entry.stderr ? <pre className="term-err">{entry.stderr}</pre> : null}
            {entry.status === 'approval_required' ? (
              <TerminalApprovalRow
                entryId={entry.id}
                note={entry.bindingNote}
                code={approvalInput[entry.id] || ''}
                onCode={(code) => setApprovalInput((prev) => ({ ...prev, [entry.id]: code }))}
                onApprove={() => submitApproval(entry)}
              />
            ) : null}
          </div>
        ))}
      </div>

      <form
        className="codex-terminal-input-row"
        onSubmit={(e) => {
          e.preventDefault();
          runCommand();
        }}
      >
        <span className="term-prompt">$</span>
        <input
          type="text"
          value={command}
          onChange={(e) => setCommand(e.target.value)}
          placeholder="Run a shell command in the sandbox (e.g. ls -la, git status, python3 --version)..."
          disabled={running}
        />
        <button type="submit" className="btn-primary-sm" disabled={running || !command.trim()}>
          {running ? 'Running…' : 'Run'}
        </button>
      </form>
    </section>
  );
};
