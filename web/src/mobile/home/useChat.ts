import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { UNAVAILABLE_MESSAGE, resolveSelection, useTypingLoads } from '../../components/ModelPicker';
import type { ChatOption, Key, PickedModel, Selected } from '../../components/ModelPicker';
import { HOSTED_STOPPED_MESSAGE, hostedModelEntries, modelKey, useHostedModel } from '../../components/EngineHostPanel';
import { useChatQueue, type SendMode } from '../../components/ChatQueue';
import { UNCONFIRMED_ADD } from '../../components/coreHelpers';
import { addUnsaved, unsavedWhy, type UnsavedReply } from '../../components/unsavedReply';
import { useSlashCommands, type BranchResult } from '../../components/CommandMenu';
import { nextModel } from '../../components/autocompact/command.ts';
import { PIN_FOUND, NOW_AUTOMATIC, NO_LONGER_AUTOMATIC, PIN_REMOVED, TIGHTENED, autoChats, pickAutomatic, until, type AutoChange } from '../../components/autoModel';
import { levelName, refusalHint } from '../../components/privacyLevel';
import { envOnly } from '../../components/airplane';
import { airplaneOf, type AirplaneState } from '../../components/airplane';
import type { EventRecord, SessionRecord, SystemDiscoveryReport } from '../../types';
import { GatewayProblem, getJson, messageOf, postJson, problemText, READ_MS, UNREACHABLE } from '../shell/reach';
import { requestBranchChat } from './branchChat';
import { DEFAULT_MODELS, askStartingModel, builtInReason, detectedModels, effectivePrivacy, startingChoice, type Privacy } from './models';
import {
  isCreatedChat,
  isPickedModel,
  lockWord,
  normalizeEvents,
  parseLockRead,
  parsePin,
  parseSetup,
  switchFailure,
  switchResult,
  type GatewayLock,
  type SwitchResult,
} from './normalize';
import { beginsWith, cutTaken, frameReader, giveBack, takeBack, wasStored, type Frame } from './words';

// The chat on the phone. The rules for sending, queueing, stopping, picking a
// reply up again and giving words back are those of App.tsx.

const LEVEL = 'Simple';
/** The first look for models on a slow computer takes a while. */
const DISCOVERY_MS = 30000;
/** Pauses between tries to read a chat after a lost connection. */
const RETRY_MS = [1000, 2000, 4000, 8000, 15000, 30000];

/** Words given back while it was not known whether the chat holds them. */
interface Doubt {
  sid: string;
  /** The message as sent: what the chat holds if it arrived. */
  text: string;
  /** What was in the box. It differs for a message typed with `//`. */
  typed: string;
  /** The chat's last message before the send, or null when that was not known. */
  after: number | null;
  /** The chat was read and still cannot say: stop looking by itself. */
  read?: boolean;
  /** The words came back instead of being queued: say how it turned out. */
  queued?: boolean;
}
const LOCKED_ELSEWHERE = 'Local Only was turned on elsewhere, so nothing from here goes to an online model.';
const TURN_OFF = 'To use an online model, turn it off under the privacy button.';
/** Why words stayed in the box. `source` is where the lock comes from. */
const lockStopped = (own: boolean, source: string | null) =>
  `${own ? 'Local Only is on.' : 'Local Only was turned on elsewhere.'} Nothing was sent; your words are still in the box. ${source === 'env' ? envOnly('use an online model') : TURN_OFF}`;
const LOST = 'Lost the connection to the reply. It may still be running.';
const LOST_SEND = 'Lost the connection. The reply may still be running.';
const NOT_ARRIVED = 'That message did not arrive. It is back in the box.';

/** A reply as read from its stream. */
interface Live {
  chat: string | null;
  run?: string;
  question?: { id?: string; text?: unknown };
  text: string;
}

export interface LiveMetrics {
  tokPerSec: number | null;
  tokSource: 'measured' | 'reported' | 'estimated';
  ttftMs: number | null;
  ttftSource?: string;
}

async function readPin(sessionId: string): Promise<Key | null> {
  const res = await fetch(`/api/model-picker/pin?session_id=${encodeURIComponent(sessionId)}`, { signal: AbortSignal.timeout(READ_MS) });
  if (!res.ok) throw new Error('pin');
  return parsePin(await res.json());
}

const NOTHING_SENT = 'Nothing was sent.';
/** For a side question while the chat is Automatic: the gateway takes a local model. */
const NO_MODEL_NAMED = { provider: 'automatic', model_id: '', label: '', residency: '' };

/** The model for one message, why there is none, or that Automatic picks it. */
type Target = { model: ChatOption; line?: string } | { error: string } | { automatic: true };

/** What the screen showed when a message was sent off. */
interface Seen {
  wasAuto: boolean;
  wasPinned: boolean;
  /** It could not read whether the chat has a pinned model. */
  pinUnseen?: boolean;
}

export interface ChatOptions {
  chatId: string | null;
  /** The open chat's privacy level, when the list is known. */
  chatPrivacy: string | null;
  setChatId: (id: string | null) => void;
  reachable: boolean;
  /** The chat list changed. */
  onListChanged: () => void;
  showList: () => void;
  showModels: () => void;
  /** A command whose screen the phone layout does not have. */
  notHere: (name: string) => void;
  /** Goes to the Agent screen. */
  showTasks: () => void;
  /** Opens a screen under More, at `item` if it has that place. */
  openScreen: (id: string, item?: string) => void;
}

