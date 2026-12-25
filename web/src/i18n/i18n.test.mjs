import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  createAnnouncerQueueState,
  createTrapStack,
  dequeueAnnouncement,
  enqueueAnnouncement,
  shouldWrapFocusTrap,
} from './a11yHelpers.ts';
import {
  DEFAULT_LOCALE,
  MIN_TOUCH_TARGET_PX,
  SUPPORTED_LOCALES,
  checkHeadingOrder,
  contrastRatio,
  formatCount,
  formatCurrency,
  formatItemCount,
  formatRelativeMinutes,
  formatShortDate,
  getNextRovingIndex,
  getStoredOrDefaultLocale,
  hasAccessibleName,
  localeDirection,
  meetsTouchTarget,
  meetsWcagAA,
  resolveLocale,
  resolveNumberLocaleTag,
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

  it('preserves required honest copy, refusal translations, and Local Only accuracy', () => {
    assert.equal(en['error.notAllowed'], 'This device may not do this.');
    assert.equal(es['error.notAllowed'], 'Este dispositivo no tiene permiso para hacer esto.');
    assert.equal(fr['error.notAllowed'], "Cet appareil n'est pas autorisé à faire cela.");
    assert.equal(ar['error.notAllowed'], 'هذا الجهاز غير مسموح له بالقيام بذلك.');

    assert.equal(en['privacy.localOnlyTitle'], 'Local Only');
    assert.equal(es['privacy.localOnlyTitle'], 'Solo local');
    assert.equal(fr['privacy.localOnlyTitle'], 'Local uniquement');
    assert.equal(ar['privacy.localOnlyTitle'], 'محلي فقط');

    assert.equal(en['privacy.toggleLabel'], 'Block paid and outside AI providers');
    assert.equal(es['privacy.toggleLabel'], 'Bloquear proveedores de IA pagos o externos');
    assert.equal(fr['privacy.toggleLabel'], "Bloquer les fournisseurs d'IA payants ou externes");
    assert.equal(ar['privacy.toggleLabel'], 'حظر مزوّدي الذكاء الاصطناعي المدفوعين أو الخارجيين');

    assert.equal(
      en['privacy.localOnlyDescription'],
      'Nothing is sent to paid or outside AI providers. Models on your own computer or your own network can be used.',
    );
    assert.equal(en['privacy.leavesComputer'], 'This leaves your computer.');
    assert.equal(en['privacy.mayCostMoney'], 'This may cost money.');
    assert.equal('privacy.noCloudNotice' in en, false);
    assert.equal('privacy.clearLocalData' in en, false);
    assert.equal('common.itemCount' in en, false);

    assert.equal(en['onboarding.skipForNow'], 'Skip');
    assert.equal(en['common.retry'], 'Try again');
    assert.equal(en['state.tryAgain'], 'Try again');

    assert.equal(en['error.cannotReach'], "Can't reach Harness.");
    assert.equal(en['error.unknown'], 'Unknown');
    assert.equal(en['error.notAvailableYet'], 'Not available yet');
    assert.equal(en['usage.badge.exact'], 'Exact');
    assert.equal(en['usage.badge.estimated'], 'Estimated');
    assert.equal(en['usage.badge.unknown'], 'Unknown');
    assert.equal(en['usage.badge.noCost'], 'No cost');
    assert.equal(en['onboarding.checkComputer'], 'Check this computer');
    assert.equal(en['onboarding.privacyPlainWords'], 'Privacy in plain words');
    assert.equal(en['onboarding.next'], 'Next');
    assert.equal(en['onboarding.back'], 'Back');
    assert.equal(en['state.couldNotRead'], 'Could not read this right now.');
    assert.equal(en['state.timedOut'], 'That took too long to answer.');
    assert.equal(en['state.showingOlderCopy'], 'Showing an older copy.');
    assert.equal(en['state.goBack'], 'Go back');
    assert.equal(en['parity.filterScreens'], 'Filter screens');
    assert.equal(en['parity.noMatchingScreens'], 'No matching screens.');
    assert.equal(en['parity.notIncludedYet'], 'Not included in this build yet.');
    assert.equal(en['a11y.skipToMain'], 'Skip to main content');
    assert.equal(en['a11y.close'], 'Close');
    assert.equal(en['a11y.loading'], 'Loading…');
    assert.equal(en['a11y.refresh'], 'Refresh');
  });

  it('uses lowercase mid-sentence relative time templates for en, es, and fr', () => {
    assert.equal(formatRelativeMinutes('en', 0), 'just now');
    assert.equal(formatRelativeMinutes('es', 0), 'ahora mismo');
    assert.equal(formatRelativeMinutes('fr', 0), "à l'instant");
    assert.equal(formatRelativeMinutes('es', -5), 'hace 5 min');
    assert.equal(formatRelativeMinutes('es', 15), 'en 15 min');
    assert.equal(formatRelativeMinutes('fr', -5), 'il y a 5 min');
    assert.equal(formatRelativeMinutes('fr', 15), 'dans 15 min');
  });
});

