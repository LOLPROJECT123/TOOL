import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  DEFAULT_LOCALE,
  MIN_TOUCH_TARGET_PX,
  SUPPORTED_LOCALES,
  checkHeadingOrder,
  contrastRatio,
  formatCount,
  formatCurrency,
  formatRelativeMinutes,
  formatShortDate,
  getNextRovingIndex,
  hasAccessibleName,
  localeDirection,
  meetsTouchTarget,
  meetsWcagAA,
  resolveLocale,
  translate,
} from './index.ts';
import { ar } from './locales/ar.ts';
import { en } from './locales/en.ts';
import { es } from './locales/es.ts';
import { fr } from './locales/fr.ts';

const CATALOGS = { en, es, fr, ar };

describe('i18n locale catalogs', () => {
  const enKeys = Object.keys(en);

  it('includes en, es, fr, and ar in SUPPORTED_LOCALES', () => {
    assert.deepEqual([...SUPPORTED_LOCALES], ['en', 'es', 'fr', 'ar']);
    assert.equal(DEFAULT_LOCALE, 'en');
  });

  it('maintains 100% key parity with no empty translations across all locales', () => {
    for (const locale of SUPPORTED_LOCALES) {
      const catalog = CATALOGS[locale];
      const localeKeys = Object.keys(catalog);

      assert.equal(
        localeKeys.length,
        enKeys.length,
        `Locale "${locale}" key count (${localeKeys.length}) does not match "en" (${enKeys.length})`,
      );

      for (const key of enKeys) {
        assert.ok(
          Object.prototype.hasOwnProperty.call(catalog, key),
          `Locale "${locale}" is missing key "${key}"`,
        );
        const value = catalog[key];
        assert.equal(typeof value, 'string', `Locale "${locale}" key "${key}" must be a string`);
        assert.ok(
          value.trim().length > 0,
          `Locale "${locale}" key "${key}" must not be empty`,
        );
      }

      for (const key of localeKeys) {
        assert.ok(
          Object.prototype.hasOwnProperty.call(en, key),
          `Locale "${locale}" has extra key "${key}" not present in "en"`,
        );
      }
    }
  });

  it('preserves required honest copy and accessibility labels in English', () => {
    assert.equal(en['error.deviceUnsupported'], 'This device may not do this.');
    assert.equal(en['error.cannotReach'], "Can't reach Harness.");
    assert.equal(en['error.unknown'], 'Unknown');
    assert.equal(en['error.notAvailableYet'], 'Not available yet');
    assert.equal(en['usage.badge.exact'], 'Exact');
    assert.equal(en['usage.badge.estimated'], 'Estimated');
    assert.equal(en['usage.badge.unknown'], 'Unknown');
    assert.equal(en['usage.badge.noCost'], 'No cost');
    assert.equal(en['onboarding.checkComputer'], 'Check this computer');
    assert.equal(en['onboarding.privacyPlainWords'], 'Privacy in plain words');
    assert.equal(en['onboarding.skipForNow'], 'Skip for now');
    assert.equal(en['onboarding.next'], 'Next');
    assert.equal(en['onboarding.back'], 'Back');
    assert.equal(en['state.couldNotRead'], 'Could not read this right now.');
    assert.equal(en['state.timedOut'], 'That took too long to answer.');
    assert.equal(en['state.showingOlderCopy'], 'Showing an older copy.');
    assert.equal(en['state.tryAgain'], 'Try again');
    assert.equal(en['state.goBack'], 'Go back');
    assert.equal(en['parity.filterScreens'], 'Filter screens');
    assert.equal(en['parity.noMatchingScreens'], 'No matching screens.');
    assert.equal(en['parity.notIncludedYet'], 'Not included in this build yet.');
    assert.equal(en['a11y.skipToMain'], 'Skip to main content');
    assert.equal(en['a11y.close'], 'Close');
    assert.equal(en['a11y.loading'], 'Loading…');
    assert.equal(en['a11y.refresh'], 'Refresh');
  });
});