export function useChat({ chatId, chatPrivacy, setChatId, reachable, onListChanged, showList, showModels, notHere, showTasks, openScreen }: ChatOptions) {
  const [loadedEvents, setLoadedEvents] = useState<{ sid: string; list: EventRecord[] } | null>(null);
  const events = loadedEvents && loadedEvents.sid === chatId ? loadedEvents.list : [];
  const [prompt, setPrompt] = useState('');
  const [discovery, setDiscovery] = useState<SystemDiscoveryReport | null>(null);
  const [chosen, setChosen] = useState<Selected>(DEFAULT_MODELS[0]);
  // Local Only until the gateway has said otherwise.
  const [privacy, setPrivacy] = useState<Privacy>('local_only');
  const [lockSource, setLockSource] = useState<string | null>(null);
  const lockSourceRef = useRef<string | null>(null);
  /** Airplane Mode, said apart. The page's own level does not change with it. */
  const [airplane, setAirplane] = useState<AirplaneState>('loading');
  const airplaneRef = useRef<AirplaneState>('loading');
  const heardAirplane = useCallback((next: AirplaneState) => {
    airplaneRef.current = next;
    setAirplane(next);
  }, []);
  /** The last read of the lock failed: nothing may go to an online model. */
  const [lockUnknown, setLockUnknown] = useState(false);
  /** Said when the lock turned out to have been turned on somewhere else. */
  const [lockNote, setLockNote] = useState<string | null>(null);
  // The same two, for a send that is already under way.
  const privacyRef = useRef<Privacy>('local_only');
  const lockUnknownRef = useRef(false);
  /** Counts the owner's own changes: a read begun before one is out of date. */
  const lockChanges = useRef(0);
  const reads = useRef({ begun: 0, taken: 0 });
  const eventsReqRef = useRef(0);
  const eventsAppliedRef = useRef<{ sid: string | null; req: number }>({ sid: null, req: 0 });
  /** The owner asked for Local Only here and no read has answered for it yet. */
  const askedLocal = useRef(false);
  const putting = useRef(false);
  /** The last tightening was not the owner's doing here. */
  const elsewhere = useRef(true);
  const choose = useCallback((next: Privacy) => {
    privacyRef.current = next;
    setPrivacy(next);
  }, []);
  /** What the gateway last said about its lock, apart from this page's level. */
  const [gatewayLock, setGatewayLock] = useState<GatewayLock>('unknown');
  const gatewayLockRef = useRef<GatewayLock>('unknown');
  /** The owner asked for Local Only here, or the lock was seen to go off. */
  const [lockWarn, setLockWarn] = useState(false);
  const lastKnownLock = useRef<GatewayLock>('unknown');
  const heard = useCallback((lock: GatewayLock) => {
    if (lock === 'off' && lastKnownLock.current === 'on') setLockWarn(true);
    if (lock !== 'unknown') lastKnownLock.current = lock;
    gatewayLockRef.current = lock;
    setGatewayLock(lock);
    lockUnknownRef.current = lock === 'unknown';
    setLockUnknown(lock === 'unknown');
  }, []);
  const [ready, setReady] = useState(false);
  const [startNote, setStartNote] = useState<string | null>(null);
  const [setupProblem, setSetupProblem] = useState<string | null>(null);
  const [setupTry, setSetupTry] = useState(0);
  const [pinned, setPinned] = useState<{ sessionId: string; model: Key } | null>(null);
  const [pinVersion, setPinVersion] = useState(0);
  /** The chat whose pin could not be read. */
  const [pinLost, setPinLost] = useState<string | null>(null);
  /** The chat whose messages have not been read, and why. */
  const [linesLost, setLinesLost] = useState<{ sid: string; why: string } | null>(null);
  const [refused, setRefused] = useState<string | null>(null);
  /** The level noted at `submit`, while the box's words are read as a command. */
  const pressed = useRef('api_ok');
  const parsing = useRef(0);
  const [sending, setSending] = useState(false);
  const [streamingText, setStreamingText] = useState<string | null>(null);
  const [metrics, setMetrics] = useState<LiveMetrics | null>(null);
  /** Replies of the open chat that could not be saved, until closed or the chat is left. */
  const [unsaved, setUnsaved] = useState<UnsavedReply[]>([]);
  const unsavedCount = useRef(0);
  /** The reply last read from a stream, as far as it got. */
  const liveRef = useRef<Live | null>(null);
  const [error, setError] = useState<string | null>(null);
  // Apart from `error`, so that neither takes the other off the screen.
  const [runNote, setRunNote] = useState<{ sid: string; why: string } | null>(null);
  /** Numbers the looks for a reply and the sends: a look's failure is said only while it is the newest. */
  const runLooks = useRef(0);
  /** The line under a refusal, kept with the error it belongs to. */
  const [hint, setHint] = useState<{ error: string; line: string } | null>(null);
  const [btw, setBtw] = useState<{ sid: string; question: string; n: number } | null>(null);
  const controllerRef = useRef<AbortController | null>(null);
  /** Held by the call that is sending or queueing the draft, until it is taken. */
  const takingDraft = useRef<object | null>(null);
  /** What the holder of the draft took from the box. */
  const taken = useRef('');
  /** More words were entered while those are on their way. */
  const [holding, setHolding] = useState(false);
  const release = (mine: object | null) => {
    if (takingDraft.current !== mine) return;
    takingDraft.current = null;
    setHolding(false);
  };
  /** New chat presses: a new chat has no id to tell one from the next. */
  const [visit, setVisit] = useState(0);
  const visits = useRef(0);
  /** The chat that the newest first message made. */
  const madeRef = useRef<string | null>(null);
  /** Set while a send's request has not left: stopping it ends only the wait. */
  const notLeft = useRef<AbortController | null>(null);
  /** The send that has not reached the gateway yet. */
  const unsent = useRef<object | null>(null);
  const runSessionRef = useRef<string | null>(null);
  const activeRef = useRef<string | null>(chatId);
  const preloadTimer = useRef<number | null>(null);
  /** The stream broke: the text on screen is only part of the reply. */
  const lost = useRef(false);
  const doubtRef = useRef<Doubt | null>(null);
  const [doubt, setDoubtState] = useState<Doubt | null>(null);
  const setDoubt = useCallback((next: Doubt | null) => {
    doubtRef.current = next;
    setDoubtState(next);
  }, []);
  /**
   * Why words came back instead of being queued. Unlike `error`, picking the
   * running reply up does not clear it: only the owner does.
   */
  const [kept, setKept] = useState<{ sid: string; message: string } | null>(null);
  const promptRef = useRef(prompt);
  useEffect(() => {
    promptRef.current = prompt;
  }, [prompt]);
  /** Words the owner is asked about before they are sent a second time. */
  const [asking, setAsking] = useState<string | null>(null);
  // While either switch is not known it counts as on. The choice is kept.
  const switchUnsure = (state: AirplaneState) => state !== 'on' && state !== 'off';
  const unsureNow = () => lockUnknownRef.current || switchUnsure(airplaneRef.current);
  const shownPrivacy: Privacy = lockUnknown || switchUnsure(airplane) ? 'local_only' : privacy;
  const effective = effectivePrivacy(shownPrivacy, chatPrivacy);
  /** The level to send with now, which may be newer than the last render's. */
  const sendLevel = () => effectivePrivacy(unsureNow() ? 'local_only' : privacyRef.current, chatPrivacy).level;
  /** A message goes at most as wide as the page said when Send was pressed. */
  const levelSince = (atPress: string) => effectivePrivacy(atPress, sendLevel()).level;

  /** Reads the lock again. It can only make this page stricter. */
  const readLock = useCallback(async () => {
    const asked = lockChanges.current;
    const read = ++reads.current.begun;
    const outdated = () => asked !== lockChanges.current || read < reads.current.taken;
    try {
      // Not from a cache: Edge also holds a switch back while a cacheable read
      // of the same address is under way.
      const answer = await getJson<unknown>('/api/settings/local-only', 'Could not read the privacy level.', { cache: 'no-store' });
      const lock = parseLockRead(answer);
      if (!lock) throw new Error('lock');
      if (outdated()) return;
      reads.current.taken = read;
      const own = askedLocal.current;
      if (!putting.current) askedLocal.current = false;
      heard(lockWord(lock.enabled));
      heardAirplane(airplaneOf(answer));
      setLockSource(lock.source);
      lockSourceRef.current = lock.source;
      if (!lock.enabled) setLockNote(null);
      else if (privacyRef.current !== 'local_only') {
        choose('local_only');
        elsewhere.current = !own;
        if (!own) setLockNote(LOCKED_ELSEWHERE);
      }
    } catch {
      if (outdated()) return;
      reads.current.taken = read;
      heard('unknown');
      heardAirplane('unreadable');
    }
  }, [choose, heard, heardAirplane]);

  /** Reads Airplane Mode again, and leaves the lock as the switch just said it is. */
  const readAirplane = async () => {
    const asked = lockChanges.current;
    const read = ++reads.current.begun;
    const answer = await getJson<unknown>('/api/settings/local-only', 'Could not read the privacy level.', { cache: 'no-store' }).catch(() => null);
    if (asked !== lockChanges.current || read < reads.current.taken) return;
    heardAirplane(airplaneOf(answer));
  };

  /** Before words leave. True when the lock has been turned on meanwhile. */
  const lockedMeanwhile = async () => {
    const was = privacyRef.current;
    elsewhere.current = true;
    await readLock();
    const locked = was !== 'local_only' && privacyRef.current === 'local_only';
    setLockNote(!locked ? null : lockStopped(!elsewhere.current, lockSourceRef.current));
    return locked;
  };

  useEffect(() => {
    if (!reachable || ready) return;
    let stale = false;
    const asked = lockChanges.current;
    const read = ++reads.current.begun;
    (async () => {
      try {
        const [rawLock, rawFound] = await Promise.all([
          getJson<unknown>('/api/settings/local-only', 'Could not read the privacy level.'),
          getJson<unknown>('/api/discovery', 'Could not look for models.', undefined, DISCOVERY_MS),
        ]);
        const setup = parseSetup(rawLock, rawFound);
        if (!setup.ok) throw new GatewayProblem(200, setup.error);
        const { lock, found } = setup;
        const answer = await askStartingModel();
        const start = startingChoice(found, answer);
        if (stale) return;
        setStartNote(builtInReason(answer));
        setDiscovery(found);
        if (asked === lockChanges.current && read >= reads.current.taken) {
          reads.current.taken = read;
          setLockSource(lock.source);
          lockSourceRef.current = lock.source;
          heard(lockWord(lock.enabled));
          heardAirplane(airplaneOf(rawLock));
        }
        setChosen(start);
        // Local Only stays until the owner chooses otherwise.
        setSetupProblem(null);
        setReady(true);
      } catch (e) {
        if (!stale) setSetupProblem(messageOf(e, 'Could not get ready to chat.'));
      }
    })();
    return () => {
      stale = true;
    };
  }, [reachable, ready, setupTry, heard, heardAirplane]);

  /** The level of this page's messages. It never touches the computer's lock. */
  const chooseLevel = (next: Privacy) => {
    // A lock that is on rules.
    if (next !== 'local_only' && gatewayLockRef.current === 'on') return;
    setError(null);
    setLockNote(null);
    if (next !== 'local_only') setLockWarn(false);
    choose(next);
  };

  /** The computer's lock, by its own switch only. */
  const setLock = async (on: boolean) => {
    setError(null);
    setLockNote(null);
    const mine = ++lockChanges.current;
    // Stricter counts at once, also for a send made while the gateway answers.
    if (on) choose('local_only');
    setLockWarn(on);
    askedLocal.current = on;
    putting.current = true;
    let status = 0;
    let data: unknown = {};
    try {
      const res = await fetch('/api/settings/local-only', postJson({ enabled: on }, 'PUT'));
      status = res.status;
      data = await res.json().catch(() => ({}));
    } catch {
      status = 0;
    }
    if (mine === lockChanges.current) await take(on, mine, switchResult(on, status, data));
  };

  /** Shows what the answer to a turn of the switch means. */
  const take = async (on: boolean, mine: number, result: SwitchResult) => {
    putting.current = askedLocal.current = false;
    // Reads begun meanwhile may hold the lock from before.
    if (!result.unsure) lockChanges.current += 1;
    if (result.lock === 'on') choose('local_only');
    heard(result.lock);
    if (result.source !== undefined) setLockSource(result.source);
    if (!result.unsure) {
      if (!on && result.lock === 'off') setLockWarn(false);
      setError(result.error);
      if (result.lock === 'off') void readLock();
      // The answer spoke for the lock only: Airplane Mode may have moved meanwhile.
      if (result.lock === 'on') void readAirplane();
      return;
    }
    await readLock();
    // Worded after the read: the lock may be on if only the answer was lost.
    if (mine === lockChanges.current && result.error) {
      setError(switchFailure(result.error, gatewayLockRef.current));
    }
  };
  const hosted = useHostedModel();
  const pinModel = pinned && pinned.sessionId === chatId ? pinned.model : null;
  const wanted: Selected = pinModel ? { ...pinModel, fromPicker: true } : chosen;
  const wantedKey = modelKey(wanted);
  const options = useMemo(
    (): ChatOption[] => [...detectedModels(discovery), ...hostedModelEntries(hosted, wantedKey), ...DEFAULT_MODELS],
    [discovery, hosted, wantedKey],
  );
  const selection = resolveSelection(options, wanted, refused);
  const selected = selection.model;
  const base = resolveSelection(options, chosen, refused).model;

  useEffect(() => {
    if (!chatId) return;
    let stale = false;
    readPin(chatId)
      .then((model) => {
        if (stale) return;
        setPinLost(null);
        setPinned(model ? { sessionId: chatId, model } : null);
      })
      // Not known is not "not pinned".
      .catch(() => !stale && setPinLost(chatId));
    return () => {
      stale = true;
    };
  }, [chatId, pinVersion]);

  // Automatic, per chat. `autos` keeps what was chosen and what the gateway has.
  const [, setAutoSeen] = useState(0);
  const [autos] = useState(() => autoChats((input, init) => fetch(input, init), () => setAutoSeen((n) => n + 1)));
  /** The model picked for the last message, and why. */
  const [autoPick, setAutoPick] = useState<{ sid: string; line: string; provider: string; model_id: string; endpoint?: string } | null>(null);
  /** Counts presses of Stop, for a message that is being queued. */
  const stops = useRef(0);
  /** What the screen showed at `submit`, while the box's words are read as a command. */
  const shownAtPress = useRef<Seen | null>(null);
  // What was chosen for a chat not made yet belongs to no other chat.
  useEffect(() => {
    if (!chatId) return;
    autos.dropDraft();
    void autos.load(chatId);
  }, [autos, chatId]);
  const auto = autos.shown(chatId);
  // A pinned model beats Automatic.
  const autoOn = auto.mode === 'auto' && !pinModel;
  const pickHere = autoOn && autoPick?.sid === chatId ? autoPick : null;
  const pinUnread = !pinModel && !!chatId && pinLost === chatId;
  const onScreen = (): Seen => ({ wasAuto: autoOn, wasPinned: Boolean(pinModel), pinUnseen: !pinModel });
  const chooseAuto = (change: AutoChange) => {
    setAutoPick(null);
    // A failed save is said by the chat's own line, until a save works.
    void autos.choose(chatId, change);
  };

  /** Returns why the choice was not taken, if it was not. */
  const chooseModel = (m: PickedModel): string | null => {
    if (pinModel) return 'This chat has a pinned model. Remove the pin to use another one here.';
    setRefused(null);
    setChosen({ provider: m.provider, model_id: m.model_id, hosted: m.hosted, endpoint: m.endpoint ?? undefined, name: m.name, fromPicker: true });
    // A model chosen by hand ends Automatic. It is always saved: what the screen
    // shows may be behind what the gateway has.
    chooseAuto({ mode: 'fixed' });
    return null;
  };

  /**
   * The model to send to, checked for this chat. Its pin and whether it is
   * Automatic are read now. `null` is a chat that has not been created yet: it
   * has no pin. `signal` ends the waits, for a send that Stop can still end.
   */
  const modelForSend = async (
    sid: string | null,
    atPress = 'api_ok',
    { signal, wasAuto, wasPinned = false, pinUnseen = false }: Partial<Seen> & { signal?: AbortSignal } = {},
  ): Promise<Target> => {
    if (!sid && autos.drafted()) return { automatic: true };
    // The pin and the setting are read side by side.
    const setting = sid ? autos.forSend(sid, signal) : null;
    let pin: Key | null;
    try {
      pin = sid ? await until(readPin(sid), signal) : null;
    } catch {
      return { error: "Could not check this chat's pinned model, so nothing was sent." };
    }
    // A read that was ended says nothing about the pin.
    if (signal?.aborted) return { error: NOTHING_SENT };
    const shown = () => (activeRef.current ?? sid) === sid;
    if (shown()) setPinned(sid && pin ? { sessionId: sid, model: pin } : null);
    if (sid && shown()) setPinLost(null);
    // A pin the screen did not show is not used until it has.
    if (pin && pinUnseen) return { error: PIN_FOUND };
    if (!pin) {
      const read = setting && (await setting);
      if (read && 'error' in read) return read;
      // A model is not picked for a screen that did not show Automatic. It does now.
      if (read && read.setting.mode === 'auto') return wasAuto === false ? { error: NOW_AUTOMATIC } : { automatic: true };
      // The model that would be used now was not the one on screen.
      if (wasAuto) return { error: NO_LONGER_AUTOMATIC };
      if (wasPinned) return { error: PIN_REMOVED };
    }
    const want: Selected = pin ? { ...pin, fromPicker: true } : chosen;
    const found = resolveSelection([...options, ...hostedModelEntries(hosted, modelKey(want))], want, null);
    if (found.problem === 'stopped') return { error: HOSTED_STOPPED_MESSAGE };
    if (found.problem) return { error: UNAVAILABLE_MESSAGE };
    if (!pin && found.listed && !chosen.fromPicker) return { model: found.model };
    const level = levelSince(atPress);
    const res = await until(
      fetch('/api/model-picker/use', {
        ...postJson({ session_id: sid ?? undefined, privacy_class: level, provider: want.provider, model_id: want.model_id, hosted: want.hosted }),
        signal,
      }),
      signal,
    );
    if (!res) return { error: NOTHING_SENT };
    const data = await until(res.json().catch(() => ({})), signal);
    if (signal?.aborted) return { error: NOTHING_SENT };
    if (!res.ok) {
      // Not a refusal of the model while the lock cannot be read, or when it
      // was asked for at a stricter level than the page has now.
      if (shown() && !unsureNow() && level === sendLevel()) setRefused(modelKey(want));
      let why = problemText(res.status, data, UNAVAILABLE_MESSAGE);
      if (pin) why = `${why} This chat's pinned model was not replaced.`;
      if (level !== sendLevel()) {
        why = `${why}${/[.!?]$/.test(why) ? '' : '.'} Checked as ${levelName(level)}, as shown when you pressed Send. Press Send again.`;
      }
      return { error: why };
    }
    if (shown()) setRefused(null);
    if (!isPickedModel(data)) {
      return { error: UNAVAILABLE_MESSAGE };
    }
    const picked = data as PickedModel;
    return { model: { ...found.model, provider: picked.provider, model_id: picked.model_id, endpoint: typeof picked.endpoint === 'string' ? picked.endpoint : undefined } };
  };

  /** Automatic's model for one message. Never another one in its place. */
  const pickFor = async (sid: string, atPress: string, text: string, signal?: AbortSignal): Promise<Target> => {
    const answer = await until(pickAutomatic(sid, levelSince(atPress), text, (input, init) => fetch(input, init), signal), signal);
    if (!answer) return { error: NOTHING_SENT };
    if ('error' in answer) return answer;
    const { provider, model_id, endpoint, name } = answer.picked;
    return { model: { provider, model_id, endpoint: endpoint ?? undefined, label: name, residency: '' }, line: answer.line };
  };

  /** A side question does not use Automatic: no model is named for it. */
  const sideModel = async (sid: string): Promise<{ model: ChatOption } | { error: string }> => {
    const target = await modelForSend(sid);
    return 'automatic' in target ? { model: NO_MODEL_NAMED } : target;
  };

  /** Why nothing may go as the press had it: the choice or the lock is stricter now. */
  const tightened = (level: string) => (effectivePrivacy(level, sendLevel()).level === level ? null : TIGHTENED);
  /** The level a message is prepared for: that of the press, or Local Only when the lock just read is unreadable. */
  const preparedFor = (atPress: string) => (unsureNow() ? levelSince(atPress) : atPress);

  const createChat = async(title: string, atPress: string): Promise<SessionRecord> => {
    const created = await getJson<SessionRecord>(
      '/api/sessions',
      'Could not start a chat.',
      postJson({
        title,
        privacy_class: effectivePrivacy(atPress, unsureNow() ? 'local_only' : privacyRef.current).level,
        provider: base.provider,
        model_id: base.model_id,
        efficiency_mode: 'Auto',
        explanation_level: LEVEL,
        runtime_adapter: 'native',
      }),
    );
    if (!isCreatedChat(created)) {
      throw new GatewayProblem(200, 'Could not start a chat.');
    }
    onListChanged();
    return created;
  };

  /** Ends a send or the watching of a reply for the chat that was left. */
  const letGo = () => {
    controllerRef.current?.abort();
    controllerRef.current = null;
    runSessionRef.current = null;
    // A send that is dropped no longer holds the draft.
    if (unsent.current) release(unsent.current);
    unsent.current = null;
    setSending(false);
  };

  const newChat = () => {
    // A first message still on its way: there is no chat to leave yet.
    const making = !chatId && controllerRef.current && !runSessionRef.current;
    if (making) {
      letGo();
      clearLive();
    }
    // What was chosen for that message stays with the words.
    if (!making) autos.dropDraft();
    setAutoPick(null);
    visits.current += 1;
    setVisit(visits.current);
    setChatId(null);
    setError(null);
  };

  const loadEvents = useCallback(
    (sid: string): Promise<EventRecord[] | null> => {
      const req = ++eventsReqRef.current;
      return getJson<EventRecord[]>(`/api/sessions/${encodeURIComponent(sid)}/events?after_seq=0`, 'Could not load this chat.')
        .then((raw) => {
          const list = normalizeEvents(raw);
          if (!list) throw new GatewayProblem(200, 'Could not load this chat.');
          const canApply = eventsAppliedRef.current.sid !== sid || req >= eventsAppliedRef.current.req;
          if (sid === activeRef.current && canApply) {
            eventsAppliedRef.current = { sid, req };
            setLoadedEvents({ sid, list });
            setLinesLost(null);
          }
          const open = doubtRef.current;
          if (open && open.sid === sid) {
            // With the chat's earlier state unknown, only absence is certain.
            const seen = wasStored(list, open.text, open.after ?? 0);
            if (seen && open.after !== null) {
              // If the box loses words, say why.
              const emptied = takeBack(promptRef.current, open.typed) !== promptRef.current;
              setPrompt((draft) => takeBack(draft, open.typed));
              setError(null);
              setKept({ sid, message: emptied ? 'That message arrived, so it was taken out of the box.' : 'That message arrived.' });
            } else if (!seen && sid === activeRef.current) {
              setError((said) => (said === LOST_SEND ? NOT_ARRIVED : said));
            }
            if (!seen || open.after !== null) {
              if (!seen && open.queued) setKept({ sid, message: NOT_ARRIVED });
              setAsking(null);
              setDoubt(null);
            } else if (!open.read) {
              setDoubt({ ...open, read: true });
            }
          }
          return list;
        })
        .catch((e) => {
          // After a lost reply or send, that message stays up while we retry.
          const waiting = lost.current || doubtRef.current?.sid === sid;
          const canApply = eventsAppliedRef.current.sid !== sid || req >= eventsAppliedRef.current.req;
          if (sid === activeRef.current && canApply) {
            const why = messageOf(e, 'Could not load this chat.');
            // With none of them on screen the reason stays there, with a way to
            // read again: also then, or "Reading…" would stay.
            if (eventsAppliedRef.current.sid !== sid) setLinesLost({ sid, why });
            else if (!waiting) setError(why);
          }
          return null;
        });
    },
    [setDoubt],
  );

  /** Keeps a reply the screen has the only copy of, apart from the next one. */
  const keepUnsaved = (live: Live, how: 'finished' | 'stopped' | 'unconfirmed') => {
    const kept = { n: ++unsavedCount.current, chat: live.chat, run: live.run ?? live.question?.id, text: live.text, why: unsavedWhy(how, live.question?.text) };
    setUnsaved((list) => addUnsaved(list, kept));
    setStreamingText(null);
    setMetrics(null);
  };

  const clearLive = () => {
    liveRef.current = null;
    lost.current = false;
    setStreamingText(null);
    setMetrics(null);
  };

  /** Read one reply stream (a fresh send or a re-attach) into the view. */
  const consume = async (res: Response, started: number, reattached: boolean) => {
    const reader = res.body!.getReader();
    const decoder = new TextDecoder();
    const live: Live = { chat: runSessionRef.current, text: '' };
    liveRef.current = live;
    let chunks = 0;
    let firstAt: number | null = null;
    let outcome: 'done' | 'cancelled' | 'error' | null = null;
    const onFrame = ({ event, data }: Frame) => {
      if (!data || typeof data !== 'object') return;
      const payload = data as Record<string, any>;
      if (event === 'snapshot') {
        live.run = payload.run?.epoch;
      } else if (event === 'meta') {
        live.question = { id: payload.user_event?.id, text: payload.user_event?.payload?.text };
      } else if (event === 'reset') {
        // Missed frames are gone: show what the gateway has so far instead.
        const partial = payload.run && typeof payload.run === 'object' ? payload.run.partial_text : undefined;
        live.text = typeof partial === 'string' ? partial : '';
        setStreamingText(live.text);
      } else if (event === 'delta') {
        const delta = typeof payload.delta === 'string' ? payload.delta : '';
        if (!delta) return;
        if (firstAt === null) firstAt = performance.now();
        chunks += 1;
        live.text += delta;
        setStreamingText(live.text);
        const elapsed = Math.max((performance.now() - started) / 1000, 0.05);
        const ttftSource = typeof payload.ttft_source === 'string' ? payload.ttft_source : undefined;
        const tokSource =
          payload.tok_per_sec_source === 'measured' ? 'measured' : payload.tok_per_sec_source === 'reported' ? 'reported' : 'estimated';
        const ttft =
          typeof payload.ttft_ms === 'number'
            ? Math.round(payload.ttft_ms)
            : ttftSource === 'measured' && firstAt !== null && !reattached
              ? Math.round(firstAt - started)
              : null;
        setMetrics({
          // After re-attaching, missed text arrives in one burst: no honest tok/s.
          tokPerSec: reattached ? null : Number((chunks / elapsed).toFixed(1)),
          tokSource,
          ttftMs: ttft,
          ttftSource,
        });
      } else if (event === 'error') {
        outcome = 'error';
        setError(typeof payload.error === 'string' && payload.error ? payload.error : 'Streaming error');
        // The chat holds what was shown, so the live copy would be a second one.
        if (payload.saved === true) setStreamingText(null);
      } else if (event === 'cancelled') {
        outcome = 'cancelled';
        if (payload.saved === false) {
          outcome = 'error';
          keepUnsaved(live, 'stopped');
        }
      } else if (event === 'done') {
        outcome = 'done';
        if (payload.assistant_event === null) keepUnsaved(live, 'finished');
      }
    };
    const read = frameReader(onFrame);
    while (true) {
      const { value, done } = await reader.read();
      if (done) break;
      read(decoder.decode(value, { stream: true }));
    }
    return outcome as 'done' | 'cancelled' | 'error' | null;
  };

  const finishRun = async (sid: string, outcome: string | null, controller: AbortController) => {
    if (controller.signal.aborted) return;
    // A stopped reply is saved with the chat, so the live copy goes too.
    if (outcome === 'done' || outcome === 'cancelled') clearLive();
    if (outcome === null) {
      lost.current = true;
      setError(LOST);
    }
    await loadEvents(sid);
    onListChanged();
  };

  /** Pick up a reply that is still being written. */
  const attach = async (sid: string) => {
    if (controllerRef.current && !controllerRef.current.signal.aborted) return;
    const encoded = encodeURIComponent(sid);
    const look = ++runLooks.current;
    const state = await fetch(`/api/sessions/${encoded}/run`).catch(() => null);
    if (state?.status === 500) {
      const why = (await state.json().catch(() => null))?.error;
      // Not for a chat left since, nor once a later look or a send has begun.
      if (look !== runLooks.current || sid !== activeRef.current) return;
      const said = 'Could not check whether a reply is still being written.';
      setRunNote({ sid, why: typeof why === 'string' && why ? `${said} ${why}` : said });
      return;
    }
    if (!state?.ok) return;
    const st = await state.json().catch(() => null);
    setRunNote((note) => (note?.sid === sid ? null : note));
    if (sid !== activeRef.current) return;
    if (!st) return;
    const ended = st.status !== 'working';
    if (ended) {
      if (!lost.current) return;
      // It ended while nobody was watching. Only the closing frame of the run
      // that was lost says whether it was saved.
      const live = liveRef.current;
      if (!live || live.chat !== sid || !live.run || st.run?.epoch !== live.run) {
        if (await loadEvents(sid)) {
          if (live && live.chat === sid && live.text) keepUnsaved(live, 'unconfirmed');
          clearLive();
          setError(null);
        }
        return;
      }
    }
    if (controllerRef.current && !controllerRef.current.signal.aborted) return;
    const controller = new AbortController();
    controllerRef.current = controller;
    runSessionRef.current = sid;
    setError(null);
    lost.current = false;
    // What was lost stays on screen until the replay takes its place.
    if (!ended) {
      liveRef.current = null;
      setStreamingText('');
    }
    setMetrics(null);
    setSending(true);
    try {
      const res = await fetch(`/api/sessions/${encoded}/attach`, { headers: { Accept: 'text/event-stream' }, signal: controller.signal });
      if (!res.ok || !res.body) {
        setError(problemText(res.status, await res.json().catch(() => ({})), 'Could not pick the reply up.'));
        // Look again later for how the lost run ended.
        if (ended) lost.current = true;
        else setStreamingText(null);
        return;
      }
      await finishRun(sid, await consume(res, performance.now(), true), controller);
    } catch (err) {
      if ((err as Error)?.name !== 'AbortError') {
        lost.current = true;
        setError(LOST);
      }
    } finally {
      if (controllerRef.current === controller) {
        controllerRef.current = null;
        runSessionRef.current = null;
        setSending(false);
      }
    }
  };

  const stop = async () => {
    stops.current += 1;
    const controller = controllerRef.current;
    const sid = runSessionRef.current;
    // Nothing of this page is on the gateway yet: only the waiting ends, at
    // once. A reply running in the chat is someone else's, and is left alone.
    if (controller && notLeft.current === controller) {
      letGo();
      clearLive();
      return;
    }
    if (sid) {
      try {
        const res = await fetch(`/api/sessions/${encodeURIComponent(sid)}/cancel`, { method: 'POST' });
        const raw = await res.json().catch(() => ({}));
        const data = raw && typeof raw === 'object' ? (raw as Record<string, unknown>) : {};
        if (!res.ok) {
          // Keep watching: detaching here would hide a reply that is still running.
          setError(`Could not stop the reply. ${problemText(res.status, data, 'It may still be running')}`);
          return;
        }
        if (data.cancelled || data.status === 'working') {
          if (!data.cancelled && typeof data.reason === 'string' && data.reason) setError(data.reason);
          return;
        }
      } catch {
        setError('Could not reach Harness to stop the reply. It may still be running — try Stop again.');
        return;
      }
    }
    controller?.abort();
  };

  const queuedModel = (model: ChatOption, atPress: string) => ({
    provider: model.provider,
    model_id: model.model_id,
    endpoint: model.endpoint,
    privacy_class: levelSince(atPress),
    explanation_level: LEVEL,
  });

  /**
   * Before words are sent that may already be in the chat: look again. Null
   * when they may be sent. Otherwise, what of the box's words should stay in it.
   */
  const heldBack = async (text: string, typed: string): Promise<{ keep: string } | null> => {
    const open = doubtRef.current;
    if (!open || open.sid !== chatId || !beginsWith(text, open.text)) return null;
    const said = error;
    setError('Looking whether that message already arrived…');
    let list = await loadEvents(open.sid);
    // This read failed, but another one may have settled the matter meanwhile:
    // then what it saw is read again.
    if (!list && doubtRef.current?.text !== open.text) {
      list = await loadEvents(open.sid);
      // Still unreadable: keep asking, also on the next Send.
      if (!list) setDoubt(open);
    }
    // What is said about that chat is said only while it is open.
    const here = activeRef.current === open.sid;
    if (list) {
      const seen = wasStored(list, open.text, open.after ?? 0);
      if (!seen) {
        if (here) {
          setError(null);
          setKept(open.queued ? { sid: open.sid, message: 'The earlier try did not arrive.' } : null);
        }
        return null;
      }
      if (open.after !== null) {
        if (here) {
          // The line below says it.
          setKept(null);
          setError('That message is already in the chat, so it was not sent again.');
        }
        return { keep: text === open.text ? '' : takeBack(typed, open.typed) };
      }
    }
    if (here) {
      setError(said);
      setAsking(text);
    }
    return { keep: typed };
  };

  // `typed` is what the composer held, when the words came from it.
  const send = async (override?: string, typed: string | undefined = override === undefined ? prompt : undefined, noted = 'api_ok') => {
    const atPress = levelSince(noted);
    // Words handed over by the command reader go with the screen of their press.
    const seen = override === undefined ? onScreen() : (shownAtPress.current ?? onScreen());
    const text = (override ?? prompt).trim();
    if (!text) return;
    const putBack = (words: string) => setPrompt((draft) => giveBack(draft, words));
    // A second Enter must not take the same draft again.
    if (typed !== undefined && takingDraft.current) {
      // The same words again (Enter twice) need no line.
      if (typed !== taken.current) setHolding(true);
      if (override !== undefined) putBack(typed);
      return;
    }
    if (sending) {
      if (override === undefined) void queueDraft('queue');
      else if (typed !== undefined) putBack(typed);
      return;
    }
    const blocked = !ready
      ? (setupProblem ?? 'Still getting ready, so nothing was sent.')
      : !chatId && selection.problem && !autos.drafted()
        ? selection.problem === 'stopped'
          ? HOSTED_STOPPED_MESSAGE
          : UNAVAILABLE_MESSAGE
        : null;
    if (blocked) {
      setError(blocked);
      if (override !== undefined && typed !== undefined) putBack(typed);
      return;
    }
    setKept(null);
    const mine = {};
    if (typed !== undefined) {
      takingDraft.current = mine;
      taken.current = typed;
    }
    const held = await heldBack(text, typed ?? '');
    if (held) {
      release(mine);
      // Slash input emptied the box before handing the words over.
      if (override !== undefined && held.keep) putBack(held.keep);
      return;
    }
    // The chat was left while the words were being checked: nothing is sent.
    if (activeRef.current !== chatId || visits.current !== visit) {
      release(mine);
      if (override !== undefined && typed !== undefined) putBack(typed);
      return;
    }
    setAsking(null);
    setError(null);
    setAutoPick(null);
    setRunNote(null);
    runLooks.current++;
    lost.current = false;
    liveRef.current = null;
    setStreamingText('');
    setMetrics(null);
    setSending(true);
    const controller = new AbortController();
    controllerRef.current = controller;
    // A new chat has no id yet: nothing else may pass for it meanwhile.
    runSessionRef.current = chatId;
    unsent.current = mine;
    notLeft.current = controller;
    const started = performance.now();
    // Slash input clears the box before it hands the words over.
    let cleared = override !== undefined && typed !== undefined;
    let posted = false;
    let answered = false;
    /** The reply to these words is already being written. */
    let follow = false;
    // The chat's last message before this one, so an older message with the
    // same words is never taken for this one.
    let before: number | null = null;
    // The gateway may have kept the message with the chat before it failed.
    // If it did not, or that cannot be read yet, the words go back in the box.
    const putBackUnlessStored = async (sid: string): Promise<'stored' | 'absent' | 'unknown'> => {
      const list = await loadEvents(sid);
      const seen = list ? wasStored(list, text, before ?? 0) : null;
      if (seen && before !== null) return 'stored';
      if (typed !== undefined) {
        putBack(typed);
        if (seen !== false) setDoubt({ sid, text, typed, after: before });
      }
      return seen === false ? 'absent' : 'unknown';
    };
    /** Stopped, or the chat left, before anything was sent: none of it happens. */
    const dropped = () => {
      if (!controller.signal.aborted) return false;
      if (controllerRef.current === controller) setStreamingText(null);
      return true;
    };
    try {
      let sid = chatId;
      if (!sid) before = 0;
      else {
        const known = loadedEvents?.sid === sid ? loadedEvents.list : await until(loadEvents(sid), controller.signal);
        before = known ? (known.at(-1)?.seq ?? 0) : null;
      }
      if (await until(lockedMeanwhile(), controller.signal)) {
        // Cleared words go back below.
        if (controllerRef.current === controller) setStreamingText(null);
        return;
      }
      if (dropped()) return;
      const level = preparedFor(atPress);
      // Checked before a new chat is created, so that a check that fails or is
      // stopped leaves no empty chat behind.
      /** True when this answer ends the send, with its reason shown. */
      const refused = (why: string | null) => {
        if (!why) return false;
        setError(why);
        setStreamingText(null);
        return true;
      };
      const from = { signal: controller.signal, ...seen };
      let target = await modelForSend(sid, level, from);
      if (dropped()) return;
      if (refused('error' in target ? target.error : tightened(level))) return;
      if (!sid) {
        sid = (await createChat(text.slice(0, 42), level)).id;
        if (dropped()) return;
        // Only a chat this send goes on with gets the held choice; the send waits for its save.
        void autos.bind(sid);
        activeRef.current = sid;
        runSessionRef.current = sid;
        madeRef.current = sid;
        setChatId(sid);
        // The new chat's choice is saved now; read it as for any chat.
        if ('automatic' in target) target = await modelForSend(sid, level, from);
      }
      if ('automatic' in target) target = await pickFor(sid, level, text, controller.signal);
      if (dropped()) return;
      // Just before the words leave.
      if (refused('error' in target ? target.error : tightened(level))) return;
      if (!('model' in target)) return;
      if (override === undefined && typed !== undefined) {
        // Only what was sent: more may have been typed meanwhile.
        setPrompt((draft) => cutTaken(draft, typed));
        cleared = true;
      }
      unsent.current = null;
      release(mine);
      notLeft.current = null;
      posted = true;
      const res = await fetch(`/api/sessions/${encodeURIComponent(sid)}/messages/stream`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', Accept: 'text/event-stream' },
        signal: controller.signal,
        body: JSON.stringify({
          text,
          provider: target.model.provider,
          model_id: target.model.model_id,
          endpoint: target.model.endpoint,
          privacy_class: levelSince(level),
          explanation_level: LEVEL,
        }),
      });
      answered = true;
      if (!res.ok || !res.body) {
        const raw = await res.json().catch(() => null);
        const data = raw && typeof raw === 'object' ? (raw as Record<string, unknown>) : {};
        setStreamingText(null);
        // Another reply got there first: keep the words by queueing them.
        if (res.status === 409 && data.status === 'working') {
          // A browser may send a request again by itself. Then the chat holds
          // the words already, and queueing would store them twice.
          const list = await loadEvents(sid);
          const seen = list ? wasStored(list, text, before ?? 0) : null;
          if (seen && before !== null) {
            follow = true;
            return;
          }
          if (seen !== false) {
            if (typed !== undefined) {
              putBack(typed);
              setDoubt({ sid, text, typed, after: before, queued: true });
            }
            setKept({ sid, message: "Harness can't tell yet whether this message arrived, so it was not queued." });
            return;
          }
          const problem = tightened(level) ?? (await chatQueue.add(sid, 'queue', text, queuedModel(target.model, level)));
          if (problem) {
            if (typed !== undefined) putBack(typed);
            setError(problem);
          }
          return;
        }
        const why = problemText(res.status, data, 'Failed to send the message');
        // The lock is read again: it decides which way on is named.
        if (data.privacy_refused) await readLock();
        const line = data.privacy_refused
          ? refusalHint(data.privacy_refused, gatewayLockRef.current === 'unknown' ? 'unreadable' : gatewayLockRef.current, privacyRef.current, chatPrivacy, airplaneRef.current)
          : null;
        setHint(line ? { error: why, line } : null);
        setError(why);
        await putBackUnlessStored(sid);
        return;
      }
      if (target.line) setAutoPick({ sid, line: target.line, provider: target.model.provider, model_id: target.model.model_id, endpoint: target.model.endpoint });
      await finishRun(sid, await consume(res, started, false), controller);
    } catch (err) {
      // A send that was dropped says nothing in the chat that is open now.
      if ((err as Error)?.name !== 'AbortError' && (posted || !controller.signal.aborted)) {
        setError(posted ? LOST_SEND : messageOf(err, UNREACHABLE));
        lost.current = answered;
        if (!answered) setStreamingText(null);
        if (posted && !answered && runSessionRef.current) {
          const found = await putBackUnlessStored(runSessionRef.current);
          // Reading the chat may have failed too: the reply may still be running.
          setError(found === 'absent' ? NOT_ARRIVED : LOST_SEND);
        }
      }
    } finally {
      // Never taken by the gateway: cleared words go back.
      if (!posted && cleared && typed !== undefined) putBack(typed);
      release(mine);
      if (controllerRef.current === controller) {
        controllerRef.current = null;
        runSessionRef.current = null;
        setSending(false);
      }
      // After this send has let go, so the running reply can be picked up.
      if (follow) window.setTimeout(() => comeBack.current(), 0);
    }
  };

  const chatQueue = useChatQueue({
    sessionId: chatId,
    watching: sending,
    // With Automatic every waiting message names the model it was given.
    currentModel: autoOn ? '' : selected.model_id,
    onSent: (sid) => {
      // The line was about an earlier message.
      setAutoPick(null);
      void loadEvents(sid).then(() => attach(sid));
    },
  });

  /**
   * Send the draft while a reply is being written. `parsed` is what the
   * command parser read the draft as. A returned message says why it was not
   * queued; the words then stay in the box.
   */
  const queueDraft = async (mode: SendMode, parsed?: string, noted = 'api_ok'): Promise<string | null> => {
    const atPress = levelSince(noted);
    const seen = parsed === undefined ? onScreen() : (shownAtPress.current ?? onScreen());
    const typed = prompt;
    const text = parsed ?? typed.trim();
    // The chat that was open at Enter, even if another one is open by now.
    const sid = chatId ?? runSessionRef.current;
    const stays = 'Your words are still in the box.';
    if (takingDraft.current && typed !== taken.current) setHolding(true);
    if (!text || !sid || takingDraft.current) return `This could not be queued. ${stays}`;
    // A command is run, never sent to a model.
    if (parsed === undefined && text.startsWith('/')) {
      void slash.submit(mode);
      return null;
    }
    const notQueued = (why: string) => {
      // Says so when that chat is no longer the one on screen.
      const elsewhere = activeRef.current !== sid;
      // A lost answer is not "not queued": the message may be in the queue.
      const lost = why === UNCONFIRMED_ADD;
      setError(elsewhere ? `${lost ? 'Unconfirmed' : 'Not queued'} in the chat you were in: ${why}` : why);
      return lost ? `${why} ${stays}` : `This could not be queued. ${stays}`;
    };
    setError(null);
    setKept(null);
    const mine = {};
    takingDraft.current = mine;
    taken.current = typed;
    try {
      // In both cases the screen already says why nothing was queued.
      const before = stops.current;
      if (await lockedMeanwhile()) return null;
      if (await heldBack(text, typed)) return null;
      const level = preparedFor(atPress);
      let target = await modelForSend(sid, level, seen);
      if ('automatic' in target) {
        // Picked now, for the queued words; the queue keeps it.
        if (stops.current === before) target = await pickFor(sid, level, text);
        if (stops.current !== before || 'automatic' in target) return notQueued('You pressed Stop, so nothing was sent.');
      }
      if ('error' in target) return notQueued(target.error);
      const late = tightened(level);
      if (late) return notQueued(late);
      const problem = await chatQueue.add(sid, mode, text, queuedModel(target.model, level));
      if (problem) return notQueued(problem);
      setPrompt((draft) => cutTaken(draft, typed));
      return null;
    } catch {
      return notQueued(UNREACHABLE);
    } finally {
      release(mine);
    }
  };

  // Opening a chat loads its history and picks up a reply still being written.
  useEffect(() => {
    activeRef.current = chatId;
    if (!chatId) {
      return () => {
        // Left before the first message was sent. Creating its chat sets the id first.
        if (controllerRef.current && !runSessionRef.current) {
          letGo();
          clearLive();
        }
      };
    }
    const sid = chatId;
    void loadEvents(sid).then(() => attach(sid));
    return () => {
      // Leaving this chat only stops watching; its reply keeps going on the gateway.
      if (runSessionRef.current === sid) letGo();
      clearLive();
      setUnsaved([]);
      setError(null);
    };
    // attach reads refs only; re-run just when the open chat changes.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [chatId]);

  // A phone drops connections in the background: look again on coming back.
  const comeBack = useRef(() => {});
  useEffect(() => {
    comeBack.current = () => {
      const sid = activeRef.current;
      if (sid && !controllerRef.current) void loadEvents(sid).then(() => attach(sid));
    };
  });
  useEffect(() => {
    const look = () => {
      if (document.visibilityState === 'visible') comeBack.current();
    };
    // Also when the gateway answers again.
    const soon = reachable ? window.setTimeout(look, 0) : undefined;
    document.addEventListener('visibilitychange', look);
    return () => {
      window.clearTimeout(soon);
      document.removeEventListener('visibilitychange', look);
    };
  }, [reachable]);

  // The lock may have been turned on while the page was not in front.
  useEffect(() => {
    const look = () => {
      if (document.visibilityState !== 'visible') return;
      // What was read before being away is not current until it is read again,
      // and neither is an answer still on its way. A change answers for itself.
      if (!putting.current) {
        reads.current.taken = reads.current.begun + 1;
        heard('unknown');
        heardAirplane('loading');
      }
      void readLock();
    };
    const soon = reachable ? window.setTimeout(look, 0) : undefined;
    document.addEventListener('visibilitychange', look);
    window.addEventListener('focus', look);
    return () => {
      window.clearTimeout(soon);
      document.removeEventListener('visibilitychange', look);
      window.removeEventListener('focus', look);
    };
  }, [reachable, readLock, heard, heardAirplane]);

  // While it is not known whether words arrived, keep trying to read the chat.
  useEffect(() => {
    if (!doubt || doubt.read) return;
    let timer: number;
    let tries = 0;
    const look = () => {
      if (activeRef.current === doubt.sid && !controllerRef.current) comeBack.current();
      else void loadEvents(doubt.sid);
      timer = window.setTimeout(look, RETRY_MS[Math.min(++tries, RETRY_MS.length - 1)]);
    };
    timer = window.setTimeout(look, RETRY_MS[0]);
    return () => window.clearTimeout(timer);
  }, [doubt, loadEvents]);

  // Only if the owner turned loading while typing on.
  const typingLoads = useTypingLoads();
  // For dictation (#46): which chat's box this is, so that text arriving later
  // does not land in another one. A new chat stays itself when its first message
  // gives it an id.
  const draftMark = () => ({ id: activeRef.current, visit: visits.current, made: madeRef.current });
  const sameDraft = (mark: { id: string | null; visit: number; made: string | null }) =>
    mark.visit === visits.current &&
    (mark.id === activeRef.current ||
      (mark.id === null && madeRef.current !== mark.made && activeRef.current === madeRef.current));
  /** Adds `text` behind what the box holds now. */
  const addToDraft = (text: string) => {
    setKept(null);
    setPrompt((draft) => {
      const gap = !draft || /\s$/.test(draft) ? '' : draft.includes('\n') ? '\n' : ' ';
      return `${draft}${gap}${text}`;
    });
  };

  const changePrompt = (value: string) => {
    setPrompt(value);
    setKept(null);
    if (preloadTimer.current) window.clearTimeout(preloadTimer.current);
    if (typingLoads && value.trim().length > 8 && !autoOn) {
      preloadTimer.current = window.setTimeout(() => {
        fetch('/api/warm-pool/preload', postJson({ provider: selected.provider, model_id: selected.model_id })).catch(() => {});
      }, 450);
    }
  };

  const compact = async () => {
    if (!chatId) return;
    try {
      const res = await fetch(`/api/sessions/${encodeURIComponent(chatId)}/compact`, { method: 'POST' });
      const data = await res.json().catch(() => ({}));
      if (!res.ok) setError(problemText(res.status, data, 'Could not tuck messages away.'));
      else await loadEvents(chatId);
    } catch {
      setError(UNREACHABLE);
    }
  };

  const undoCompact = async (snapshotId: string) => {
    const res = await fetch(
      `/api/compaction/${encodeURIComponent(snapshotId)}/undo`,
      postJson(chatId ? { session_id: chatId } : {}),
    );
    if (!res.ok) throw new Error(problemText(res.status, await res.json().catch(() => ({})), 'Could not put them back.'));
    if (chatId) await loadEvents(chatId);
  };

  // `/branch`: copy the open chat and go on in the copy (#110).
  const branch = async (name: string): Promise<BranchResult> => {
    const from = chatId;
    const result = await requestBranchChat(from, name);
    if (!result.ok) {
      if (result.mayExist) onListChanged();
      return { problem: result.problem };
    }
    onListChanged();
    // Another chat opened meanwhile stays open.
    const open = activeRef.current === from;
    if (open) {
      activeRef.current = result.branchId;
      setChatId(result.branchId);
      setError(null);
    }
    const where = open ? 'Copied. You are in the copy.' : 'Copied. The copy is in your chat list.';
    return { note: [where, ...result.notes].join(' ') };
  };

  const commands = useSlashCommands({
    text: prompt,
    setText: changePrompt,
    sessionId: chatId,
    running: sending,
    send: (text?: string) => void send(text, prompt, pressed.current),
    queue: (text, mode) => queueDraft(mode, text, pressed.current),
    model: nextModel({ autoUnknown: Boolean(auto.unknown) && !pinModel, pinUnread, autoOn }, pickHere, selected),
    actions: {
      new: newChat,
      sessions: showList,
      ...{ queue: () => chatQueue.show() },
      compact: () => void compact(),
      branch,
      stop: () => void stop(),
      model: showModels,
      settings: () => openScreen('settings'),
      usage: () => openScreen('usage'),
      approvals: () => setError('Waiting approvals are on Home: start a new chat and press "Review approvals". The button is there only while a request waits.'),
      skills: () => openScreen('plugins'),
      memory: () => openScreen('settings', 'memory'),
      agents: () => notHere('Agents'),
      eval: () => notHere('Eval'),
      tasks: showTasks,
      context: () => notHere('Context'),
      voice: () => openScreen('voice'),
      btw: (question) => {
        if (chatId) setBtw({ sid: chatId, question, n: Date.now() });
      },
    },
  });
  const slash = {
    ...commands,
    submit: async (mode?: SendMode) => {
      pressed.current = parsing.current ? levelSince(pressed.current) : sendLevel();
      if (!parsing.current) shownAtPress.current = onScreen();
      parsing.current += 1;
      try {
        await commands.submit(mode);
      } finally {
        if (--parsing.current === 0) {
          pressed.current = 'api_ok';
          shownAtPress.current = null;
        }
      }
    },
  };

  return {
    events,
    prompt,
    changePrompt,
    draftMark,
    sameDraft,
    addToDraft,
    privacy: shownPrivacy,
    /** The owner's choice, which a switch that is not known does not change. */
    chosen: privacy,
    effective,
    lockSource,
    airplane,
    lockUnknown,
    gatewayLock,
    lockWarn,
    lockNote,
    closeLockNote: () => setLockNote(null),
    readLock,
    chooseLevel,
    setLock,
    ready,
    setupProblem,
    retrySetup: () => setSetupTry((n) => n + 1),
    options,
    selected,
    /** Said while the built-in model is the starting choice. */
    startNote: !chatId && !chosen.fromPicker && !pinModel ? startNote : null,
    pinModel,
    chooseModel,
    modelForSend,
    sideModel,
    /** Automatic for the open chat, or for the one not made yet. */
    auto,
    autoOn,
    /** "Picked …" for the last message, once it was sent. */
    picked: pickHere,
    chooseAuto,
    pinChanged: () => setPinVersion((v) => v + 1),
    /** The chat's pin could not be read, so it is not known that it has none. */
    pinUnread,
    /** Why the chat's messages are not on screen, when they could not be read. */
    linesUnread: linesLost && linesLost.sid === chatId && loadedEvents?.sid !== chatId ? linesLost.why : null,
    /** The chat's messages are being read: none shown does not mean it has none. */
    linesReading: Boolean(chatId) && loadedEvents?.sid !== chatId && linesLost?.sid !== chatId,
    readLines: () => {
      if (chatId) void loadEvents(chatId).then((list) => list && attach(chatId));
    },
    sending,
    streamingText,
    metrics,
    unsaved: unsaved.filter((reply) => reply.chat === chatId),
    closeUnsaved: (n: number) => setUnsaved((list) => list.filter((reply) => reply.n !== n)),
    error,
    errorHint: hint && hint.error === error ? hint.line : null,
    closeError: () => setError(null),
    runNote: !sending && runNote && runNote.sid === chatId ? runNote.why : null,
    closeRunNote: () => setRunNote(null),
    holding,
    stop,
    queueDraft,
    queuePanel: chatQueue.panel,
    slash,
    newChat,
    undoCompact,
    btw,
    setBtw,
    reconnect: () => comeBack.current(),
    kept: kept && kept.sid === chatId ? kept.message : null,
    closeKept: () => setKept(null),
    /** It is not known whether words given back arrived. */
    unsure: !!doubt && doubt.sid === chatId,
    asking: asking !== null,
    sendAnyway: () => {
      const words = asking;
      setAsking(null);
      setDoubt(null);
      // Through the composer's own path, so a `//` message is read again.
      if (words !== null) void slash.submit();
    },
    keepWaiting: () => setAsking(null),
  };
}

export type Chat = ReturnType<typeof useChat>;
