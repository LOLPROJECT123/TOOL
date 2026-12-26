// Which models a bot can be given, from the model picker's answer. Pure.

export interface BotModelChoice {
  provider: string;
  model: string;
  label: string;
}

/** One entry of the picker's answer, as far as bots need it. */
interface Entry {
  provider: string;
  model_id: string;
  name: string;
  paid: boolean;
  /** A bot can run it: see `runs`. */
  usable: boolean;
  changed: boolean;
  /** Ollama did not say where it runs. */
  whereUnknown: boolean;
  /** Offered, but never preselected. */
  notFirst: boolean;
}

export interface ModelList {
  entries: Entry[];
  /** False while the gateway has not finished looking: not even the built-in model is listed. */
  ready: boolean;
  localOnly: boolean;
  allowPaid: boolean;
  /** A model of the llama.cpp server TOOL started is left out. */
  ownServerLeftOut: boolean;
}

export const PAID_OFF = 'Paid models are off. You can allow them in the model picker with "Let the automatic choice pick paid models".';
export const LOCAL_ONLY = 'Local Only or Airplane Mode is on, so only models on this computer are listed.';
export const LIST_READING = 'Reading the list of models\u2026';
export const LIST_UNREAD = 'Could not read the list of models.';
export const STILL_LOOKING = 'TOOL is still looking for models on this computer.';
export const BUILTIN_HINT =
  "This bot uses the built-in test model, which only sends a test reply. For real answers, choose another model under Exact Model in this bot's details.";
export const OWN_SERVER = "Models that TOOL itself runs in llama.cpp can't be used by bots yet.";

/** The built-in model, named as the picker names it. */
export const BUILTIN: BotModelChoice = {
  provider: 'local_builtin',
  model: 'qwen3-4b-local',
  label: 'Built-in diagnostic (not a real model)',
};

/** A model id as the page shows it: the built-in one never reads like a real one. */
export const modelName = (provider: string, model: string) => (provider === BUILTIN.provider ? BUILTIN.label : model);

/** A message says only which model wrote it. */
export const writtenBy = (model: string) => (model === BUILTIN.model ? BUILTIN.label : model);

// Engines of the owner's own that bots are not offered: never paid.
const OTHER_ENGINES = ['vllm', 'basalt', 'magnitude'];

// A bot has no address of its own, so a turn goes to the engine's usual one.
const ENGINE_ADDRESS: Record<string, string> = {
  ollama: 'http://127.0.0.1:11434/v1',
  llamacpp: 'http://127.0.0.1:8080/v1',
  lmstudio: 'http://127.0.0.1:1234/v1',
};

/** The request that reads the list. The gateway's Local Only lock still applies. */
export const LIST_REQUEST = { privacy_class: 'api_ok' };

export const choiceKey = (c: { provider: string; model: string }) => JSON.stringify([c.provider, c.model]);

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null;

/** Would a bot's turn reach this model? Paid ones are judged separately. */
function runs(e: Record<string, unknown>): boolean {
  if (e.allowed_by_privacy === false) return false;
  if (e.provider === BUILTIN.provider) return e.model_id === BUILTIN.model;
  if (e.not_for_chat || e.hosted === true || e.group === 'fleet') return false;
  if (e.device === 'Location unknown' || OTHER_ENGINES.includes(String(e.provider))) return false;
  const check = isObject(e.file_check) ? e.file_check : {};
  if (check.blocked === true || check.status === 'unreadable') return false;
  const address = ENGINE_ADDRESS[String(e.provider)];
  // An engine on this computer must be running where the turn will look.
  if (address) return e.running === true && e.endpoint === address;
  // A paid service has its own address.
  return e.paid === true && !e.endpoint;
}