describe('translate()', () => {
  it('interpolates {{param}} placeholders as plain text', () => {
    assert.equal(translate('en', 'common.itemCount', { count: 12 }), '12 items');
    assert.equal(translate('es', 'common.itemCount', { count: 5 }), '5 elementos');
    assert.equal(
      translate('en', 'common.greeting', { name: '<script>alert(1)</script>' }),
      'Welcome back, <script>alert(1)</script>',
    );
  });

  it('leaves missing or nullish placeholders intact instead of rendering undefined', () => {
    assert.equal(translate('en', 'a11y.pageOf', { current: 2 }), 'Page 2 of {{total}}');
    assert.equal(
      translate('en', 'a11y.pageOf', { current: null, total: undefined }),
      'Page {{current}} of {{total}}',
    );
  });

  it('falls back to English when a key is missing in an unknown locale', () => {
    assert.equal(translate('xx', 'nav.settings'), 'Settings');
  });
});

describe('resolveLocale() and localeDirection()', () => {
  it('matches BCP-47 tags accurately', () => {
    assert.equal(resolveLocale('es-MX', ['en-US']), 'es');
    assert.equal(resolveLocale('ar-SA', ['en-US']), 'ar');
    assert.equal(resolveLocale('fr_CA', ['en-US']), 'fr');
    assert.equal(resolveLocale(null, ['de-DE', 'es-ES', 'en-US']), 'es');
    assert.equal(resolveLocale('de-DE', ['ja-JP']), 'en');
    assert.equal(resolveLocale(undefined, undefined), 'en');
  });

  it('detects RTL for Arabic and LTR for Latin-script locales', () => {
    assert.equal(localeDirection('ar'), 'rtl');
    assert.equal(localeDirection('en'), 'ltr');
    assert.equal(localeDirection('es'), 'ltr');
    assert.equal(localeDirection('fr'), 'ltr');
  });
});

describe('safe Intl formatters', () => {
  it('returns honest localized Unknown for NaN, Infinity, null, and undefined', () => {
    assert.equal(formatCount('en', Number.NaN), 'Unknown');
    assert.equal(formatCount('en', Number.POSITIVE_INFINITY), 'Unknown');
    assert.equal(formatCount('en', null), 'Unknown');
    assert.equal(formatCount('es', undefined), 'Desconocido');
    assert.equal(formatCount('fr', Number.NaN), 'Inconnu');
    assert.equal(formatCount('ar', Number.NaN), 'غير معروف');

    assert.equal(formatCurrency('en', Number.NaN, 'USD'), 'Unknown');
    assert.equal(formatCurrency('en', undefined, 'USD'), 'Unknown');
    assert.equal(formatShortDate('en', 'not-a-date'), 'Unknown');
    assert.equal(formatShortDate('en', Number.NaN), 'Unknown');
    assert.equal(formatShortDate('en', null), 'Unknown');
    assert.equal(formatRelativeMinutes('en', Number.NaN), 'Unknown');
    assert.equal(formatRelativeMinutes('ar', undefined), 'غير معروف');
  });

  it('never throws on invalid currency code and formats valid values', () => {
    assert.equal(formatCount('en', 1234), '1,234');
    assert.equal(formatCurrency('en', 12.5, 'USD'), '$12.50');
    assert.ok(formatCurrency('en', 12.5, 'INVALID_CODE').includes('12.5'));
    assert.equal(formatRelativeMinutes('en', 0), 'Just now');
    assert.equal(formatRelativeMinutes('en', -5), '5 min ago');
    assert.equal(formatRelativeMinutes('en', 15), 'In 15 min');
    assert.equal(formatRelativeMinutes('en', -120), '2 hr ago');
    assert.equal(formatRelativeMinutes('en', 2880), 'In 2 d');
    assert.ok(formatShortDate('en', new Date('2026-05-01T12:00:00Z')).includes('May'));
  });
});

