import { ui } from "../../shared/src/ui.ts";
import { useState } from "react";
import type { RenderedClientConfig } from "@memobaton/shared";
import { onboardingPrompt } from "./domain";
import { CopyButton } from "./AccessControls";

export const skillId = "skill_http";

export function IssuedSetup({ issued, preview, generic, display, guidance }: {
  guidance: string;
  issued: { name: string; token: string };
  preview: RenderedClientConfig;
  generic: boolean;
  display: string;
}) {
  const [include, setInclude] = useState(false);
  const [visible, reveal] = useState(false);
  const [error, fail] = useState(false);
  const isSkill = preview.client === skillId;
  const url = isSkill ? preview.api_base_url : preview.mcp_url;
  const stdio = preview.transport === "stdio";
  // Build from protocol fields only. Do not serialize templates, deep links or session credentials.
  const prompt = (token?: string) => onboardingPrompt({ name: issued.name, clientLabel: display, isSkill, stdio, url, token, guidance });
  const text = prompt(include ? issued.token : undefined);
  return (
    <>
      <div className="preview-box issuedSetup">
        <label className="check-item">
          <input type="checkbox" checked={include} onChange={e => {
            setInclude(e.target.checked);
            reveal(false);
            fail(false);
          }} />
          {ui("提示词包含本次 Agent 令牌", "Include this agent’s token in the prompt")}
        </label>
        <small className={include ? "warn-text" : ""}>
          {include
            ? ui("复制或分享将包含完整令牌，仅交给可信目标。", "Copying or sharing includes the full token. Only send it to a trusted destination.")
            : stdio ? ui("复制客户端配置，在密钥设置中填写 MEMOBATON_TOKEN，再重启客户端。", "Copy the configuration, set MEMOBATON_TOKEN in client secrets and restart.")
            : ui("请单独复制接入点和令牌，在客户端设置中填写地址与 Bearer 令牌，保存并启用。", "Copy the endpoint and token separately. Set the URL and Bearer token in the client, save and enable.")}
        </small>
        <div className="row">
          <CopyButton key={String(include)} text={text} label={ui("复制提示词", "Copy prompt")} />
          {typeof navigator.share === "function" && <button onClick={async () => {
            fail(false);
            try { await navigator.share({ text }); }
            catch (e) { if (!(e instanceof DOMException && e.name === "AbortError")) fail(true); }
          }}>{ui("分享提示词", "Share prompt")}</button>}
        </div>
        {error && <small role="alert">{ui("无法分享，请使用复制。", "Sharing unavailable. Use Copy.")}</small>}
        <details>
          <summary>{ui("预览提示词", "Preview prompt")}</summary>
          <pre>{include ? prompt("••••••••") : text}</pre>
        </details>
      </div>
      <div className="secret-box">
        <strong>{isSkill ? "HTTP Skill" : "MCP"} · {ui("接入点", "Endpoint")}</strong>
        <pre>{url}</pre>
        <CopyButton text={url} label={ui("复制接入点", "Copy endpoint")} />
        <p>{ui("令牌仅本次可见，请在关闭前安全保存。", "Save the token securely before closing. It is shown only once.")}</p>
        {visible && <pre>{issued.token}</pre>}
        <div className="row">
          <CopyButton text={issued.token} label={ui("复制令牌", "Copy token")} />
          <button onClick={() => reveal(!visible)}>{visible ? ui("隐藏令牌", "Hide token") : ui("显示令牌", "Show token")}</button>
        </div>
      </div>
      {!generic && <details>
        <summary>{ui("客户端配置", "Client configuration")}</summary>
        <ConfigPreview preview={preview} name={issued.name} isGeneric={false} configOnly />
      </details>}
    </>
  );
}

export function ConfigPreview({
  guidance,
  preview,
  name,
  isGeneric,
  configOnly,
}: {
  guidance?: string;
  configOnly?: boolean;
  preview: RenderedClientConfig;
  name: string;
  isGeneric: boolean;
}) {
  const isSkill = preview.client === skillId;
  const content = isGeneric ? preview.mcp_url : preview.content;
  const promptText = onboardingPrompt({
    guidance,
    name,
    clientLabel: isGeneric ? ui("MCP 客户端", "MCP client") : preview.label,
    isSkill,
    stdio: preview.transport === "stdio",
    url: isSkill ? preview.api_base_url : preview.mcp_url,
  });
  return (
    <div className="preview-box">
      <div className="split">
        <small>{ui("配置已生成", "Configuration ready")}</small>
        <CopyButton text={content} label={ui("复制配置", "Copy configuration")} />
      </div>
      {!isGeneric && <small>{preview.config_path}</small>}
      <pre>{content}</pre>

      {!configOnly && (
        <>
          <div className="split">
            <small>{ui("首次接入验证提示词（不含明文令牌）", "Verification prompt (no raw token)")}</small>
            <CopyButton text={promptText} label={ui("复制提示词", "Copy prompt")} />
          </div>
          <pre>{promptText}</pre>
        </>
      )}

      {!isGeneric && (
        <details className="details-box">
          <summary>{ui("更多命令行 / 环境变量 / 说明", "Commands, environment and help")}</summary>
          {preview.cli_command && (
            <div>
              <div className="split">
                <small>{ui("CLI 命令", "CLI command")}</small>
                <CopyButton text={preview.cli_command} />
              </div>
              <pre>{preview.cli_command}</pre>
            </div>
          )}
          {preview.stdio_config && (
            <div>
              <div className="split">
                <small>{ui("Stdio 配置", "Stdio configuration")}</small>
                <CopyButton text={preview.stdio_config} />
              </div>
              <pre>{preview.stdio_config}</pre>
            </div>
          )}
          {preview.env_setup_posix && (
            <div>
              <div className="split">
                <small>{ui("macOS / Linux 环境变量", "macOS / Linux environment")}</small>
                <CopyButton text={preview.env_setup_posix} />
              </div>
              <pre>{preview.env_setup_posix}</pre>
            </div>
          )}
          {preview.env_setup_powershell && (
            <div>
              <div className="split">
                <small>{ui("Windows PowerShell 环境变量", "Windows PowerShell environment")}</small>
                <CopyButton text={preview.env_setup_powershell} />
              </div>
              <pre>{preview.env_setup_powershell}</pre>
            </div>
          )}
          {preview.curl_snippet && (
            <div>
              <div className="split">
                <small>{ui("cURL 示例", "cURL example")}</small>
                <CopyButton text={preview.curl_snippet} />
              </div>
              <pre>{preview.curl_snippet}</pre>
            </div>
          )}
          {preview.notes?.length > 0 && (
            <ul className="notes-list">
              {preview.notes.map((n, i) => (
                <li key={i}>{n}</li>
              ))}
            </ul>
          )}
        </details>
      )}
    </div>
  );
}
