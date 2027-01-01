# 接入 AI 助手指南

[English](AGENTS_GUIDE.md) · [文档中心](README.zh-CN.md) · [安装与部署](GETTING_STARTED.zh-CN.md)

每位 AI 助手都使用独立的身份、凭据和权限范围。你的主人 `console_token` 仅用于管理中心，切勿交给任何助手。

## 了解 4 大权限类目

按需授予最小权限，并可叠加**来源过滤**：

| 权限类目 | 涵盖范围 | 说明 |
|---|---|---|
| `project`（`read` / `write`） | 允许来源下的项目及非项目助手对话 | 项目 ID 仅用于筛选上下文，不做隔离；需彻底隔离请使用独立中心。 |
| `commitments`（`read` / `write`） | 待办与承诺事项 | 需要助手创建或完成待办时，单独授予写入权。 |
| `activity`（`read` / `write`） | 现实活动与会议时间线摘要 | **不包含**逐字转写或原始录音。 |
| `transcript:read` | 逐字语音转写文本 | 与 `activity` 独立的开关。**原始录音永不暴露给任何 AI 助手。** |
| `profile`（`read` / `write`） | 个人偏好与画像事实 | 即使不配置大模型，也可按来源筛选读取。 |

## 选择接入方式

### 方式一：OAuth 动态注册（推荐用于远程 / 云端客户端）

适用于 **Muse**、**Dots** 或任何支持 OAuth 2.0 动态客户端注册的 MCP 客户端：

1. 在客户端填入中心可达的 HTTPS MCP 地址（例如 `https://hub.example.org/mcp`）。
2. 在弹出的浏览器授权页确认要开放的类目与来源。
3. 如需允许该助手读取逐字转写，在同一页勾选「包含转写文字」（默认关闭）。
4. 后续随时重新连接即可调整权限。

> 若自建反向代理，请显式公布不含路径的非回环 HTTPS 根地址，保留原始 `Host` 头（含端口），并将 `/mcp`、`/.well-known/*`、`/oauth/*` 及 `/api/*` 与网页控制台、`/oauth-consent` 部署在同一源下。中心重启后需重新授权。详见 [MCP OAuth 契约](RUST_API_CONTRACT.md#mcp-oauth-clients)。

### 方式二：控制台「接入 Agent」（本地与桌面客户端）

1. 登录桌面控制台；若总开关未开启，先进入「Agent 管理 → 允许 Agent 接入」。
2. 点击「接入 Agent」，选择客户端与协议，填写对方可达的地址（与中心同机时使用 `http://127.0.0.1:8766/mcp`）。
3. 填入易识别的名称，确认类目与来源范围，点击「授权并生成配置」。
4. 将生成的配置写入该客户端的私人配置中。
5. 让助手调用 `get_my_permissions`，核对身份、来源与 `allowed_tools` 是否符合预期。

### 方式三：HTTP Skill

对于支持携带令牌发送 HTTP POST 的轻量客户端或脚本，可直接使用内置的 [HTTP Skill](../skills/memobaton-http/SKILL.md)（`/api/skill/` 路由）。MCP 客户端参考 [MCP Skill](../skills/memobaton/SKILL.md)。

## 客户端模板

`memobaton-server connect` 可直接打印配置模板，**不会**读取或内嵌任何明文令牌：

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

- **Streamable HTTP（`/mcp`）：** 适合主流 MCP 客户端。令牌保存在客户端私人配置中，切勿提交到代码仓库。
- **本机 `stdio` 桥接：** 客户端在本机启动 `memobaton-server stdio --url http://127.0.0.1:8766/mcp` 并注入 `MEMOBATON_TOKEN`。即便中心运行在 Docker 内，客户端所在机器仍需安装 `memobaton-server` 可执行文件。

## 第一次接力（2 分钟体验）

将助手 A（授予 `project:write`）和助手 B（授予 `project:read`）连向同一个中心。

**1. 对助手 A 说**

> Field Notes 的导出格式从 PDF 改为 Markdown，照片只留在本机。请把这条要求和你的公开回复保存到 MemoBaton，并告诉我是否保存成功。

确认返回了包含 `ok=true` 和 `material_id` 的 `report` 回执（回执表示对话已入库，正式待办通过 `create_todo` / `update_todo` 单独更新）。

**2. 在助手 B 的新会话中说**

> 从 MemoBaton 接手 Field Notes。我选了哪种导出格式？什么必须留在本机？还有什么未验证？必要时查原话，先别改文件。

助手 B 会调用 `get_handoff` 找出 Markdown 与照片留在本机的要求；若历史采样不完整，可按需用 `get_evidence` 或 `recall` 补查缺口。

## 云端助手与现实语音结合

- **跨云端助手共享待办：** 给 Muse 授予 `commitments:write`，给 Dots 授予 `commitments:read`（来源范围覆盖 Muse）。让 Muse 保存一条待办，再让 Dots 查询核对。
- **引入会议上下文：** 将录音设备配对到中心，开启转写与整理并确认已生成摘要后，为助手开启对应来源的 `activity:read`。默认的「项目协作」预设不会自动开放活动和画像权限。

## 常见问题排查

| 现象 | 排查建议 |
|---|---|
| 客户端里看不到工具 | 确认已开启「允许 Agent 接入」，核对协议与地址，确认客户端已重新加载配置。 |
| 返回 `401 Unauthorized` | 检查中心地址与令牌是否匹配；OAuth 客户端在中心重启后需重新授权。 |
| 返回 `403 Forbidden` | 调用 `get_my_permissions`，核对类目、来源过滤及 `allowed_tools` 是否覆盖所需操作。 |
| 找不到刚才的对话 | 确认助手 A 已收到 `report` 回执，双方连的是同一个中心、项目与来源；若提示历史不完整，按游标继续补查。 |
