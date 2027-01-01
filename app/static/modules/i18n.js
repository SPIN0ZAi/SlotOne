// Localization dictionaries for English, Spanish, French, and Arabic (RTL).
// Uses textContent only so strict CSP & XSS invariants hold.
const SLOTONE_I18N = {
  en: {
    nav_home: "Home",
    nav_library: "Library",
    nav_backups: "Backups",
    nav_health: "Sync & Health",
    nav_settings: "Settings",
    btn_play: "▶ Play",
    btn_snapshot: "Snapshot Now",
    btn_before_mod: "Before-Mod Snapshot",
    btn_restore_healthy: "Go back to last healthy save",
    btn_share_card: "Share Progress Card",
    lang_label: "Language",
  },
  es: {
    nav_home: "Inicio",
    nav_library: "Biblioteca",
    nav_backups: "Copias",
    nav_health: "Sincronización y Salud",
    nav_settings: "Ajustes",
    btn_play: "▶ Jugar",
    btn_snapshot: "Guardar copia ahora",
    btn_before_mod: "Copia antes de mods",
    btn_restore_healthy: "Volver a la última copia sana",
    btn_share_card: "Compartir tarjeta de progreso",
    lang_label: "Idioma",
  },
  fr: {
    nav_home: "Accueil",
    nav_library: "Bibliothèque",
    nav_backups: "Sauvegardes",
    nav_health: "Synchro & Santé",
    nav_settings: "Paramètres",
    btn_play: "▶ Jouer",
    btn_snapshot: "Instantané maintenant",
    btn_before_mod: "Instantané avant mods",
    btn_restore_healthy: "Revenir à la dernière sauvegarde saine",
    btn_share_card: "Partager la carte de progression",
    lang_label: "Langue",
  },
  ar: {
    nav_home: "الرئيسية",
    nav_library: "المكتبة",
    nav_backups: "النسخ الاحتياطية",
    nav_health: "المزامنة والصحة",
    nav_settings: "الإعدادات",
    btn_play: "▶ تشغيل",
    btn_snapshot: "حفظ نسخة الآن",
    btn_before_mod: "نسخة قبل التعديلات",
    btn_restore_healthy: "العودة إلى آخر نسخة سليمة",
    btn_share_card: "مشاركة بطاقة التقدم",
    lang_label: "اللغة",
  },
};

function applyLanguage(lang) {
  const code = Object.prototype.hasOwnProperty.call(SLOTONE_I18N, lang) ? lang : "en";
  const dict = SLOTONE_I18N[code];
  if (typeof document !== "undefined") {
    document.documentElement.lang = code;
    document.documentElement.dir = code === "ar" ? "rtl" : "ltr";
    document.querySelectorAll("[data-i18n]").forEach((el) => {
      const key = el.getAttribute("data-i18n");
      if (key && dict[key]) el.textContent = dict[key];
    });
  }
  return code;
}
