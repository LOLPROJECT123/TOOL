/**
 * Canonical English message catalog (source of truth for all message keys).
 * Plain language, honest states, no HTML markup in values.
 */
export const en = {
  // Common UI chrome
  'common.appName': 'Harness',
  'common.save': 'Save',
  'common.cancel': 'Cancel',
  'common.close': 'Close',
  'common.confirm': 'Confirm',
  'common.delete': 'Delete',
  'common.edit': 'Edit',
  'common.retry': 'Try again',
  'common.refresh': 'Refresh',
  'common.search': 'Search',
  'common.back': 'Back',
  'common.next': 'Next',
  'common.done': 'Done',
  'common.copy': 'Copy',
  'common.copied': 'Copied',
  'common.showMore': 'Show more',
  'common.showLess': 'Show less',
  'common.language': 'Language',
  'common.itemCount': '{{count}} items',
  'common.greeting': 'Welcome back, {{name}}',
  'common.updatedAt': 'Updated {{time}}',

  // Navigation
  'nav.home': 'Home',
  'nav.agent': 'Agent',
  'nav.images': 'Images',
  'nav.more': 'More',
  'nav.projects': 'Projects',
  'nav.library': 'Library',
  'nav.scheduled': 'Scheduled',
  'nav.code': 'Code',
  'nav.plugins': 'Plugins',
  'nav.voice': 'Voice',
  'nav.settings': 'Settings',

  // Privacy & Local Only copy
  'privacy.localOnly': 'Local only',
  'privacy.localOnlyTitle': 'Private on this device',
  'privacy.localOnlyDescription':
    'Nothing is sent to paid or outside AI providers. Models on your own computer or your own network can be used.',
  'privacy.toggleLabel': 'Keep everything local only',
  'privacy.leavesComputer': 'This leaves your computer.',
  'privacy.mayCostMoney': 'This may cost money.',

  // Honest error & status states
  'error.notAllowed': 'This device may not do this.',
  'error.cannotReach': "Can't reach Harness.",
  'error.unknown': 'Unknown',
  'error.notAvailableYet': 'Not available yet',
  'error.checkConnection': 'Check that Harness is running and try again.',
  'error.generic': 'Something went wrong.',
  'error.permissionNeeded': 'Permission needed to continue.',

  // Usage meter badges
  'usage.badge.exact': 'Exact',
  'usage.badge.estimated': 'Estimated',
  'usage.badge.unknown': 'Unknown',
  'usage.badge.noCost': 'No cost',
  'usage.label.usage': 'Usage',
  'usage.label.cost': 'Cost',
  'usage.label.tokens': 'Tokens',
  'usage.label.summary': '{{amount}} ({{precision}})',

  // Relative time formatting
  'time.justNow': 'Just now',
  'time.minutesAgo': '{{count}} min ago',
  'time.inMinutes': 'In {{count}} min',
  'time.hoursAgo': '{{count}} hr ago',
  'time.inHours': 'In {{count}} hr',
  'time.daysAgo': '{{count}} d ago',
  'time.inDays': 'In {{count}} d',

  // Onboarding
  'onboarding.checkComputer': 'Check this computer',
  'onboarding.privacyPlainWords': 'Privacy in plain words',
  'onboarding.skipForNow': 'Skip',
  'onboarding.next': 'Next',
  'onboarding.back': 'Back',

  // Empty & error states
  'state.couldNotRead': 'Could not read this right now.',
  'state.timedOut': 'That took too long to answer.',
  'state.showingOlderCopy': 'Showing an older copy.',
  'state.tryAgain': 'Try again',
  'state.goBack': 'Go back',

  // Desktop parity
  'parity.filterScreens': 'Filter screens',
  'parity.noMatchingScreens': 'No matching screens.',
  'parity.notIncludedYet': 'Not included in this build yet.',

  // Accessibility labels
  'a11y.skipToMain': 'Skip to main content',
  'a11y.close': 'Close',
  'a11y.loading': 'Loading…',
  'a11y.refresh': 'Refresh',
  'a11y.mainNavigation': 'Main navigation',
  'a11y.openMenu': 'Open navigation menu',
  'a11y.closeMenu': 'Close navigation menu',
  'a11y.settingsMenu': 'Settings menu',
  'a11y.clearSearch': 'Clear search',
  'a11y.dismissNotice': 'Dismiss notice',
  'a11y.selected': 'Selected',
  'a11y.notSelected': 'Not selected',
  'a11y.pageOf': 'Page {{current}} of {{total}}',
  'a11y.languageChanged': 'Language changed to {{language}}',
} as const;

export type MessageKey = keyof typeof en;
export type MessageCatalog = Record<MessageKey, string>;
