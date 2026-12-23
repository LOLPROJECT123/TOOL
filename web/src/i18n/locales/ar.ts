import type { MessageCatalog } from './en.ts';

/**
 * Arabic (RTL) message catalog. Must maintain 100% key parity with `en`.
 */
export const ar: MessageCatalog = {
  // Common UI chrome
  'common.appName': 'Harness',
  'common.save': 'حفظ',
  'common.cancel': 'إلغاء',
  'common.close': 'إغلاق',
  'common.confirm': 'تأكيد',
  'common.delete': 'حذف',
  'common.edit': 'تعديل',
  'common.retry': 'إعادة المحاولة',
  'common.refresh': 'تحديث',
  'common.search': 'بحث',
  'common.back': 'رجوع',
  'common.next': 'التالي',
  'common.done': 'تم',
  'common.copy': 'نسخ',
  'common.copied': 'تم النسخ',
  'common.showMore': 'عرض المزيد',
  'common.showLess': 'عرض أقل',
  'common.language': 'اللغة',
  'common.itemCount': '{{count}} عناصر',
  'common.greeting': 'مرحبًا بعودتك، {{name}}',
  'common.updatedAt': 'تم التحديث {{time}}',

  // Navigation
  'nav.home': 'الرئيسية',
  'nav.agent': 'الوكيل',
  'nav.images': 'الصور',
  'nav.more': 'المزيد',
  'nav.projects': 'المشاريع',
  'nav.library': 'المكتبة',
  'nav.scheduled': 'المجدول',
  'nav.code': 'الشيفرة',
  'nav.plugins': 'الإضافات',
  'nav.voice': 'الصوت',
  'nav.settings': 'الإعدادات',

  // Privacy & Local Only copy
  'privacy.localOnly': 'محلي فقط',
  'privacy.localOnlyTitle': 'خاص على هذا الجهاز',
  'privacy.localOnlyDescription':
    'لا يتم إرسال أي شيء إلى مزودي ذكاء اصطناعي مدفوعين أو خارجيين. يمكن استخدام النماذج الموجودة على جهازك أو شبكتك الخاصة.',
  'privacy.toggleLabel': 'إبقاء كل شيء محليًا فقط',
  'privacy.leavesComputer': 'يغادر هذا جهازك.',
  'privacy.mayCostMoney': 'قد يكلّف هذا مالاً.',

  // Honest error & status states
  'error.notAllowed': 'هذا الجهاز غير مسموح له بالقيام بذلك.',
  'error.cannotReach': 'تعذر الاتصال بـ Harness.',
  'error.unknown': 'غير معروف',
  'error.notAvailableYet': 'غير متاح بعد',
  'error.checkConnection': 'تحقق من تشغيل Harness ثم أعد المحاولة.',
  'error.generic': 'حدث خطأ ما.',
  'error.permissionNeeded': 'يلزم منح الإذن للمتابعة.',

  // Usage meter badges
  'usage.badge.exact': 'دقيق',
  'usage.badge.estimated': 'تقديري',
  'usage.badge.unknown': 'غير معروف',
  'usage.badge.noCost': 'بدون تكلفة',
  'usage.label.usage': 'الاستخدام',
  'usage.label.cost': 'التكلفة',
  'usage.label.tokens': 'الرموز',
  'usage.label.summary': '{{amount}} ({{precision}})',

  // Relative time formatting
  'time.justNow': 'الآن',
  'time.minutesAgo': 'منذ {{count}} د',
  'time.inMinutes': 'خلال {{count}} د',
  'time.hoursAgo': 'منذ {{count}} س',
  'time.inHours': 'خلال {{count}} س',
  'time.daysAgo': 'منذ {{count}} ي',
  'time.inDays': 'خلال {{count}} ي',

  // Onboarding
  'onboarding.checkComputer': 'فحص هذا الجهاز',
  'onboarding.privacyPlainWords': 'الخصوصية بكلمات واضحة',
  'onboarding.skipForNow': 'تخطي',
  'onboarding.next': 'التالي',
  'onboarding.back': 'رجوع',

  // Empty & error states
  'state.couldNotRead': 'تعذرت قراءة هذا الآن.',
  'state.timedOut': 'استغرق الرد وقتًا طويلاً.',
  'state.showingOlderCopy': 'يتم عرض نسخة أقدم.',
  'state.tryAgain': 'إعادة المحاولة',
  'state.goBack': 'العودة',

  // Desktop parity
  'parity.filterScreens': 'تصفية الشاشات',
  'parity.noMatchingScreens': 'لا توجد شاشات مطابقة.',
  'parity.notIncludedYet': 'غير مضمن في هذا الإصدار بعد.',

  // Accessibility labels
  'a11y.skipToMain': 'الانتقال إلى المحتوى الرئيسي',
  'a11y.close': 'إغلاق',
  'a11y.loading': 'جارٍ التحميل…',
  'a11y.refresh': 'تحديث',
  'a11y.mainNavigation': 'التنقل الرئيسي',
  'a11y.openMenu': 'فتح قائمة التنقل',
  'a11y.closeMenu': 'إغلاق قائمة التنقل',
  'a11y.settingsMenu': 'قائمة الإعدادات',
  'a11y.clearSearch': 'مسح البحث',
  'a11y.dismissNotice': 'إخفاء التنبيه',
  'a11y.selected': 'محدد',
  'a11y.notSelected': 'غير محدد',
  'a11y.pageOf': 'صفحة {{current}} من {{total}}',
  'a11y.languageChanged': 'تم تغيير اللغة إلى {{language}}',
};