/** Null: the answer is not a list of models. */
export function readModelList(reply: unknown): ModelList | null {
  if (!isObject(reply) || !Array.isArray(reply.entries)) return null;
  const entries: Entry[] = [];
  let ownServerLeftOut = false;
  for (const e of reply.entries) {
    if (!isObject(e) || typeof e.provider !== 'string' || typeof e.model_id !== 'string' || typeof e.name !== 'string') continue;
    if (e.hosted === true && !e.not_for_chat) ownServerLeftOut = true;
    entries.push({
      provider: e.provider,
      model_id: e.model_id,
      name: e.name,
      paid: e.paid === true && !OTHER_ENGINES.includes(e.provider) && e.device !== 'Location unknown',
      usable: runs(e),
      changed: !!e.refusals_removed,
      whereUnknown: e.device === 'Location unknown',
      notFirst: !!e.refusals_removed || e.split_unknown === true || (isObject(e.fit) && e.fit.badge === 'too_large'),
    });
  }
  return {
    entries,
    ready: entries.some((e) => e.provider === BUILTIN.provider && e.model_id === BUILTIN.model),
    localOnly: reply.privacy_class === 'local_only',
    allowPaid: reply.allow_paid === true,
    ownServerLeftOut,
  };
}

/** What the dialog says about the list. */
export function listLines(list: ModelList | null, failed: boolean): string[] {
  if (!list) return [failed ? LIST_UNREAD : LIST_READING];
  if (!list.ready) return [STILL_LOOKING];
  const paid = list.localOnly ? [LOCAL_ONLY] : list.allowPaid ? [] : [PAID_OFF];
  return list.ownServerLeftOut ? [...paid, OWN_SERVER] : paid;
}

function label(e: Entry, all: Entry[]): string {
  const twice = all.some((o) => o !== e && o.name === e.name && o.provider !== e.provider);
  return `${e.name}${twice ? ` · ${e.provider}` : ''}${e.changed ? ' (changed so it refuses less)' : ''}${e.paid ? ' (paid)' : ''}`;
}

/** What can be chosen: models on this computer, the built-in one, then paid ones if allowed. */
export function offered(list: ModelList | null): BotModelChoice[] {
  if (!list?.ready) return [BUILTIN];
  const usable = list.entries.filter((e) => e.usable && e.provider !== BUILTIN.provider && (!e.paid || list.allowPaid));
  const choice = (e: Entry) => ({ provider: e.provider, model: e.model_id, label: label(e, list.entries) });
  const builtin = list.entries.find((e) => e.provider === BUILTIN.provider && e.model_id === BUILTIN.model);
  return [
    ...usable.filter((e) => !e.paid).map(choice),
    builtin ? { ...BUILTIN, label: builtin.name } : BUILTIN,
    ...usable.filter((e) => e.paid).map(choice),
  ];
}

/** The preselected one: never paid, changed to refuse less, too large or possibly split. */
export function firstChoice(list: ModelList | null): BotModelChoice {
  const skip = new Set(list?.entries.filter((e) => e.notFirst).map((e) => choiceKey({ provider: e.provider, model: e.model_id })));
  return offered(list).find((c) => !skip.has(choiceKey(c)) && !isPaid(list, c)) ?? BUILTIN;
}

function isPaid(list: ModelList | null, c: { provider: string; model: string }): boolean {
  const entry = list?.entries.find((e) => e.provider === c.provider && e.model_id === c.model);
  // Not listed: only what runs on this computer is known to be free.
  return entry ? entry.paid : c.provider !== BUILTIN.provider && !(c.provider in ENGINE_ADDRESS) && !OTHER_ENGINES.includes(c.provider);
}

/** The dialog's selection: what was picked while it is still offered, else the first choice. */
export function chosen(list: ModelList | null, picked: string | null): BotModelChoice {
  return offered(list).find((c) => choiceKey(c) === picked) ?? firstChoice(list);
}

/** The edit list of one bot. Its stored model is always in it. */
export function editChoices(read: ModelList | null, bot: { provider: string; model: string }): BotModelChoice[] {
  // A list that is not ready says nothing about what is missing.
  const list = read?.ready ? read : null;
  const options = offered(list);
  if (options.some((c) => choiceKey(c) === choiceKey(bot))) return options;
  const entry = list?.entries.find((e) => e.provider === bot.provider && e.model_id === bot.model);
  const paid = isPaid(list, bot);
  // Left out only because paid models are off: not a missing model.
  const listed = !list || (!!entry && (entry.whereUnknown || (entry.usable && entry.paid && !list.allowPaid)));
  const mark = entry?.whereUnknown ? ' (location not known)' : paid ? ' (paid)' : '';
  const name = `${entry?.name ?? modelName(bot.provider, bot.model)}${mark}`;
  return [{ provider: bot.provider, model: bot.model, label: listed ? name : `${name} (not in the list)` }, ...options];
}
