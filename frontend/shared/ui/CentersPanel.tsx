import { useEffect, useMemo, useState } from "react";
import {
  parseCenterInviteLink,
  type AsrDelegateConfig,
  type CenterGroupStatus,
  type CenterInviteCreateResult,
  type CenterInvitePreview,
} from "@memobaton/shared";
import { ui } from "../src/ui.ts";
import { formatLocalTime } from "./domain";
import { useAction, useRead } from "./hooks";
import { Icon } from "./Visual";
import { encodeQrMatrix, qrSvgPath } from "./qr";
import type { Session } from "./session";

function CenterQr({ value }: { value: string }) {
  const rendered = useMemo(() => {
    try {
      return qrSvgPath(encodeQrMatrix(value), 4);
    } catch (err) {
      return { error: err instanceof Error ? err.message : ui("二维码生成失败", "QR code failed") };
    }
  }, [value]);
  if ("error" in rendered) return <small className="warn-text">{rendered.error}</small>;
  return (
    <svg
      className="qr-svg"
      viewBox={`0 0 ${rendered.viewBoxSize} ${rendered.viewBoxSize}`}
      role="img"
      aria-label={ui("中心组网一次性邀请二维码", "Center group one-time invite QR")}
      shapeRendering="crispEdges"
    >
      <rect width={rendered.viewBoxSize} height={rendered.viewBoxSize} fill="#ffffff" />
      <path d={rendered.path} fill="#12302b" />
    </svg>
  );
}

