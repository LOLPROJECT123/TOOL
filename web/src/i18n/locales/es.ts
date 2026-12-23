import type { MessageCatalog } from './en.ts';

/**
 * Spanish (LTR) message catalog. Must maintain 100% key parity with `en`.
 */
export const es: MessageCatalog = {
  // Common UI chrome
  'common.appName': 'Harness',
  'common.save': 'Guardar',
  'common.cancel': 'Cancelar',
  'common.close': 'Cerrar',
  'common.confirm': 'Confirmar',
  'common.delete': 'Eliminar',
  'common.edit': 'Editar',
  'common.retry': 'Reintentar',
  'common.refresh': 'Actualizar',
  'common.search': 'Buscar',
  'common.back': 'Atrás',
  'common.next': 'Siguiente',
  'common.done': 'Listo',
  'common.copy': 'Copiar',
  'common.copied': 'Copiado',
  'common.showMore': 'Mostrar más',
  'common.showLess': 'Mostrar menos',
  'common.language': 'Idioma',
  'common.itemCount': '{{count}} elementos',
  'common.greeting': 'Hola de nuevo, {{name}}',
  'common.updatedAt': 'Actualizado {{time}}',

  // Navigation
  'nav.home': 'Inicio',
  'nav.agent': 'Agente',
  'nav.images': 'Imágenes',
  'nav.more': 'Más',
  'nav.projects': 'Proyectos',
  'nav.library': 'Biblioteca',
  'nav.scheduled': 'Programado',
  'nav.code': 'Código',
  'nav.plugins': 'Complementos',
  'nav.voice': 'Voz',
  'nav.settings': 'Ajustes',

  // Privacy & Local Only copy
  'privacy.localOnly': 'Solo local',
  'privacy.localOnlyTitle': 'Privado en este dispositivo',
  'privacy.localOnlyDescription':
    'No se envía nada a proveedores de IA de pago ni externos. Se pueden usar modelos en tu propio equipo o en tu propia red.',
  'privacy.toggleLabel': 'Mantener todo solo en local',
  'privacy.leavesComputer': 'Esto sale de tu equipo.',
  'privacy.mayCostMoney': 'Esto puede costar dinero.',

  // Honest error & status states
  'error.notAllowed': 'Este dispositivo no tiene permiso para hacer esto.',
  'error.cannotReach': 'No se puede conectar con Harness.',
  'error.unknown': 'Desconocido',
  'error.notAvailableYet': 'Aún no disponible',
  'error.checkConnection': 'Comprueba que Harness esté en ejecución e inténtalo de nuevo.',
  'error.generic': 'Algo salió mal.',
  'error.permissionNeeded': 'Se necesita permiso para continuar.',

  // Usage meter badges
  'usage.badge.exact': 'Exacto',
  'usage.badge.estimated': 'Estimado',
  'usage.badge.unknown': 'Desconocido',
  'usage.badge.noCost': 'Sin costo',
  'usage.label.usage': 'Uso',
  'usage.label.cost': 'Costo',
  'usage.label.tokens': 'Tokens',
  'usage.label.summary': '{{amount}} ({{precision}})',

  // Relative time formatting
  'time.justNow': 'Ahora mismo',
  'time.minutesAgo': 'hace {{count}} min',
  'time.inMinutes': 'en {{count}} min',
  'time.hoursAgo': 'hace {{count}} h',
  'time.inHours': 'en {{count}} h',
  'time.daysAgo': 'hace {{count}} d',
  'time.inDays': 'en {{count}} d',

  // Onboarding
  'onboarding.checkComputer': 'Revisar este equipo',
  'onboarding.privacyPlainWords': 'Privacidad en palabras claras',
  'onboarding.skipForNow': 'Omitir',
  'onboarding.next': 'Siguiente',
  'onboarding.back': 'Atrás',

  // Empty & error states
  'state.couldNotRead': 'No se pudo leer esto en este momento.',
  'state.timedOut': 'Tardó demasiado en responder.',
  'state.showingOlderCopy': 'Mostrando una copia anterior.',
  'state.tryAgain': 'Reintentar',
  'state.goBack': 'Volver',

  // Desktop parity
  'parity.filterScreens': 'Filtrar pantallas',
  'parity.noMatchingScreens': 'No hay pantallas que coincidan.',
  'parity.notIncludedYet': 'Aún no incluido en esta compilación.',

  // Accessibility labels
  'a11y.skipToMain': 'Saltar al contenido principal',
  'a11y.close': 'Cerrar',
  'a11y.loading': 'Cargando…',
  'a11y.refresh': 'Actualizar',
  'a11y.mainNavigation': 'Navegación principal',
  'a11y.openMenu': 'Abrir menú de navegación',
  'a11y.closeMenu': 'Cerrar menú de navegación',
  'a11y.settingsMenu': 'Menú de ajustes',
  'a11y.clearSearch': 'Borrar búsqueda',
  'a11y.dismissNotice': 'Descartar aviso',
  'a11y.selected': 'Seleccionado',
  'a11y.notSelected': 'No seleccionado',
  'a11y.pageOf': 'Página {{current}} de {{total}}',
  'a11y.languageChanged': 'Idioma cambiado a {{language}}',
};
