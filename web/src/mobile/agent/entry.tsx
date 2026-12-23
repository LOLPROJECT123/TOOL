import { lazy } from 'react';
import { getJson } from '../shell/reach';
import { formatRecents, normalizeLifecycles, normalizeOwnerTasks } from './logic';

export const id = 'agent';
export const title = 'Agent';
export const icon =
  'M12 3v3M7 8h10a2 2 0 0 1 2 2v7a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2v-7a2 2 0 0 1 2-2ZM9 13h.01M15 13h.01';
export const place = 'tab' as const;
export const Component = lazy(() => import('./AgentScreen'));

// oxlint-disable-next-line react/only-export-components -- required by mobile shell entry contract
export const recents = async () => {
  const [tasksRaw, lifecycleRaw] = await Promise.all([
    getJson<unknown>('/api/owner-tasks', 'Could not load owner tasks.'),
    getJson<unknown>('/api/agents/lifecycle', 'Could not load agent runs.'),
  ]);
  const tasks = normalizeOwnerTasks(tasksRaw);
  const { agents } = normalizeLifecycles(lifecycleRaw);
  return formatRecents(tasks, agents);
};