export function CentersPanel({ s, initialInviteUrl }: { s: Session; initialInviteUrl?: string }) {
  const owner = s.scopes.includes("owner") || s.scopes.includes("admin");
  const status = useRead<CenterGroupStatus>(
    (signal) => s.client.getCentersStatus(signal),
    String(s.viewId),
    owner,
  );
  const asrDelegate = useRead<{ ok: boolean; asr_delegate: AsrDelegateConfig }>(
    (signal) => s.client.getAsrDelegate(signal),
    String(s.viewId),
    owner && Boolean(status.data?.joined),
  );
  const action = useAction();
  const [issued, setIssued] = useState<CenterInviteCreateResult | null>(null);
  const [inviteUrl, setInviteUrl] = useState(() => {
    if (initialInviteUrl) return initialInviteUrl;
    try {
      const saved = sessionStorage.getItem("memobaton.pending_center_invite") || "";
      if (saved) sessionStorage.removeItem("memobaton.pending_center_invite");
      return saved;
    } catch {
      return "";
    }
  });
  const [preview, setPreview] = useState<CenterInvitePreview | null>(null);
  const [addrEdit, setAddrEdit] = useState<{ memberId: string; value: string } | null>(null);
  const [selectedBase, setSelectedBase] = useState("");

  useEffect(() => {
    if (initialInviteUrl) {
      setInviteUrl(initialInviteUrl);
      setPreview(null);
    }
    const onCenterInvite = (e: Event) => {
      const url = (e as CustomEvent).detail?.url;
      if (typeof url === "string" && url.includes("#center-invite=")) {
        try { sessionStorage.removeItem("memobaton.pending_center_invite"); } catch {}
        setInviteUrl(url);
        setPreview(null);
      }
    };
    window.addEventListener("memobaton:center-invite", onCenterInvite);
    return () => window.removeEventListener("memobaton:center-invite", onCenterInvite);
  }, [initialInviteUrl]);

  if (!owner) return null;
  const data = status.data;
  const reachable = data?.reachable_addresses ?? [];
  const baseUrl = reachable.includes(selectedBase) ? selectedBase : reachable[0] || "";
  const members = data?.members ?? [];
  const visibleMembers = members.filter((m) => m.status !== "removed");

  return (
    <section className="box settings" aria-label={ui("记忆中心组网", "Center Group")}>
      <h2>
        <Icon name="globe" size={19} />
        {ui("记忆中心组网", "Center Group")}
      </h2>
      <small>
        {ui(
          "已入组中心会自动双向增量同步项目、记忆、待办、纠正与规则配置。原音与附件默认保留在原设备（按需回听或手动归档）。",
          "Joined centers automatically merge and incrementally sync projects, memories, todos, corrections, and shared rules. Raw recordings stay on their original device by default.",
        )}
      </small>
      {data?.joined && (
        <small>
          {data.pending_sync_count
            ? ui(`待同步变更：${data.pending_sync_count} 条`, `${data.pending_sync_count} pending changes`)
            : ui("当前与在线成员保持同步", "In sync with online members")}
          {data.remote_media_count
            ? ui(` · 已关联 ${data.remote_media_count} 条远端录音引用（按需回听）`, ` · ${data.remote_media_count} remote recording refs`)
            : ""}
        </small>
      )}
      {data?.detached_backup_copy && (
        <small role="alert" className="warn-text">
          {ui(
            "检测到从备份恢复的副本，已停止沿用原成员身份。如需重新入组，请作为新中心加入。",
            "Detached backup copy detected. Previous member identity is disabled; re-join as a new center if needed.",
          )}
        </small>
      )}
      {status.error && (
        <small role="alert" className="warn-text">{status.error}</small>
      )}

      {visibleMembers.length > 0 && (
        <div className="device-list">
          {visibleMembers.map((m) => {
            const isActive = m.status === "active";
            const isRevoked = m.status === "auth_revoked";
            const isOnline = isActive && m.consecutive_failures === 0 && Boolean(m.last_exchange_at);
            const label = isRevoked
              ? ui("权限已失效", "Access revoked")
              : isOnline
                ? ui("已连接", "Connected")
                : ui("离线", "Offline");
            const tone = isRevoked ? "is-off" : isOnline ? "is-active" : "is-warn";
            return (
              <details key={m.member_id} className="device-row">
                <summary className="device-row-info" style={{ cursor: "pointer" }}>
                  <div>
                    <b>{m.display_name || m.instance_id.slice(0, 8)}</b>{" "}
                    <span className={`tag status-badge ${tone}`}>{label}</span>
                  </div>
                  <small>
                    {m.last_exchange_at
                      ? ui(`最近连接：${formatLocalTime(m.last_exchange_at)}`, `Last seen: ${formatLocalTime(m.last_exchange_at)}`)
                      : ui("尚未完成首次交换", "Waiting for first exchange")}
                    {m.capture_status?.capturing
                      ? ui(" · 采集中", " · Capturing")
                      : m.capture_status?.paused_intake
                        ? ui(" · 已暂停接收", " · Intake paused")
                        : m.capture_status?.capture_host_connected === false
                          ? ui(" · 无本机采集宿主", " · No capture host")
                          : ""}
                    {m.capture_status?.pending_upload
                      ? ui(` · 待上传 ${m.capture_status.pending_upload}`, ` · ${m.capture_status.pending_upload} queued`)
                      : ""}
                    {m.capture_status?.pending_asr
                      ? ui(` · 待转写 ${m.capture_status.pending_asr}`, ` · ${m.capture_status.pending_asr} ASR`)
                      : ""}
                    {m.last_error ? ` · ${m.last_error}` : ""}
                  </small>
                </summary>
                <div style={{ marginTop: 8, display: "grid", gap: 6 }}>
                  <small>{ui("当前地址：", "Active address: ")}{m.active_address || ui("无", "None")}</small>
                  <small>{ui("对端状态序号：", "Remote state seq: ")}{m.remote_state_seq} · {ui("已确认本机序号：", "Acked local seq: ")}{m.acked_state_seq}</small>
                  <div className="row" style={{ margin: 0 }}>
                    {isActive && (
                      <button
                        type="button"
                        disabled={action.busy}
                        onClick={() => action.run(async () => {
                          await s.client.syncCenterNow();
                          status.reload();
                          return ui("已触发一次状态交换", "Exchange requested");
                        })}
                      >
                        {ui("立即重试", "Retry now")}
                      </button>
                    )}
                    {isActive && (
                      <button
                        type="button"
                        disabled={action.busy}
                        onClick={() => setAddrEdit({ memberId: m.member_id, value: m.active_address || "" })}
                      >
                        {ui("补充入口地址", "Update address")}
                      </button>
                    )}
                    {isOnline && (
                      <>
                        <button
                          type="button"
                          disabled={action.busy}
                          onClick={() => action.run(async () => {
                            await s.client.sendRemoteCaptureControl(m.member_id, "start");
                            status.reload();
                            return ui("已发送开始录音指令", "Start recording sent");
                          })}
                        >
                          {ui("开始录音", "Start mic")}
                        </button>
                        <button
                          type="button"
                          disabled={action.busy}
                          onClick={() => action.run(async () => {
                            await s.client.sendRemoteCaptureControl(m.member_id, "pause");
                            status.reload();
                            return ui("已发送暂停录音指令", "Pause recording sent");
                          })}
                        >
                          {ui("暂停录音", "Pause mic")}
                        </button>
                        <button
                          type="button"
                          disabled={action.busy}
                          onClick={() => action.run(async () => {
                            await s.client.sendRemoteCaptureControl(m.member_id, "stop");
                            status.reload();
                            return ui("已发送停止录音指令", "Stop recording sent");
                          })}
                        >
                          {ui("停止录音", "Stop mic")}
                        </button>
                      </>
                    )}
                    <button
                      type="button"
                      disabled={action.busy}
                      onClick={() => {
                        if (confirm(ui("移出该成员并停止后续交换？对方本机已有数据不会被清空。", "Remove this center from the group? Its local data will remain."))) {
                          action.run(async () => {
                            await s.client.removeCenterMember(m.member_id);
                            status.reload();
                            return ui("已移出组网", "Removed from group");
                          });
                        }
                      }}
                    >
                      {ui("移出组网", "Remove")}
                    </button>
                  </div>
                  {addrEdit?.memberId === m.member_id && (
                    <div className="row" style={{ margin: 0 }}>
                      <input
                        className="mono-input"
                        placeholder="http://192.168.1.x:8766"
                        value={addrEdit.value}
                        onChange={(e) => setAddrEdit({ memberId: m.member_id, value: e.target.value })}
                      />
                      <button
                        type="button"
                        className="primary"
                        disabled={action.busy || !addrEdit.value.trim()}
                        onClick={() => action.run(async () => {
                          await s.client.updateCenterMemberAddresses(m.member_id, [addrEdit.value.trim()]);
                          setAddrEdit(null);
                          status.reload();
                          return ui("已更新入口并尝试重连", "Address updated and reconnecting");
                        })}
                      >
                        {ui("保存并重连", "Save & reconnect")}
                      </button>
                    </div>
                  )}
                </div>
              </details>
            );
          })}
        </div>
      )}

      {!reachable.length && data?.desktop_host_managed && !data.lan_access_enabled && (
        <div className="llm-card" style={{ marginBottom: 8 }}>
          <small>
            {ui(
              "这台电脑当前仅限本机访问。如需用手机扫码加入，请先允许局域网连接（不会开启公网）。",
              "This computer currently listens on loopback only. Allow LAN access so another device can join (no public exposure).",
            )}
          </small>
          <button
            type="button"
            disabled={action.busy}
            onClick={() => action.run(async () => {
              await s.client.setDesktopLanAccess(true);
              status.reload();
              return ui("正在开启局域网连接，请稍候刷新", "Enabling LAN access…");
            })}
          >
            {ui("允许这台设备通过局域网连接", "Allow LAN connections")}
          </button>
        </div>
      )}

      <div className="row" style={{ marginTop: 8 }}>
        {reachable.length > 1 && (
          <select value={baseUrl} onChange={(e) => setSelectedBase(e.target.value)}>
            {reachable.map((u) => <option key={u} value={u}>{u}</option>)}
          </select>
        )}
        <button
          type="button"
          className="primary"
          disabled={action.busy || !baseUrl}
          onClick={() => action.run(async () => {
            const created = await s.client.createCenterInvite({
              base_url: baseUrl,
              display_name: data?.local_display_name || "MemoBaton",
            });
            setIssued(created);
            status.reload();
            return ui("已生成一次性组网邀请（10 分钟内有效）", "One-time center invite created (10 min)");
          })}
        >
          {ui("添加记忆中心", "Add center")}
        </button>
      </div>

      {issued && (
        <div className="qr-card">
          <CenterQr value={issued.url} />
          <div className="qr-meta">
            <b>{ui("一次性组网邀请", "One-time center invite")}</b>
            <small>{ui("仅显示一次，请用另一台设备扫码或复制粘贴。", "Shown once. Scan or paste on the other center.")}</small>
            <pre style={{ margin: 0, padding: "8px 10px", fontSize: 12 }}>{issued.url}</pre>
            <div className="row" style={{ margin: 0 }}>
              <button
                type="button"
                onClick={async () => {
                  try { await navigator.clipboard.writeText(issued.url); } catch {}
                }}
              >
                {ui("复制邀请链接", "Copy invite")}
              </button>
              <button type="button" onClick={() => setIssued(null)}>
                {ui("隐藏", "Hide")}
              </button>
            </div>
          </div>
        </div>
      )}

      <details className="details-box" open={Boolean(inviteUrl)} style={{ marginTop: 10 }}>
        <summary>{ui("加入已有组网", "Join existing group")}</summary>
        <fieldset disabled={action.busy} style={{ display: "grid", gap: 8, marginTop: 8 }}>
          <input
            className="mono-input"
            placeholder={ui("粘贴 #center-invite= 邀请链接", "Paste #center-invite= link")}
            value={inviteUrl}
            onChange={(e) => {
              setInviteUrl(e.target.value);
              setPreview(null);
            }}
          />
          <button
            type="button"
            disabled={!inviteUrl.trim()}
            onClick={() => action.run(async () => {
              if (!parseCenterInviteLink(inviteUrl)) {
                throw Error(ui("组网邀请链接格式无效", "Invalid center invite link"));
              }
              const p = await s.client.previewCenterInvite(inviteUrl.trim());
              setPreview(p);
              return ui("已验证对方身份（未消耗邀请）", "Peer identity verified (invite unused)");
            })}
          >
            {ui("核对邀请", "Verify invite")}
          </button>
          {preview && (
            <div className="llm-card" style={{ marginBottom: 0 }}>
              <b>{preview.display_name || ui("对方记忆中心", "Remote center")}</b>
              <small>{ui("地址：", "Address: ")}{preview.base_url}</small>
              <small>{ui("实例：", "Instance: ")}{preview.issuer_instance_id}</small>
              <small>
                {ui(
                  "加入后，两台设备将自动合并并同步记忆、项目、待办和共享设置。录音等原始文件默认保留在原设备。",
                  "After joining, both devices will automatically merge and sync memories, projects, todos, and shared settings. Raw recordings stay on their original device by default.",
                )}
              </small>
              <button
                type="button"
                className="primary"
                onClick={() => action.run(async () => {
                  await s.client.joinCenterGroup({
                    url: inviteUrl.trim(),
                    display_name: data?.local_display_name || "MemoBaton",
                  });
                  setPreview(null);
                  setInviteUrl("");
                  status.reload();
                  return ui("已加入组网并开始同步", "Joined center group and started syncing");
                })}
              >
                {ui("加入并同步", "Join & sync")}
              </button>
            </div>
          )}
        </fieldset>
      </details>

      {data?.joined && (
        <details className="details-box" style={{ marginTop: 10 }}>
          <summary>{ui("高级与同步设置", "Advanced sync & recording settings")}</summary>
          <div style={{ display: "grid", gap: 8, marginTop: 8 }}>
            <label style={{ display: "grid", gap: 4 }}>
              <small>{ui("语音识别执行设备（仅在入组时生效）", "Speech recognition device")}</small>
              <select
                disabled={action.busy}
                value={
                  asrDelegate.data?.asr_delegate?.asr_disabled
                    ? "__disabled__"
                    : asrDelegate.data?.asr_delegate?.target_member_id || "__local__"
                }
                onChange={(e) => {
                  const val = e.target.value;
                  const fallback = Boolean(asrDelegate.data?.asr_delegate?.fallback_local);
                  void action.run(async () => {
                    if (val === "__disabled__") {
                      await s.client.updateAsrDelegate({ target_member_id: null, fallback_local: false, asr_disabled: true });
                    } else if (val === "__local__") {
                      await s.client.updateAsrDelegate({ target_member_id: null, fallback_local: fallback, asr_disabled: false });
                    } else {
                      await s.client.updateAsrDelegate({ target_member_id: val, fallback_local: fallback, asr_disabled: false });
                    }
                    asrDelegate.reload();
                    return ui("已更新语音识别执行设备", "Updated ASR execution device");
                  });
                }}
              >
                <option value="__local__">{ui("本机识别", "This device")}</option>
                <option value="__disabled__">{ui("关闭本机转写", "Disable local transcription")}</option>
                {visibleMembers.filter((m) => m.status === "active").map((m) => (
                  <option key={m.member_id} value={m.member_id}>
                    {m.display_name || m.instance_id.slice(0, 8)}
                  </option>
                ))}
              </select>
            </label>
            {Boolean(asrDelegate.data?.asr_delegate?.target_member_id) && !asrDelegate.data?.asr_delegate?.asr_disabled && (
              <label style={{ display: "flex", gap: 8, alignItems: "center" }}>
                <input
                  type="checkbox"
                  checked={Boolean(asrDelegate.data?.asr_delegate?.fallback_local)}
                  disabled={action.busy}
                  onChange={(e) => {
                    const target = asrDelegate.data?.asr_delegate?.target_member_id || null;
                    void action.run(async () => {
                      await s.client.updateAsrDelegate({
                        target_member_id: target,
                        fallback_local: e.target.checked,
                        asr_disabled: false,
                      });
                      asrDelegate.reload();
                      return e.target.checked
                        ? ui("指定设备离线时将回退本机识别", "Will fall back to local ASR when offline")
                        : ui("指定设备离线时将等待上线后再转写", "Will wait for target device when offline");
                    });
                  }}
                />
                <small>{ui("指定识别设备离线时回退本机识别", "Fall back to local ASR if target device is offline")}</small>
              </label>
            )}
            <label style={{ display: "flex", gap: 8, alignItems: "center" }}>
              <input
                type="checkbox"
                checked={Boolean(data.share_llm_credentials)}
                disabled={action.busy}
                onChange={(e) => action.run(async () => {
                  await s.client.updateCenterSyncSettings({ share_llm_credentials: e.target.checked });
                  status.reload();
                  return e.target.checked
                    ? ui("已允许通过加密成员通道共享非本机模型密钥", "Enabled encrypted LLM credential sharing")
                    : ui("已停止共享模型密钥", "Stopped sharing LLM credentials");
                })}
              />
              <small>{ui("通过加密成员通道共享非本机模型密钥（默认关闭，不写入同步日志或备份）", "Share non-loopback LLM API key over encrypted channel (off by default)")}</small>
            </label>
            <label style={{ display: "flex", gap: 8, alignItems: "center" }}>
              <input
                type="checkbox"
                checked={Boolean(data.allow_remote_capture_control)}
                disabled={action.busy}
                onChange={(e) => action.run(async () => {
                  await s.client.updateCaptureControlPolicy(e.target.checked);
                  status.reload();
                  return e.target.checked
                    ? ui("已允许组内本人远程控制本机录音", "Remote capture control enabled")
                    : ui("已关闭远程控制本机录音", "Remote capture control disabled");
                })}
              />
              <small>{ui("允许组内本人远程启动/暂停/停止本机录音（默认关闭）", "Allow remote start/pause/stop of this device's mic (off by default)")}</small>
            </label>
            {Boolean(data.config_backups?.length) && (
              <div className="row" style={{ margin: 0 }}>
                <button
                  type="button"
                  disabled={action.busy}
                  onClick={() => action.run(async () => {
                    const res = await s.client.restoreCenterConfigBackup();
                    status.reload();
                    if (res.restored.includes("llm.config")) {
                      return ui(
                        "已恢复本机模型配置，已停止共享模型凭据。其他记忆继续同步。",
                        "Restored local model config and stopped sharing model credentials. Other memories continue syncing.",
                      );
                    }
                    return ui(`已恢复旧配置：${res.restored.join(", ")}`, `Restored: ${res.restored.join(", ")}`);
                  })}
                >
                  {ui("恢复合并前旧配置", "Restore pre-merge config")}
                </button>
              </div>
            )}
          </div>
        </details>
      )}
      {action.message && <output aria-live="polite">{action.message}</output>}
    </section>
  );
}