describe('translate()', () => {
  it('interpolates {{param}} placeholders as plain text', () => {
    assert.equal(translate('en', 'common.updatedAt', { time: 'just now' }), 'Updated just now');
    assert.equal(
      translate('es', 'common.updatedAt', { time: 'ahora mismo' }),
      'Actualizado ahora mismo',
    );
    assert.equal(
      translate('fr', 'common.updatedAt', { time: "à l'instant" }),
      "Mis à jour à l'instant",
    );
    assert.equal(
      translate('en', 'common.greeting', { name: '<script>alert(1)</script>' }),
      'Welcome back, <script>alert(1)</script>',
    );
  });

  it('guards against Object.prototype keys like toString', () => {
    assert.equal(translate('en', 'toString', { a: 1 }), 'toString');
    assert.equal(translate('en', 'constructor'), 'constructor');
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

describe('getStoredOrDefaultLocale(), resolveLocale(), resolveNumberLocaleTag(), and localeDirection()', () => {
  it('defaults to English unless a valid stored locale is explicitly chosen', () => {
    assert.equal(getStoredOrDefaultLocale(null), 'en');
    assert.equal(getStoredOrDefaultLocale(undefined), 'en');
    assert.equal(getStoredOrDefaultLocale('de'), 'en');
    assert.equal(getStoredOrDefaultLocale('ar'), 'ar');
    assert.equal(getStoredOrDefaultLocale('es-MX'), 'es');
  });

  it('matches BCP-47 tags accurately in resolveLocale()', () => {
    assert.equal(resolveLocale('es-MX', ['en-US']), 'es');
    assert.equal(resolveLocale('ar-SA', ['en-US']), 'ar');
    assert.equal(resolveLocale('fr_CA', ['en-US']), 'fr');
    assert.equal(resolveLocale(null, ['de-DE', 'es-ES', 'en-US']), 'es');
    assert.equal(resolveLocale('de-DE', ['ja-JP']), 'en');
    assert.equal(resolveLocale(undefined, undefined), 'en');
  });

  it('preserves full BCP-47 region tag in resolveNumberLocaleTag()', () => {
    assert.equal(resolveNumberLocaleTag('es', ['es-MX']), 'es-MX');
    assert.equal(resolveNumberLocaleTag('es', ['fr-FR', 'es_AR']), 'es-AR');
    assert.equal(resolveNumberLocaleTag('es', ['en-US']), 'es');
    assert.equal(resolveNumberLocaleTag('en', null), 'en');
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
    assert.equal(formatItemCount('en', Number.NaN), 'Unknown');
  });

  it('never shows small positive costs as zero, honors high precision, and preserves unknown currency codes', () => {
    assert.equal(formatCurrency('en', 0.0004, 'USD'), 'less than $0.01');
    assert.equal(formatCurrency('en', 0.0049, 'USD'), 'less than $0.01');
    assert.equal(
      formatCurrency('en-US', 0.00042, 'USD', { maximumFractionDigits: 5 }),
      '$0.00042',
    );
    const eurSmall = formatCurrency('en', 0.0049, 'EUR');
    assert.equal(
      eurSmall,
      `less than ${new Intl.NumberFormat('en', {
        style: 'currency',
        currency: 'EUR',
        minimumFractionDigits: 2,
        maximumFractionDigits: 2,
      }).format(0.01)}`,
    );
    const esSmall = formatCurrency('es', 0.0049, 'USD');
    assert.equal(
      esSmall,
      `menos de ${new Intl.NumberFormat('es', {
        style: 'currency',
        currency: 'USD',
        minimumFractionDigits: 2,
        maximumFractionDigits: 2,
      }).format(0.01)}`,
    );
    assert.equal(formatCurrency('en', 12.5, 'USD'), '$12.50');

    const unknownCur = formatCurrency('en', 12.5, 'INVALID_CODE');
    assert.ok(unknownCur.includes('12.50'));
    assert.ok(unknownCur.includes('INVALID_CODE'));
  });

  it('preserves full BCP-47 tag (e.g. es-MX) for Intl.NumberFormat', () => {
    const formatted = formatCurrency('es-MX', 1234.5, 'USD');
    assert.ok(formatted.includes('1,234.50'), `Expected es-MX grouping in "${formatted}"`);
  });

  it('parses date-only YYYY-MM-DD strings with round-trip validation and accurate years', () => {
    const formatted = formatShortDate('en', '2026-05-01');
    assert.ok(formatted.includes('May'), `Expected May in "${formatted}"`);
    assert.ok(formatted.includes('1'), `Expected day 1 in "${formatted}"`);

    const otherYear = formatShortDate('en', '2020-05-01');
    assert.ok(otherYear.includes('2020'), `Expected year 2020 in "${otherYear}"`);

    assert.equal(formatShortDate('en', '2026-02-31'), 'Unknown');
    assert.equal(formatShortDate('en', '2026-13-45'), 'Unknown');

    const year50 = formatShortDate('en', '0050-05-01');
    assert.ok(year50.includes('50'), `Expected year 50 in "${year50}"`);
    assert.ok(!year50.includes('1950'), `Expected exact year 0050, not 1950, in "${year50}"`);
  });

  it('handles plurals via Intl.PluralRules across en, es, fr, and ar', () => {
    assert.equal(formatItemCount('en', 1), '1 item');
    assert.equal(formatItemCount('en', 2), '2 items');
    assert.equal(formatItemCount('es', 1), '1 elemento');
    assert.equal(formatItemCount('es', 3), '3 elementos');
    assert.equal(formatItemCount('fr', 1), '1 élément');
    assert.equal(formatItemCount('fr', 4), '4 éléments');
    assert.equal(formatItemCount('ar', 1), 'عنصر واحد');
    assert.equal(formatItemCount('ar', 2), 'عنصران');
    assert.ok(formatItemCount('ar', 3).includes('عناصر'));
    assert.ok(formatItemCount('ar', 11).includes('عنصرًا'));
  });

  it('formats relative minutes and counts', () => {
    assert.equal(formatCount('en', 1234), '1,234');
    assert.equal(formatRelativeMinutes('en', 0), 'just now');
    assert.equal(formatRelativeMinutes('en', -5), '5 min ago');
    assert.equal(formatRelativeMinutes('en', 15), 'In 15 min');
    assert.equal(formatRelativeMinutes('en', -120), '2 hr ago');
    assert.equal(formatRelativeMinutes('en', 2880), 'In 2 d');
  });
});

describe('announcer FIFO queue', () => {
  it('keeps distinct messages arriving within 250ms and drops exact consecutive duplicates', () => {
    let state = createAnnouncerQueueState();

    const first = enqueueAnnouncement(state, 'Saved.', 1000);
    assert.equal(first.accepted, true);
    assert.equal(first.shouldEmitNow, true);
    state = first.nextState;

    // Distinct message arriving 50ms later must be queued, NOT dropped.
    const second = enqueueAnnouncement(state, 'Not saved: the disk is full.', 1050);
    assert.equal(second.accepted, true);
    assert.equal(second.shouldEmitNow, false);
    assert.equal(second.delayMs, 200);
    state = second.nextState;

    // Exact duplicate of the queued message must be dropped.
    const dup = enqueueAnnouncement(state, 'Not saved: the disk is full.', 1060);
    assert.equal(dup.accepted, false);
    state = dup.nextState;

    const drained = dequeueAnnouncement(state, 1250);
    assert.equal(drained.message, 'Not saved: the disk is full.');
    assert.equal(drained.nextState.queue.length, 0);
  });
});

describe('focus trap stack', () => {
  it('only treats the topmost active panel as eligible for Escape', () => {
    const stack = createTrapStack();
    const outer = Symbol('outer');
    const inner = Symbol('inner');

    stack.push(outer);
    assert.equal(stack.isTop(outer), true);

    stack.push(inner);
    assert.equal(stack.isTop(outer), false);
    assert.equal(stack.isTop(inner), true);

    stack.remove(inner);
    assert.equal(stack.isTop(outer), true);
    assert.equal(stack.size(), 1);
  });
});

describe('shouldWrapFocusTrap()', () => {
  it('wraps Shift+Tab from container or first element to last', () => {
    assert.equal(shouldWrapFocusTrap('backward', false, true, true), true);
    assert.equal(shouldWrapFocusTrap('backward', true, false, true), true);
    assert.equal(shouldWrapFocusTrap('backward', false, false, true), false);
    assert.equal(shouldWrapFocusTrap('backward', false, false, false), true);
  });

  it('wraps Tab only from last element or outside container', () => {
    assert.equal(shouldWrapFocusTrap('forward', false, true, true), false);
    assert.equal(shouldWrapFocusTrap('forward', true, false, true), true);
    assert.equal(shouldWrapFocusTrap('forward', false, false, true), false);
    assert.equal(shouldWrapFocusTrap('forward', false, false, false), true);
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
