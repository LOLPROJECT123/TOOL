import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import type {
  EventRecord,
  RuntimeAdapterInfo,
  SessionRecord,
  SystemDiscoveryReport,
  UsageRecord,
  WarmModelEntry,
} from './types';

import { MarkdownRenderer } from './components/MarkdownRenderer';
import { ImprovePromptButton } from './components/ImprovePromptButton';
import { cacheLabel, firstTokenLabel, prefixLabel, speedLabel } from './components/cacheMetrics';
import { CodexTerminalDrawer } from './components/CodexTerminalDrawer';
import { CodexWorkspaceView } from './components/CodexWorkspaceView';
import { AgentHubView } from './components/AgentHubView';
import { PricingAndEnginePanel } from './components/PricingAndEnginePanel';
import { TeamsAndRouterView } from './components/Phase2Views';
import { EvalArenaPanel } from './components/EvalArenaPanel';
import { ModelPicker, ModelsInMemory, UNAVAILABLE_MESSAGE, resolveSelection, useTypingLoads } from './components/ModelPicker';
import type { ChatOption, Key, PickedModel, Selected } from './components/ModelPicker';
import { ContextPanel } from './components/ContextPanel';
import { AUTOMATIC_WORDS, PINNED_NOTE, SIDE_NOTE, TIGHTENED, autoChats, pickAutomatic, until, type AutoChange } from './components/autoModel';
import { EffortPicker } from './components/EffortPicker';
import { askToUse, MODEL_NOT_CONFIRMED } from './components/confirmModel';
import { ALLOW_PAID_FIRST, decidePaid } from './components/startModel';
import {
  LOCK_BUTTON, LOCK_WORDS, OFFERED, ONLY_HERE, badgeWords, chatNote, choiceName, headerBadge, levelName, lockNotTurned, lockStateOf, lockUnconfirmed, refusalHint, sendAs, shortName, stricter, untickedLevel,
  type Level, type LockState,
} from './components/privacyLevel';
import { DesktopMeter } from './components/DesktopMeter';
import { gpuBandwidth, gpuMemory, replyCost } from './components/meterText';
import { TracePanel } from './components/TracePanel';
import { FailuresPanel } from './components/FailuresPanel';
import { TerminalAndSecurityView } from './components/Phase3Views';
import { VoiceSettingsPanel } from './components/VoiceSettingsPanel';
import { OpenSpecPanel } from './components/OpenSpecPanel';
import { CuratedMemoryPanel } from './components/CuratedMemoryPanel';
import { SkillPacksPanel } from './components/SkillPacksPanel';
import { LoraAdaptersPanel } from './components/LoraAdaptersPanel';
import { EngineHostPanel, HOSTED_STOPPED_MESSAGE, hostedModelEntries, modelKey, useHostedModel } from './components/EngineHostPanel';
import { ModelDownloadsPanel } from './components/ModelDownloadsPanel';
import { AgentWorktreesPanel } from './components/AgentWorktreesPanel';
import { ContextTuckChip } from './components/ContextTuckChip';
import { useSlashCommands, type BranchResult } from './components/CommandMenu';
import { OwnCommandsCard } from './components/OwnCommandsCard';
import { BtwPanel } from './components/BtwPanel';
import { SendChoices, sendModeOf, useChatQueue, type SendMode } from './components/ChatQueue';
import {
  BlackboardAndOfflineView,
  FleetAndServicesView,
  PackagesAndAuditView,
} from './components/Phases4to9Views';

type Tab =
  | 'chat'
  | 'codex'
  | 'terminal'
  | 'agents'
  | 'discovery'
  | 'metrics'
  | 'teams'
  | 'benchmark'
  | 'context'
  | 'fleet'
  | 'blackboard'
  | 'packages'
  | 'providers'
  | 'settings';

const BUILTIN_MODELS = [
  { provider: 'gemini', model_id: 'gemini-3.5-flash-lite', label: 'Gemini 3.5 Flash Lite (BYOK)', residency: 'Third-party API' },
  { provider: 'gemini', model_id: 'gemini-3.6-flash', label: 'Gemini 3.6 Flash (BYOK)', residency: 'Third-party API' },
  { provider: 'openrouter', model_id: 'openai/gpt-4.1', label: 'OpenRouter — GPT-4.1 (BYOK)', residency: 'Third-party API' },
  { provider: 'openrouter', model_id: 'openai/gpt-4.1-mini', label: 'OpenRouter — GPT-4.1 Mini (BYOK)', residency: 'Third-party API' },
  { provider: 'openrouter', model_id: 'anthropic/claude-sonnet-5', label: 'OpenRouter — Claude Sonnet 5 (BYOK)', residency: 'Third-party API' },
  { provider: 'openrouter', model_id: 'deepseek/deepseek-v4.1-flash-1214', label: 'OpenRouter — DeepSeek V4.1 Flash (BYOK)', residency: 'Third-party API' },
  { provider: 'openrouter', model_id: 'qwen/qwen3.8-max-prime', label: 'OpenRouter — Qwen 3.8 Max Prime (BYOK)', residency: 'Third-party API' },
  { provider: 'openrouter', model_id: 'minimax/minimax-m3', label: 'OpenRouter — MiniMax M3 (BYOK)', residency: 'Third-party API' },
  { provider: 'openrouter', model_id: 'xiaomi/mimo-7b-rl', label: 'OpenRouter — Xiaomi MiMo-7B-RL (BYOK)', residency: 'Third-party API' },
  { provider: 'basalt', model_id: 'qwen4', label: 'Basalt Local — Qwen4-35B-A3B NVFP4 (NVIDIA Blackwell)', residency: 'Local' },
  { provider: 'magnitude', model_id: 'Qwen4-35B-A3B-Q4_K_M.gguf', label: 'Magnitude Local — Universal GPU+RAM+SSD GGUF', residency: 'Local' },
  { provider: 'local_builtin', model_id: 'qwen3-4b-local', label: 'Local Built-in (Qwen3-4B diagnostic)', residency: 'Local' },
  { provider: 'claude', model_id: 'claude-sonnet-4-20250514', label: 'Anthropic Direct — Claude Sonnet (BYOK)', residency: 'Third-party API' },
  { provider: 'openai', model_id: 'gpt-4.1', label: 'OpenAI Direct — GPT-4.1 (BYOK)', residency: 'Third-party API' },
  { provider: 'deepseek', model_id: 'deepseek-chat', label: 'DeepSeek Direct API (BYOK)', residency: 'Third-party API' },
  { provider: 'minimax', model_id: 'MiniMax-M3', label: 'MiniMax Direct API (BYOK)', residency: 'Third-party API' },
  { provider: 'qwen', model_id: 'qwen-max', label: 'Qwen DashScope Direct (BYOK)', residency: 'Third-party API' },
  { provider: 'bedrock', model_id: 'anthropic.claude-sonnet-5-v1:0', label: 'AWS Bedrock — Claude Sonnet 5 (BYOK)', residency: 'Third-party API' },
  { provider: 'azure_foundry', model_id: 'gpt-4.1', label: 'Azure AI Foundry — GPT-4.1 (BYOK)', residency: 'Third-party API' },
  { provider: 'databricks', model_id: 'databricks-llama-3-3-70b-instruct', label: 'Databricks Mosaic AI — Llama 3.3 70B (BYOK)', residency: 'Third-party API' },
  { provider: 'opencode', model_id: 'deepseek-v4.1-flash-free', label: 'OpenCode Zen — DeepSeek V4.1 Flash (BYOK)', residency: 'Third-party API' },
];

/** The model list's entry for Automatic. No model has this key. */
const AUTOMATIC_KEY = 'automatic';
const NO_LONGER_AUTOMATIC = 'This chat is no longer set to Automatic. Nothing was sent. Check the model and send again.';
const PIN_REMOVED = "This chat's pin was removed. Nothing was sent. Check the model and send again.";
/** For a side question while the chat is Automatic: the gateway takes a local model. */
const NO_MODEL_NAMED = { provider: AUTOMATIC_KEY, model_id: '', label: '', residency: '' };

/** The provider name the chat uses for a model found on this computer. */
const chatProvider = (runtime: string) => (['ollama', 'lmstudio', 'basalt'].includes(runtime) ? runtime : 'llamacpp');

const LOCKED_NOTE = 'Local Only is locked for the gateway. Change it in Settings, Privacy.';
const ENV_LOCKED_NOTE =
  'Local Only is locked by HARNESS_LOCAL_ONLY where the gateway was started. Remove it there and restart TOOL to change this.';

/** In an error that holds the only copy of the words; watching a reply keeps it. */
const NOT_PUT_BACK = 'Could not check whether your message was saved, so it was not put back.';

/** What a message goes to, why it may not go, or that Automatic is to pick. */
type Target = { model: ChatOption; line?: string } | { error: string } | { automatic: true };

/** The chat's pinned model, or null. Throws when it cannot be read. */
async function readPin(sessionId: string, signal?: AbortSignal): Promise<Key | null> {
  const res = await fetch(`/api/model-picker/pin?session_id=${encodeURIComponent(sessionId)}`, { signal });
  if (!res.ok) throw new Error('pin');
  return (await res.json()).pin;
}

/** A key that is there, not one that was tried. */
const keyBadge = (source: string) => (source === 'env_var' ? 'Key from environment' : 'Key saved');

