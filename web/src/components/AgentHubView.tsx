import React, { useEffect, useRef, useState } from 'react';
import { MarkdownRenderer } from './MarkdownRenderer';
import { TeamWorkspacePanel } from './TeamWorkspacePanel';
import { useFocusTrap } from '../i18n/a11y';
import { lists, readNote, readOnce, type Problem } from './readOrSay';
import { onShownAgain } from './shownAgain';
import { BOT_STOP_FAILED, BOT_STOPPED, isStoppedReply, MAY_STILL_RUN, Run, STILL_RUNNING } from '../stops';
import { MAY_STILL_WORK, arrived, notTaken, postMessage, restoreWords, type SendResult } from './botSend';
import { CLOSING_NOTE, STOP_ASKED, WATCH_LOST, handoffsIn, keepReading, stopHandoff, workingLine, type Handoff } from './botHandoff';
import {
  BUILTIN, BUILTIN_HINT, LIST_REQUEST, LIST_UNREAD, STILL_LOOKING, choiceKey, chosen, editChoices, listLines, modelName, offered, readModelList, writtenBy,
  type ModelList,
} from './botModels';
import './botFields.css';

interface BotProfile {
  id: string;
  name: string;
  job: string;
  avatar_shape: string;
  avatar_color: string;
  provider: string;
  model: string;
  status: string;
  is_main: boolean;
  created_at: string;
}

interface BotMessage {
  id: string;
  bot_id: string;
  sender: string; // "user" | "bot" | "handoff"
  sender_label: string;
  content: string;
  delegated_to?: string | null;
  model_used?: string | null;
  cost_usd?: number | null;
  created_at: string;
}

interface BotMemoryEntry {
  id: string;
  bot_id: string;
  content: string;
  created_at: string;
}

interface BotRoutine {
  id: string;
  bot_id: string;
  name: string;
  cron_expr: string;
  prompt: string;
  enabled: boolean;
}

// With a name when the dialog that asked was closed before the answer came.
const botNotMade = (name: string) => `Could not make ${name}.`;
const botNotConfirmed = (name: string) => `Could not confirm that ${name} was made. Look at the list before you try again.`;

const AVATAR_SHAPES = [
  'orb', 'cube', 'owl', 'cloud', 'waddle', 'drop',
  'bean', 'onigiri', 'sprout', 'dome', 'hex', 'pixel',
];

const AVATAR_COLORS = [
  '#1a73e8', '#10a37f', '#8e44ad', '#e67e22', '#e74c3c',
  '#00acc1', '#f39c12', '#2ecc71', '#ec407a', '#5c6bc0', '#455a64',
];

/** Squish-style cute robot SVG avatar (12 shapes x 11 colors) inspired by SuperBot */
const RobotAvatar: React.FC<{ shape: string; color: string; size?: number }> = ({
  shape,
  color,
  size = 34,
}) => {
  const body = () => {
    switch (shape) {
      case 'cube':
        return <rect x="6" y="8" width="24" height="22" rx="6" fill={color} />;
      case 'cloud':
        return <path d="M10 28h16a6 6 0 0 0 1-11.9A7 7 0 0 0 13.5 13 5.5 5.5 0 0 0 10 28Z" fill={color} />;
      case 'onigiri':
        return <path d="M18 7 L30 28 Q31 30 28 30 L8 30 Q5 30 6 28 Z" fill={color} />;
      case 'hex':
        return <polygon points="18,6 29,12 29,24 18,30 7,24 7,12" fill={color} />;
      case 'drop':
        return <path d="M18 6 C25 14 29 19 29 23 A11 11 0 0 1 7 23 C7 19 11 14 18 6 Z" fill={color} />;
      case 'dome':
        return <path d="M7 28 V18 A11 11 0 0 1 29 18 V28 Z" fill={color} />;
      case 'owl':
        return (
          <>
            <polygon points="8,12 12,6 15,12" fill={color} />
            <polygon points="28,12 24,6 21,12" fill={color} />
            <rect x="7" y="10" width="22" height="20" rx="10" fill={color} />
          </>
        );
      case 'sprout':
        return (
          <>
            <path d="M18 10 C18 6 23 5 24 8 C22 10 19 10 18 10Z" fill="#2ecc71" />
            <circle cx="18" cy="20" r="11" fill={color} />
          </>
        );
      case 'bean':
        return <rect x="8" y="6" width="20" height="24" rx="10" fill={color} />;
      case 'pixel':
        return <rect x="7" y="9" width="22" height="20" rx="2" fill={color} />;
      case 'waddle':
        return <ellipse cx="18" cy="20" rx="12" ry="10" fill={color} />;
      default:
        return <circle cx="18" cy="18" r="12" fill={color} />;
    }
  };

  return (
    <svg width={size} height={size} viewBox="0 0 36 36" aria-hidden="true" style={{ flexShrink: 0 }}>
      {body()}
      <circle cx="13.5" cy="18" r="2.2" fill="#ffffff" />
      <circle cx="22.5" cy="18" r="2.2" fill="#ffffff" />
      <circle cx="13.9" cy="18" r="1.0" fill="#131314" />
      <circle cx="22.9" cy="18" r="1.0" fill="#131314" />
      <path d="M15 22.8 Q18 25 21 22.8" stroke="#ffffff" strokeWidth="1.6" strokeLinecap="round" fill="none" />
    </svg>
  );
};

const UNREAD_BOTS = { done: false, problem: null as Problem | null, why: '', reading: false };
const UNREAD_PART = { data: null as unknown, problem: null as Problem | null, why: '' };
const UNREAD_BOT = {
  said: UNREAD_PART,
  kept: UNREAD_PART,
  planned: UNREAD_PART,
  reading: false,
  had: { said: false, kept: false, planned: false },
};

