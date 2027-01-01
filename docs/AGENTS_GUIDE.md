# Connect two assistants

[Documentation](README.md) · [接入助手](#接入助手) · [Install a hub](GETTING_STARTED.md)

Start with a running hub. A second assistant is optional for the handoff example. Each connection has its own identity. Keep the owner token for managing the hub.

## Grant access

**OAuth with dynamic registration** · Enter the hub’s HTTPS MCP URL in the client, for example `https://hub.example.org/mcp`. Review permissions in your browser and approve. You can skip the manual setup below. To let the assistant read transcript text, select **Include transcript text** on that same screen. This permission is off by default and independent of activity summaries. It enables `get_transcripts` and `search_transcript` for permitted sources and keeps audio private. Reconnect to change permissions for the same client.

**Manual setup** · Use these steps for clients that need a generated configuration.

1. Sign in to the hub. If access is off, open **Manage agents → Allow agent access** (「Agent 管理 → 允许 Agent 接入」). Select **Connect agent** (「接入 Agent」).
2. Choose a client or protocol and an endpoint reachable from the client. `http://127.0.0.1:8766/mcp` works only when the client runs on the hub computer or can reach that local port.
3. Give each connection a distinct name. Review the categories and permitted sources. Choose **Authorize and generate** (「授权并生成配置」), then apply the configuration in that client. A preview alone does not connect the client.
4. Ask each assistant to call `get_my_permissions` and tell you its identity, permitted tools and source restrictions. Compare them with the grant. For a first one-way handoff, assistant A needs `project:write` and assistant B needs `project:read`. To report a result back and have A read it, give each both permissions if appropriate.

| Category | What the grant covers |
|---|---|
| `project` | Project and non-project assistant conversations across allowed sources. A project ID is a context selector. |
| `commitments` | Tasks and commitments. Grant read/write separately if assistants need to update a task. |
| `activity` | Activity summaries. Transcript text requires an additional `transcript:read` grant. Original audio is reserved for owners and personal management devices. |
| `profile` | Profile facts, including information contributed by different sources. |

Before granting project read access, consider all conversations visible within the source filters. Use a separate hub for work requiring a hard data boundary. For a read-only assistant, leave writing and historical imports disabled.

## Cloud agents and voice context

For a compatible Muse or Dots client, choose the remote MCP option and an HTTPS endpoint reachable from the cloud client. Connect each agent separately to the same hub. To share a task, grant the first agent task write access and the second task read access, including the relevant source. Ask the first to save a task, then ask the second to retrieve it. Verify each result in the hub.

For meeting context, pair the recording device to that hub, enable transcription and summarization, and confirm that a summary exists. Allow activity read access for that source. Grant profile read access separately for personal preferences. The default project collaboration preset excludes both categories.

## Try a real handoff

Choose a current decision that you are comfortable sharing. Here is an example you can adapt.

**In assistant A**

> For Field Notes, export Markdown instead of PDF. Keep photos on this device. Save this request and your public reply in MemoBaton. Tell me whether it was saved.

Look for a successful `report` receipt with `ok=true` and a `material_id`. The receipt confirms that the hub received the turn. It does not mark any task complete.

**In a fresh session with assistant B**

> Resume Field Notes from MemoBaton. What format did I choose, what must remain local, and what is still unverified? Check the original words if needed. Do not change any files yet.

The assistant should identify the project, call `get_handoff` with its ID and report Markdown and local photos. When a project matches ambiguously, clarify the match first. For incomplete samples, retrieve only the missing evidence through `get_evidence` or `recall`. Prior conversations do not authorize new actions.

## Client templates

The bundled template generator outputs configuration without reading a live token. The names below are MemoBaton’s template IDs. Client versions and supported transports vary. Use **one** matching command with the server executable on your path.

```sh
memobaton-server connect --url http://127.0.0.1:8766/mcp --client codex --transport http
memobaton-server connect --url http://127.0.0.1:8766/mcp --client claude_code --transport http
memobaton-server connect --url http://127.0.0.1:8766/mcp --client claude_desktop --transport stdio
memobaton-server connect --url http://127.0.0.1:8766/mcp --client cursor --transport http
memobaton-server connect --url http://127.0.0.1:8766/mcp --client kiro --transport http
memobaton-server connect --url http://127.0.0.1:8766/mcp --client windsurf --transport http
memobaton-server connect --url http://127.0.0.1:8766/mcp --client openclaw --transport http
memobaton-server connect --url http://127.0.0.1:8766/mcp --client skill_http --transport http
```

- **Streamable HTTP** · Use the hub’s `/mcp` endpoint. Configure the agent credential in the client’s private settings. Keep it out of shared project files.
- **stdio bridge** · The client starts `memobaton-server stdio --url http://127.0.0.1:8766/mcp` locally. Supply `MEMOBATON_TOKEN` to that process. If the hub runs in Docker, the client still needs a local executable for stdio.
- **HTTP Skill** · For clients with authenticated HTTP POST, use the [HTTP Skill](../skills/memobaton-http/SKILL.md) and its `/api/skill/` routes. For MCP clients, see the [MCP Skill](../skills/memobaton/SKILL.md).
- **Remote OAuth** · A compatible cloud client needs a reachable HTTPS hub. Dynamic registration requires an explicitly advertised non-loopback HTTPS origin without a path. Preserve the original Host at the proxy, including its port. Forward `/mcp`, `/.well-known/*`, `/oauth/*` and `/api/*`, and serve Web assets and `/oauth-consent` on that same origin. Begin consent in the client. Reauthorize after a hub restart. [Registration, manual fallback and consent](RUST_API_CONTRACT.md#mcp-oauth-clients)

## Troubleshooting

| Symptom | Check |
|---|---|
| No tools | Verify agent access, selected protocol, endpoint and whether the client loaded its configuration. |
| `401` | Verify the selected hub and active credential. Reconnect OAuth clients after restart. |
| `403` | Refresh `get_my_permissions` and check categories, sources and `allowed_tools`. Have the owner review the grant. |
| No matching turn | Verify the receipt, hub, project ID, source and any incomplete history flag. |

---

## 接入助手

[安装与部署](GETTING_STARTED.md#安装与部署) · [隐私与授权](README.md#隐私与授权)

**支持 OAuth 动态注册时**，在客户端填入中心的 HTTPS MCP 地址，例如 `https://hub.example.org/mcp`，在浏览器确认权限即可。可跳过下方手动配置。需要逐字转写时，在同一页勾选「包含转写文字」。此项默认关闭，可独立于活动摘要授权。开启后助手可用 `get_transcripts` 和 `search_transcript` 读取获准来源的转写，原音仍保密。重新连接时可直接调整权限。

**需要手动配置时**，按以下步骤接入。

1. 在中心登录。若入口关闭，到「Agent 管理」开启「允许 Agent 接入」，点击「接入 Agent」。
2. 选择客户端和接入方式。助手运行在中心所在电脑上时，可使用 `http://127.0.0.1:8766/mcp`。另一台设备需使用它能访问的地址。
3. 每位助手使用独立名称和凭据。检查允许来源和类目，点击「授权并生成配置」，按提示在客户端应用。预览成功后仍需真实连接。主人令牌只留给自己管理中心。
4. 让每位助手调用 `get_my_permissions`，核对身份、来源和可用工具。单向接续时，A 需要 `project:write`，B 需要 `project:read`。若 B 还要回写结果、A 还要回读，再按需分别补上写入和读取权。

项目读取权覆盖允许来源的所有项目和非项目助手对话。项目 ID 用来选择上下文。待办、活动和画像分别授权。转写原文还需要 `transcript:read`，原始录音只供主人和本人的管理设备读取。需要严格隔离时使用不同中心。

### 云端 Agent 与现实语音

以支持远程 MCP 的 Muse、Dots 客户端为例，选择「非本地」和对方能访问的 HTTPS 地址，分别接入同一个中心。给 Muse 待办写入权，给 Dots 待办读取权，确认来源范围覆盖 Muse。让 Muse 保存一条待办，再让 Dots 查询这条待办，在中心核对结果。

要让助手结合会议内容，把录音设备配对到该中心，配置转写和整理，确认会议摘要已生成。为助手开启对应来源的「现实活动」读取权。个人偏好则需要「记忆画像」读取权。默认的「项目协作」预设不包含这两类权限。

### 第一次接续

在你愿意分享的真实任务中试用。可以参考下面的表达。

**对助手 A 说**

> Field Notes 的导出格式从 PDF 改为 Markdown，照片只留在本机。请把这条要求和你的公开回复保存到 MemoBaton，告诉我是否保存成功。

核对 `report` 的 `ok=true` 和 `material_id`。回执只证明已收到内容，待办状态仍需单独更新。

**在助手 B 的新会话中说**

> 从 MemoBaton 接手 Field Notes。我要哪种导出格式？什么内容必须留在本机？还有什么没验证？必要时查原话，先别改文件。

B 应选中匹配的项目并调用 `get_handoff`，说明 Markdown 和照片留在本机两个条件。项目有歧义时先澄清。历史采样不完整时，只针对缺口使用 `get_evidence` 或 `recall`。历史记录不代表新的执行授权。

### 按客户端选择

上方[接入模板](#client-templates)提供 Codex、Claude Code、Claude Desktop、Cursor、Kiro、Windsurf、OpenClaw 和 HTTP Skill 的示例。`connect` 只生成配置模板。客户端版本和协议支持可能不同。

- **HTTP MCP** 使用 `/mcp`，将助手凭据保存在客户端私人配置中。
- **stdio** 由客户端在本机启动桥接程序，通过 `MEMOBATON_TOKEN` 提供凭据。即使中心在 Docker 内，客户端本机仍需可执行程序。
- **HTTP Skill** 适用于支持带令牌的 HTTP POST 的客户端。见 [HTTP Skill](../skills/memobaton-http/SKILL.md)。
- **远程 OAuth** 从客户端发起授权。动态注册需要显式公布、可达且不带路径的 HTTPS 根地址，并在同源部署网页、实际接口和授权页。服务重启后重新授权。见 [OAuth 接入](RUST_API_CONTRACT.md#mcp-oauth-clients)。

遇 `401` 先检查中心与凭据。遇 `403` 重新读取权限，核对类目、来源和允许工具。没有工具时先检查接入总开关、协议、服务地址以及客户端是否加载配置。
