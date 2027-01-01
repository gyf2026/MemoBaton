import { createContext, useContext } from "react";
import { Languages } from "lucide-react";
import { changeLanguage } from "./locale";
import { english, ui } from "../../shared/src/ui.ts";

// The sign-in page has no session. A workspace must be resumable before reloading.
export const CanResume = createContext<() => boolean>(() => true);

export function LanguageSwitch() {
  const canResume = useContext(CanResume);
  const next = english ? "zh-CN" : "en";
  function change() {
    if (!canResume()) {
      window.alert(ui("当前连接无法在刷新后恢复。请在下次登录前切换语言。", "This session cannot resume after a reload. Switch languages before your next sign-in."));
      return;
    }
    if (!changeLanguage(next)) {
      window.alert(ui("请允许浏览器保存网站数据后再切换语言。", "Allow site storage to change the language."));
    }
  }
  return (
    <button type="button" className="languageSwitch" onClick={change}
      title={ui("切换到英文并刷新页面", "Switch to Chinese and reload")}>
      <Languages size={17} aria-hidden="true" />
      <span lang={next}>{ui("English", "简体中文")}</span>
    </button>
  );
}
