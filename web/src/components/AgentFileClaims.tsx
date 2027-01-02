import { useState } from 'react';
import { answerLost } from '../mobile/shell/reach';
import { lists, readNote, useRead } from './readOrSay';

// Files agents have claimed (#33). The owner sees every claim and can release
// one; nothing is claimed from here.

interface Claim {
  id: string;
  path: string;
  agent: string;
  session_id: string;
  chat: string | null;
  until: string;
}

/** Closed until asked for, and nothing is read before that. */
export function AgentFileClaims() {
  const [open, setOpen] = useState(false);
  const [said, setSaid] = useState('');
  const [releasing, setReleasing] = useState('');
  const claims = useRead<{ claims: Claim[] }>(open ? '/api/agents/claims/all' : null, (body) => lists(body, 'claims'));

  const release = async (claim: Claim) => {
    setReleasing(claim.id);
    setSaid('');
    let status: number | null = null;
    let body: { released?: unknown; error?: unknown } | null = null;
    try {
      const res = await fetch('/api/agents/claims/free', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ id: claim.id }),
      });
      status = res.status;
      body = await res.json().catch(() => null);
    } catch {
      // No answer at all: `status` stays null.
    }
    if (status === 200 && typeof body?.released === 'boolean') {
      setSaid(body.released ? '' : `The claim on ${claim.path} had already ended.`);
    } else if (status === 200 || answerLost(status)) {
      setSaid(`Could not confirm that ${claim.path} was released. Look at the list before you try again.`);
    } else {
      setSaid(`${claim.path} was not released.${typeof body?.error === 'string' ? ` ${body.error}` : ''}`);
    }
    await claims.again();
    setReleasing('');
  };

  return (
    <div>
      <h4>Files agents have claimed</h4>
      <button type="button" className="btn sm" aria-expanded={open} onClick={() => setOpen((o) => !o)}>
        {open ? 'Hide claimed files' : 'Show claimed files'}
      </button>
      {open && (
        <div style={{ marginTop: 8 }}>
          <p style={{ fontSize: 12 }}>While a claim holds, other agents' file tools leave the file alone. You are not held back.</p>
          <button type="button" className="btn sm" onClick={() => void claims.again()}>
            Read again
          </button>
          {/* Always here, so that what appears in it is announced. */}
          <div role="status" style={{ fontSize: 12 }}>
            {said && <p>{said}</p>}
          </div>
          {readNote([['the claimed files', claims]], !!claims.data?.claims.length)}
          {!claims.data && !claims.problem && <p style={{ fontSize: 12 }}>Reading the claimed files…</p>}
          {claims.data && !claims.problem && claims.data.claims.length === 0 && <p style={{ fontSize: 12 }}>No files are claimed.</p>}
          {claims.data?.claims.map((c) => (
            <div key={c.id} style={{ borderTop: '1px solid var(--border)', padding: '6px 0' }}>
              <span style={{ wordBreak: 'break-word' }}>{c.path}</span>
              <span style={{ fontSize: 12 }}>
                {` · ${c.agent} · ${c.chat || c.session_id.slice(0, 8)} · until ${new Date(c.until).toLocaleTimeString()} `}
              </span>
              <button
                type="button"
                className="btn sm"
                aria-disabled={releasing !== ''}
                onClick={() => {
                  if (releasing === '') void release(c);
                }}
              >
                {releasing === c.id ? 'Releasing…' : 'Release'}
              </button>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
