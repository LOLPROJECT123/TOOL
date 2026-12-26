import React, { useEffect, useRef, useState } from 'react';
import { MarkdownRenderer } from './MarkdownRenderer';
import { lists, readNote, readOnce, useRead, type Problem } from './readOrSay';
import { BOT_STOP_FAILED, CHANNEL_STOPPED, isStoppedReply, MAY_STILL_RUN, NOTHING_SENT, Run, STILL_RUNNING } from '../stops';
import { arrived, clearAcceptedInput, notTaken, postMessage, silentBots } from './botSend';
import { BAD_LIMIT, limitText, NO_LIMIT, readLimit, saveLimit, UNCONFIRMED_LIMIT, unconfirmedText, usedText, ZERO_NOTE } from './botLimit';

interface Member {
  id: string;
  handle: string;
  display_name: string;
  kind: string;
  role: string;
  /** Null when it could not be read. */
  monthly_budget_usd: number | null;
  /** False: nothing records what this member spends. */
  spend_tracked: boolean;
  /** This calendar month (UTC); null when it is not tracked or could not be read. */
  spent_this_month_usd: number | null;
  unconfirmed_usd: number | null;
  /** The bot this member is, when it is one. */
  bot_id?: string | null;
  can_use_shared_keys: boolean;
  can_use_local_gpu: boolean;
}

interface UnlimitedBot {
  id: string;
  name: string;
  spent_this_month_usd: number | null;
  unconfirmed_usd: number | null;
}

interface TeamRead {
  members: Member[];
  total_pool_budget_usd?: number | null;
  total_pool_spent_usd?: number | null;
  total_pool_unconfirmed_usd?: number | null;
  bots_without_limit?: UnlimitedBot[];
}

interface Channel {
  id: string;
  name: string;
  topic: string;
  owner_bot_id: string;
  member_bot_ids: string[];
  status: string;
}

interface ChannelMsg {
  id: string;
  sender_handle: string;
  sender_kind: string;
  content: string;
  mentioned_handles: string[];
  cost_usd: number;
  created_at: string;
}

interface Ticket {
  id: string;
  title: string;
  description: string;
  status: string;
  assignee_handle: string;
  assignee_kind: string;
}

const LOST_CHANNEL = 'Could not confirm that a channel was made. Your message was not sent.';

