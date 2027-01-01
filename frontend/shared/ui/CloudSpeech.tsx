import { ApiError } from "@memobaton/shared";
import { useEffect, useRef, useState } from "react";
import { ui } from "../../shared/src/ui.ts";
import { Modal } from "./Modal";
import type { Session } from "./session";
import "./speech.css";

type CloudParameters = NonNullable<Session["cloudSpeech"]>;
const defaults = { baseUrl: "", model: "whisper-1", apiKey: "" };

export function validCloudUrl(value: string) {
  try {
    const url = new URL(value);
    return ["https:", "http:"].includes(url.protocol) && !!url.hostname && !url.username && !url.password && !/[?#]/.test(value);
  } catch {
    return false;
  }
}

export function CloudSettings({ s }: { s: Session }) {
  const [draft, edit] = useState<CloudParameters>();
  const title = ui("配置云端语音识别", "Configure cloud transcription");
  if (!s.canListTokens || !s.canPlaySpeech) return null;
  return (
    <>
      <button className="line" onClick={() => edit(s.cloudSpeech ?? defaults)}>
        {title}
        <small>{s.cloudSpeech ? ui("本次会话已配置", "Configured for session") : ui("未配置", "Not configured")}</small>
      </button>
      {draft && (
        <Modal title={title} close={() => edit(undefined)}>
          <p>{ui("仅在当前中心会话中保存。不会自动上传录音。请在录音详情中确认外发。", "Saved for this hub session only. To send audio, confirm in recording details.")}</p>
          <form autoComplete="off" className="cloudSpeech" onSubmit={e => {
            e.preventDefault();
            s.cloudSpeech = {
              baseUrl: draft.baseUrl.trim(),
              model: draft.model.trim() || defaults.model,
              apiKey: draft.apiKey.trim(),
            };
            edit(undefined);
          }}>
            <CloudFields s={s} value={draft} change={edit} />
            <div className="row">
              <button type="submit" className="primary" disabled={!validCloudUrl(draft.baseUrl)}>{ui("保存", "Save")}</button>
              <button type="button" onClick={() => {
                s.cloudSpeech = undefined;
                edit(undefined);
              }}>{ui("清除配置", "Clear settings")}</button>
            </div>
          </form>
        </Modal>
      )}
    </>
  );
}

export function CloudFields({ s, value, change }: {
  s: Session;
  value: CloudParameters;
  change: (next: CloudParameters) => void;
}) {
  const [models, setModels] = useState<string[]>();
  const [result, setResult] = useState("");
  const [busy, setBusy] = useState<"list" | "test">();
  const current = useRef<AbortController | null>(null);
  useEffect(() => () => current.current?.abort(), [s]);
  const valid = validCloudUrl(value.baseUrl);

  function update(next: CloudParameters) {
    current.current?.abort();
    setBusy(undefined);
    setResult("");
    if (next.baseUrl !== value.baseUrl || next.apiKey !== value.apiKey) setModels(undefined);
    change(next);
  }

  async function request(action: "list" | "test") {
    if (!valid || busy) return;
    const draft = { base_url: value.baseUrl.trim(), api_key: value.apiKey.trim() || undefined, cloud_consent: true as const };
    const controller = new AbortController();
    current.current = controller;
    const { signal } = controller;
    setBusy(action);
    if (action === "list") setModels(undefined);
    else setResult("");
    try {
      if (action === "list") {
        const { models } = await s.client.listCloudSpeechModels(draft, signal);
        if (!signal.aborted) setModels(models);
      } else {
        const model = value.model.trim() || defaults.model;
        const { text } = await s.client.testCloudSpeech({ ...draft, model }, signal);
        if (!signal.aborted) setResult(text?.trim()
          ? ui("实际识别：", "Transcript: ") + text.trim()
          : ui("没有识别到文字。", "No speech recognized."));
      }
    } catch (error) {
      if (signal.aborted) return;
      if (action === "list") setModels([]);
      else if (error instanceof ApiError && error.code === "cloud_timeout")
        setResult(ui("识别超时，请重试。", "Test timed out. Try again."));
      else if (error instanceof ApiError && error.code === "empty_transcript")
        setResult(ui("没有识别到文字。", "No speech recognized."));
      else setResult(ui("识别失败，请检查地址、密钥和模型 ID。", "Test failed. Check the URL, key and model ID."));
    } finally {
      if (!signal.aborted) setBusy(undefined);
    }
  }

  return (
    <div className="cloudSpeech" data-mobile={s.mobile}>
      <label>{ui("云端 API 地址", "Cloud API URL")}
        <input type="url" placeholder="https://api.openai.com/v1" value={value.baseUrl}
          onChange={e => update({ ...value, baseUrl: e.target.value, apiKey: "" })} />
      </label>
      {value.baseUrl && !valid && (
        <small role="alert">{ui("请填写不含凭据、查询或片段的 HTTP(S) 地址。", "Use an HTTP(S) URL without credentials, query or fragment.")}</small>
      )}
      <div className="cloudPair">
        <label>{ui("API 密钥（可选）", "API key (optional)")}
          <input type="password" autoComplete="off" value={value.apiKey}
            onChange={e => update({ ...value, apiKey: e.target.value })} />
        </label>
        <button type="button" disabled={!valid || !!busy} onClick={() => request("list")}>
          {busy === "list" ? ui("获取中…", "Loading…") : ui("获取模型", "Get models")}
        </button>
      </div>
      <small>{ui("获取列表会向此地址发送密钥，不发送音频。", "Listing sends your key to this URL without audio.")}</small>
      {models && (models.length ? (
        <select aria-label={ui("可用模型", "Available models")} value={models.includes(value.model) ? value.model : ""}
          onChange={e => update({ ...value, model: e.target.value })}>
          <option value="" disabled>{ui("选择模型（未验证语音能力）", "Select a model (speech support unverified)")}</option>
          {models.map(id => <option key={id} value={id}>{id}</option>)}
        </select>
      ) : <small role="status">{ui("未获取到列表，可手填 ID 测试。", "No list available. Enter an ID to test.")}</small>)}
      <label>{ui("模型名称 / ID（可手填）", "Model ID (editable)")}
        <input placeholder={ui("模型名称，默认 whisper-1", "Default: whisper-1")} value={value.model}
          onChange={e => update({ ...value, model: e.target.value })} />
      </label>
      <div className="cloudPair cloudTrial">
        <div>
          <b>{ui("预期：", "Expected: ")}One, two, three.</b>
          <small>{ui("仅发送内置合成样音，不发送你的录音。可能计费。", "Only the built-in synthetic sample is sent. Your recordings stay private. Charges may apply.")}</small>
        </div>
        <button type="button" disabled={!valid || !!busy} onClick={() => request("test")}>
          {busy === "test" ? ui("识别中…", "Testing…") : ui("测试识别", "Test speech")}
        </button>
        {result && <div role="status">{result}</div>}
      </div>
    </div>
  );
}
