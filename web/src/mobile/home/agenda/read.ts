// What the "Today" strip reads (#137). Reads only.

import { parseReport } from '../../../components/notices/logic';
import { GatewayProblem, getJson } from '../../shell/reach';

/** What was read, or why not. `denied`: this device's token may not see it. */
export type Read<T> = { got: T } | 'failed' | 'denied';

export interface Task {
  id: string;
  title: string;
  at: Date;
}

const COULD_NOT = 'Could not check.';

async function read<T>(url: string, parse: (body: unknown) => T | null): Promise<Read<T>> {
  try {
    const got = parse(await getJson<unknown>(url, COULD_NOT));
    return got === null ? 'failed' : { got };
  } catch (e) {
    return e instanceof GatewayProblem && e.status === 403 ? 'denied' : 'failed';
  }
}

export const readReminders = () =>
  read('/api/notices', (body) => {
    const report = parseReport(body);
    if (!report || report.unread.includes('reminders')) return null;
    return report.notices.flatMap((n) => (n.kind === 'reminder' ? [{ id: n.key, title: n.title }] : []));
  });

/** Every saved task that has a time, or `null` when one cannot be read. */
function timed(body: unknown): Task[] | null {
  const tasks = (body as { tasks?: unknown } | null)?.tasks;
  if (!Array.isArray(tasks)) return null;
  const found: Task[] = [];
  for (const task of tasks) {
    const { id, title, status, next_run_at } = (task ?? {}) as Record<string, unknown>;
    if (typeof id !== 'string' || typeof title !== 'string' || typeof status !== 'string') return null;
    if (next_run_at === null || next_run_at === undefined) continue;
    const at = new Date(typeof next_run_at === 'string' ? next_run_at : NaN);
    if (Number.isNaN(at.getTime())) return null;
    if (status === 'active') found.push({ id, title, at });
  }
  return found;
}

export const readTasks = () => read('/api/scheduled', timed);

/** Those still to come on the day it is on this device, soonest first. */
export const laterToday = (tasks: Task[], now: Date): Task[] =>
  tasks
    .filter((t) => t.at > now && t.at.toDateString() === now.toDateString())
    .sort((a, b) => a.at.getTime() - b.at.getTime());

/** When "later today" next changes: the next task time, else midnight here. */
export const nextChange = (tasks: Task[], now: Date): Date =>
  laterToday(tasks, now)[0]?.at ?? new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1);
