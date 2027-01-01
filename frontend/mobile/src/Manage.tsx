import { useEffect, useRef, useState } from "react";
import { backendAddressKind } from "@memobaton/shared";
import { advertised } from "../../shared/ui/domain";
import { ui } from "../../shared/src/ui.ts";
import { HostAccess } from "./HostAccess";
import { Agents, Network, appendAddress, publicCandidate, type NetworkSetup, type NetworkDone, type AgentHint } from "../../shared/ui/Access";
import { PeopleView, PeopleSettings } from "../../shared/ui/People";
import { Devices } from "../../shared/ui/Devices";
import { Models, Management } from "../../shared/ui/Settings";
import { VoiceSettings } from "../../shared/ui/VoiceSettings";
import { useAction, useRead } from "../../shared/ui/hooks";
import type { MobileSession } from "./session";
type Props = Parameters<typeof PeopleView>[0] & { s: MobileSession; page: string; back: () => void; source?: string; openNetwork: () => void };
function Speech({ s, go }: Props) {
  const plugins = useRead((signal) => s.client.getPlugins(signal, { independent: true }), String(s.viewId), true);
  return (
    <VoiceSettings
      s={s}
      go={go}
      plugins={plugins.data}
      pluginsPending={plugins.pending}
      pluginError={plugins.error}
      changed={plugins.reload}
    />
  );
}
function OtherAddresses({ s, setup, done }: { s: MobileSession; setup?: NetworkSetup; done?: NetworkDone }) {
  const local = s.target.mode === "local";
  const [draft, edit] = useState("");
  const action = useAction();
  const saved = useRead(async signal => {
    const { advertised_urls, tailscale } = await s.client.getNetworkStatus(signal);
    const automatic = advertised(tailscale.funnel_urls);
    return advertised_urls.filter(url =>
      (!local || backendAddressKind(url) === "https") && !automatic.includes(advertised([url])[0]));
  });
  const section = useRef<HTMLElement>(null);
  useEffect(() => {
    if (setup === "https" || (!local && setup === "lan"))
      section.current?.scrollIntoView({ block: "start" });
  }, [setup, local]);

  async function save() {
    const raw = draft.trim();
    const [url] = advertised([raw]);
    const lan = !local && setup !== "https" && backendAddressKind(raw) === "lan-http";
    if (!url || (!lan && !publicCandidate(url, s)))
      return ui("请添加公网可访问的 HTTPS 地址。", "Add a publicly reachable HTTPS URL.");
    const { advertised_urls } = await s.client.getNetworkStatus();
    if (!section.current) return;
    if (!(await appendAddress(s, advertised_urls, raw)))
      return ui("未能保存该地址，请检查后重试。", "URL not saved. Check it and retry.");
    saved.reload();
    if (done && section.current) return done({ method: lan ? "lan" : "custom", url });
    edit("");
    return ui("地址已保存，尚未验证外网可达性。", "URL saved. Public access is unverified.");
  }
  async function remove(url: string) {
    if (!confirm(ui("仅移除这条公布地址？代理或隧道仍会运行。", "Remove this advertised URL? The proxy or tunnel will keep running.") + "\n" + url)) return;
    // Android's admin list excludes live listeners. Never write the merged Core/bridge list back.
    const { advertised_urls, tailscale } = await s.client.getNetworkStatus();
    if (!section.current) return;
    if (advertised(tailscale.funnel_urls).includes(advertised([url])[0])) {
      saved.reload();
      return ui("该地址正在用于 Funnel。", "This URL is in use by Funnel.");
    }
    if (advertised_urls.includes(url)) {
      const result = await s.client.saveAdvertisedUrls(advertised_urls.filter(u => u !== url));
      if (!result.ok || result.advertised_urls.includes(url))
        return ui("移除失败，请重试。", "Could not remove the URL. Retry.");
    }
    saved.reload();
  }
  return (
    <section className="box settings otherAddresses" ref={section}>
      <h2>{ui("其他公网 HTTPS", "Other public HTTPS")}</h2>
      <p>{ui("使用已指向此中心的代理或隧道。保存仅公布地址，不建隧道或验证可达性。", "Use an existing proxy or tunnel to this hub. Saving publishes the URL without creating a tunnel or checking access.")}</p>
      <label>
        {ui("添加公网 HTTPS 地址", "Add a public HTTPS URL")}
        {!local && setup !== "https" && <small>{ui("也可添加局域网 HTTP 地址。", "LAN HTTP URLs are also supported.")}</small>}
        <input type="url" autoComplete="off" spellCheck={false} placeholder="https://memo.example.com"
          value={draft} onChange={e => { edit(e.target.value); action.clear(); }} disabled={action.busy} />
      </label>
      <button className="primary" disabled={action.busy} onClick={() => action.run(save)}>
        {ui("保存接入地址", "Save address")}
      </button>
      <output role="status">{action.message}</output>
      {saved.error && <p role="alert">{saved.error}<button className="link" onClick={saved.reload}>{ui("重试", "Retry")}</button></p>}
      {saved.data?.map(url =>
        <div className="line" key={url}>
          <div>{url}</div>
          <button className="link" disabled={action.busy} onClick={() => action.run(() => remove(url))}>
            {ui("移除", "Remove")}
          </button>
        </div>)}
    </section>
  );
}

export default function Manage(props: Props) {
  const { s, go, back, source, openNetwork } = props;
  const page = source || props.page;
  const localOwner = s.target.mode === "local" && s.device?.network && (s.identity.scopes.includes("owner") || s.identity.scopes.includes("admin"));
  const networkPage = (done?: NetworkDone, setup?: NetworkSetup, hint?: AgentHint) => {
    const addresses = <OtherAddresses s={s} setup={setup} done={done} />;
    return localOwner
      ? <HostAccess s={s} setup={setup} hint={hint} done={done} go={go} addresses={addresses} />
      : <Network s={s} setup={setup} hint={hint} addresses={addresses} onConfigured={done} />;
  };
  const navigation = { network: openNetwork, networkPanel: networkPage, networkBack: source ? back : undefined };
  switch (page) {
    case "people":
      return <PeopleView {...props} />;
    case ui("人物设置", "People settings"):
      return <PeopleSettings {...props} />;
    case "devices":
      return <Devices s={s} {...navigation} />;
    case "network":
      return networkPage();
    case "access":
      return <Agents s={s} {...navigation} initialRemote onClose={back} />;
    case ui("Agent 管理", "Manage agents"):
      return <Agents s={s} {...navigation} manage />;
    case ui("声音设置", "Voice settings"):
      return <Speech {...props} />;
    case ui("智能整理设置", "Organization settings"):
      return (
        <div className="legacy">
          <Models s={s} mobile />
        </div>
      );
    case "system":
      return <div className="legacy"><Management s={s} /></div>;
    case "manage":
      return (
        <section className="box settings">
          {[ui("首页设置", "Home settings"), ui("Agent 管理", "Manage agents"), ui("声音设置", "Voice settings"), ui("智能整理设置", "Organization settings"), ui("人物设置", "People settings")].map((k) => (
            <button className="line" key={k} onClick={() => go(k)}>
              {k}
            </button>
          ))}
          <button className="line" onClick={() => go("hidden")}>
            {ui("已隐藏的内容", "Hidden items")}<small>{props.hidden.size} {ui("项", "items")}</small>
          </button>
        </section>
      );
    default:
      return <p role="alert">{ui("此页暂不可用。", "Page unavailable.")}</p>;
  }
}