export default function App() {
  const [theme, setTheme] = useState<'light' | 'dark'>('light');
  const [tab, setTab] = useState<Tab>('chat');
  const [terminalOpen, setTerminalOpen] = useState(false);
  const [sidebarOpen, setSidebarOpen] = useState(true);
  const [chatSearch, setChatSearch] = useState('');
  const [copiedId, setCopiedId] = useState<string | null>(null);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key === '`') {
        e.preventDefault();
        setTerminalOpen((o) => !o);
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);

  const [discovery, setDiscovery] = useState<SystemDiscoveryReport | null>(null);
  const [scanning, setScanning] = useState(false);

  const [keyProvider, setKeyProvider] = useState<string>('openrouter');
  const [apiKeyInput, setApiKeyInput] = useState('');
  const [keyStatus, setKeyStatus] = useState<string | null>(null);

  const [sessions, setSessions] = useState<SessionRecord[]>([]);
  const [activeSessionId, setActiveSessionId] = useState<string | null>(null);
  const [events, setEvents] = useState<EventRecord[]>([]);
  const [usage, setUsage] = useState<UsageRecord[]>([]);
  // undefined while it is being read, null when it could not be.
  const [adapters, setAdapters] = useState<RuntimeAdapterInfo[] | null>();
  const [warmPool, setWarmPool] = useState<WarmModelEntry[]>([]);

  // Composer controls
  const [prompt, setPrompt] = useState('');
  // The model the owner chose, held as the object itself. A chat's pin goes
  // over it; nothing else replaces it.
  const [chosen, setChosen] = useState<Selected>({ provider: 'local_builtin', model_id: 'qwen3-4b-local' });
  const [pinned, setPinned] = useState<{ sessionId: string; model: Key } | null>(null);
  const [pinVersion, setPinVersion] = useState(0);
  const [refused, setRefused] = useState<string | null>(null);
  const [showPicker, setShowPicker] = useState(false);
  // The owner's choice on this page. The lock never changes it.
  const [privacyClass, setPrivacyClass] = useState<Level>('local_only');
  // The gateway's lock, only as the gateway answered it.
  const [lockState, setLockState] = useState<LockState>('loading');
  const [localOnlyLockSource, setLocalOnlyLockSource] = useState<string | null>(null);
  const [lockProblem, setLockProblem] = useState<string | null>(null);
  const [lockSaving, setLockSaving] = useState(false);
  // Set once the owner uses the privacy level or the lock: loading leaves them alone then.
  const privacyTouched = useRef(false);
  // The newest read or change of the lock: an older answer is not shown.
  const lockAsked = useRef(0);
  const lockBusy = useRef(false);
  const lockNow = useRef(lockState);
  lockNow.current = lockState;
  // The last lock the gateway answered readably.
  const lockSeen = useRef<'on' | 'off' | null>(null);
  // Held while a chat is being made: a second one is not made, and nothing is sent.
  const makingChat = useRef(false);
  const [holdSend, setHoldSend] = useState(false);
  // The level chosen before the sidebar's "Local Only" box was ticked.
  const beforeTick = useRef<Level | null>(null);
  // The line under a refusal, kept with the error it belongs to.
  const [hint, setHint] = useState<{ error: string; line: string } | null>(null);
  // Set once the owner sends, queues or opens a chat: nothing is selected after that.
  const started = useRef(false);
  const pinNow = useRef(false);
  const [paidNote, setPaidNote] = useState(false);
  const chosenNow = useRef(chosen);
  chosenNow.current = chosen;
  const [explanationLevel, setExplanationLevel] = useState<'Simple' | 'Standard' | 'Technical' | 'Expert'>('Simple');
  // Automatic, per chat. The number only makes the page look again.
  const [, setAutoSeen] = useState(0);
  const [autos] = useState(() => autoChats((input, init) => fetch(input, init), () => setAutoSeen((n) => n + 1)));
  /** What Automatic picked for the last message sent from here. */
  const [autoPick, setAutoPick] = useState<{ sid: string; line: string; provider: string; model_id: string } | null>(null);
  /** The send that has not left yet, so Stop ends it here and nothing follows. */
  const unsent = useRef<AbortController | null>(null);
  const stops = useRef(0);
  /** The choice of level as it is now, for a send that took a while. */
  const privacyNow = useRef(privacyClass);
  useLayoutEffect(() => {
    privacyNow.current = privacyClass;
  }, [privacyClass]);
  const [sending, setSending] = useState(false);
  // Send takes Stop's place when a reply ends, so it stays off for a second:
  // a click meant for Stop must not send the draft. Enter in the box still does.
  const [wasSending, setWasSending] = useState(sending);
  const [sendHeld, setSendHeld] = useState(0);
  if (wasSending !== sending) {
    setWasSending(sending);
    if (!sending) setSendHeld((n) => n + 1);
  }
  useEffect(() => {
    if (!sendHeld) return;
    const timer = window.setTimeout(() => setSendHeld(0), 1000);
    return () => window.clearTimeout(timer);
  }, [sendHeld]);
  // Stop takes its focus with it when a reply ends. The frame round the message
  // box gets it, so an Enter meant for Stop does not send the draft.
  const stopFocused = useRef(false);
  useLayoutEffect(() => {
    if (sending || !stopFocused.current) return;
    stopFocused.current = false;
    if (document.activeElement && document.activeElement !== document.body) return;
    document.querySelector<HTMLElement>('.composer-box')?.focus();
  }, [sending]);
  const [streamingText, setStreamingText] = useState<string | null>(null);
  const [streamMetrics, setStreamMetrics] = useState<{
    tokPerSec: number | null;
    tokSource: 'measured' | 'reported' | 'estimated';
    ttftMs: number | null;
    ttftSource?: string;
  } | null>(null);
  const abortControllerRef = useRef<AbortController | null>(null);
  /** Held by the call that is sending or queueing the draft, until it is taken. */
  const takingDraft = useRef<object | null>(null);
  // Session whose reply this tab is currently watching, and the open chat.
  const runSessionRef = useRef<string | null>(null);
  const activeSessionRef = useRef<string | null>(null);
  const [chatError, setChatError] = useState<string | null>(null);
  // An error that stays until the owner types, sends or closes it.
  const keptError = useRef<string | null>(null);
  // The chat a kept error is about, while its words do not name it.
  const keptChat = useRef<string | null>(null);
  const [lastCompactionId, setLastCompactionId] = useState<string | null>(null);
  // Side question panel (#110): the chat it was opened for and its first question.
  const [btw, setBtw] = useState<{ sid: string; question: string; n: number } | null>(null);
  const preloadTimer = useRef<number | null>(null);

  useEffect(() => {
    document.documentElement.setAttribute('data-theme', theme);
    try { localStorage.setItem('harness-theme', theme); } catch { /* private mode */ }
  }, [theme]);
  useEffect(() => {
    try {
      const saved = localStorage.getItem('harness-theme');
      if (saved === 'dark' || saved === 'light') setTheme(saved);
    } catch { /* ignore */ }
  }, []);

  /** A choice of level is this page's alone. It never touches the gateway's lock. */
  const chooseLevel = (next: Level) => {
    privacyTouched.current = true;
    beforeTick.current = null;
    setPrivacyClass(next);
  };

  /** The sidebar's "Local Only" box. Unticking goes back to the level before the tick. */
  const tickLocal = (on: boolean) => {
    if (!on) {
      chooseLevel(untickedLevel(beforeTick.current));
      return;
    }
    const before = privacyClass;
    chooseLevel('local_only');
    beforeTick.current = before;
  };

  const showLock = (answer: unknown) => {
    const state = lockStateOf(answer);
    if (state !== 'unreadable') lockSeen.current = state;
    setLockState(state);
    setLocalOnlyLockSource(state === 'on' ? ((answer as { source?: string | null }).source ?? 'settings') : null);
  };

  const fetchLock = (within = 10000) =>
    fetch('/api/settings/local-only', { cache: 'no-store', signal: AbortSignal.timeout(within) })
      .then((r) => (r.ok ? r.json() : null))
      .catch(() => null);

  /** Reads the lock, shows it and returns it. */
  const readLock = async (within?: number): Promise<LockState> => {
    // A change on its way answers for itself.
    if (lockBusy.current) return lockNow.current;
    const mine = ++lockAsked.current;
    const answer = await fetchLock(within);
    if (mine === lockAsked.current) showLock(answer);
    return lockStateOf(answer);
  };

  /**
   * The lock as it is now, for what cannot be taken back. Waits about two
   * seconds, then goes by the last readable answer; never seen counts as on.
   */
  const lockToday = async (): Promise<'on' | 'off'> => {
    const read = await readLock(2000);
    return read === 'on' || read === 'off' ? read : (lockSeen.current ?? 'on');
  };

  /** Turns the gateway's lock on or off. What is shown changes only by its answer. */
  const changeLock = async (on: boolean) => {
    if (lockBusy.current) return;
    lockBusy.current = true;
    lockAsked.current += 1;
    privacyTouched.current = true;
    setLockSaving(true);
    setLockProblem(null);
    const unsure = lockUnconfirmed(on);
    try {
      const res = await fetch('/api/settings/local-only', {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ enabled: on }),
        signal: AbortSignal.timeout(10000),
      });
      const data = await res.json().catch(() => null);
      if (res.ok && lockStateOf(data) !== 'unreadable') {
        showLock(data);
        return;
      }
      setLockProblem(res.ok ? unsure : lockNotTurned(on, data?.error));
      showLock(await fetchLock());
    } catch {
      setLockProblem(unsure);
      showLock(await fetchLock());
    } finally {
      lockBusy.current = false;
      setLockSaving(false);
    }
  };
  const loadInitial = async () => {
    // The built-in and Local Only until more is known, also if the gateway
    // cannot be asked. A model chosen by hand meanwhile stays.
    const waiting: Selected = { provider: 'local_builtin', model_id: 'qwen3-4b-local' };
    setChosen((now) => (now === chosen ? waiting : now));
    setPrivacyClass('local_only');
    // The lock is shown as soon as its own answer is in.
    const lockRead = ++lockAsked.current;
    const lockAnswer = fetchLock().then((answer) => {
      if (lockRead === lockAsked.current) showLock(answer);
      return answer;
    });
    try {
      const [discRes, sessRes, adaptRes, warmRes, useRes] = await Promise.all([
        fetch('/api/discovery'),
        fetch('/api/sessions'),
        fetch('/api/runtime/adapters'),
        fetch('/api/warm-pool'),
        fetch('/api/usage'),
      ]);
      const lockData = await lockAnswer;
      const gatewayOff = lockData?.enabled === false;
      if (discRes.ok) {
        const d: SystemDiscoveryReport = await discRes.json();
        setDiscovery(d);
        void (async () => {
          try {
            const res = await fetch('/api/model-picker/starting-model', { signal: AbortSignal.timeout(10000) });
            if (!res.ok) return;
            const start = await res.json();
            const first = (provider: string, model_id: string) =>
              setChosen((now) => (now === waiting ? { provider, model_id } : now));
            if (start.model) {
              first(chatProvider(start.model.source_runtime), start.model.model_id);
            } else if (start.changed_only) {
              setChatError('The models on this computer were changed so they refuse less. Choose one yourself to use it.');
            } else {
              // A paid model may start only where there is none on this computer,
              // and only if the owner allows paid models.
              const read = (url: string, init?: RequestInit) =>
                fetch(url, { ...init, signal: AbortSignal.timeout(10000) })
                  .then((r) => (r.ok ? r.json() : null))
                  .catch(() => null);
              const chose = () =>
                chosenNow.current !== waiting || privacyTouched.current || started.current;
              const found = { start, scanFoundLocal: Boolean(d.local_models?.length), locked: !gatewayOff, providers: d.api_providers };
              const answer = await decidePaid(found, read, chose);
              if (answer.step === 'say' && !pinNow.current) setPaidNote(true);
              if (answer.step === 'select') {
                first(answer.paid.provider, answer.paid.model_id);
                setPrivacyClass('api_ok');
              }
            }
          } catch {
            // The built-in stays.
          }
        })();
      }
      if (sessRes.ok) {
        const list: SessionRecord[] = await sessRes.json();
        setSessions(list);
        if (list.length > 0 && !activeSessionId) {
          setActiveSessionId(list[0].id);
        }
      }
      setAdapters(adaptRes.ok ? await adaptRes.json() : null);
      if (warmRes.ok) setWarmPool(await warmRes.json());
      if (useRes.ok) setUsage(await useRes.json());
    } catch {
      // Gateway may still be booting
      setAdapters((now) => now ?? null);
      if (lockRead === lockAsked.current) showLock(await lockAnswer);
    }
  };

  useEffect(() => {
    loadInitial();
  }, []);

  // Another screen may have changed the lock since.
  useEffect(() => {
    if (tab === 'settings') void readLock();
  }, [tab]);
  // So may another window or device, while this one was away.
  useEffect(() => {
    const look = () => {
      if (document.visibilityState === 'visible') void readLock();
    };
    document.addEventListener('visibilitychange', look);
    window.addEventListener('focus', look);
    return () => {
      document.removeEventListener('visibilitychange', look);
      window.removeEventListener('focus', look);
    };
  }, []);

  // The note about paid models goes once a model or privacy level is chosen.
  useEffect(() => {
    setPaidNote(false);
  }, [chosen, pinned, privacyClass]);

  // The llama.cpp server TOOL started (#118).
  const hosted = useHostedModel();

  const pinModel = pinned && pinned.sessionId === activeSessionId ? pinned.model : null;
  pinNow.current = Boolean(pinModel);
  const wanted: Selected = pinModel ? { ...pinModel, fromPicker: true } : chosen;
  const wantedKey = modelKey(wanted);

  const modelOptions = useMemo((): ChatOption[] => {
    const detected = (discovery?.local_models ?? []).map((m) => ({
      provider: chatProvider(m.source_runtime),
      model_id: m.path_or_ref || m.name,
      label: `${m.name} (${m.source_runtime}, ${m.quant})`,
      residency: 'Local',
      endpoint: m.endpoint ?? undefined,
    }));
    return [
      ...detected,
      ...hostedModelEntries(hosted, wantedKey),
      ...BUILTIN_MODELS.map((b) => ({ ...b, endpoint: undefined as string | undefined })),
    ];
  }, [discovery, hosted, wantedKey]);

  // Shown in the chat. New chats record the owner's choice, never another
  // chat's pin.
  const sentAs = sendAs(privacyClass, lockState);
  // The open chat keeps its own level; the gateway takes the stricter one.
  const chatLevel = sessions.find((s) => s.id === activeSessionId)?.privacy_class;
  const usedLevel = stricter(sentAs, chatLevel ?? 'api_ok');
  const levelNote = chatNote(privacyClass, chatLevel, lockState);
  const selection = resolveSelection(modelOptions, wanted, refused);
  const selectedModel = selection.model;
  const baseModel = resolveSelection(modelOptions, chosen, refused).model;

  useEffect(() => {
    if (!activeSessionId) return;
    let stale = false;
    readPin(activeSessionId)
      .then((model) => {
        if (!stale) setPinned(model ? { sessionId: activeSessionId, model } : null);
      })
      .catch(() => {});
    return () => {
      stale = true;
    };
  }, [activeSessionId, pinVersion]);

  // A chat's setting is read when it is opened. What was chosen for a chat
  // not made yet belongs to no other chat.
  useEffect(() => {
    if (!activeSessionId) return;
    autos.dropDraft();
    void autos.load(activeSessionId);
  }, [autos, activeSessionId]);

  const auto = autos.shown(activeSessionId);
  // A pinned model beats Automatic.
  const autoOn = auto.mode === 'auto' && !pinModel;
  const pickHere = autoOn && autoPick?.sid === activeSessionId ? autoPick : null;

  // A failure is said once: not here while the error above the box says it.
  const problemLine = auto.problem && chatError?.includes(auto.problem) ? null : auto.problem;

  const chooseAuto = (change: AutoChange) => {
    setAutoPick(null);
    // A failed save is said by the chat's own line, until a save works.
    void autos.choose(activeSessionId, change);
  };
  /**
   * A model chosen by hand ends Automatic for the chat. It is always saved: what
   * the screen shows may be behind what the gateway has.
   */
  const leaveAuto = () => chooseAuto({ mode: 'fixed' });

  const chooseFromPicker = (m: PickedModel) => {
    if (pinModel) {
      setChatError('This chat has a pinned model. Remove the pin to use another one here.');
      return;
    }
    leaveAuto();
    setRefused(null);
    setChosen({ provider: m.provider, model_id: m.model_id, hosted: m.hosted, endpoint: m.endpoint ?? undefined, name: m.name, fromPicker: true });
    setShowPicker(false);
  };

  /**
   * The model to send to, checked for this chat. Its pin is read now, not
   * from the screen. Returns a plain message when nothing may be sent, and
   * `automatic` when the chat leaves the choice to `pickFor`.
   */
  const targetFor = async (
    sid: string,
    level: Level = sentAs,
    // `signal`: ends the waits, for a send that Stop can still end.
    // `wasAuto`, `wasPinned`: the screen showed Automatic, or a pin, when this
    // message was sent off.
    { signal, wasAuto = false, wasPinned = false }: { signal?: AbortSignal; wasAuto?: boolean; wasPinned?: boolean } = {},
  ): Promise<Target> => {
    // The pin and the setting are read side by side.
    const setting = autos.forSend(sid, signal);
    let pin: Key | null;
    try {
      pin = await until(readPin(sid, signal), signal);
    } catch {
      return { error: "Could not check this chat's pinned model, so nothing was sent." };
    }
    // A read that was ended says nothing about the pin.
    if (signal?.aborted) return { error: 'Nothing was sent.' };
    // What is on screen changes only if this chat is still the one shown.
    const shown = () => (activeSessionRef.current ?? sid) === sid;
    if (shown()) setPinned(pin ? { sessionId: sid, model: pin } : null);
    if (!pin) {
      const read = await setting;
      if ('error' in read) return read;
      if (read.setting.mode === 'auto') return { automatic: true };
      // The model that would be used now was not the one on screen.
      if (wasAuto) return { error: NO_LONGER_AUTOMATIC };
      if (wasPinned) return { error: PIN_REMOVED };
    }
    const want: Selected = pin ? { ...pin, fromPicker: true } : chosen;
    const options = [...modelOptions, ...hostedModelEntries(hosted, modelKey(want))];
    const found = resolveSelection(options, want, null);
    if (found.problem === 'stopped') return { error: HOSTED_STOPPED_MESSAGE };
    if (found.problem) return { error: UNAVAILABLE_MESSAGE };
    // A choice from the picker is checked again, even if the chat lists it too.
    if (!pin && found.listed && !chosen.fromPicker) return { model: found.model };
    // Stop ends this wait too.
    const ask = async (url: RequestInfo | URL, init?: RequestInit) => {
      const res = await until(fetch(url, { ...init, signal }), signal);
      if (!res) throw new Error('Stopped');
      return res;
    };
    const answer = await askToUse({ session_id: sid, privacy_class: level, provider: want.provider, model_id: want.model_id, hosted: want.hosted }, ask);
    if (signal?.aborted) return { error: 'Nothing was sent.' };
    if ('unconfirmed' in answer) return { error: MODEL_NOT_CONFIRMED };
    if ('why' in answer) {
      if (shown()) setRefused(modelKey(want));
      const why = answer.why || UNAVAILABLE_MESSAGE;
      return { error: pin ? `${why} This chat's pinned model was not replaced.` : why };
    }
    if (shown()) setRefused(null);
    const picked = answer.picked;
    return {
      model: { ...found.model, provider: picked.provider, model_id: picked.model_id, endpoint: picked.endpoint ?? undefined },
    };
  };

  /** Automatic's model for one message. Never another one in its place. */
  const pickFor = async (
    sid: string,
    level: Level,
    text: string,
    signal?: AbortSignal,
  ): Promise<Target> => {
    const answer = await pickAutomatic(sid, level, text, fetch, signal);
    if ('error' in answer) return answer;
    const { provider, model_id, hosted, endpoint, name } = answer.picked;
    return {
      model: { provider, model_id, hosted, endpoint: endpoint ?? undefined, label: name, residency: '' },
      line: answer.line,
    };
  };

  /** Why nothing may go at `level` any more: the choice or the lock is stricter now. */
  const tightened = (level: Level) =>
    stricter(level, sendAs(privacyNow.current, lockNow.current)) === level ? null : TIGHTENED;

  /** A side question does not use Automatic: no model is named for it. */
  const sideModel = async (sid: string) => {
    const target = await targetFor(sid);
    return 'automatic' in target ? { model: NO_MODEL_NAMED } : target;
  };

  const handleRescan = async () => {
    setScanning(true);
    try {
      const res = await fetch('/api/discovery/rescan', { method: 'POST' });
      if (res.ok) setDiscovery(await res.json());
    } finally {
      setScanning(false);
    }
  };

  const handleSaveKey = async () => {
    setKeyStatus(null);
    const res = await fetch('/api/providers/key', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ provider: keyProvider, api_key: apiKeyInput }),
    });
    if (res.ok) {
      const answer: { kept?: boolean; notice?: string } | null = await res.json().catch(() => null);
      const where =
        answer?.kept === true
          ? " in your system's key store. It stays after a restart."
          : answer?.kept === false
            ? ' in memory only. Enter it again after a restart.'
            : '.';
      const done = apiKeyInput.trim() ? `Saved the ${keyProvider} key${where}` : `Removed the ${keyProvider} key.`;
      setKeyStatus(answer?.notice ? `${done} ${answer.notice}` : done);
      setApiKeyInput('');
      handleRescan();
    }
  };

  /** Runs `make` unless a chat is already being made. */
  const oneChatAtATime = async <T,>(make: () => Promise<T>): Promise<T | undefined> => {
    if (makingChat.current) return undefined;
    makingChat.current = true;
    setHoldSend(true);
    try {
      return await make();
    } finally {
      makingChat.current = false;
      setHoldSend(false);
    }
  };

  /** The chat to send in, the level to send with, and the level the chat has recorded. */
  const ensureSession = async (): Promise<{ sid: string; level: Level; recorded: unknown }> => {
    started.current = true;
    if (activeSessionId) {
      return { sid: activeSessionId, level: sentAs, recorded: sessions.find((s) => s.id === activeSessionId)?.privacy_class };
    }
    // A new chat keeps its level for good, so the lock is read first.
    const level = sendAs(privacyClass, await lockToday());
    const res = await fetch('/api/sessions', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        title: prompt.trim().slice(0, 42) || 'New Local Session',
        privacy_class: level,
        provider: baseModel.provider,
        model_id: baseModel.model_id,
        efficiency_mode: 'Auto',
        explanation_level: explanationLevel,
        runtime_adapter: 'native',
      }),
    });
    const created: SessionRecord = await res.json();
    // Saved before the first message: the send waits for it.
    if (typeof created?.id === 'string') void autos.bind(created.id);
    setSessions((prev) => [created, ...prev]);
    setActiveSessionId(created.id);
    return { sid: created.id, level, recorded: level };
  };

  const handleNewChat = async () => {
    started.current = true;
    await oneChatAtATime(makeNewChat);
  };
  const makeNewChat = async () => {
    started.current = true;
    // A new chat keeps its level for good, so the lock is read first.
    const level = sendAs(privacyClass, await lockToday());
    const res = await fetch('/api/sessions', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        title: `Session ${sessions.length + 1}`,
        privacy_class: level,
        provider: baseModel.provider,
        model_id: baseModel.model_id,
        efficiency_mode: 'Auto',
        explanation_level: explanationLevel,
        runtime_adapter: 'native',
      }),
    });
    if (res.ok) {
      const created: SessionRecord = await res.json();
      void autos.bind(created.id);
      setSessions((prev) => [created, ...prev]);
      setActiveSessionId(created.id);
      setEvents([]);
      setTab('chat');
    }
  };

  // Only if the owner turned loading while typing on (debounced). Otherwise
  // typing sends nothing.
  const typingLoads = useTypingLoads();
  const lockNote =
    localOnlyLockSource === 'env' ? ENV_LOCKED_NOTE : localOnlyLockSource !== null ? LOCKED_NOTE : undefined;
  const handlePromptChange = (val: string) => {
    // Someone who types at once stays on the built-in model.
    started.current = true;
    setPrompt(val);
    setChatError((e) => (e === keptError.current ? null : e));
    if (preloadTimer.current) window.clearTimeout(preloadTimer.current);
    // With Automatic the model is not known yet, so none is loaded ahead.
    if (typingLoads && val.trim().length > 8 && selectedModel && !autoOn) {
      preloadTimer.current = window.setTimeout(() => {
        fetch('/api/warm-pool/preload', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            provider: selectedModel.provider,
            model_id: selectedModel.model_id,
          }),
        }).catch(() => {});
      }, 450);
    }
  };

  // #55: a reply belongs to the gateway, not this tab. Closing the tab or
  // switching chats only stops watching (the reply keeps going and can be
  // picked up again); the Stop button asks the gateway to end it.
  const stopGeneration = async () => {
    stops.current += 1;
    const controller = abortControllerRef.current;
    // Nothing has left for the gateway: ending the send here is all there is to stop.
    if (controller && unsent.current === controller) {
      controller.abort();
      return;
    }
    const sid = runSessionRef.current;
    if (sid) {
      try {
        const res = await fetch(`/api/sessions/${sid}/cancel`, { method: 'POST' });
        const data = await res.json().catch(() => ({}));
        if (!res.ok) {
          // Keep watching: detaching here would hide a reply that is still running.
          setChatError(
            `Could not stop the reply${data.error ? ` (${data.error})` : ''}. It may still be running — try Stop again.`,
          );
          return;
        }
        if (data.cancelled || data.status === 'working') {
          // The open stream gets the final "cancelled" (or "done") frame and closes itself.
          if (!data.cancelled && data.reason) setChatError(data.reason);
          return;
        }
      } catch {
        setChatError('Could not reach the gateway to stop the reply. It may still be running — try Stop again.');
        return;
      }
    }
    // Nothing running on the gateway (or no session yet): stop this request.
    // The finally block in sendMessage / attachToRun resets the chat state.
    controller?.abort();
  };

  const refreshAfterRun = async (sid: string) => {
    if (sid === activeSessionRef.current) {
      const evRes = await fetch(`/api/sessions/${sid}/events?after_seq=0`);
      if (evRes.ok && sid === activeSessionRef.current) setEvents(await evRes.json());
    }
    const useRes = await fetch('/api/usage');
    if (useRes.ok) setUsage(await useRes.json());
    const warmRes = await fetch('/api/warm-pool');
    if (warmRes.ok) setWarmPool(await warmRes.json());
  };

  /** Read one run's SSE stream (fresh send or re-attach) into the chat view. */
  const consumeRunStream = async (
    res: Response,
    reqStart: number,
    reattached: boolean,
    onError?: (why: string) => void,
  ) => {
    const reader = res.body!.getReader();
    const decoder = new TextDecoder();
    let buffer = '';
    let currentEvent = 'message';
    let accText = '';
    let chunkCount = 0;
    let firstTokenAt: number | null = null;
    let outcome: 'done' | 'cancelled' | 'error' | null = null;

    const processLine = (rawLine: string) => {
      const line = rawLine.replace(/\r$/, '');
      if (line === '') {
        currentEvent = 'message';
        return;
      }
      if (line.startsWith('event:')) {
        currentEvent = line.slice(6).trim();
        return;
      }
      if (!line.startsWith('data:')) return;
      const rawData = line.slice(5).trim();
      if (!rawData) return;
      let payload;
      try {
        payload = JSON.parse(rawData);
      } catch {
        return; // ignore malformed SSE frame
      }
      if (currentEvent === 'reset') {
        // Missed frames are gone: show what the gateway has so far instead.
        accText = payload.run?.partial_text ?? '';
        setStreamingText(accText);
      } else if (currentEvent === 'meta') {
        if (payload.compaction?.snapshot_id) setLastCompactionId(payload.compaction.snapshot_id);
      } else if (currentEvent === 'delta') {
        const delta: string = payload.delta ?? '';
        if (!delta) return;
        if (firstTokenAt === null) firstTokenAt = performance.now();
        chunkCount += 1;
        accText += delta;
        setStreamingText(accText);
        const elapsedSec = Math.max((performance.now() - reqStart) / 1000, 0.05);
        const ttftSource = typeof payload.ttft_source === 'string' ? payload.ttft_source : undefined;
        const tokSource: 'measured' | 'reported' | 'estimated' =
          payload.tok_per_sec_source === 'measured'
            ? 'measured'
            : payload.tok_per_sec_source === 'reported'
              ? 'reported'
              : 'estimated';
        const ttftVal =
          typeof payload.ttft_ms === 'number'
            ? Math.round(payload.ttft_ms)
            : ttftSource === 'measured' && firstTokenAt !== null && !reattached
              ? Math.round(firstTokenAt - reqStart)
              : null;
        setStreamMetrics({
          // After re-attaching, missed text arrives in one burst: no honest tok/s.
          tokPerSec: reattached ? null : Number((chunkCount / elapsedSec).toFixed(1)),
          tokSource,
          ttftMs: ttftVal,
          ttftSource,
        });
      } else if (currentEvent === 'error') {
        outcome = 'error';
        setChatError(payload.error || 'Streaming error');
        // A declined reply is not kept, so what was shown of it goes too. So
        // does one the chat holds: the live copy would be a second one.
        if (payload.declined || payload.saved === true) setStreamingText(null);
        onError?.(payload.error || '');
      } else if (currentEvent === 'cancelled') {
        outcome = 'cancelled';
        if (payload.saved === false) {
          // Keep the text on screen: it is the only copy.
          outcome = 'error';
          setChatError('The reply was stopped, but what was written could not be saved. Copy it now if you need it.');
        }
      } else if (currentEvent === 'done') {
        outcome = 'done';
        if (payload.compaction?.snapshot_id) setLastCompactionId(payload.compaction.snapshot_id);
      }
    };

    while (true) {
      const { value, done } = await reader.read();
      if (done) break;
      buffer += decoder.decode(value, { stream: true });
      let nl = buffer.indexOf('\n');
      while (nl !== -1) {
        processLine(buffer.slice(0, nl));
        buffer = buffer.slice(nl + 1);
        nl = buffer.indexOf('\n');
      }
    }
    return outcome as 'done' | 'cancelled' | 'error' | null;
  };

  /** Pick up a reply that is still being written (after a reload, a closed tab, or switching chats). */
  const attachToRun = async (sid: string) => {
    if (abortControllerRef.current && !abortControllerRef.current.signal.aborted) return;
    const stRes = await fetch(`/api/sessions/${sid}/run`).catch(() => null);
    if (!stRes?.ok) return;
    const st = await stRes.json().catch(() => null);
    if (st?.status !== 'working' || sid !== activeSessionRef.current) return;
    if (abortControllerRef.current && !abortControllerRef.current.signal.aborted) return;
    const controller = new AbortController();
    abortControllerRef.current = controller;
    runSessionRef.current = sid;
    setChatError((e) => (e === keptError.current || e?.includes(NOT_PUT_BACK) ? e : null));
    setStreamingText('');
    setStreamMetrics(null);
    setSending(true);
    try {
      const res = await fetch(`/api/sessions/${sid}/attach`, {
        headers: { Accept: 'text/event-stream' },
        signal: controller.signal,
      });
      if (!res.ok || !res.body) return;
      const outcome = await consumeRunStream(res, performance.now(), true);
      // A stopped reply is saved with the chat, so the live copy goes too.
      if ((outcome === 'done' || outcome === 'cancelled') && !controller.signal.aborted) {
        setStreamingText(null);
        setStreamMetrics(null);
      }
      await refreshAfterRun(sid);
    } catch (err) {
      if ((err as Error)?.name !== 'AbortError') {
        setChatError((err as Error)?.message || 'Lost the connection to the reply.');
      }
    } finally {
      if (abortControllerRef.current === controller) {
        abortControllerRef.current = null;
        runSessionRef.current = null;
        setSending(false);
      }
    }
  };

  /**
   * Whether the gateway saved `text` as a message after event `after`, read
   * from the chat itself. Null when the chat cannot be read.
   */
  const wasSaved = async (sid: string, text: string, after: number): Promise<boolean | null> => {
    try {
      const res = await fetch(`/api/sessions/${sid}/events?after_seq=0`);
      const list: EventRecord[] | null = res.ok ? await res.json() : null;
      if (!Array.isArray(list)) return null;
      if (sid === activeSessionRef.current) setEvents(list);
      return list.some((e) => e.seq > after && e.actor_kind === 'user' && e.payload?.text === text);
    } catch {
      return null;
    }
  };

  /** Take the sent words out of the box, keeping anything typed since. */
  const removeSent = (sent: string) =>
    setPrompt((draft) => (draft.startsWith(sent) ? draft.slice(sent.length).trimStart() : draft));

  /** An error about chat `sid`: names it once another chat is open. */
  const about = (sid: string, why: string) => {
    if (!activeSessionRef.current || activeSessionRef.current === sid) return why;
    const name = `the chat “${sessions.find((s) => s.id === sid)?.title ?? 'you were in'}”`;
    return /this chat/i.test(why)
      ? why.replace(/this chat/i, (found) => found[0] + name.slice(1))
      : `In ${name}: ${why}`;
  };

  // `typed` is what the composer held, when the words came from it.
  const sendMessage = async (
    overrideText?: string,
    overrideLevel?: typeof explanationLevel,
    typed: string | undefined = overrideText === undefined ? prompt : undefined,
  ) => {
    const text = (overrideText ?? prompt).trim();
    if (!text) return;
    started.current = true;
    setPaidNote(false);
    // Words that were not taken go back before anything typed since, once.
    const putBack = (words: string) =>
      setPrompt((draft) => (draft && draft !== words ? `${words}\n\n${draft}` : words));
    // Slash input has already cleared the box, so words not sent go back.
    const giveBack = () => {
      if (overrideText !== undefined && typed !== undefined) putBack(typed);
    };
    // A second Enter must not take the same draft again.
    if (typed !== undefined && takingDraft.current) {
      giveBack();
      return;
    }
    // The command parser answered after another chat was opened. The words
    // belong to the chat open at Enter: the gateway sends them from its queue,
    // so nothing of that reply shows here.
    if (activeSessionId && activeSessionRef.current !== activeSessionId) {
      void queueDraft('queue', text).then((problem) => {
        if (problem) giveBack();
      });
      return;
    }
    // A chat is being made: the words stay until it is there.
    if (makingChat.current) {
      giveBack();
      return;
    }
    if (sending) {
      // A typed message waits its turn; the other buttons do nothing meanwhile.
      if (overrideText === undefined) void queueDraft('queue');
      else giveBack();
      return;
    }
    // With no chat yet there is no pin: check before making one.
    if (!activeSessionId && selection.problem && !autos.drafted()) {
      setChatError(selection.problem === 'stopped' ? HOSTED_STOPPED_MESSAGE : UNAVAILABLE_MESSAGE);
      giveBack();
      return;
    }
    setChatError(null);
    setStreamingText('');
    setStreamMetrics(null);
    setSending(true);
    const mine = {};
    if (typed !== undefined) takingDraft.current = mine;
    const controller = new AbortController();
    abortControllerRef.current = controller;
    unsent.current = controller;
    setAutoPick(null);
    const reqStart = performance.now();
    // Set once the words are on their way to the gateway.
    let posted = false;
    // A chat whose running reply to watch once this send is done.
    let watch: string | null = null;
    // What this press of Send goes with, as the screen has it.
    const modelForSend = (to: string, at: Level) => targetFor(to, at, { signal: controller.signal, wasAuto: autoOn, wasPinned: Boolean(pinModel) });
    try {
      const made = await oneChatAtATime(ensureSession);
      if (!made) {
        giveBack();
        return;
      }
      const { sid, level, recorded } = made;
      runSessionRef.current = sid;
      let target: Target = await modelForSend(sid, level);
      if ('automatic' in target && !controller.signal.aborted) {
        target = await pickFor(sid, level, text, controller.signal);
      }
      // Stopped, or another chat was opened: a late answer sends nothing.
      if (controller.signal.aborted || 'automatic' in target) {
        // Another chat's reply may be on screen by now.
        if (abortControllerRef.current === controller) setStreamingText(null);
        giveBack();
        return;
      }
      unsent.current = null;
      const refusal = 'error' in target ? target.error : tightened(level);
      if ('error' in target || refusal) {
        setChatError(refusal);
        setStreamingText(null);
        giveBack();
        return;
      }
      if (!overrideText && typed !== undefined) removeSent(typed);
      // The draft is taken (slash input cleared the box already).
      if (takingDraft.current === mine) takingDraft.current = null;
      const lastSeq = events.reduce((n, e) => (e.session_id === sid ? Math.max(n, e.seq) : n), 0);
      // After a failure the words go back only if the gateway did not save
      // them, so they are never there twice.
      const unsure = (why: string) =>
        typed === undefined
          ? why
          : `${why} ${NOT_PUT_BACK} Your message: ${typed}`;
      const failed = async (why: string, notSaved: boolean, line: string | null = null) => {
        const saved = notSaved ? false : await wasSaved(sid, text, lastSeq);
        if (saved === false && typed !== undefined) putBack(typed);
        const shownError = saved === null ? unsure(about(sid, why)) : about(sid, why);
        setHint(line ? { error: shownError, line } : null);
        setChatError(shownError);
        setStreamingText(null);
      };
      posted = true;
      const res = await fetch(`/api/sessions/${sid}/messages/stream`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', Accept: 'text/event-stream' },
        signal: controller.signal,
        body: JSON.stringify({
          text,
          provider: target.model.provider,
          model_id: target.model.model_id,
          endpoint: target.model.endpoint,
          privacy_class: level,
          explanation_level: overrideLevel ?? explanationLevel,
        }),
      }).catch(async (err: Error) => {
        if (err.name !== 'AbortError') await failed(err.message || 'Failed to send message', false);
        return null;
      });
      if (!res) return;
      if (!res.ok || !res.body) {
        const errData = await res.json().catch(() => ({}));
        // Another reply got there first: keep the words by queueing them.
        if (res.status === 409 && errData.status === 'working') {
          // The reply may be to this very message: a request the browser
          // sent again after a dropped connection finds it already saved.
          const saved = await wasSaved(sid, text, lastSeq);
          if (saved === true) {
            watch = sid;
          } else if (saved === null) {
            setChatError(unsure(about(sid, errData.error || 'This chat is still working on a reply.')));
          } else {
            const problem = tightened(level) ?? (await chatQueue.add(sid, 'queue', text, queuedModel(target.model, overrideLevel)));
            // Not queued (a full queue, say): the words go back in the box.
            if (problem && typed !== undefined) putBack(typed);
            if (problem) {
              keptChat.current = activeSessionRef.current === sid ? sid : null;
              setChatError((keptError.current = about(sid, problem)));
            }
          }
          setStreamingText(null);
          return;
        }
        // These are refused before the message is stored. After any other
        // answer it may have been stored, so the chat is read first.
        const refused = [400, 401, 403, 404, 409, 413].includes(res.status);
        const why = errData.error || `Failed to stream message (${res.status})`;
        // The lock is read again: it decides which way on is named.
        const line = errData.privacy_refused
          ? refusalHint(errData.privacy_refused, await readLock(2000), privacyClass, recorded)
          : null;
        await failed(why, refused, line);
        return;
      }
      if ('model' in target && target.line) {
        setAutoPick({ sid, line: target.line, provider: target.model.provider, model_id: target.model.model_id });
      }

      let streamError: string | null = null;
      const outcome = await consumeRunStream(res, reqStart, false, (why) => {
        streamError = why;
      });
      // A stopped reply is saved with the chat, so the live copy goes too.
      if ((outcome === 'done' || outcome === 'cancelled') && !controller.signal.aborted) {
        setStreamingText(null);
        setStreamMetrics(null);
      }
      await refreshAfterRun(sid);
      // Words the chat does not hold come back. Stored ones can be copied there.
      const why = streamError as string | null;
      if (why !== null && typed !== undefined) {
        const saved = await wasSaved(sid, text, lastSeq);
        if (saved === false) putBack(typed);
        else if (saved === null) setChatError(unsure(about(sid, why)));
        else if (why.startsWith('Blocked by ')) {
          setChatError(about(sid, `${why} Your message is in the chat. Nothing was sent to a model.`));
        }
      }
    } catch (err) {
      if ((err as Error)?.name !== 'AbortError') {
        setChatError((err as Error)?.message || 'Failed to send message');
        if (!posted) giveBack();
      }
    } finally {
      if (takingDraft.current === mine) takingDraft.current = null;
      if (unsent.current === controller) unsent.current = null;
      if (abortControllerRef.current === controller) {
        abortControllerRef.current = null;
        runSessionRef.current = null;
        setSending(false);
      }
      if (watch) void attachToRun(watch);
    }
  };

  const queuedModel = (model: ChatOption, level?: typeof explanationLevel) => ({
    provider: model.provider,
    model_id: model.model_id,
    endpoint: model.endpoint,
    privacy_class: sentAs,
    explanation_level: level ?? explanationLevel,
  });

  const chatQueue = useChatQueue({
    sessionId: activeSessionId,
    watching: sending,
    // With Automatic every waiting message names the model it was given.
    currentModel: autoOn ? '' : selectedModel.model_id,
    onSent: (sid) => {
      // The line was about an earlier message.
      setAutoPick(null);
      fetch(`/api/sessions/${sid}/events?after_seq=0`)
        .then((r) => r.json())
        .then((data) => {
          if (sid === activeSessionRef.current && Array.isArray(data)) setEvents(data);
        })
        .then(() => attachToRun(sid))
        .catch(() => {});
    },
  });

  /**
   * Send the draft while a reply is being written. `parsed` is what the
   * command parser read the draft as. A returned message says why it was not
   * queued; the words then stay in the box.
   */
  const queueDraft = async (mode: SendMode, parsed?: string): Promise<string | null> => {
    started.current = true;
    const typed = prompt;
    const text = parsed ?? typed.trim();
    // The chat that was open at Enter, even if another one is open by now.
    const sid = activeSessionId ?? runSessionRef.current;
    const stays = 'Your words are still in the box.';
    if (!text || !sid || takingDraft.current) return `This could not be queued. ${stays}`;
    // A command is run, never sent to a model.
    if (parsed === undefined && text.startsWith('/')) {
      void slash.submit(mode);
      return null;
    }
    // Names the chat when it is no longer the one on screen.
    const notQueued = (why: string) => {
      const elsewhere = activeSessionRef.current !== sid;
      const title = sessions.find((s) => s.id === sid)?.title;
      const where = elsewhere ? ` in the chat “${title ?? 'you were in'}”` : '';
      keptChat.current = elsewhere ? null : sid;
      setChatError((keptError.current = elsewhere ? `Not queued${where}: ${why}` : why));
      return `This could not be queued${where}. ${stays}`;
    };
    setChatError(null);
    const mine = {};
    takingDraft.current = mine;
    try {
      const before = stops.current;
      let target: Target = await targetFor(sid, sentAs, { wasAuto: autoOn, wasPinned: Boolean(pinModel) });
      if ('automatic' in target) {
        // Picked now, for the queued words; the queue keeps it.
        if (stops.current === before) target = await pickFor(sid, sentAs, text);
        if (stops.current !== before || 'automatic' in target) return notQueued('You pressed Stop, so nothing was sent.');
      }
      if ('error' in target) return notQueued(target.error);
      const late = tightened(sentAs);
      if (late) return notQueued(late);
      const problem = await chatQueue.add(sid, mode, text, queuedModel(target.model));
      if (problem) return notQueued(problem);
      removeSent(typed);
      return null;
    } catch {
      // Thrown words must still come back, so this is an answer too.
      return notQueued('The gateway could not be reached.');
    } finally {
      if (takingDraft.current === mine) takingDraft.current = null;
    }
  };

  // Opening a chat loads its history and picks up a reply still being written.
  useEffect(() => {
    activeSessionRef.current = activeSessionId;
    if (!activeSessionId) return;
    const sid = activeSessionId;
    // A kept error that is now about another chat says which one.
    const of = keptChat.current;
    const was = keptError.current;
    if (of && was && of !== sid) {
      const named = about(of, was);
      keptChat.current = null;
      keptError.current = named;
      setChatError((e) => (e === was ? named : e));
    }
    fetch(`/api/sessions/${sid}/events?after_seq=0`)
      .then((r) => r.json())
      .then((data) => {
        if (sid === activeSessionRef.current) setEvents(Array.isArray(data) ? data : []);
      })
      .then(() => attachToRun(sid))
      .catch(() => {});
    return () => {
      if (runSessionRef.current === sid) {
        // Leaving this chat only stops watching; its reply keeps going on the gateway.
        abortControllerRef.current?.abort();
        abortControllerRef.current = null;
        runSessionRef.current = null;
        setSending(false);
        setStreamingText(null);
        setStreamMetrics(null);
      }
    };
    // attachToRun reads refs only; re-run just when the open chat changes.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activeSessionId]);

  const handleTogglePin = async (ev: EventRecord) => {
    await fetch(`/api/events/${ev.id}/pin`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ pinned: !ev.pinned }),
    });
    if (activeSessionId) {
      const r = await fetch(`/api/sessions/${activeSessionId}/events?after_seq=0`);
      if (r.ok) setEvents(await r.json());
    }
  };

  const handleManualCompact = async () => {
    if (!activeSessionId) return;
    const res = await fetch(`/api/sessions/${activeSessionId}/compact`, { method: 'POST' });
    const data = await res.json().catch(() => ({}));
    if (!res.ok) {
      window.alert(`${data.error ?? `Could not tuck messages away (${res.status}).`}`);
      return;
    }
    if (data.ok && data.compaction?.snapshot_id) {
      setLastCompactionId(data.compaction.snapshot_id);
      const r = await fetch(`/api/sessions/${activeSessionId}/events?after_seq=0`);
      if (r.ok) setEvents(await r.json());
    }
  };

  const handleUndoCompact = async (snapshotId: string) => {
    const res = await fetch(`/api/compaction/${encodeURIComponent(snapshotId)}/undo`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      // A branch's copied summary belongs to its parent chat: the gateway refuses it here.
      body: JSON.stringify(activeSessionId ? { session_id: activeSessionId } : {}),
    });
    if (!res.ok) {
      // 409: a stored copy or the log failed its hash check; nothing changed.
      const d = await res.json().catch(() => ({}));
      throw new Error(d.error ?? `Could not put them back (${res.status}).`);
    }
    if (activeSessionId) {
      setLastCompactionId(null);
      const r = await fetch(`/api/sessions/${activeSessionId}/events?after_seq=0`);
      if (r.ok) setEvents(await r.json());
    }
  };

  // `/branch`: copy the open chat and go on in the copy (#110).
  const branchChat = async (name: string): Promise<BranchResult> => {
    const from = activeSessionId;
    if (!from) return { problem: 'Open or start a chat first.' };
    try {
      const res = await fetch(`/api/sessions/${encodeURIComponent(from)}/branch`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(name ? { label: name } : {}),
      });
      const data = await res.json().catch(() => ({}));
      if (!res.ok || !data.session) return { problem: data.error ?? `The chat could not be copied (${res.status}).` };
      setSessions((prev) => [data.session as SessionRecord, ...prev]);
      // Another chat opened meanwhile stays open.
      const open = activeSessionRef.current === from;
      if (open) {
        started.current = true;
        setActiveSessionId(data.branch_id);
        setEvents([]);
        setTab('chat');
      }
      const where = open ? 'Copied. You are in the copy.' : 'Copied. The copy is in your chat list.';
      return { note: [where, ...(data.notes ?? [])].join(' ') };
    } catch {
      return { problem: 'Could not reach the gateway, so the chat may not have been copied. Look at your chat list.' };
    }
  };

  const queueCommand = { queue: chatQueue.show };
  // Slash commands (#110): each calls what its button calls.
  const slash = useSlashCommands({
    text: prompt,
    setText: handlePromptChange,
    sessionId: activeSessionId,
    running: sending,
    // Slash input hands over composer words (`//x`, a path), so they can be put back.
    send: (text?: string) => sendMessage(text, undefined, prompt),
    queue: (text, mode) => queueDraft(mode, text),
    actions: {
      new: handleNewChat,
      sessions: () => {
        setSidebarOpen(true);
        window.setTimeout(() => document.querySelector<HTMLInputElement>('input[aria-label="Search chats"]')?.focus(), 0);
      },
      ...queueCommand,
      compact: handleManualCompact,
      branch: branchChat,
      stop: stopGeneration,
      model: () => document.getElementById('model-picker')?.focus(),
      settings: () => setTab('settings'),
      usage: () => setTab('metrics'),
      approvals: () => setTab('terminal'),
      skills: () => setTab('terminal'),
      memory: () => setTab('terminal'),
      agents: () => setTab('agents'),
      eval: () => setTab('benchmark'),
      btw: (question) => {
        if (activeSessionId) setBtw({ sid: activeSessionId, question, n: Date.now() });
      },
    },
  });

  return (
    <div className={`app-shell ${sidebarOpen ? 'sidebar-open' : 'sidebar-collapsed'}`}>
      <aside className="sidebar" aria-label="Main navigation">
        <div className="brand-row">
          <div className="brand-title">
            <span className="brand-dot" />
            <span>Harness</span>
          </div>
          <button
            id="theme-toggle"
            className="btn sm"
            onClick={() => setTheme((t) => (t === 'light' ? 'dark' : 'light'))}
            aria-label="Toggle color theme"
          >
            {theme === 'light' ? 'Dark' : 'Light'}
          </button>
        </div>

        <button id="new-chat-btn" className="btn new-chat-btn" onClick={handleNewChat}>
          + New chat
        </button>

        <div className="sidebar-search">
          <input aria-label="Search chats" placeholder="Search chats" value={chatSearch} onChange={(e) => setChatSearch(e.target.value)} />
        </div>
        <nav className="nav-group" aria-label="Primary surfaces">
          <div className="nav-section">Main</div>
          {([
            ['chat','◐','Chat', String(sessions.length)],
            ['agents','◎','Agents · SuperBot','Bots'],
            ['teams','⬡','Teams & Channels','Router'],
            ['blackboard','▦','Blackboard','Doc·IDE'],
          ] as [Tab,string,string,string][]).map(([id,icon,label,pill]) => (
            <button key={id} id={`nav-${id}`} className={`nav-btn ${tab===id?'active':''}`} onClick={() => { setTab(id); if (window.innerWidth<=840) setSidebarOpen(false); }}>
              <span className="nav-label"><span className="nav-icon" aria-hidden>{icon}</span>{label}</span><span className="mono">{pill}</span>
            </button>
          ))}
          <div className="nav-section">Build</div>
          {([
            ['codex','⌘','IDE · Codex','Worktrees'],
            ['terminal','>_','Terminal','Sandbox'],
            ['context','▥','Context','Chat'],
            ['benchmark','◈','Benchmark · Eval','Arena'],
            ['packages','▤','Security audit',''],
          ] as [Tab,string,string,string][]).map(([id,icon,label,pill]) => (
            <button key={id} id={`nav-${id}`} className={`nav-btn ${tab===id?'active':''}`} onClick={() => { setTab(id); if (window.innerWidth<=840) setSidebarOpen(false); }}>
              <span className="nav-label"><span className="nav-icon" aria-hidden>{icon}</span>{label}</span><span className="mono">{pill}</span>
            </button>
          ))}
          <div className="nav-section">System</div>
          {([
            ['discovery','⬢','Hardware & Models', discovery ? String(discovery.local_models.length) : '…'],
            ['providers','⬣','Providers · BYOK Vault','12+'],
            ['fleet','⬔','Other devices',''],
            ['metrics','◍','Metrics & Usage', String(usage.length)],
            ['settings','⚙','Settings','Local'],
          ] as [Tab,string,string,string][]).map(([id,icon,label,pill]) => (
            <button key={id} id={`nav-${id}`} className={`nav-btn ${tab===id?'active':''}`} onClick={() => { setTab(id); if (window.innerWidth<=840) setSidebarOpen(false); }}>
              <span className="nav-label"><span className="nav-icon" aria-hidden>{icon}</span>{label}</span><span className="mono">{pill}</span>
            </button>
          ))}
        </nav>
        <label className="local-only-toggle" title={lockNote}>
          <span><strong>Local Only</strong><small id="local-only-note">{lockNote ?? `Only for what you send from here. Lock: ${LOCK_WORDS[lockState]}`}</small></span>
          <input type="checkbox" checked={sentAs==='local_only'} disabled={lockState === 'on'} onChange={(e)=>tickLocal(e.target.checked)} aria-label="Local Only mode" aria-describedby="local-only-note" />
        </label>

        <div className="section-label">Recent</div>
        <div className="session-list">
          {sessions.length === 0 ? (
            <div style={{ padding: '6px 10px', fontSize: 12.5, color: 'var(--text-muted)' }}>
              Start a chat to create a local session.
            </div>
          ) : (
            sessions.filter((s)=>s.title.toLowerCase().includes(chatSearch.toLowerCase())).map((s) => (
              <button
                key={s.id}
                className={`session-item ${activeSessionId === s.id && tab === 'chat' ? 'active' : ''}`}
                onClick={() => {
                  started.current = true;
                  setActiveSessionId(s.id);
                  setTab('chat');
                }}
              >
                <span className="session-title">{s.title}</span>
                <span className="session-meta">
                  {s.model_id} · {shortName(s.privacy_class)}
                </span>
              </button>
            ))
          )}
        </div>
      </aside>

      <main className="main-pane">
        <header className="topbar">
          <div className="topbar-left">
            <button
              className="btn sm"
              onClick={() => setSidebarOpen((o) => !o)}
              aria-label="Toggle sidebar"
              title="Toggle sidebar"
            >
              ☰
            </button>
            <h1>
              {tab === 'discovery' && 'Hardware & Local Models'}
              {tab === 'chat' && 'Harness'}
              {tab === 'codex' && 'Codex Workspace'}
              {tab === 'teams' && 'Teams & Auto-Router'}
              {tab === 'benchmark' && 'Eval Arena'}
              {tab === 'terminal' && 'Terminal & Sandbox'}
              {tab === 'fleet' && 'Other devices'}
              {tab === 'agents' && 'Agents · SuperBot Teammates'}
              {tab === 'blackboard' && 'Blackboard & Offline'}
              {tab === 'packages' && 'Security audit'}
              {tab === 'metrics' && 'Metrics, Usage & Pricing'}
              {tab === 'providers' && 'Providers & BYOK Vault'}
              {tab === 'settings' && 'Settings'}
            </h1>
            <span className={`badge ${usedLevel === 'api_ok' ? 'api' : 'local'}`}>
              {headerBadge(usedLevel, lockState, chatLevel)}
            </span>
          </div>
          <div className="control-group">
            <button
              id="toggle-terminal-btn"
              className={`btn sm ${terminalOpen ? 'primary' : ''}`}
              onClick={() => setTerminalOpen((o) => !o)}
              title="Toggle Codex Terminal (Ctrl+`)"
            >
              {terminalOpen ? '>_ Codex Split On' : '>_ Codex Terminal'}
            </button>
            <button id="rescan-btn" className="btn sm" onClick={handleRescan} disabled={scanning}>
              {scanning ? 'Probing…' : 'Rescan'}
            </button>
          </div>
        </header>

        <div className={`workspace-body ${terminalOpen ? 'codex-split' : ''}`}>
          <div className="workspace-main">

        {tab === 'discovery' && (
          <div className="content-scroll">
            <div className="container-wide">
              {!discovery ? (
                <div className="card">Probing OS, CPU, memory, GPUs, storage, and local model runtimes…</div>
              ) : (
                <>
                  <section className="summary-banner">
                    <div>
                      <h2>What TOOL found on this computer ({discovery.probe_duration_ms} ms)</h2>
                      <p>{discovery.os.value.name} ({discovery.os.value.arch}), {discovery.memory.value.total_gb} GB of memory, graphics processors: {discovery.gpus.value.length}, local models: {discovery.local_models.length}.</p>
                    </div>
                    <button className="btn primary" onClick={() => setTab('chat')}>
                      Open Chat
                    </button>
                  </section>

                  <div className="grid-2">
                    <div className="card">
                      <div className="card-header">
                        <h3 className="card-title">Operating System &amp; Topology</h3>
                        <span className="badge local">{discovery.os.confidence}</span>
                      </div>
                      <div className="kv-list">
                        <div className="kv-row">
                          <span className="kv-key">OS</span>
                          <span className="kv-val">{discovery.os.value.name}</span>
                        </div>
                        <div className="kv-row">
                          <span className="kv-key">Family / Arch</span>
                          <span className="kv-val">{discovery.os.value.family} / {discovery.os.value.arch}</span>
                        </div>
                        <div className="kv-row">
                          <span className="kv-key">Kernel</span>
                          <span className="kv-val">{discovery.os.value.kernel}</span>
                        </div>
                      </div>
                      {discovery.os.value.topology_note && (
                        <p style={{ fontSize: 12.5, color: 'var(--text-secondary)', marginTop: 10, marginBottom: 0 }}>
                          {discovery.os.value.topology_note}
                        </p>
                      )}
                    </div>

                    <div className="card">
                      <div className="card-header">
                        <h3 className="card-title">Compute: CPU, Memory &amp; Storage</h3>
                        <span className="badge local">{discovery.cpu.source}</span>
                      </div>
                      <div className="kv-list">
                        <div className="kv-row">
                          <span className="kv-key">CPU</span>
                          <span className="kv-val">{discovery.cpu.value.brand}</span>
                        </div>
                        <div className="kv-row">
                          <span className="kv-key">Cores (Decode / Prefill)</span>
                          <span className="kv-val">
                            {discovery.cpu.value.physical_cores}P / {discovery.cpu.value.logical_cores}L (
                            {discovery.cpu.value.recommended_decode_threads}t / {discovery.cpu.value.recommended_prefill_threads}t)
                          </span>
                        </div>
                        <div className="kv-row">
                          <span className="kv-key">SIMD</span>
                          <span className="kv-val">{discovery.cpu.value.simd_features.join(', ') || 'baseline'}</span>
                        </div>
                        <div className="kv-row">
                          <span className="kv-key">RAM (Usable for models)</span>
                          <span className="kv-val">
                            {discovery.memory.value.available_gb} / {discovery.memory.value.total_gb} GB (usable {discovery.memory.value.usable_for_models_gb} GB)
                          </span>
                        </div>
                        <div className="kv-row">
                          <span className="kv-key">Storage ({discovery.storage.value.disk_kind})</span>
                          <span className="kv-val">
                            {discovery.storage.value.free_gb} / {discovery.storage.value.total_gb} GB free
                          </span>
                        </div>
                      </div>
                      {discovery.storage.value.warning && (
                        <div className="badge warn" style={{ marginTop: 10 }}>
                          {discovery.storage.value.warning}
                        </div>
                      )}
                    </div>
                  </div>

                  <div className="card" style={{ marginBottom: 20 }}>
                    <div className="card-header">
                      <h3 className="card-title">Detected GPUs &amp; Accelerators</h3>
                      <span className="badge">{discovery.gpus.source}</span>
                    </div>
                    {discovery.gpus.value.length === 0 ? (
                      <p style={{ margin: 0, fontSize: 13.5, color: 'var(--text-secondary)' }}>
                        No graphics processor was detected.
                      </p>
                    ) : (
                      <table className="data-table">
                        <thead>
                          <tr>
                            <th>Vendor</th>
                            <th>Device</th>
                            <th>VRAM (Free / Total)</th>
                            <th>Primary / Fallback</th>
                            <th>Est. BW</th>
                          </tr>
                        </thead>
                        <tbody>
                          {discovery.gpus.value.map((g, i) => (
                            <tr key={i}>
                              <td>{g.vendor}</td>
                              <td className="mono">{g.name}</td>
                              <td className="mono">{gpuMemory(g, discovery.gpus.source)}</td>
                              <td>{g.primary_backend} / {g.fallback_backend}</td>
                              <td className="mono">{gpuBandwidth(g)}</td>
                            </tr>
                          ))}
                        </tbody>
                      </table>
                    )}
                  </div>

                  <div className="grid-2">
                    <div className="card">
                      <div className="card-header">
                        <h3 className="card-title">Detected Local Runtimes &amp; Models</h3>
                        <span className="badge">{discovery.local_models.length} model(s)</span>
                      </div>
                      <table className="data-table">
                        <thead>
                          <tr>
                            <th>Runtime</th>
                            <th>Status</th>
                            <th>License</th>
                          </tr>
                        </thead>
                        <tbody>
                          {discovery.runtimes.map((rt) => (
                            <tr key={rt.id}>
                              <td>{rt.name}</td>
                              <td>
                                <span className={`badge ${rt.status === 'running' ? 'local' : ''}`}>
                                  {rt.status}
                                </span>
                              </td>
                              <td className="mono">{rt.license}</td>
                            </tr>
                          ))}
                        </tbody>
                      </table>
                      {discovery.local_models.length > 0 && (
                        <div style={{ marginTop: 12 }}>
                          <div className="section-label" style={{ paddingLeft: 0 }}>Discovered Local Models</div>
                          {discovery.local_models.map((m) => (
                            <div className="kv-row" key={m.id}>
                              <span>{m.name} ({m.source_runtime})</span>
                              <span className="kv-val">{m.quant} · {m.size_gb} GB</span>
                            </div>
                          ))}
                        </div>
                      )}
                    </div>

                    <ModelPicker
                      sessionId={activeSessionId}
                      privacyClass={sentAs}
                      automatic={{ ...auto, pinned: Boolean(pinModel), choose: chooseAuto }}
                      onChoose={chooseFromPicker}
                      onPinChange={() => setPinVersion((v) => v + 1)}
                    />

                    <div className="card">
                      <div className="card-header">
                        <h3 className="card-title">API providers (your own key)</h3>
                        <span className="badge api">Third-party API</span>
                      </div>
                      <p style={{ margin: '0 0 10px', fontSize: 13, color: 'var(--text-secondary)' }}>
                        Add a key for the providers you use. A saved key has not been tested. Azure AI Foundry and Databricks need your own address, which cannot be set here yet. A key for a custom server is used in Eval Arena. Keys are kept in your system&apos;s key store, or in memory only when it can&apos;t keep them, and are hard-blocked on Local Only sessions.
                      </p>
                      <div className="kv-list" style={{ marginBottom: 10 }}>
                        {discovery.api_providers.map((ap) => (
                          <div className="kv-row" key={ap.provider}>
                            <span>{ap.display_name}</span>
                            <span className={`badge ${ap.configured ? 'local' : ''}`}>
                              {ap.configured ? keyBadge(ap.auth_source) : 'Not configured'}
                            </span>
                          </div>
                        ))}
                      </div>
                      <div className="input-row">
                        <select
                          id="provider-key-select"
                          className="select-pill"
                          aria-label="Choose API provider"
                          value={keyProvider}
                          onChange={(e) => setKeyProvider(e.target.value)}
                        >
                          <option value="gemini">Google Gemini</option>
                          <option value="openrouter">OpenRouter</option>
                          <option value="claude">Anthropic Claude</option>
                          <option value="openai">OpenAI</option>
                          <option value="deepseek">DeepSeek</option>
                          <option value="minimax">MiniMax</option>
                          <option value="qwen">Alibaba Qwen</option>
                          <option value="bedrock">Amazon Bedrock</option>
                          <option value="azure_foundry">Azure AI Foundry</option>
                          <option value="databricks">Databricks Mosaic AI</option>
                          <option value="opencode">OpenCode (Zen / Go)</option>
                          <option value="openai_compat">Custom OpenAI-Compat (MiMo/LiteLLM)</option>
                        </select>
                        <input
                          id="api-key-input"
                          type="password"
                          className="text-input"
                          placeholder={`Paste ${keyProvider} API key…`}
                          value={apiKeyInput}
                          onChange={(e) => setApiKeyInput(e.target.value)}
                        />
                        <button className="btn sm primary" onClick={handleSaveKey}>
                          Save Key
                        </button>
                      </div>
                      {keyStatus && (
                        <p style={{ margin: '8px 0 0', fontSize: 12.5, color: 'var(--accent-text)' }}>{keyStatus}</p>
                      )}
                      <div style={{ marginTop: 14, paddingTop: 10, borderTop: '1px solid var(--border)' }}>
                        <strong style={{ fontSize: 12.5 }}>Safety guarantee — never auto-changed:</strong>
                        <p style={{ margin: '4px 0 0', fontSize: 12, color: 'var(--text-muted)' }}>
                          {discovery.never_auto_changed.join(' · ')}
                        </p>
                      </div>
                    </div>
                  </div>
                </>
              )}
              <EngineHostPanel />
              <ModelDownloadsPanel />
            </div>
          </div>
        )}

        {tab === 'chat' && (
          <div className="chat-wrap">
            <div className="chat-messages">
              <div className="message-list">
                {events.length === 0 && (
                  <div className="gemini-welcome">
                    <h2 className="gemini-greeting">What can we build or figure out today?</h2>
                    <p className="gemini-sub">
                      Clear, plain-English answers with formatted code, live speed &amp; cost metrics, and a built-in sandboxed terminal.
                    </p>
                    <div className="gemini-chips">
                      <button
                        className="gemini-chip"
                        onClick={() => sendMessage('Code a depth-first search (DFS) in Python and explain how it works in plain English.')}
                      >
                        Code a DFS in Python &amp; explain simply
                      </button>
                      <button
                        className="gemini-chip"
                        onClick={() => sendMessage('Explain what AI models fit best on my computer in simple terms.')}
                      >
                        What AI models fit my computer?
                      </button>
                      <button className="gemini-chip" onClick={() => sendMessage('Compare two local models and a paid model on this task, with cost and speed.')}>Compare local vs paid models</button>
                      <button className="gemini-chip" onClick={() => setTab('agents')}>Ask my SuperBot teammates</button>
                      <button
                        className="gemini-chip"
                        onClick={() => setTerminalOpen(true)}
                      >
                        Open terminal &gt;_
                      </button>
                    </div>
                  </div>
                )}

                {events.map((ev) => (
                  <div key={ev.id} className={`msg ${ev.actor_kind}`}>
                    <div className="msg-bubble">
                      {ev.event_type === 'compaction_summary' && ev.payload?.snapshot_id && !ev.compacted ? (
                        <ContextTuckChip event={ev} onPutBack={handleUndoCompact} />
                      ) : ev.actor_kind === 'assistant' ? (
                        <MarkdownRenderer content={ev.payload?.text ?? ''} />
                      ) : (
                        ev.payload?.text ?? ''
                      )}
                    </div>
                    <div className="msg-footer">
                      <div className="msg-actions">
                        <span className="mono">#{ev.seq}</span>
                        {ev.pinned && <span className="badge local">Pinned</span>}
                        {ev.compacted && <span className="badge">Compacted</span>}
                        <button className="btn sm" onClick={() => handleTogglePin(ev)}>
                          {ev.pinned ? 'Unpin' : 'Pin fact'}
                        </button>
                        <button className="btn sm" onClick={async () => { try { await navigator.clipboard.writeText(ev.payload?.text ?? ''); setCopiedId(ev.id); } catch { /* clipboard unavailable */ } }}>
                          {copiedId === ev.id ? 'Copied' : 'Copy'}
                        </button>
                        {ev.actor_kind === 'user' && (
                          <button className="btn sm" onClick={() => sendMessage(ev.payload?.text ?? '')}>Retry</button>
                        )}
                        {ev.actor_kind === 'assistant' && (
                          <>
                            <button
                              className="btn sm"
                              onClick={() => sendMessage('Explain your previous answer more simply with an everyday analogy.', 'Simple')}
                            >
                              Explain simpler
                            </button>
                            <button
                              className="btn sm"
                              onClick={() => sendMessage('Go deeper technically on your previous answer.', 'Technical')}
                            >
                              Go deeper
                            </button>
                          </>
                        )}
                      </div>
                      {(ev.payload as { stopped_early?: boolean } | undefined)?.stopped_early && (
                        <span className="metrics-chip">Stopped early · tokens and cost not reported</span>
                      )}
                      {((ev.payload?.metrics as { cut_off?: boolean } | undefined)?.cut_off || (ev.payload as { cut_off?: boolean } | undefined)?.cut_off) && <span className="metrics-chip">Cut off · reached the length limit</span>}
                      {ev.payload?.metrics && (
                        <span className="metrics-chip">
                          {speedLabel(ev.payload.metrics.tok_per_sec, ev.payload.metrics.tok_per_sec_source)} · {firstTokenLabel(ev.payload.metrics.ttft_ms, ev.payload.metrics.ttft_source)}
                          {' · '}{cacheLabel(ev.payload.metrics)}
                          {prefixLabel(ev.payload.metrics.prefix) && <>{' · '}{prefixLabel(ev.payload.metrics.prefix)}</>}
                          {' · '}{replyCost(ev.payload.metrics)}
                        </span>
                      )}
                    </div>
                  </div>
                ))}
                {streamingText !== null && (
                  <div className="msg assistant">
                    <div className="msg-head">
                      <span>Assistant {sending ? '(streaming…)' : '(stopped)'}</span>
                    </div>
                    <div className="msg-body">
                      <MarkdownRenderer content={streamingText || '…'} />
                    </div>
                    {streamMetrics && (
                      <div className="msg-foot">
                        <span className="metrics-chip">
                          {streamMetrics.tokPerSec !== null
                            ? `${streamMetrics.tokPerSec} tok/s (${streamMetrics.tokSource})`
                            : '— tok/s'}
                          {' · '}
                          {firstTokenLabel(streamMetrics.ttftMs, streamMetrics.ttftSource)}
                        </span>
                      </div>
                    )}
                  </div>
                )}
              </div>
            </div>

            <div className="composer-dock">
              <div role="status">
                {paidNote && (
                  <div className="context-meter" style={{ marginBottom: 8 }}>
                    <span>{ALLOW_PAID_FIRST}</span>
                    <button type="button" className="btn sm" aria-label="Close this note" onClick={() => setPaidNote(false)}>
                      Close
                    </button>
                  </div>
                )}
              </div>
              {chatError && (
                <div className="context-meter chat-error" style={{ color: 'var(--danger-text)', marginBottom: 8 }}>
                  <span tabIndex={0}>{chatError}{hint?.error === chatError && <><br />{hint.line}</>}</span>
                  <button type="button" className="btn sm" aria-label="Close this message" onClick={() => setChatError(null)}>
                    Close
                  </button>
                </div>
              )}
              <DesktopMeter
                chatId={activeSessionId}
                selectedModel={autoOn ? pickHere?.model_id : selectedModel.model_id}
                selectedProvider={autoOn ? pickHere?.provider : selectedModel.provider}
                sending={sending}
                refreshKey={events.length}
              />
              <div className="context-meter">
                <div className="control-group">
                  <button className="btn sm" onClick={handleManualCompact} disabled={!activeSessionId}>
                    Tuck away earlier messages
                  </button>
                  {lastCompactionId && (
                    <button
                      className="btn sm"
                      onClick={() =>
                        handleUndoCompact(lastCompactionId).catch((e) =>
                          window.alert(e instanceof Error ? `${e.message} Nothing was changed.` : String(e)),
                        )
                      }
                    >
                      Put back last tucked-away messages
                    </button>
                  )}
                </div>
              </div>

              {showPicker && (
                <div style={{ maxHeight: '50vh', overflow: 'auto' }}>
                  <ModelPicker
                    sessionId={activeSessionId}
                    privacyClass={sentAs}
                    prompt={prompt}
                    current={{ provider: selectedModel.provider, model_id: selectedModel.model_id, hosted: selectedModel.hosted }}
                    automatic={{ ...auto, problem: problemLine, pinned: Boolean(pinModel), choose: chooseAuto }}
                    onChoose={chooseFromPicker}
                    onPinChange={() => setPinVersion((v) => v + 1)}
                  />
                </div>
              )}
              {btw && btw.sid === activeSessionId && (
                <BtwPanel
                  key={btw.n}
                  sessionId={btw.sid}
                  question={btw.question}
                  onAsked={() => setBtw((b) => b && { ...b, question: '' })}
                  models={modelOptions}
                  current={autoOn ? NO_MODEL_NAMED : selectedModel}
                  checkCurrent={sideModel}
                  privacyClass={sentAs}
                  onClose={() => setBtw(null)}
                  onAddToChat={(t) => handlePromptChange(prompt ? `${prompt}\n\n${t}` : t)}
                />
              )}
              {btw && btw.sid === activeSessionId && autoOn && <p className="muted-sm">{SIDE_NOTE}</p>}
              {chatQueue.panel}
              {slash.menu}
              <div role="status" style={{ width: '100%', maxWidth: 780, margin: '0 auto' }}>
                {autoOn && <p className="muted-sm" style={{ overflowWrap: 'anywhere' }}>{AUTOMATIC_WORDS}</p>}
                {auto.mode === 'auto' && pinModel && <p className="muted-sm">{PINNED_NOTE}</p>}
                {problemLine && <p className="muted-sm" style={{ overflowWrap: 'anywhere' }}>{problemLine}</p>}
                {pickHere && !sending && <p className="muted-sm" style={{ overflowWrap: 'anywhere' }}>{pickHere.line}</p>}
              </div>
              <div className="composer-box" tabIndex={-1}>
                <textarea
                  id="chat-composer"
                  placeholder="Ask anything…"
                  value={prompt}
                  onChange={(e) => handlePromptChange(e.target.value)}
                  {...slash.inputProps}
                  onKeyDown={(e) => {
                    if (slash.onKeyDown(e)) return;
                    if (e.key === 'Enter' && !e.shiftKey) {
                      e.preventDefault();
                      if (sending && sendModeOf(e) !== 'queue') void queueDraft(sendModeOf(e));
                      else void slash.submit();
                    }
                  }}
                />
                <div className="composer-controls">
                  <div className="control-group">
                    <label className="btn sm attach-btn" title="Attach a text file into the prompt">
                      + Attach
                      <input type="file" accept=".txt,.md,.json,.csv,.rs,.ts,.tsx,.py" hidden onChange={async (e) => { const f=e.target.files?.[0]; if(f){ const t=await f.text(); handlePromptChange((prompt?prompt+'\n\n':'')+'File: '+f.name+'\n'+t.slice(0,20000)); } e.target.value=''; }} />
                    </label>
                    <button type="button" className="btn sm" aria-expanded={showPicker} onClick={() => setShowPicker((v) => !v)}>
                      {showPicker ? 'Close picker' : 'Model picker'}
                    </button>
                    <ImprovePromptButton text={prompt} sessionId={activeSessionId} onAccept={handlePromptChange} />
                    <select
                      id="model-picker"
                      className="select-pill"
                      aria-label="Select model"
                      value={autoOn ? AUTOMATIC_KEY : wantedKey}
                      disabled={!!pinModel}
                      title={pinModel ? 'This chat has a pinned model. Remove the pin in the model picker to change it.' : undefined}
                      onChange={(e) => {
                        const val = e.target.value;
                        if (val === AUTOMATIC_KEY) {
                          chooseAuto({ mode: 'auto' });
                          return;
                        }
                        leaveAuto();
                        const next = modelOptions.find((m) => modelKey(m) === val);
                        if (next) setChosen({ provider: next.provider, model_id: next.model_id, hosted: next.hosted });
                        setRefused(null);
                      }}
                    >
                      <option value={AUTOMATIC_KEY}>Automatic</option>
                      {!selection.listed && <option value={wantedKey}>{selectedModel.label}</option>}
                      {modelOptions.map((m) => (
                        <option key={modelKey(m)} value={modelKey(m)}>
                          {m.label}
                        </option>
                      ))}
                    </select>
                    <select
                      id="privacy-picker"
                      className="select-pill"
                      aria-label="Privacy residency policy"
                      aria-describedby="privacy-level-note"
                      value={sentAs}
                      disabled={lockState === 'on'}
                      onChange={(e) => chooseLevel(e.target.value as Level)}
                    >
                      {OFFERED.map((level) => (
                        <option key={level} value={level}>
                          {choiceName(level, 'API Allowed (BYOK)')}
                        </option>
                      ))}
                    </select>
                    <small id="privacy-level-note" className="muted-sm">
                      {levelNote}
                      {sentAs === 'local_only' && lockState !== 'on' && ` ${ONLY_HERE} Lock: ${LOCK_WORDS[lockState]}`}
                      {(sentAs === 'local_only' || levelNote) && (
                        <>
                          {' '}
                          <button type="button" className="btn sm" onClick={() => setTab('settings')}>Local Only lock</button>
                        </>
                      )}
                    </small>
                    <select
                      id="depth-picker"
                      className="select-pill"
                      aria-label="Explanation depth"
                      value={explanationLevel}
                      onChange={(e) => setExplanationLevel(e.target.value as typeof explanationLevel)}
                    >
                      <option value="Simple">Simple (Plain)</option>
                      <option value="Standard">Standard</option>
                      <option value="Technical">Technical</option>
                      <option value="Expert">Expert</option>
                    </select>
                    {autoOn && <EffortPicker effort={auto.effort} onChange={(effort) => chooseAuto({ mode: 'auto', effort })} />}
                  </div>
                  {sending ? (
                    <>
                    <SendChoices disabled={!prompt.trim()} onSend={(mode) => void queueDraft(mode)} />
                    <button
                      id="stop-btn"
                      onFocus={() => (stopFocused.current = true)}
                      onBlur={() => (stopFocused.current = false)}
                      className="btn danger"
                      onClick={stopGeneration}
                    >
                      Stop
                    </button>
                    </>
                  ) : (
                    <button
                      id="send-btn"
                      className="btn primary"
                      onClick={() => void slash.submit()}
                      disabled={!prompt.trim() || sendHeld > 0 || holdSend}
                    >
                      Send
                    </button>
                  )}
                </div>
              </div>
            </div>
          </div>
        )}

        {tab === 'metrics' && (
          <div className="content-scroll">
            <div className="container-wide">
              <PricingAndEnginePanel />
              <div className="grid-2">
                <div className="card">
                  <div className="card-header">
                    <h3 className="card-title">Agent runtime</h3>
                  </div>
                  {adapters === null && <p style={{ margin: 0, fontSize: 13 }}>Could not be loaded.</p>}
                  {adapters?.filter((a) => a.status === 'active_default').map((a) => (
                    <p key={a.id} style={{ margin: 0, fontSize: 13 }}>
                      {a.name} · {a.license}
                    </p>
                  ))}
                </div>

                <div className="card">
                  <div className="card-header">
                    <h3 className="card-title">Models in memory</h3>
                  </div>
                  <ModelsInMemory />
                  <h4>Recent chat models</h4>
                  {warmPool.length === 0 ? (
                    <p style={{ margin: 0, fontSize: 13, color: 'var(--text-secondary)' }}>
                      No reply has recorded a model since TOOL started.
                    </p>
                  ) : (
                    <table className="data-table">
                      <thead>
                        <tr>
                          <th>Provider</th>
                          <th>Model</th>
                        </tr>
                      </thead>
                      <tbody>
                        {warmPool.map((w, idx) => (
                          <tr key={idx}>
                            <td>{w.provider}</td>
                            <td className="mono">{w.model_id}</td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  )}
                </div>
              </div>

              <div className="card">
                <div className="card-header">
                  <h3 className="card-title">Usage &amp; Performance Ledger</h3>
                  <span className="badge">{usage.length} recorded run(s)</span>
                </div>
                {usage.length === 0 ? (
                  <p style={{ margin: 0, fontSize: 13.5, color: 'var(--text-secondary)' }}>
                    Send a message in Chat to populate tok/s, TTFT, cache hit rate, and cost telemetry.
                  </p>
                ) : (
                  <table className="data-table">
                    <thead>
                      <tr>
                        <th>Model</th>
                        <th>Residency</th>
                        <th>In / Out / Cached</th>
                        <th>Prompt cache</th>
                        <th>Speed</th>
                        <th>Time to first token<div className="muted" style={{ textTransform: 'none' }}>TOOL did not store how these were timed.</div></th>
                        <th>Cost</th>
                      </tr>
                    </thead>
                    <tbody>
                      {usage.map((u) => (
                        <tr key={u.id}>
                          <td className="mono">{u.provider}:{u.model_id}</td>
                          <td>
                            <span className={`badge ${u.residency === 'Local' || u.residency === 'Self-hosted' ? 'local' : 'api'}`}>
                              {u.residency === 'Self-hosted' ? 'Self-hosted (your network)' : u.residency}
                            </span>
                          </td>
                          <td className="mono">{u.input_tokens} / {u.output_tokens} / {u.cache_reported ? u.cached_tokens : 'not reported'}</td>
                          <td>
                            {cacheLabel(u)}
                            {prefixLabel({ status: u.prefix_status, divergence_index: u.prefix_divergence_index, reason: u.prefix_divergence_reason }) && (
                              <div className="muted">
                                {prefixLabel({ status: u.prefix_status, divergence_index: u.prefix_divergence_index, reason: u.prefix_divergence_reason })}
                              </div>
                            )}
                          </td>
                          <td className="mono">{u.tok_per_sec} tok/s</td>
                          <td className="mono">{firstTokenLabel(u.ttft_ms)}</td>
                          <td className="mono">{replyCost(u)}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                )}
              </div>
            </div>
          </div>
        )}


        {tab === 'providers' && (
          <div className="content-scroll"><div className="container-wide">
            <section className="summary-banner"><div>
              <h2>Providers &amp; BYOK Vault</h2>
              <p>Local models are free and stay on your devices. Paid providers are optional, use your own key, and are blocked in Local Only mode. Keys go to the gateway vault — never stored as plaintext in the browser.</p>
            </div><span className={`badge ${sentAs==='api_ok'?'api':'local'}`}>{lockState === 'on' ? badgeWords(sentAs, lockState) : sentAs === 'api_ok' ? 'Your choice: API allowed (BYOK)' : `Your choice: ${levelName(sentAs)}`}</span></section>
            <div className="grid-2">
              <div className="card"><div className="card-header"><h3 className="card-title">Local models</h3></div>
                <p className="muted-sm">Auto-detected on this machine: {discovery ? `${discovery.local_models.length} local model(s), ${discovery.runtimes.filter(r=>r.status==='running').length} runtime(s) running` : 'scanning…'}</p>
                <button className="btn sm" onClick={()=>setTab('discovery')}>Open Hardware &amp; Models</button>
              </div>
              <div className="card"><div className="card-header"><h3 className="card-title">Paid &amp; enterprise providers</h3><span className="badge api">Optional BYOK</span></div>
                <div className="chip-wrap">{['Gemini','Claude','OpenAI','OpenRouter','DeepSeek','MiniMax','Xiaomi MiMo','Qwen','AWS Bedrock','Azure Foundry','Databricks','OpenCode','Custom OpenAI-compatible'].map(n=><span className="chip" key={n}>{n}</span>)}</div>
                <div className="kv-list" style={{marginTop:12}}>
                  {(discovery?.api_providers ?? []).map(ap=>(
                    <div className="kv-row" key={ap.provider}><span>{ap.display_name}</span><span className={`badge ${ap.configured?'local':''}`}>{ap.configured?keyBadge(ap.auth_source):'Not configured'}</span></div>))}
                </div>
                <div className="input-row">
                  <select className="select-pill" aria-label="Choose API provider" value={keyProvider} onChange={(e)=>setKeyProvider(e.target.value)}>
                    <option value="gemini">Google Gemini</option><option value="openrouter">OpenRouter</option><option value="claude">Anthropic Claude</option><option value="openai">OpenAI</option><option value="deepseek">DeepSeek</option><option value="minimax">MiniMax</option><option value="qwen">Alibaba Qwen</option><option value="bedrock">Amazon Bedrock</option><option value="azure_foundry">Azure AI Foundry</option><option value="databricks">Databricks Mosaic AI</option><option value="opencode">OpenCode</option><option value="openai_compat">Custom OpenAI-compat</option>
                  </select>
                  <input type="password" className="text-input" placeholder={`Paste ${keyProvider} API key…`} value={apiKeyInput} onChange={(e)=>setApiKeyInput(e.target.value)} />
                  <button className="btn sm primary" onClick={handleSaveKey}>Save key</button>
                </div>
                {keyStatus && <p className="muted-sm">{keyStatus}</p>}
              </div>
            </div>
          </div></div>
        )}

        {tab === 'settings' && (
          <div className="content-scroll"><div className="container-narrow">
            <section className="summary-banner"><div><h2>Settings</h2><p>Plain controls for privacy, explanations, speed and appearance. Everything runs locally by default; paid models are optional.</p></div></section>
            <VoiceSettingsPanel />
            <OwnCommandsCard />
            <div className="card"><div className="kv-list">
              <div className="kv-row"><span>Appearance</span><button className="btn sm" onClick={()=>setTheme(t=>t==='light'?'dark':'light')}>{theme==='light'?'Use dark':'Use light'}</button></div>
              <div className="kv-row" id="privacy-lock-row">
                <span>Privacy<br /><small className="muted-sm">Local Only lock for the whole gateway</small></span>
                <span className="kv-val">
                  <span role="status">{LOCK_WORDS[lockState]}</span>{' '}
                  {(lockState === 'on' || lockState === 'off') && localOnlyLockSource !== 'env' && (
                    <button type="button" className="btn sm" disabled={lockSaving} onClick={() => void changeLock(lockState === 'off')}>
                      {LOCK_BUTTON[lockState]}
                    </button>
                  )}
                  {lockState === 'unreadable' && (
                    <button type="button" className="btn sm" onClick={() => void readLock()}>Read again</button>
                  )}
                  {localOnlyLockSource === 'env' && <small className="muted-sm">{ENV_LOCKED_NOTE}</small>}
                  {lockProblem && <small role="alert" style={{ display: 'block', color: 'var(--danger-text)' }}>{lockProblem}</small>}
                </span>
              </div>
              <div className="kv-row"><span>Explanation depth</span><select className="select-pill" value={explanationLevel} onChange={(e)=>setExplanationLevel(e.target.value as typeof explanationLevel)}><option>Simple</option><option>Standard</option><option>Technical</option><option>Expert</option></select></div>
              <div className="kv-row"><span>Model</span><span className="kv-val">{autoOn ? 'Automatic' : selectedModel?.label}</span></div>
              <div className="kv-row"><span>Cost rule</span><span className="kv-val">Free · internet + electricity + optional paid models</span></div>
            </div>
            <div className="control-group" style={{marginTop:14}}>
              <button className="btn sm" onClick={handleRescan} disabled={scanning}>{scanning?'Probing…':'Rescan hardware & models'}</button>
              <button className="btn sm" onClick={()=>setTab('providers')}>Providers & BYOK Vault</button>
              <button className="btn sm" onClick={()=>setTab('packages')}>Security audit</button>
            </div></div>
          </div></div>
        )}

        {tab === 'codex' && <CodexWorkspaceView activeSessionId={activeSessionId} privacyClass={sentAs} />}
        {tab === 'teams' && <TeamsAndRouterView />}
        {tab === 'benchmark' && (
          <div style={{ flex: 1, overflowY: 'auto' }}>
            <EvalArenaPanel />
            <FailuresPanel />
          </div>
        )}
        {tab === 'context' && (
          <div style={{ flex: 1, overflowY: 'auto' }}>
            <ContextPanel sessionId={activeSessionId} />
            <TracePanel sessionId={activeSessionId} />
          </div>
        )}
        {tab === 'terminal' && (
          <div className="content-scroll">
            <div className="container-wide" style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
              <div style={{ borderRadius: 14, overflow: 'hidden', border: '1px solid var(--border)' }}>
                <CodexTerminalDrawer open={true} onClose={() => setTab('chat')} sessionId={activeSessionId} />
              </div>
              <TerminalAndSecurityView activeSessionId={activeSessionId} />
              <OpenSpecPanel activeSessionId={activeSessionId} />
              <CuratedMemoryPanel activeSessionId={activeSessionId} />
              <SkillPacksPanel activeSessionId={activeSessionId} />
              <LoraAdaptersPanel />
              <AgentWorktreesPanel />
            </div>
          </div>
        )}
        {tab === 'fleet' && <FleetAndServicesView />}
        {tab === 'agents' && <AgentHubView />}
        {tab === 'blackboard' && <BlackboardAndOfflineView />}
        {tab === 'packages' && <PackagesAndAuditView />}
          </div>

          <CodexTerminalDrawer
            open={terminalOpen}
            onClose={() => setTerminalOpen(false)}
            sessionId={activeSessionId}
          />
        </div>

        <nav className="mobile-nav" aria-label="Mobile navigation">
          {([['chat','Chat'],['agents','Agents'],['codex','IDE'],['metrics','Metrics']] as [Tab,string][]).map(([id,label])=>(
            <button key={id} className={tab===id?'active':''} onClick={()=>setTab(id)}>{label}</button>
          ))}
          <button className={sidebarOpen?'active':''} onClick={()=>setSidebarOpen(o=>!o)}>More</button>
        </nav>
      </main>
    </div>
  );
}
