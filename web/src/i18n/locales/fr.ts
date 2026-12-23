import type { MessageCatalog } from './en.ts';

/**
 * French (LTR) message catalog. Must maintain 100% key parity with `en`.
 */
export const fr: MessageCatalog = {
  // Common UI chrome
  'common.appName': 'Harness',
  'common.save': 'Enregistrer',
  'common.cancel': 'Annuler',
  'common.close': 'Fermer',
  'common.confirm': 'Confirmer',
  'common.delete': 'Supprimer',
  'common.edit': 'Modifier',
  'common.retry': 'Réessayer',
  'common.refresh': 'Actualiser',
  'common.search': 'Rechercher',
  'common.back': 'Retour',
  'common.next': 'Suivant',
  'common.done': 'Terminé',
  'common.copy': 'Copier',
  'common.copied': 'Copié',
  'common.showMore': 'Afficher plus',
  'common.showLess': 'Afficher moins',
  'common.language': 'Langue',
  'common.itemCount': '{{count}} éléments',
  'common.greeting': 'Bon retour, {{name}}',
  'common.updatedAt': 'Mis à jour {{time}}',

  // Navigation
  'nav.home': 'Accueil',
  'nav.agent': 'Agent',
  'nav.images': 'Images',
  'nav.more': 'Plus',
  'nav.projects': 'Projets',
  'nav.library': 'Bibliothèque',
  'nav.scheduled': 'Planifié',
  'nav.code': 'Code',
  'nav.plugins': 'Extensions',
  'nav.voice': 'Voix',
  'nav.settings': 'Paramètres',

  // Privacy & Local Only copy
  'privacy.localOnly': 'Local uniquement',
  'privacy.localOnlyTitle': 'Privé sur cet appareil',
  'privacy.localOnlyDescription':
    "Rien n'est envoyé à des fournisseurs d'IA payants ou externes. Les modèles sur votre propre ordinateur ou votre propre réseau peuvent être utilisés.",
  'privacy.toggleLabel': 'Tout garder en local uniquement',
  'privacy.leavesComputer': 'Ceci quitte votre ordinateur.',
  'privacy.mayCostMoney': "Ceci peut coûter de l'argent.",

  // Honest error & status states
  'error.notAllowed': "Cet appareil n'est pas autorisé à faire cela.",
  'error.cannotReach': 'Impossible de joindre Harness.',
  'error.unknown': 'Inconnu',
  'error.notAvailableYet': 'Pas encore disponible',
  'error.checkConnection': 'Vérifiez que Harness est en cours d’exécution et réessayez.',
  'error.generic': 'Une erreur s’est produite.',
  'error.permissionNeeded': 'Autorisation requise pour continuer.',

  // Usage meter badges
  'usage.badge.exact': 'Exact',
  'usage.badge.estimated': 'Estimé',
  'usage.badge.unknown': 'Inconnu',
  'usage.badge.noCost': 'Sans coût',
  'usage.label.usage': 'Utilisation',
  'usage.label.cost': 'Coût',
  'usage.label.tokens': 'Jetons',
  'usage.label.summary': '{{amount}} ({{precision}})',

  // Relative time formatting
  'time.justNow': 'À l’instant',
  'time.minutesAgo': 'il y a {{count}} min',
  'time.inMinutes': 'dans {{count}} min',
  'time.hoursAgo': 'il y a {{count}} h',
  'time.inHours': 'dans {{count}} h',
  'time.daysAgo': 'il y a {{count}} j',
  'time.inDays': 'dans {{count}} j',

  // Onboarding
  'onboarding.checkComputer': 'Vérifier cet ordinateur',
  'onboarding.privacyPlainWords': 'Confidentialité en termes simples',
  'onboarding.skipForNow': 'Passer',
  'onboarding.next': 'Suivant',
  'onboarding.back': 'Retour',

  // Empty & error states
  'state.couldNotRead': 'Impossible de lire ceci pour le moment.',
  'state.timedOut': 'La réponse a pris trop de temps.',
  'state.showingOlderCopy': 'Affichage d’une ancienne copie.',
  'state.tryAgain': 'Réessayer',
  'state.goBack': 'Revenir en arrière',

  // Desktop parity
  'parity.filterScreens': 'Filtrer les écrans',
  'parity.noMatchingScreens': 'Aucun écran correspondant.',
  'parity.notIncludedYet': 'Pas encore inclus dans cette version.',

  // Accessibility labels
  'a11y.skipToMain': 'Aller au contenu principal',
  'a11y.close': 'Fermer',
  'a11y.loading': 'Chargement…',
  'a11y.refresh': 'Actualiser',
  'a11y.mainNavigation': 'Navigation principale',
  'a11y.openMenu': 'Ouvrir le menu de navigation',
  'a11y.closeMenu': 'Fermer le menu de navigation',
  'a11y.settingsMenu': 'Menu des paramètres',
  'a11y.clearSearch': 'Effacer la recherche',
  'a11y.dismissNotice': 'Ignorer la notification',
  'a11y.selected': 'Sélectionné',
  'a11y.notSelected': 'Non sélectionné',
  'a11y.pageOf': 'Page {{current}} sur {{total}}',
  'a11y.languageChanged': 'Langue changée en {{language}}',
};