export const TeamWorkspacePanel: React.FC = () => {
  // The channel whose messages were last read, and why reading them failed.
  const [readChannel, setReadChannel] = useState('');
  const [lost, setLost] = useState<{ problem: Problem | null; why: string; reading: boolean }>({ problem: null, why: '', reading: false });
  const newestMessages = useRef(0);
  // Saved limits the list has not been read with yet.
  const [savedLimits, setSavedLimits] = useState<Record<string, number>>({});
  // By bot: what was typed (absent: the stored figure), what was said of the
  // last save, and the one being saved.
  const [limitDrafts, setLimitDrafts] = useState<Record<string, string>>({});
  const [limitNotes, setLimitNotes] = useState<Record<string, string>>({});
  const [savingLimit, setSavingLimit] = useState('');
  const [activeChannelId, setActiveChannelId] = useState<string>('');
  const [messages, setMessages] = useState<ChannelMsg[]>([]);
  const [msgInput, setMsgInput] = useState('Hey @developer and @researcher, summarize our release readiness.');
  // Why a post to a channel did not go, by channel.
  const [notices, setNotices] = useState<Record<string, string>>({});
  // Said over whichever channel is then shown.
  const [unsure, setUnsure] = useState('');
  // The channel on screen, for answers that arrive after it was left.
  const shownChannel = useRef('');
  // The lines of the channel on screen, as last read. Null when that is not known.
  const known = useRef<{ cid: string; ids: Set<string> } | null>(null);
  const [sending, setSending] = useState(false);
  const [stopping, setStopping] = useState(false);
  // What a Stop did, for the channel it was said about ('' for none yet).
  const [stopNote, setStopNote] = useState<{ cid: string; text: string; failed?: boolean } | null>(null);
  // The channel whose post is running: Stop is shown there only.
  const [workingChannel, setWorkingChannel] = useState('');
  // The post a Stop would end, and its channel once known.
  const running = useRef<{ run: Run; cid: string; sentText: string } | null>(null);
  const messageRef = useRef<HTMLInputElement>(null);

  const [newTicketTitle, setNewTicketTitle] = useState('');
  const [newTicketAssignee, setNewTicketAssignee] = useState('developer');

  const [newMemberHandle, setNewMemberHandle] = useState('');
  const [newMemberName, setNewMemberName] = useState('');
  const [newMemberCap, setNewMemberCap] = useState('5.00');

  // Each read fails or succeeds on its own. After a failure what was read
  // before stays, marked as older; null means nothing has been read.
  const team = useRead<TeamRead>(
    '/api/workspace/members',
    (b) => lists(b, 'members'),
    (read) => read && setSavedLimits({}),
  );
  const rooms = useRead<{ channels: Channel[] }>(
    '/api/channels',
    (b) => lists(b, 'channels'),
    (read) => read?.channels.length && setActiveChannelId((open) => open || read.channels[0].id),
  );
  const board = useRead<{ tickets: Ticket[] }>('/api/tickets', (b) => lists(b, 'tickets'));
  const members = team.data?.members ?? null;
  const poolBudget = team.data?.total_pool_budget_usd ?? null;
  const poolSpent = team.data?.total_pool_spent_usd ?? null;
  const poolUnconfirmed = team.data?.total_pool_unconfirmed_usd ?? null;
  const unlimitedBots = team.data?.bots_without_limit ?? [];
  const channels = rooms.data?.channels ?? null;
  const tickets = board.data?.tickets ?? null;

  const loadAll = async () => {
    await Promise.all([team.again(), rooms.again(), board.again()]);
  };

  useEffect(() => {
    shownChannel.current = activeChannelId;
    setMessages([]);
    setReadChannel('');
    setLost({ problem: null, why: '', reading: false });
    if (activeChannelId) void loadMessages(activeChannelId);
  }, [activeChannelId]);

  const loadMessages = async (cid: string) => {
    // A post made in another channel can end now; its read must not count as
    // the newest one, or the answer for the channel on screen would be dropped.
    if (shownChannel.current !== cid) return;
    const mine = ++newestMessages.current;
    setLost((l) => ({ ...l, reading: true }));
    const { data, problem, why } = await readOnce<{ messages: ChannelMsg[] }>(`/api/channels/${encodeURIComponent(cid)}/messages`, (b) => lists(b, 'messages'));
    // Another channel was opened, or a newer read made, meanwhile.
    if (shownChannel.current !== cid || mine !== newestMessages.current) return;
    setLost({ problem, why, reading: false });
    // Lines this browser may no longer see are taken off.
    if (problem && problem !== 'failed') setMessages([]);
    if (!data) return;
    setMessages(data.messages);
    setReadChannel(cid);
    known.current = { cid, ids: new Set(data.messages.map((m) => m.id)) };
  };

  const setNotice = (cid: string, notice: string) => setNotices((all) => ({ ...all, [cid]: notice }));

  const ensureDefaultChannel = async (): Promise<string> => {
    if (activeChannelId) return activeChannelId;
    let res: Response | null = null;
    let created: Channel | null = null;
    try {
      res = await fetch('/api/channels', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          name: 'general-team',
          topic: 'Humans + Bots collaborating with @mentions',
          owner_bot_id: 'superbot',
          member_bot_ids: ['superbot', 'developer', 'researcher', 'inbox'],
        }),
      });
      created = await res.json();
    } catch {
      // Lost, unless the status below says that it was refused.
    }
    if (!res?.ok || !created?.id) {
      // It may have been made all the same: the list says, and a second post
      // then goes to it instead of making another.
      await loadAll();
      throw new Error((!res || res.ok) && !created ? LOST_CHANNEL : 'Could not send: no channel could be opened.');
    }
    await loadAll();
    shownChannel.current = created.id;
    // A channel just made has no lines yet.
    known.current = { cid: created.id, ids: new Set() };
    setActiveChannelId(created.id);
    return created.id;
  };

  const release = () => {
    running.current = null;
    setSending(false);
    setStopping(false);
  };

  // What is stored may have changed, whether the bots answered or were stopped.
  const reload = (cid: string) => Promise.all([loadMessages(cid), loadAll()]);

  const postChannelMessage = async (e: React.FormEvent) => {
    e.preventDefault();
    const sentText = msgInput;
    if (!sentText.trim() || sending) return;
    // With the channels not read, posting would make another "general-team".
    if (!activeChannelId && (!rooms.data || rooms.problem)) {
      // "Try again" is there only after a read that failed.
      const why =
        rooms.problem === 'signed-out' ? 'this browser is not signed in. Sign in again.'
          : rooms.problem === 'not-allowed' ? 'you are not allowed to see the list of channels.'
            : rooms.problem && !rooms.reading ? 'the list of channels has not been read. Try again above first.'
              : 'the list of channels is still being read.';
      setNotice('', `Could not send: ${why}`);
      return;
    }
    setUnsure('');
    const run = new Run();
    const current = { run, cid: '', sentText };
    running.current = current;
    setNotice(activeChannelId, '');
    setWorkingChannel(activeChannelId);
    setSending(true);
    setStopNote(null);
    try {
      let cid: string;
      try {
        cid = await ensureDefaultChannel();
      } catch (err) {
        if (run.over) return;
        if (err instanceof Error && err.message === LOST_CHANNEL) setUnsure(LOST_CHANNEL);
        else setNotice(activeChannelId, 'Could not send: no channel could be opened.');
        return;
      }
      // Stopped before it was sent.
      if (run.over) return;
      current.cid = cid;
      setWorkingChannel(cid);
      // The ids read before this post. A later post needs a later read.
      const before = known.current?.cid === cid ? known.current.ids : null;
      known.current = null;
      const result = await postMessage(
        `/api/channels/${encodeURIComponent(cid)}/messages`,
        { sender_handle: 'you', sender_kind: 'human', content: sentText },
        run.headers(),
      );
      // Already stopped: nothing that comes now is shown.
      if (run.over) return;
      const stopped = isStoppedReply(result.status, result.data);
      // A lost answer can leave the post in the channel.
      const there =
        !result.sent &&
        !result.reason &&
        result.data?.held_back !== true &&
        (await arrived(
          `/api/channels/${encodeURIComponent(cid)}/messages`,
          before,
          (m) => m.sender_kind === 'human' && m.content.trim() === sentText.trim(),
        ));
      // A Stop during that read says what happened.
      if (run.over) return;
      // The box is emptied only of what was posted.
      if (stopped || result.sent || there) setMsgInput((prev) => clearAcceptedInput(prev, sentText));
      // A lost answer: the gateway may still be at it.
      const lost = !result.sent && !result.reason && result.data?.held_back !== true;
      const said = there ? 'Your post is in the channel, but the answer was lost. Bots you named may have replied or may still be working. A paid model may still bill it.' : result.reason ? result.notice : notTaken(result, there);
      if (stopped) setStopNote({ cid, text: CHANNEL_STOPPED });
      else if (result.sent) setNotice(cid, silentBots(result.data?.agent_errors));
      else {
        // A notice for a stored post already says that the bots may still be working.
        const more = !lost ? '' : said === result.notice ? MAY_STILL_RUN : there === null ? STILL_RUNNING : '';
        setNotice(cid, more ? `${said} ${more}` : said);
      }
      await reload(cid);
    } finally {
      run.finish();
      if (running.current === current) {
        release();
        // The post is over: "could not confirm the stop" is no longer the news.
        setStopNote((note) => (note?.failed ? null : note));
      }
    }
  };

  const stop = async () => {
    const current = running.current;
    if (!current) return;
    setStopNote(null);
    messageRef.current?.focus();
    const result = await current.run.stop(() => setStopping(true));
    if (result === null || running.current !== current) return;
    if (result === 'unsent') {
      release();
      setStopNote({ cid: current.cid, text: NOTHING_SENT });
      return;
    }
    if (result === 'stopped') {
      release();
      setStopNote({ cid: current.cid, text: CHANNEL_STOPPED });
      setMsgInput((prev) => clearAcceptedInput(prev, current.sentText));
      await reload(current.cid);
      return;
    }
    setStopping(false);
    if (result === 'failed') setStopNote({ cid: current.cid, text: BOT_STOP_FAILED, failed: true });
  };

  const createTicket = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!newTicketTitle.trim()) return;
    await fetch('/api/tickets', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        title: newTicketTitle,
        assignee_handle: newTicketAssignee,
        assignee_kind: newTicketAssignee === 'you' ? 'human' : 'agent',
      }),
    });
    setNewTicketTitle('');
    await loadAll();
  };

  const advanceTicket = async (t: Ticket) => {
    // The next status is worked out from the list, which may be out of date
    // after a failed read; the gateway stores what it is sent.
    if (board.problem) return;
    const order = ['todo', 'in_progress', 'review', 'done'];
    const next = order[(order.indexOf(t.status) + 1) % order.length];
    await fetch(`/api/tickets/${encodeURIComponent(t.id)}/update`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ status: next }),
    });
    await loadAll();
  };

  const submitLimit = async (e: React.FormEvent, botId: string, text: string) => {
    e.preventDefault();
    if (savingLimit) return;
    const limit = readLimit(text);
    if (limit === null) {
      setLimitNotes((all) => ({ ...all, [botId]: BAD_LIMIT }));
      return;
    }
    setSavingLimit(botId);
    setLimitNotes((all) => ({ ...all, [botId]: '' }));
    const outcome = await saveLimit(botId, limit);
    // Kept on screen if the list cannot be read after this.
    const kept = outcome.limit;
    if (kept !== undefined) setSavedLimits((all) => ({ ...all, [botId]: kept }));
    // Saved or not known: what is stored is read again, and shown.
    await loadAll();
    // A refused figure stays in the field; otherwise the field shows what is stored.
    if (outcome.saved || outcome.said === UNCONFIRMED_LIMIT) {
      setLimitDrafts((all) => Object.fromEntries(Object.entries(all).filter(([id]) => id !== botId)));
    }
    setLimitNotes((all) => ({ ...all, [botId]: outcome.said }));
    setSavingLimit('');
  };

  // `stored` is null for a bot without a limit.
  const limitControl = (botId: string, name: string, stored: number | null) => {
    const draft = limitDrafts[botId];
    const text = draft ?? (stored === null ? null : String(stored));
    return (
      <div style={{ width: '100%', display: 'flex', flexWrap: 'wrap', justifyContent: 'flex-end', alignItems: 'center', gap: 6 }}>
        {text === null ? (
          <button type="button" className="btn sm" onClick={() => setLimitDrafts((all) => ({ ...all, [botId]: '' }))}>
            Set a limit
          </button>
        ) : (
          <form onSubmit={(e) => submitLimit(e, botId, text)} style={{ display: 'flex', gap: 6, alignItems: 'center' }}>
            <label style={{ display: 'flex', gap: 6, alignItems: 'center', fontSize: 12 }}>
              Monthly limit
              <input
                type="text"
                inputMode="decimal"
                aria-label={`Monthly limit in dollars for ${name}`}
                className="text-input"
                style={{ width: 90 }}
                value={text}
                onChange={(e) => setLimitDrafts((all) => ({ ...all, [botId]: e.target.value }))}
              />
            </label>
            {/* An untyped figure from before a failed read must not be saved over what is stored. */}
            <button type="submit" className="btn sm" disabled={savingLimit !== '' || (draft === undefined && !!team.problem)}>
              {savingLimit === botId ? 'Saving…' : 'Save'}
            </button>
          </form>
        )}
        <span role="status" style={{ width: '100%', textAlign: 'right', fontSize: 11.5, overflowWrap: 'anywhere' }}>
          {limitNotes[botId]}
        </span>
      </div>
    );
  };

  const addMember = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!newMemberHandle.trim() || !newMemberName.trim()) return;
    await fetch('/api/workspace/members', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        handle: newMemberHandle,
        display_name: newMemberName,
        kind: 'human',
        role: 'member',
        // A typed 0 is a limit of 0, not an empty box.
        monthly_budget_usd: Number.isFinite(parseFloat(newMemberCap)) ? parseFloat(newMemberCap) : 5.0,
      }),
    });
    setNewMemberHandle('');
    setNewMemberName('');
    await loadAll();
  };

  // No channel at all is known to have no messages.
  const noMessages = activeChannelId ? readChannel === activeChannelId && !lost.problem : !rooms.problem && channels?.length === 0;
  const ticketsKnown = !!tickets && (tickets.length > 0 || !board.problem);
  const thread = { data: null, ...lost, again: () => loadMessages(activeChannelId) };

  return (
    <div style={{ flex: 1, overflowY: 'auto', padding: 20 }}>
      <div className="container-wide" style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
        {/* Shared Channel with @mention Bot routing */}
        <div className="card">
          <div className="card-header">
            <div>
              <h3 className="card-title">Shared Human + Agent Channel (@mention Routing)</h3>
              <p style={{ margin: '4px 0 0', fontSize: 12.5, color: 'var(--text-secondary)' }}>
                Mention <code>@superbot</code>, <code>@developer</code>, <code>@researcher</code>, or <code>@inbox</code> in a group message to wake those Bots directly inside the thread.
              </p>
            </div>
            {!!channels?.length && (
              <select
                value={activeChannelId}
                onChange={(e) => setActiveChannelId(e.target.value)}
                className="select-pill"
              >
                {channels.map((c) => (
                  <option key={c.id} value={c.id}>
                    #{c.name} (owner: @{c.owner_bot_id})
                  </option>
                ))}
              </select>
            )}
          </div>

          <div style={{ maxHeight: 260, overflowY: 'auto', display: 'flex', flexDirection: 'column', gap: 8, marginBottom: 12 }}>
            {readNote(
              [['the list of channels', rooms], ['the messages of this channel', thread]],
              // Only what failed to be read again is older.
              (rooms.problem === 'failed' && !!channels?.length) ||
                (lost.problem === 'failed' && readChannel === activeChannelId && messages.length > 0),
            )}
            {messages.length === 0 ? (
              <div style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>
                {noMessages && (
                  <>
                    No channel messages yet — send an <code>@developer</code> mention below to kick off a team thread.
                  </>
                )}
              </div>
            ) : (
              messages.map((m) => (
                <div
                  key={m.id}
                  style={{
                    padding: '10px 14px',
                    borderRadius: 12,
                    background: m.sender_kind === 'agent' ? 'var(--bg-surface)' : 'var(--bg-surface-subtle)',
                    border: '1px solid var(--border)',
                    fontSize: 13.5,
                  }}
                >
                  <div style={{ fontSize: 11.5, fontWeight: 600, color: 'var(--text-secondary)', marginBottom: 4 }}>
                    @{m.sender_handle} ({m.sender_kind}) {m.cost_usd > 0 ? `· $${m.cost_usd.toFixed(5)}` : ''}
                  </div>
                  <MarkdownRenderer content={m.content} />
                </div>
              ))
            )}
          </div>

          {(notices[activeChannelId] || unsure) && (
            <div
              role="alert"
              style={{
                fontSize: 12.5,
                color: 'var(--danger-text)',
                background: 'rgba(217, 48, 37, 0.08)',
                border: '1px solid rgba(217, 48, 37, 0.25)',
                borderRadius: 10,
                padding: '7px 12px',
                marginBottom: 8,
              }}
            >
              {notices[activeChannelId] || unsure}
            </div>
          )}

          <form onSubmit={postChannelMessage} style={{ display: 'flex', gap: 8 }}>
            <input
              ref={messageRef}
              type="text"
              className="text-input"
              value={msgInput}
              onChange={(e) => setMsgInput(e.target.value)}
              placeholder="Message team channel with @developer or @researcher..."
              style={{ flex: 1 }}
            />
            {sending && workingChannel === activeChannelId ? (
              <button
                key="stop"
                type="button"
                className="btn"
                disabled={stopping}
                style={{ minHeight: 44, minWidth: 44 }}
                // The second click of a double click on Post lands here.
                onClick={(e) => {
                  if (e.detail < 2) void stop();
                }}
              >
                {stopping ? 'Stopping…' : 'Stop'}
              </button>
            ) : (
              <button key="post" type="submit" className="btn primary" disabled={sending}>
                Post to Channel
              </button>
            )}
          </form>
          <div role="status" aria-live="polite" style={{ fontSize: 12.5, overflowWrap: 'anywhere' }}>
            {sending &&
              (workingChannel !== activeChannelId
                ? `A post to #${channels?.find((c) => c.id === workingChannel)?.name ?? 'another channel'} is still being answered. You can stop it there.`
                : stopping ? 'Stopping…' : 'Dispatching…')}
            {stopNote && (!stopNote.cid || stopNote.cid === activeChannelId) && (
              <span style={stopNote.failed ? { color: 'var(--danger-text)' } : undefined}> {stopNote.text}</span>
            )}
          </div>
        </div>

        <div className="grid-2">
          {/* Shared Usage Pool & Monthly Caps (Paperclip + Buzz) */}
          <div className="card">
            <div className="card-header">
              <h3 className="card-title">Shared Usage Pool &amp; Monthly Caps</h3>
              <span className="badge local">
                {!members ? (
                  'spend and limits not known'
                ) : (
                  <>
                    {typeof poolSpent === 'number' ? `Spent ${usedText(poolSpent)}` : usedText(poolSpent)}
                    {' · '}
                    {typeof poolBudget === 'number' ? `limits add up to ${limitText(poolBudget)}` : 'a limit could not be read'}
                  </>
                )}
              </span>
            </div>
            {readNote([['the team with its spend and limits', team]], !!members)}
            <div style={{ fontSize: 11.5, color: 'var(--text-secondary)', marginBottom: 8 }}>
              Spent this calendar month (UTC). {unconfirmedText(poolUnconfirmed) && `The total ${unconfirmedText(poolUnconfirmed)}. `}
              Limits hold for bots only. {ZERO_NOTE}
            </div>
            <div className="kv-list" style={{ marginBottom: 12 }}>
              {members?.map((m) => (
                <div className="kv-row" key={m.id} style={{ flexWrap: 'wrap' }}>
                  <span>
                    <strong>@{m.handle}</strong> ({m.display_name} · {m.role})
                  </span>
                  <span className="mono">
                    {m.spend_tracked === false ? 'not tracked' : usedText(m.spent_this_month_usd)}
                    {' / '}
                    {limitText(savedLimits[m.bot_id ?? ''] ?? m.monthly_budget_usd)}
                  </span>
                  {unconfirmedText(m.unconfirmed_usd) && (
                    <span style={{ width: '100%', textAlign: 'right', fontSize: 11.5, color: 'var(--text-secondary)' }}>
                      {unconfirmedText(m.unconfirmed_usd)}
                    </span>
                  )}
                  {m.bot_id && limitControl(m.bot_id, m.display_name, savedLimits[m.bot_id] ?? m.monthly_budget_usd)}
                </div>
              ))}
              {unlimitedBots.map((b) => (
                <div className="kv-row" key={b.id} style={{ flexWrap: 'wrap' }}>
                  <span>
                    <strong>@{b.id}</strong> ({b.name})
                  </span>
                  <span className="mono">
                    {usedText(b.spent_this_month_usd)}
                    {' / '}
                    {savedLimits[b.id] === undefined ? NO_LIMIT : limitText(savedLimits[b.id])}
                  </span>
                  {unconfirmedText(b.unconfirmed_usd) && (
                    <span style={{ width: '100%', textAlign: 'right', fontSize: 11.5, color: 'var(--text-secondary)' }}>
                      {unconfirmedText(b.unconfirmed_usd)}
                    </span>
                  )}
                  {limitControl(b.id, b.name, savedLimits[b.id] ?? null)}
                </div>
              ))}
            </div>
            <form onSubmit={addMember} style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }}>
              <input
                type="text"
                placeholder="@handle"
                value={newMemberHandle}
                onChange={(e) => setNewMemberHandle(e.target.value)}
                className="text-input"
                style={{ width: 95 }}
              />
              <input
                type="text"
                placeholder="Teammate name"
                value={newMemberName}
                onChange={(e) => setNewMemberName(e.target.value)}
                className="text-input"
                style={{ flex: 1 }}
              />
              <input
                type="number"
                step="0.5"
                placeholder="Cap $"
                value={newMemberCap}
                onChange={(e) => setNewMemberCap(e.target.value)}
                className="text-input"
                style={{ width: 75 }}
              />
              <button type="submit" className="btn sm primary">Invite</button>
            </form>
          </div>

          {/* Goal & Ticket Board */}
          <div className="card">
            <div className="card-header">
              <h3 className="card-title">Team Goal &amp; Ticket Board</h3>
              <span className="badge">{ticketsKnown ? tickets.length : 'unknown'} ticket(s)</span>
            </div>
            {readNote([['the list of tickets', board]], !!tickets?.length)}
            <form onSubmit={createTicket} style={{ display: 'flex', gap: 6, marginBottom: 12 }}>
              <input
                type="text"
                placeholder="New ticket goal..."
                value={newTicketTitle}
                onChange={(e) => setNewTicketTitle(e.target.value)}
                className="text-input"
                style={{ flex: 1 }}
              />
              <select
                value={newTicketAssignee}
                onChange={(e) => setNewTicketAssignee(e.target.value)}
                className="select-pill"
              >
                {members?.map((m) => (
                  <option key={m.handle} value={m.handle}>@{m.handle}</option>
                ))}
                {/* With the team unread, who gets the ticket is still shown. */}
                {!members && <option value={newTicketAssignee}>@{newTicketAssignee}</option>}
              </select>
              <button type="submit" className="btn sm primary">Add</button>
            </form>
            {!!board.problem && !!tickets?.length && (
              <p style={{ fontSize: 12, margin: '0 0 8px' }}>A ticket's status cannot be changed until the list has been read again.</p>
            )}
            <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
              {tickets?.map((t) => (
                <div
                  key={t.id}
                  style={{
                    padding: '9px 12px',
                    borderRadius: 10,
                    border: '1px solid var(--border)',
                    background: 'var(--bg-surface-subtle)',
                    display: 'flex',
                    justifyContent: 'space-between',
                    alignItems: 'center',
                    fontSize: 12.5,
                  }}
                >
                  <div>
                    <strong>{t.id}</strong> · {t.title}
                    <div style={{ fontSize: 11.5, color: 'var(--text-secondary)' }}>
                      Assignee: @{t.assignee_handle}
                    </div>
                  </div>
                  <button type="button" className="btn sm" disabled={!!board.problem} onClick={() => advanceTicket(t)}>
                    {t.status} →
                  </button>
                </div>
              ))}
            </div>
          </div>
        </div>
      </div>
    </div>
  );
};
