import { ui } from "../../shared/src/ui.ts";
import { brandIcons } from "./brands";
import { Icon } from "./Visual";
export function Logo({ name }: { name: string }) {
  const client = name.split(" · ")[0];
  const src = Object.hasOwn(brandIcons, client)
    ? brandIcons[client]
    : client === "Codex"
      ? "./ChatGPT.png"
      : ["Gemini", "Cursor"].includes(client)
        ? "./" + client + ".png"
        : "";
  return src ? (
    <img width="24" height="24" alt="" src={src} />
  ) : client === "小豆" ? (
    <b className="bean">{ui("豆", "B")}</b>
  ) : (
    <Icon name="terminal" size={21} />
  );
}
