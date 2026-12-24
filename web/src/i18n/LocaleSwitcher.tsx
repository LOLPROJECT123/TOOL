import { useRef, type KeyboardEvent as ReactKeyboardEvent } from 'react';
import { rovingTabIndexKeyDown, useAnnouncer } from './a11y.tsx';
import { useI18n, translate } from './index.ts';
import type { LocaleCode } from './types.ts';

export interface LocaleSwitcherProps {
  readonly className?: string;
  /** Optional callback fired after the user selects a locale. */
  readonly onChange?: (next: LocaleCode) => void;
}

/**
 * Accessible >=44px language switcher supporting en, es, fr, and ar (RTL).
 * - Displays native language names with `lang` and `dir` attributes on each option.
 * - Uses RTL-aware roving tabindex arrow navigation via `rovingTabIndexKeyDown`.
 * - Announces locale switches politely via `useAnnouncer()`.
 * - Wraps cleanly at 320px viewport width and 200% zoom.
 */
export function LocaleSwitcher({ className, onChange }: LocaleSwitcherProps) {
  const { locale, dir, setLocale, t, supportedLocales, localeMetadata } = useI18n();
  const { announce } = useAnnouncer();
  const buttonRefs = useRef<Array<HTMLButtonElement | null>>([]);

  const selectLocale = (next: LocaleCode) => {
    if (next === locale) return;
    setLocale(next);
    onChange?.(next);
    const meta = localeMetadata[next];
    announce(translate(next, 'a11y.languageChanged', { language: meta.nativeName }), {
      politeness: 'polite',
    });
  };

  const handleKeyDown = (event: ReactKeyboardEvent<HTMLButtonElement>, index: number) => {
    const nextIndex = rovingTabIndexKeyDown(
      event,
      index,
      supportedLocales.length,
      'both',
      dir,
    );
    if (nextIndex !== null) {
      selectLocale(supportedLocales[nextIndex]);
      buttonRefs.current[nextIndex]?.focus();
    }
  };

  const classes = className ? `locale-switcher ${className}` : 'locale-switcher';

  return (
    <div
      className={classes}
      role="radiogroup"
      aria-label={t('common.language')}
      dir={dir}
    >
      {supportedLocales.map((code, index) => {
        const meta = localeMetadata[code];
        const isSelected = code === locale;

        return (
          <button
            key={code}
            ref={(el) => {
              buttonRefs.current[index] = el;
            }}
            type="button"
            role="radio"
            aria-checked={isSelected}
            tabIndex={isSelected ? 0 : -1}
            lang={meta.code}
            dir={meta.dir}
            className={
              isSelected
                ? 'locale-switcher__option locale-switcher__option--active touch-target'
                : 'locale-switcher__option touch-target'
            }
            onClick={() => selectLocale(code)}
            onKeyDown={(event) => handleKeyDown(event, index)}
          >
            <span className="locale-switcher__label">{meta.nativeName}</span>
          </button>
        );
      })}
    </div>
  );
}