describe('getNextRovingIndex() (LTR & RTL)', () => {
  it('navigates horizontally in LTR with wrapping', () => {
    assert.equal(getNextRovingIndex('ArrowRight', 0, 3, 'horizontal', 'ltr'), 1);
    assert.equal(getNextRovingIndex('ArrowRight', 2, 3, 'horizontal', 'ltr'), 0);
    assert.equal(getNextRovingIndex('ArrowLeft', 0, 3, 'horizontal', 'ltr'), 2);
    assert.equal(getNextRovingIndex('Home', 2, 3, 'horizontal', 'ltr'), 0);
    assert.equal(getNextRovingIndex('End', 0, 3, 'horizontal', 'ltr'), 2);
  });

  it('reverses horizontal arrows in RTL', () => {
    assert.equal(getNextRovingIndex('ArrowRight', 0, 3, 'horizontal', 'rtl'), 2);
    assert.equal(getNextRovingIndex('ArrowLeft', 0, 3, 'horizontal', 'rtl'), 1);
    assert.equal(getNextRovingIndex('ArrowLeft', 2, 3, 'horizontal', 'rtl'), 0);
    assert.equal(getNextRovingIndex('ArrowRight', 1, 3, 'horizontal', 'rtl'), 0);
  });

  it('navigates vertically and ignores unrelated keys or empty lists', () => {
    assert.equal(getNextRovingIndex('ArrowDown', 0, 4, 'vertical', 'ltr'), 1);
    assert.equal(getNextRovingIndex('ArrowUp', 0, 4, 'vertical', 'ltr'), 3);
    assert.equal(getNextRovingIndex('ArrowLeft', 0, 4, 'vertical', 'ltr'), null);
    assert.equal(getNextRovingIndex('Enter', 0, 4, 'both', 'ltr'), null);
    assert.equal(getNextRovingIndex('ArrowRight', 0, 0, 'horizontal', 'ltr'), null);
  });
});

describe('a11yAudit helpers', () => {
  it('computes WCAG contrast ratios and AA thresholds accurately', () => {
    const blackOnWhite = contrastRatio('#000000', '#ffffff');
    assert.ok(blackOnWhite !== null && Math.abs(blackOnWhite - 21) < 0.01);

    const shortHex = contrastRatio('#000', '#fff');
    assert.ok(shortHex !== null && Math.abs(shortHex - 21) < 0.01);

    assert.equal(contrastRatio('not-hex', '#ffffff'), null);
    assert.equal(meetsWcagAA('#1f1f1f', '#ffffff'), true);
    assert.equal(meetsWcagAA('#767676', '#ffffff', false), true);
    assert.equal(meetsWcagAA('#999999', '#ffffff', false), false);
    assert.equal(meetsWcagAA('#8e8e8e', '#ffffff', true), true);
    assert.equal(meetsWcagAA('invalid', '#ffffff'), false);
  });

  it('flags skipped and invalid heading levels', () => {
    assert.deepEqual(checkHeadingOrder([1, 2, 2, 3, 2, 3, 4]), { ok: true, issues: [] });

    const skipped = checkHeadingOrder([1, 3, 4]);
    assert.equal(skipped.ok, false);
    assert.equal(skipped.issues.length, 1);
    assert.equal(skipped.issues[0].reason, 'skipped-level');
    assert.equal(skipped.issues[0].previousLevel, 1);
    assert.equal(skipped.issues[0].level, 3);

    const invalid = checkHeadingOrder([0, 2, 7]);
    assert.equal(invalid.ok, false);
    assert.equal(invalid.issues.length, 2);
    assert.equal(invalid.issues[0].reason, 'invalid-level');
    assert.equal(invalid.issues[1].reason, 'invalid-level');
  });

  it('checks 44x44px minimum touch targets', () => {
    assert.equal(MIN_TOUCH_TARGET_PX, 44);
    assert.equal(meetsTouchTarget(44, 44), true);
    assert.equal(meetsTouchTarget(48, 52), true);
    assert.equal(meetsTouchTarget(43, 44), false);
    assert.equal(meetsTouchTarget(44, 43), false);
    assert.equal(meetsTouchTarget(Number.NaN, 44), false);
  });

  it('checks accessible naming props', () => {
    assert.equal(hasAccessibleName({ text: 'Save' }), true);
    assert.equal(hasAccessibleName({ ariaLabel: 'Close dialog' }), true);
    assert.equal(hasAccessibleName({ ariaLabelledBy: 'dialog-title' }), true);
    assert.equal(hasAccessibleName({ text: '   ', ariaLabel: '' }), false);
    assert.equal(hasAccessibleName({}), false);
  });
});
