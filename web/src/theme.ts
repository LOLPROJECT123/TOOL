// The computer layout's look, kept on this device. The phone layout keeps its own.

export type Theme = 'light' | 'dark';

export const THEME_KEY = 'harness-theme';

/** What was chosen before, or light. A device that refuses storage gets light. */
export function savedTheme(storage: () => Pick<Storage, 'getItem'> = () => localStorage): Theme {
  try {
    return storage().getItem(THEME_KEY) === 'dark' ? 'dark' : 'light';
  } catch {
    return 'light';
  }
}
