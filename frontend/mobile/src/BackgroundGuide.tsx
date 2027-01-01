import { useEffect, useState } from "react";
import { ui } from "../../shared/src/ui.ts";
import { Modal } from "../../shared/ui/Modal";

const seen = "memobaton.mobile.backgroundGuide";

export function BackgroundGuide({ manual, openSettings }: {
  manual?: boolean;
  openSettings: (page: "app" | "battery") => void;
}) {
  const [open, show] = useState(false);
  useEffect(() => {
    if (manual) return;
    try {
      if (localStorage.getItem(seen)) return;
      localStorage.setItem(seen, "1");
      show(true);
    } catch {
      // Without persistent storage, keep only the manual entry.
    }
  }, [manual]);

  const title = ui("保持本机中心运行", "Keep the local hub running");
  return (
    <>
      {manual && <button className="link" onClick={() => show(true)}>{title}</button>}
      {open && (
        <Modal title={title} close={() => show(false)}>
          <p>{ui("后台停止后，其他设备可能断连。以下设置可选，因机型而异。", "Other devices may lose access if the app stops. Options vary by phone.")}</p>
          <ol className="backgroundGuide">
            <li>{ui("在最近任务中长按续记卡片或打开菜单，选择锁定。", "In Recents, hold the MemoBaton card or open its menu and choose Lock.")}</li>
            <li>
              {ui("在应用信息或手机管家中允许续记自启动。", "Allow auto-start in App info or Phone Manager.")}
              <button className="link" onClick={() => openSettings("app")}>{ui("打开应用信息", "Open app info")}</button>
            </li>
            <li>
              {ui("将续记设为「不优化」或「无限制」。", "Set MemoBaton to Don’t optimize or Unrestricted.")}
              <button className="link" onClick={() => openSettings("battery")}>{ui("打开电池优化", "Open battery optimization")}</button>
            </li>
          </ol>
          <footer>
            <button onClick={() => show(false)}>{ui("跳过", "Skip")}</button>
            <button className="primary" onClick={() => show(false)}>{ui("完成", "Done")}</button>
          </footer>
        </Modal>
      )}
    </>
  );
}
