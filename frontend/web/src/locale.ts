// Load before shared views. Their section names and formatters are initialized once.
const preference = "memobaton.desktop.language";
type Language = "zh-CN" | "en";

function preferredLanguage(): Language {
  try {
    const saved = localStorage.getItem(preference);
    if (saved === "zh-CN" || saved === "en") return saved;
  } catch {
    // Browser privacy settings may block storage.
  }
  return /^zh(?:[-_]|$)/i.test(navigator.language || "zh-CN") ? "zh-CN" : "en";
}

const language = preferredLanguage();
document.documentElement.lang = language;
document.title = language === "en" ? "MemoBaton" : "续记 · MemoBaton";

export function changeLanguage(next: Language) {
  try {
    localStorage.setItem(preference, next);
  } catch {
    return false;
  }
  location.reload();
  return true;
}