export const AgentHubView: React.FC = () => {
  const [viewMode, setViewMode] = useState<'bots' | 'team'>('bots');
  const [bots, setBots] = useState<BotProfile[]>([]);
  const [activeBotId, setActiveBotId] = useState<string>('superbot');
  const [messages, setMessages] = useState<BotMessage[]>([]);
  const [memories, setMemories] = useState<BotMemoryEntry[]>([]);
  const [routines, setRoutines] = useState<BotRoutine[]>([]);
  // What became of the reads. A list is only "none" after it was read as none.
  const [botsRead, setBotsRead] = useState<{ done: boolean; problem: Problem | null; why: string; reading: boolean }>(UNREAD_BOTS);
  const [botData, setBotData] = useState(UNREAD_BOT);
  const newestBots = useRef(0);
  const newestBotData = useRef(0);
  // What is typed, and what did not go, belong to their bot. Memory only.
  const [drafts, setDrafts] = useState<Record<string, string>>({});
  const [notices, setNotices] = useState<Record<string, string>>({});
  // The bot on screen, for answers that arrive after it was left.
  const shownBot = useRef('superbot');
  const [sending, setSending] = useState(false);
  const [stopping, setStopping] = useState(false);
  // The bot whose turn is running: Stop is shown in its chat only.
  const [workingBot, setWorkingBot] = useState('');
  // What a Stop did, or why it did not, for the bot it was said about.
  // `handoff`: the note is said only while that hand-off is still running.
  const [stopNote, setStopNote] = useState<{ botId: string; text: string; failed?: boolean; handoff?: string } | null>(null);
  // The hand-offs the gateway is running from or to the bot on screen.
  const [handoffs, setHandoffs] = useState<Handoff[]>([]);
  const [watchLost, setWatchLost] = useState(false);
  const [stoppingHandoff, setStoppingHandoff] = useState('');
  const sends = useRef(0);
  // The turn a Stop would end.
  const running = useRef<{ run: Run; botId: string; stopped: string } | null>(null);
  const composerRef = useRef<HTMLInputElement>(null);
  const [detailsOpen, setDetailsOpen] = useState(true);
  const [detailsTab, setDetailsTab] = useState<'overview' | 'memory' | 'routines'>('overview');

  // New Bot modal (Grok Bot / SuperBot style)
  const [showNewBotModal, setShowNewBotModal] = useState(false);
  // Counts the openings, so that a late answer only closes and clears its own.
  const newBotOpening = useRef(0);
  // The bot asked for and not yet answered. The ref stops a second request.
  const makingBot = useRef<string | null>(null);
  // For the page: the same name, and whether the dialog was opened again since.
  const [beingMade, setBeingMade] = useState<{ name: string; reopened: boolean } | null>(null);
  const [createError, setCreateError] = useState('');
  // What failed is shown until the dialog that showed it is closed.
  const leftNewBot = useRef(false);
  const closeNewBot = () => {
    leftNewBot.current = true;
    setShowNewBotModal(false);
    setCreateError('');
  };
  const [newName, setNewName] = useState('');
  const [newJob, setNewJob] = useState('');
  const [newShape, setNewShape] = useState('waddle');
  const [newColor, setNewColor] = useState('#1a73e8');
  // Focus stays in the dialog, and goes back to the button when it closes.
  // Closing it does not stop a bot that is being made.
  const newBotDialog = useRef<HTMLDivElement>(null);
  const newNameInput = useRef<HTMLInputElement>(null);
  useFocusTrap(newBotDialog, showNewBotModal, () => closeNewBot());
  // After the trap, which has noted by now where focus came from.
  useEffect(() => {
    if (showNewBotModal) newNameInput.current?.focus();
  }, [showNewBotModal]);
  // Null until a model is picked in the dialog.
  const [newModel, setNewModel] = useState<string | null>(null);
  const [newModelName, setNewModelName] = useState('');
  // The model picker's list. Null while it is read, or if it cannot be.
  const [models, setModels] = useState<ModelList | null>(null);
  const [listFailed, setListFailed] = useState(false);
  const newestList = useRef(0);

  // Memory & Routine inputs
  const [newMemory, setNewMemory] = useState('');
  const [newRoutineName, setNewRoutineName] = useState('');
  const [newRoutineCron, setNewRoutineCron] = useState('0 9 * * 1-5');
  const [newRoutinePrompt, setNewRoutinePrompt] = useState('');

  // The lines of the chat on screen, as last read. Null when that is not known.
  const known = useRef<{ botId: string; ids: Set<string> } | null>(null);
  const messagesEndRef = useRef<HTMLDivElement>(null);

  const loadBots = async () => {
    const mine = ++newestBots.current;
    setBotsRead((r) => ({ ...r, reading: true }));
    const { data, problem, why } = await readOnce<{ bots: BotProfile[] }>('/api/bots', (b) => lists(b, 'bots'));
    if (mine !== newestBots.current) return;
    setBotsRead((r) => ({ done: r.done || !!data, problem, why, reading: false }));
    if (problem && problem !== 'failed') setBots([]);
    if (!data) return;
    setBots(data.bots);
    if (data.bots.length > 0 && !data.bots.some((b) => b.id === activeBotId)) {
      setActiveBotId(data.bots[0].id);
    }
  };

  // Each of the three fails or succeeds on its own.
  const loadActiveBotData = async (botId: string) => {
    // An action begun on another bot can end now; its read must not count as
    // the newest one, or the answer for the bot on screen would be dropped.
    if (shownBot.current !== botId) return;
    const mine = ++newestBotData.current;
    const part = <T,>(what: string, name: string) =>
      readOnce<T>(`/api/bots/${encodeURIComponent(botId)}/${what}`, (b) => lists(b, name));
    setBotData((d) => ({ ...d, reading: true }));
    const [said, kept, planned] = await Promise.all([
      part<{ messages: BotMessage[] }>('messages', 'messages'),
      part<{ memories: BotMemoryEntry[] }>('memory', 'memories'),
      part<{ routines: BotRoutine[] }>('routines', 'routines'),
    ]);
    // Another bot was opened, or a newer read made, meanwhile.
    if (shownBot.current !== botId || mine !== newestBotData.current) return;
    const refused = (r: { problem: Problem | null }) => !!r.problem && r.problem !== 'failed';
    // Whether what is on screen for each part came from a read.
    const has = (r: { data: unknown; problem: Problem | null }, before: boolean) => !!r.data || (before && !refused(r));
    setBotData((d) => ({
      said,
      kept,
      planned,
      reading: false,
      had: { said: has(said, d.had.said), kept: has(kept, d.had.kept), planned: has(planned, d.had.planned) },
    }));
    if (said.data) {
      setMessages(said.data.messages);
      setHandoffs(handoffsIn(said.data));
      setWatchLost(false);
      known.current = { botId, ids: new Set(said.data.messages.map((m) => m.id)) };
    } else if (refused(said)) {
      setMessages([]);
      setHandoffs([]);
    }
    if (kept.data) setMemories(kept.data.memories);
    else if (refused(kept)) setMemories([]);
    if (planned.data) setRoutines(planned.data.routines);
    else if (refused(planned)) setRoutines([]);
  };

  // One function for the three parts, so that "Try again" reads them once.
  const readBot = () => loadActiveBotData(activeBotId);

  // The picker's ordinary read: it loads, starts and sends no model. Nothing
  // in the chat waits for it.
  const loadModels = async () => {
    const mine = ++newestList.current;
    let list: ModelList | null = null;
    try {
      const res = await fetch('/api/model-picker', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(LIST_REQUEST),
        signal: AbortSignal.timeout(30000),
      });
      if (res.ok) list = readModelList(await res.json());
    } catch {
      // The page says that the list could not be read.
    }
    if (mine !== newestList.current) return;
    setModels(list);
    setListFailed(!list);
  };

  useEffect(() => {
    loadBots();
    void loadModels();
  }, []);

  // Shown again: the list says whether only models on this computer are offered,
  // so the old one is put away until it has been read.
  useEffect(
    () =>
      onShownAgain(() => {
        setModels(null);
        setListFailed(false);
        void loadModels();
      }),
    [],
  );

  useEffect(() => {
    shownBot.current = activeBotId;
    setMessages([]);
    setMemories([]);
    setRoutines([]);
    setHandoffs([]);
    setWatchLost(false);
    setBotData(UNREAD_BOT);
    if (activeBotId) loadActiveBotData(activeBotId);
  }, [activeBotId]);

  // While a hand-off runs, the chat is read again so that its end shows. A read
  // that fails says so, and nothing is taken as ended.
  const watching = viewMode === 'bots' && handoffs.length > 0;
  // The newest `loadBots`, without starting the watch again at every render.
  const readList = useRef(loadBots);
  useEffect(() => {
    readList.current = loadBots;
  });
  useEffect(() => {
    if (!watching) return;
    const botId = activeBotId;
    let left = false;
    const end = keepReading(async () => {
      const mine = newestBotData.current;
      const sent = sends.current;
      let data: any = null;
      try {
        const res = await fetch(`/api/bots/${encodeURIComponent(botId)}/messages`, { signal: AbortSignal.timeout(15000) });
        if (res.ok) data = await res.json();
      } catch {
        // Said below.
      }
      // Left, or a newer read was made meanwhile.
      if (left || shownBot.current !== botId || mine !== newestBotData.current) return;
      if (!Array.isArray(data?.messages)) {
        setWatchLost(true);
        return;
      }
      const now = handoffsIn(data);
      setWatchLost(false);
      setMessages(data.messages);
      setHandoffs(now);
      if (sent === sends.current) known.current = { botId, ids: new Set(data.messages.map((m: BotMessage) => m.id)) };
      if (now.length === 0) void readList.current();
    });
    return () => {
      left = true;
      end();
    };
  }, [watching, activeBotId]);

  useEffect(() => {
    messagesEndRef.current?.scrollIntoView({ behavior: 'smooth' });
  }, [messages.length]);

  const activeBot = bots.find((b) => b.id === activeBotId) || bots[0];

  const composer = drafts[activeBotId] ?? '';
  const setDraft = (botId: string, change: (current: string) => string) =>
    setDrafts((all) => ({ ...all, [botId]: change(all[botId] ?? '') }));
  const setNotice = (botId: string, notice: string) => setNotices((all) => ({ ...all, [botId]: notice }));
  // The open bot is read again, and the list, whatever became of the send.
  const reread = (botId: string) =>
    Promise.all([shownBot.current === botId ? loadActiveBotData(botId) : null, loadBots()]);

  // The ids read before a send. A later send needs a later read.
  const takeKnown = (botId: string) => {
    const ids = known.current?.botId === botId ? known.current.ids : null;
    known.current = null;
    sends.current += 1;
    return ids;
  };
  const messagesUrl = (botId: string) => `/api/bots/${encodeURIComponent(botId)}/messages`;

  const sendMessage = async (e?: React.FormEvent, overrideText?: string) => {
    if (e) e.preventDefault();
    const text = (overrideText ?? composer).trim();
    if (!text || !activeBot || sending) return;
    const botId = activeBot.id;
    const name = activeBot.name;
    const before = takeKnown(botId);
    const fromBox = overrideText === undefined;
    if (fromBox) setDraft(botId, () => '');
    await runTurn(botId, 'messages', { content: text }, BOT_STOPPED, async (result) => {
      const there =
        result.data?.held_back !== true &&
        (await arrived(messagesUrl(botId), before, (m) => m.sender === 'user' && m.content.trim() === text));
      return {
        words: !there && fromBox ? text : undefined,
        unseen: there === null,
        notice: !there
          ? notTaken(result, there)
          : result.reason
            ? `Your message is in the chat, but ${name} did not reply: ${result.reason}`
            : `Your message is in the chat, but the answer was lost. ${name} ${MAY_STILL_WORK}`,
      };
    });
  };

  const delegateToBot = async (targetBotId: string, task: string) => {
    if (!activeBot || sending) return;
    const botId = activeBot.id;
    const before = takeKnown(botId);
    // Accepted at once: its Stop is on the running hand-off, not on this send.
    await runTurn(botId, 'delegate', { target_bot_id: targetBotId, task, background: true }, null, async (result) => {
      const there =
        result.data?.held_back !== true &&
        (await arrived(
          messagesUrl(botId),
          before,
          (m) => m.sender === 'handoff' && m.content.startsWith('Handed off to') && m.content.endsWith(`: ${task}`),
        ));
      return {
        unseen: there === null,
        notice: !there
          ? notTaken(result, there)
          : result.reason
            ? `The task was handed off, but no result came back: ${result.reason}`
            : `The task was handed off, but the answer was lost. The other bot ${MAY_STILL_WORK}`,
      };
    });
  };

  const release = () => {
    running.current = null;
    setSending(false);
    setStopping(false);
  };

  // `failed` says what to tell of a turn that did not answer, and which words
  // go back into the bot's box.
  const runTurn = async (
    botId: string,
    path: string,
    payload: object,
    // Null: this send has no Stop of its own.
    stopped: string | null,
    failed: (result: SendResult) => Promise<{ notice: string; words?: string; unseen?: boolean }>,
  ) => {
    const run = new Run();
    running.current = stopped === null ? null : { run, botId, stopped };
    setWorkingBot(stopped === null ? '' : botId);
    setNotice(botId, '');
    setSending(true);
    setStopNote(null);
    try {
      const headers: Record<string, string> = stopped === null ? {} : run.headers();
      const result = await postMessage(`/api/bots/${encodeURIComponent(botId)}/${path}`, payload, headers);
      // Already stopped: nothing that comes now is shown.
      if (run.over) return;
      if (stopped !== null && isStoppedReply(result.status, result.data)) setStopNote({ botId, text: stopped });
      else if (!result.sent) {
        const said = await failed(result);
        // A Stop during that read says what happened.
        if (run.over) return;
        const { words } = said;
        if (words !== undefined) setDraft(botId, (current) => restoreWords(current, words));
        // A lost answer: the gateway may still be at it.
        const lost = !result.reason && result.data?.held_back !== true;
        // A notice for a stored message already says that the bot may still be working.
        const more = !lost ? '' : said.notice === result.notice ? MAY_STILL_RUN : said.unseen ? STILL_RUNNING : '';
        setNotice(botId, more ? `${said.notice} ${more}` : said.notice);
      }
      await reread(botId);
    } finally {
      run.finish();
      if (stopped === null) setSending(false);
      if (running.current?.run === run) {
        release();
        // The turn is over: "could not confirm the stop" is no longer the news.
        setStopNote((note) => (note?.failed ? null : note));
      }
    }
  };

  const stop = async () => {
    const current = running.current;
    if (!current) return;
    const { run, botId } = current;
    setStopNote(null);
    composerRef.current?.focus();
    const result = await run.stop(() => setStopping(true));
    if (result === null || running.current !== current) return;
    if (result === 'stopped') {
      release();
      setStopNote({ botId, text: current.stopped });
      await reread(botId);
      return;
    }
    setStopping(false);
    if (result === 'failed') setStopNote({ botId, text: BOT_STOP_FAILED, failed: true });
  };

  const stopRunningHandoff = async (id: string) => {
    const botId = activeBotId;
    setStopNote(null);
    setStoppingHandoff(id);
    const answer = await stopHandoff(id);
    setStoppingHandoff('');
    if (answer === 'failed') setStopNote({ botId, text: BOT_STOP_FAILED, failed: true });
    else if (answer === 'stopping') setStopNote({ botId, text: STOP_ASKED, handoff: id });
    // Stopped or finished: both chats say what came of it.
    else await reread(botId);
  };

  const clearNewBot = () => {
    setNewName('');
    setNewJob('');
    setNewShape('waddle');
    setNewColor('#1a73e8');
    setNewModel(null);
  };

  // While the list is on its way, and for a picked model without a full list,
  // the built-in test model must not take another's place.
  const pickUnchecked = newModel === choiceKey(BUILTIN) ? false : newModel === null ? !models && !listFailed : !models?.ready;
  // The list was read and the picked model is not in it: none takes its place.
  const gone = newModel !== null && !!models?.ready && !offered(models).some((c) => choiceKey(c) === newModel);
  // A picked model keeps its place and name in the dropdown until the owner picks again.
  const held = gone || (pickUnchecked && newModel !== null);

  const handleCreateBot = async (e: React.FormEvent) => {
    e.preventDefault();
    // One at a time: a second press would make a second bot.
    if (!newName.trim() || makingBot.current !== null || pickUnchecked || gone) return;
    const picked = chosen(models, newModel);
    const opening = newBotOpening.current;
    makingBot.current = newName;
    setBeingMade({ name: newName, reopened: false });
    setCreateError('');
    leftNewBot.current = false;
    const named = () => (leftNewBot.current ? newName : 'the bot');
    let created: BotProfile;
    try {
      const res = await fetch('/api/bots', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          name: newName,
          job: newJob || 'General purpose teammate Bot',
          avatar_shape: newShape,
          avatar_color: newColor,
          provider: picked.provider,
          model: picked.model,
        }),
      });
      if (!res.ok) {
        setCreateError(botNotMade(named()));
        return;
      }
      created = await res.json();
    } catch {
      setCreateError(botNotConfirmed(named()));
      // It may have been made: the list is read again, so that it can be seen.
      void loadBots();
      return;
    } finally {
      makingBot.current = null;
      setBeingMade(null);
    }
    // A dialog opened again since then stays as it is.
    if (opening === newBotOpening.current) {
      setShowNewBotModal(false);
      clearNewBot();
    }
    await loadBots();
    setActiveBotId(created.id);
  };

  const updateBotConfig = async (patch: Partial<BotProfile>) => {
    if (!activeBot) return;
    await fetch(`/api/bots/${encodeURIComponent(activeBot.id)}/config`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(patch),
    });
    await loadBots();
  };

  const handleAddMemory = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!activeBot || !newMemory.trim()) return;
    await fetch(`/api/bots/${encodeURIComponent(activeBot.id)}/memory`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ content: newMemory }),
    });
    setNewMemory('');
    await loadActiveBotData(activeBot.id);
  };

  const handleAddRoutine = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!activeBot || !newRoutineName.trim() || !newRoutinePrompt.trim()) return;
    await fetch(`/api/bots/${encodeURIComponent(activeBot.id)}/routines`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        name: newRoutineName,
        cron_expr: newRoutineCron,
        prompt: newRoutinePrompt,
      }),
    });
    setNewRoutineName('');
    setNewRoutinePrompt('');
    await loadActiveBotData(activeBot.id);
  };

  const handleDeleteRoutine = async (routineId: string) => {
    if (!activeBot) return;
    await fetch(`/api/bots/${encodeURIComponent(activeBot.id)}/routines/${encodeURIComponent(routineId)}`, {
      method: 'DELETE',
    });
    await loadActiveBotData(activeBot.id);
  };

  const statusColor = (st: string) => {
    if (st === 'working') return '#1a73e8';
    if (st === 'blocked') return '#d93025';
    if (st === 'done') return '#188038';
    return '#80868b';
  };

  return (
    <div className="bot-page" style={{ display: 'flex', flexDirection: 'column', height: '100%', minHeight: 0, overflow: 'hidden', background: 'var(--bg-canvas)' }}>
      <div
        style={{
          padding: '8px 16px',
          borderBottom: '1px solid var(--border)',
          background: 'var(--bg-surface)',
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: 8,
          flexShrink: 0,
        }}
      >
        <div style={{ display: 'flex', gap: 6 }}>
          <button
            type="button"
            className={`btn sm ${viewMode === 'bots' ? 'primary' : ''}`}
            onClick={() => setViewMode('bots')}
            style={{ borderRadius: 999 }}
          >
            Teammate Bots (SuperBot / Grok)
          </button>
          <button
            type="button"
            className={`btn sm ${viewMode === 'team' ? 'primary' : ''}`}
            onClick={() => setViewMode('team')}
            style={{ borderRadius: 999 }}
          >
            Team Channels, @Mentions &amp; Tickets (Shared Usage)
          </button>
        </div>
        <span style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
          {botsRead.done && !botsRead.problem ? bots.length : 'unknown'} Bots · Shared Workspace &amp; monthly limits per bot
        </span>
      </div>
      {readNote(
        [
          ['the list of bots', { ...botsRead, data: null, again: loadBots }],
          ['the chat', { ...botData.said, data: null, reading: botData.reading, again: readBot }],
          ['the saved memories', { ...botData.kept, data: null, reading: botData.reading, again: readBot }],
          ['the routines', { ...botData.planned, data: null, reading: botData.reading, again: readBot }],
        ],
        // Only what failed to be read again is older.
        (botsRead.problem === 'failed' && bots.length > 0) ||
          (['said', 'kept', 'planned'] as const).some((k) => botData[k].problem === 'failed' && botData.had[k]),
        '0 16px',
      )}

      {viewMode === 'team' ? (
        <TeamWorkspacePanel />
      ) : (
      <div style={{ display: 'flex', flex: 1, minHeight: 0, overflow: 'hidden' }}>
      {/* LEFT RAIL: SuperBot Teammate Roster */}
      <aside
        style={{
          width: 248,
          borderRight: '1px solid var(--border)',
          background: 'var(--bg-surface-subtle)',
          display: 'flex',
          flexDirection: 'column',
          flexShrink: 0,
        }}
      >
        <div style={{ padding: '14px 12px 10px', display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
          <span style={{ fontSize: 13, fontWeight: 600, color: 'var(--text-primary)' }}>Your Bots</span>
          <button
            type="button"
            className="btn primary"
            onClick={(e) => {
              // Not every browser focuses a clicked button; the dialog returns here.
              e?.currentTarget?.focus();
              newBotOpening.current += 1;
              // What is already on its way is not offered to be sent again.
              if (makingBot.current !== null) setBeingMade({ name: makingBot.current, reopened: true });
              if (makingBot.current === newName) clearNewBot();
              setShowNewBotModal(true);
              // Paid models may have been turned off since the last read.
              setModels(null);
              setListFailed(false);
              void loadModels();
            }}
            style={{ padding: '5px 11px', fontSize: 12, borderRadius: 999 }}
          >
            + New Bot
          </button>
        </div>

        <div style={{ flex: 1, overflowY: 'auto', padding: '0 8px 12px', display: 'flex', flexDirection: 'column', gap: 4 }}>
          {bots.map((b) => {
            const selected = activeBot?.id === b.id;
            return (
              <button
                key={b.id}
                type="button"
                onClick={() => setActiveBotId(b.id)}
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  gap: 10,
                  padding: '9px 10px',
                  borderRadius: 12,
                  border: selected ? '1px solid var(--accent-soft-border, var(--border))' : '1px solid transparent',
                  background: selected ? 'var(--bg-surface)' : 'transparent',
                  cursor: 'pointer',
                  textAlign: 'left',
                  width: '100%',
                }}
              >
                <div style={{ position: 'relative' }}>
                  <RobotAvatar shape={b.avatar_shape} color={b.avatar_color} size={34} />
                  <span
                    title={b.status}
                    style={{
                      position: 'absolute',
                      right: -1,
                      bottom: -1,
                      width: 10,
                      height: 10,
                      borderRadius: '50%',
                      background: statusColor(b.status),
                      border: '2px solid var(--bg-surface-subtle)',
                    }}
                  />
                </div>
                <div style={{ minWidth: 0, flex: 1 }}>
                  <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                    <span style={{ fontSize: 13.5, fontWeight: 600, color: 'var(--text-primary)', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                      {b.name}
                    </span>
                    {b.is_main && (
                      <span style={{ fontSize: 10, padding: '1px 6px', borderRadius: 999, background: 'rgba(26,115,232,0.12)', color: 'var(--accent-text)', fontWeight: 600 }}>
                        Main
                      </span>
                    )}
                  </div>
                  <div style={{ fontSize: 11.5, color: 'var(--text-secondary)', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                    {modelName(b.provider, b.model)}
                  </div>
                </div>
              </button>
            );
          })}
        </div>

        <div style={{ padding: 10, borderTop: '1px solid var(--border)', fontSize: 11.5, color: 'var(--text-secondary)' }}>
          Each Bot keeps its own memory.
        </div>
      </aside>

      {/* CENTER: Teammate Chat Stream */}
      <section style={{ flex: 1, display: 'flex', flexDirection: 'column', minWidth: 0 }}>
        {activeBot && (
          <>
            <header
              style={{
                padding: '12px 20px',
                borderBottom: '1px solid var(--border)',
                display: 'flex',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: 12,
                background: 'var(--bg-surface)',
              }}
            >
              <button
                type="button"
                onClick={() => setDetailsOpen((v) => !v)}
                title="Click to toggle Bot Details drawer"
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  gap: 10,
                  background: 'none',
                  border: 'none',
                  cursor: 'pointer',
                  textAlign: 'left',
                  padding: 0,
                }}
              >
                <RobotAvatar shape={activeBot.avatar_shape} color={activeBot.avatar_color} size={36} />
                <div>
                  <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                    <span style={{ fontSize: 15.5, fontWeight: 600, color: 'var(--text-primary)' }}>{activeBot.name}</span>
                    <span className="badge local" style={{ fontSize: 11 }}>{activeBot.status}</span>
                  </div>
                  <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>{activeBot.job}</div>
                </div>
              </button>

              <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                <span className="pill-subtle" style={{ fontSize: 11.5 }}>{modelName(activeBot.provider, activeBot.model)}</span>
                <button
                  type="button"
                  className="btn"
                  onClick={() => setDetailsOpen((v) => !v)}
                  style={{ fontSize: 12, padding: '6px 12px', borderRadius: 999 }}
                >
                  {detailsOpen ? 'Hide Details' : 'Bot Details'}
                </button>
              </div>
            </header>

            <div style={{ flex: 1, overflowY: 'auto', padding: '20px 24px', display: 'flex', flexDirection: 'column', gap: 14 }}>
              <div style={{ maxWidth: 780, width: '100%', margin: '0 auto', display: 'flex', flexDirection: 'column', gap: 14 }}>
                {messages.map((m) => {
                  if (m.sender === 'handoff') {
                    return (
                      <div
                        key={m.id}
                        style={{
                          alignSelf: 'center',
                          fontSize: 12,
                          padding: '6px 14px',
                          borderRadius: 999,
                          background: 'rgba(26,115,232,0.08)',
                          border: '1px solid rgba(26,115,232,0.2)',
                          color: 'var(--text-primary)',
                        }}
                      >
                        <MarkdownRenderer content={m.content} />
                      </div>
                    );
                  }
                  const isUser = m.sender === 'user';
                  return (
                    <div
                      key={m.id}
                      style={{
                        display: 'flex',
                        justifyContent: isUser ? 'flex-end' : 'flex-start',
                        gap: 10,
                      }}
                    >
                      {!isUser && (
                        <RobotAvatar shape={activeBot.avatar_shape} color={activeBot.avatar_color} size={28} />
                      )}
                      <div
                        style={{
                          maxWidth: '82%',
                          padding: isUser ? '11px 16px' : '12px 16px',
                          borderRadius: isUser ? '20px 20px 6px 20px' : '18px',
                          background: isUser ? 'var(--bg-surface-subtle)' : 'var(--bg-surface)',
                          border: '1px solid var(--border)',
                          fontSize: 14,
                          lineHeight: 1.55,
                        }}
                      >
                        {!isUser && (
                          <div style={{ fontSize: 11.5, fontWeight: 600, color: 'var(--text-secondary)', marginBottom: 4, display: 'flex', gap: 8 }}>
                            <span>{m.sender_label}</span>
                            {m.model_used && <span>· {writtenBy(m.model_used)}</span>}
                            {typeof m.cost_usd === 'number' && m.cost_usd > 0 && <span>· ${m.cost_usd.toFixed(5)}</span>}
                          </div>
                        )}
                        <MarkdownRenderer content={m.content} />
                      </div>
                    </div>
                  );
                })}
                <div ref={messagesEndRef} />
              </div>
            </div>

            {/* Bottom SuperBot Floating Pill Composer + Quick Handoff Chips */}
            <div style={{ padding: '10px 24px 14px', borderTop: '1px solid var(--border)', background: 'var(--bg-canvas)' }}>
              <div style={{ maxWidth: 780, margin: '0 auto', display: 'flex', flexDirection: 'column', gap: 8 }}>
                <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }}>
                  <button
                    type="button"
                    className="btn"
                    onClick={() => sendMessage(undefined, 'What do you remember about me?')}
                    style={{ fontSize: 11.5, padding: '4px 10px', borderRadius: 999 }}
                  >
                    What do you remember?
                  </button>
                  {bots
                    .filter((b) => b.id !== activeBot.id)
                    .slice(0, 2)
                    .map((peer) => (
                      <button
                        key={peer.id}
                        type="button"
                        className="btn"
                        disabled={sending}
                        onClick={() =>
                          delegateToBot(
                            peer.id,
                            composer.trim() || `Give a 2-sentence status update on your specialty (${peer.job}).`
                          )
                        }
                        style={{ fontSize: 11.5, padding: '4px 10px', borderRadius: 999 }}
                      >
                        Hand off to {peer.name}
                      </button>
                    ))}
                </div>

                {handoffs.map((h) => (
                  <div key={h.id} style={{ display: 'flex', alignItems: 'center', gap: 8, fontSize: 12.5, flexWrap: 'wrap' }}>
                    <span role="status">{`${workingLine(h)} ${CLOSING_NOTE}`}</span>
                    <button
                      type="button"
                      className="btn"
                      aria-label={`Stop the hand-off to ${h.to_name}`}
                      disabled={stoppingHandoff === h.id}
                      onClick={() => void stopRunningHandoff(h.id)}
                      style={{ borderRadius: 999, padding: '4px 12px', fontSize: 12, minHeight: 44, minWidth: 44 }}
                    >
                      {stoppingHandoff === h.id ? 'Stopping…' : 'Stop'}
                    </button>
                  </div>
                ))}
                {watchLost && (
                  <div role="status" style={{ fontSize: 12.5, color: 'var(--danger-text)' }}>
                    {WATCH_LOST}
                  </div>
                )}

                {notices[activeBot.id] && (
                  <div
                    role="alert"
                    style={{
                      fontSize: 12.5,
                      color: 'var(--danger-text)',
                      background: 'rgba(217, 48, 37, 0.08)',
                      border: '1px solid rgba(217, 48, 37, 0.25)',
                      borderRadius: 12,
                      padding: '7px 12px',
                    }}
                  >
                    {notices[activeBot.id]}
                  </div>
                )}

                {activeBot.provider === BUILTIN.provider && (
                  <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>{BUILTIN_HINT}</div>
                )}

                <form
                  onSubmit={(e) => sendMessage(e)}
                  style={{
                    display: 'flex',
                    alignItems: 'center',
                    gap: 8,
                    padding: '6px 8px 6px 16px',
                    borderRadius: 28,
                    border: '1px solid var(--border)',
                    background: 'var(--bg-surface)',
                    boxShadow: '0 2px 10px rgba(0,0,0,0.04)',
                  }}
                >
                  <input
                    ref={composerRef}
                    type="text"
                    value={composer}
                    onChange={(e) => setDraft(activeBotId, () => e.target.value)}
                    placeholder={`Message ${activeBot.name} like a teammate...`}
                    style={{
                      flex: 1,
                      border: 'none',
                      outline: 'none',
                      background: 'transparent',
                      fontSize: 14,
                      color: 'var(--text-primary)',
                    }}
                  />
                  {sending && workingBot === activeBot.id ? (
                    <button
                      key="stop"
                      type="button"
                      className="btn"
                      disabled={stopping}
                      // The second click of a double click on Send lands here.
                      onClick={(e) => {
                        if (e.detail < 2) void stop();
                      }}
                      style={{ borderRadius: 999, padding: '8px 16px', fontSize: 13, minHeight: 44, minWidth: 44 }}
                    >
                      {stopping ? 'Stopping…' : 'Stop'}
                    </button>
                  ) : (
                    <button
                      key="send"
                      type="submit"
                      className="btn primary"
                      disabled={sending || !composer.trim()}
                      style={{ borderRadius: 999, padding: '8px 16px', fontSize: 13 }}
                    >
                      Send
                    </button>
                  )}
                </form>

                <div role="status" aria-live="polite" style={{ fontSize: 12.5, overflowWrap: 'anywhere' }}>
                  {sending &&
                    (workingBot === ''
                      ? 'Handing off…'
                      : workingBot !== activeBot.id
                      ? `${bots.find((b) => b.id === workingBot)?.name ?? 'Another bot'} is still working. You can stop it in its chat.`
                      : stopping ? 'Stopping…' : 'Working…')}
                  {stopNote && stopNote.botId === activeBot.id && (!stopNote.handoff || handoffs.some((h) => h.id === stopNote.handoff)) && (
                    <span style={stopNote.failed ? { color: 'var(--danger-text)' } : undefined}> {stopNote.text}</span>
                  )}
                </div>

                <div style={{ textAlign: 'center', fontSize: 11.5, color: 'var(--text-secondary)' }}>
                  A message that looks like it holds a password or key is held back.
                </div>
              </div>
            </div>
          </>
        )}
      </section>

      {/* RIGHT DRAWER: SuperBot Details (Overview, Memory, Routines) */}
      {detailsOpen && activeBot && (
        <aside
          style={{
            width: 310,
            borderLeft: '1px solid var(--border)',
            background: 'var(--bg-surface)',
            display: 'flex',
            flexDirection: 'column',
            flexShrink: 0,
          }}
        >
          <div style={{ padding: '12px 14px', borderBottom: '1px solid var(--border)', display: 'flex', gap: 6 }}>
            {(['overview', 'memory', 'routines'] as const).map((tab) => (
              <button
                key={tab}
                type="button"
                onClick={() => setDetailsTab(tab)}
                style={{
                  flex: 1,
                  padding: '6px 4px',
                  fontSize: 12,
                  fontWeight: detailsTab === tab ? 600 : 500,
                  borderRadius: 8,
                  border: 'none',
                  cursor: 'pointer',
                  background: detailsTab === tab ? 'var(--bg-surface-subtle)' : 'transparent',
                  color: detailsTab === tab ? 'var(--text-primary)' : 'var(--text-secondary)',
                  textTransform: 'capitalize',
                }}
              >
                {tab}
              </button>
            ))}
          </div>

          <div style={{ flex: 1, overflowY: 'auto', padding: 14, display: 'flex', flexDirection: 'column', gap: 14 }}>
            {detailsTab === 'overview' && (
              <>
                <div style={{ display: 'flex', alignItems: 'center', gap: 10 }}>
                  <RobotAvatar shape={activeBot.avatar_shape} color={activeBot.avatar_color} size={44} />
                  <div>
                    <div style={{ fontSize: 15, fontWeight: 600 }}>{activeBot.name}</div>
                    <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>Shape: {activeBot.avatar_shape}</div>
                  </div>
                </div>
                <label style={{ fontSize: 12, fontWeight: 600, display: 'flex', flexDirection: 'column', gap: 4 }}>
                  Exact Model
                  <select
                    value={choiceKey(activeBot)}
                    onFocus={() => {
                      if (listFailed || (models && !models.ready)) void loadModels();
                    }}
                    onChange={(e) => {
                      const opt = editChoices(models, activeBot).find((o) => choiceKey(o) === e.target.value);
                      if (opt) updateBotConfig({ model: opt.model, provider: opt.provider });
                    }}
                    style={{ padding: 8, borderRadius: 8, border: '1px solid var(--border)', background: 'var(--bg-surface-subtle)', fontSize: 12.5 }}
                  >
                    {editChoices(models, activeBot).map((o) => (
                      <option key={choiceKey(o)} value={choiceKey(o)}>{o.label}</option>
                    ))}
                  </select>
                </label>
                {(listFailed || (models && !models.ready)) && (
                  <div role="status" style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
                    {listFailed ? LIST_UNREAD : STILL_LOOKING}
                  </div>
                )}
                <div style={{ fontSize: 12.5, color: 'var(--text-secondary)', lineHeight: 1.5 }}>
                  <strong>Role:</strong> {activeBot.job}
                </div>
              </>
            )}

            {detailsTab === 'memory' && (
              <>
                <div style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>
                  Plain-text rules &amp; preferences remembered by <strong>{activeBot.name}</strong> across tasks:
                </div>
                <form onSubmit={handleAddMemory} style={{ display: 'flex', gap: 6 }}>
                  <input
                    type="text"
                    value={newMemory}
                    onChange={(e) => setNewMemory(e.target.value)}
                    placeholder="Add a rule or preference..."
                    style={{ flex: 1, padding: '7px 10px', borderRadius: 8, border: '1px solid var(--border)', fontSize: 12.5 }}
                  />
                  <button type="submit" className="btn primary" style={{ fontSize: 12, padding: '6px 10px' }}>Save</button>
                </form>
                <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                  {memories.map((mem) => (
                    <div key={mem.id} style={{ padding: 10, borderRadius: 10, background: 'var(--bg-surface-subtle)', fontSize: 12.5, border: '1px solid var(--border)' }}>
                      {mem.content}
                    </div>
                  ))}
                  {memories.length === 0 && !!botData.kept.data && (
                    <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>No saved memories yet.</div>
                  )}
                </div>
              </>
            )}

            {detailsTab === 'routines' && (
              <>
                <div style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>
                  Routines saved for <strong>{activeBot.name}</strong>:
                </div>
                <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
                  TOOL doesn't run these by itself yet. The bot is told about them when you write to it.
                </div>
                <form onSubmit={handleAddRoutine} style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                  <input
                    type="text"
                    value={newRoutineName}
                    onChange={(e) => setNewRoutineName(e.target.value)}
                    placeholder="Routine name (e.g. Daily Digest)"
                    style={{ padding: '7px 10px', borderRadius: 8, border: '1px solid var(--border)', fontSize: 12.5 }}
                  />
                  <input
                    type="text"
                    value={newRoutineCron}
                    onChange={(e) => setNewRoutineCron(e.target.value)}
                    placeholder="Schedule to note, as cron (e.g. 0 9 * * 1-5)"
                    className="mono"
                    style={{ padding: '7px 10px', borderRadius: 8, border: '1px solid var(--border)', fontSize: 12 }}
                  />
                  <input
                    type="text"
                    value={newRoutinePrompt}
                    onChange={(e) => setNewRoutinePrompt(e.target.value)}
                    placeholder="What should the Bot do?"
                    style={{ padding: '7px 10px', borderRadius: 8, border: '1px solid var(--border)', fontSize: 12.5 }}
                  />
                  <button type="submit" className="btn primary" style={{ fontSize: 12 }}>Save Routine</button>
                </form>
                <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                  {routines.map((rt) => (
                    <div key={rt.id} style={{ padding: 10, borderRadius: 10, background: 'var(--bg-surface-subtle)', border: '1px solid var(--border)', fontSize: 12.5 }}>
                      <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
                        <strong>{rt.name}</strong>
                        <button type="button" onClick={() => handleDeleteRoutine(rt.id)} style={{ border: 'none', background: 'none', color: 'var(--danger-text)', cursor: 'pointer', fontSize: 11.5 }}>
                          Remove
                        </button>
                      </div>
                      <div className="mono" style={{ fontSize: 11, color: 'var(--text-secondary)', margin: '2px 0 4px' }}>{rt.cron_expr}</div>
                      <div>{rt.prompt}</div>
                    </div>
                  ))}
                  {routines.length === 0 && !!botData.planned.data && (
                    <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>No routines saved yet.</div>
                  )}
                </div>
              </>
            )}

          </div>
        </aside>
      )}

      {/* GROK BOT / SUPERBOT NEW BOT MODAL */}
      {showNewBotModal && (
        <div
          ref={newBotDialog}
          role="dialog"
          aria-modal="true"
          aria-labelledby="new-bot-title"
          style={{
            position: 'fixed',
            inset: 0,
            background: 'rgba(0,0,0,0.45)',
            display: 'flex',
            alignItems: 'center',
            justifyContent: 'center',
            zIndex: 1000,
            padding: 16,
          }}
        >
          <form
            onSubmit={handleCreateBot}
            style={{
              width: '100%',
              maxWidth: 460,
              background: 'var(--bg-surface)',
              borderRadius: 20,
              border: '1px solid var(--border)',
              padding: 20,
              display: 'flex',
              flexDirection: 'column',
              gap: 14,
              boxShadow: '0 16px 40px rgba(0,0,0,0.2)',
            }}
          >
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
              <div style={{ display: 'flex', alignItems: 'center', gap: 10 }}>
                <RobotAvatar shape={newShape} color={newColor} size={40} />
                <div>
                  <h3 id="new-bot-title" style={{ margin: 0, fontSize: 16 }}>Create New Bot</h3>
                  <span style={{ fontSize: 12, color: 'var(--text-secondary)' }}>12 robot shapes · 11 colors</span>
                </div>
              </div>
              <button type="button" aria-label="Close" onClick={closeNewBot} style={{ border: 'none', background: 'none', fontSize: 18, cursor: 'pointer', color: 'var(--text-secondary)' }}>
                ×
              </button>
            </div>

            <input
              ref={newNameInput}
              type="text"
              required
              value={newName}
              onChange={(e) => setNewName(e.target.value)}
              placeholder="Bot Name (e.g. QA Scout, Finance Analyst)"
              style={{ padding: '9px 12px', borderRadius: 10, border: '1px solid var(--border)', fontSize: 13.5 }}
            />
            <input
              type="text"
              value={newJob}
              onChange={(e) => setNewJob(e.target.value)}
              placeholder="Job description (one sentence)"
              style={{ padding: '9px 12px', borderRadius: 10, border: '1px solid var(--border)', fontSize: 13.5 }}
            />

            <div>
              <div style={{ fontSize: 12, fontWeight: 600, marginBottom: 6 }}>Avatar Shape</div>
              <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}>
                {AVATAR_SHAPES.map((sh) => (
                  <button
                    key={sh}
                    type="button"
                    onClick={() => setNewShape(sh)}
                    style={{
                      padding: 4,
                      borderRadius: 10,
                      border: newShape === sh ? `2px solid ${newColor}` : '1px solid var(--border)',
                      background: 'var(--bg-surface-subtle)',
                      cursor: 'pointer',
                    }}
                    title={sh}
                  >
                    <RobotAvatar shape={sh} color={newColor} size={26} />
                  </button>
                ))}
              </div>
            </div>

            <div>
              <div style={{ fontSize: 12, fontWeight: 600, marginBottom: 6 }}>Avatar Color</div>
              <div style={{ display: 'flex', gap: 7, flexWrap: 'wrap' }}>
                {AVATAR_COLORS.map((col) => (
                  <button
                    key={col}
                    type="button"
                    onClick={() => setNewColor(col)}
                    style={{
                      width: 24,
                      height: 24,
                      borderRadius: '50%',
                      background: col,
                      border: newColor === col ? '3px solid var(--text-primary)' : '2px solid transparent',
                      cursor: 'pointer',
                    }}
                  />
                ))}
              </div>
            </div>

            <div style={{ display: 'grid', gap: 8 }}>
              <select
                aria-label="Model"
                value={held ? newModel : choiceKey(chosen(models, newModel))}
                onChange={(e) => {
                  setNewModel(e.target.value);
                  const picked = offered(models).find((c) => choiceKey(c) === e.target.value);
                  if (picked) setNewModelName(picked.label);
                }}
                style={{ minWidth: 0, padding: 8, borderRadius: 8, border: '1px solid var(--border)', fontSize: 12.5 }}
              >
                {held && <option value={newModel!} disabled={gone}>{newModelName}</option>}
                {offered(models).map((o) => (
                  <option key={choiceKey(o)} value={choiceKey(o)}>{o.label}</option>
                ))}
              </select>
            </div>
            {listLines(models, listFailed).map((line) => (
              <p key={line} role="status" style={{ margin: 0, fontSize: 12, color: 'var(--text-secondary)' }}>
                {line}
              </p>
            ))}

            {beingMade?.reopened && (
              <p role="status" style={{ margin: 0, fontSize: 12, color: 'var(--text-secondary)' }}>
                {`${beingMade.name} is still being made.`}
              </p>
            )}
            {createError && (
              <p role="alert" style={{ margin: 0, fontSize: 12, color: 'var(--text-primary)' }}>
                {createError}
              </p>
            )}

            <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8 }}>
              <button type="button" className="btn" onClick={closeNewBot}>Cancel</button>
              {pickUnchecked && (
                <span role="status" style={{ alignSelf: 'center', fontSize: 12, color: 'var(--text-secondary)' }}>
                  {listFailed || models
                    ? 'The model you picked cannot be checked. Close this and open New Bot to try again.'
                    : newModel === null
                      ? 'The list of models is being read.'
                      : 'The model you picked is being checked again.'}
                </span>
              )}
              {gone && (
                <span role="status" style={{ alignSelf: 'center', fontSize: 12, color: 'var(--text-secondary)' }}>
                  The model you picked is no longer offered. Pick another one.
                </span>
              )}
              <button type="submit" className="btn primary" disabled={beingMade !== null || pickUnchecked || gone}>{beingMade ? 'Creating…' : 'Create Bot'}</button>
            </div>
          </form>
        </div>
      )}
      </div>
      )}
    </div>
  );
};
