# MemoBaton 桌面 Web

使用 React、TypeScript 和 `@memobaton/shared`。生产构建默认访问同源 Memo Core `/api`，静态文件位于 `frontend/web/dist`。不写入 Python 服务目录。未提供默认开发代理。

桌面 Web 与[移动界面](../mobile)分别构建，共用[客户端 SDK](../shared)。缩小桌面页面的视口只能验证桌面页面的适配。移动端运行环境见 [Android 宿主说明](../../android/README.md)。

## 录音与时间线

声音设置列出授权来源，全局和单台暂停分别恢复。时间线与语音页按参与设备筛选整章，原音标签按设备显示可读证据。摘要、原文与播放分别鉴权。见[录音指南](../../docs/RECORDING.zh-CN.md)和[远程切页](../../docs/remote-snapshots.md)。需要批注移动页面时使用[独立工具](../../tools/mobile-review/README.md)。

## 连接和授权边界

`dist` 是独立静态产物。开发端口选择来自显式 Vite 配置，不能据此认定正式服务已托管 Web、已完成跨设备配对或已签发 Agent 访问权。本机宿主的 `pair-local` 输出含敏感凭据，不粘贴到 Agent 对话、URL 或日志。

授权时核对四类权限和来源。`project:read` 覆盖允许来源的全部项目与非项目 Agent 对话。切换项目只会切换当前上下文。签发后使用 `get_my_permissions` 核对实际权限。

## 本机运行

在本目录执行以下命令。端口必须对应自己启动的隔离 Memo Core 实例，每次登录只向选定实例提供该实例的凭据。

```sh
npm ci
MEMOBATON_WEB_PORTS=19441,19442 npm run dev
```

访问 [本机 Web](http://127.0.0.1:19431/)。开发代理只允许显式指定的回环端口，拒绝 8765。访问令牌、接入点草稿、外发确认和检测结果只留在当前连接内。切换后端后重新核对实例并登录。已应用的模型配置由 Memo Core 持久化。

Agent 的配置预览调用后端模板接口，签发和撤销令牌使用独立管理接口。最近连接和持久化记录来自当前服务进程。跨域检测不携带凭据，浏览器拦截时显示无法确认。地址检测无法证明远端 Agent 已连接。仅将后端公布的无凭据 HTTPS 地址用于远程配置。

## 验证

```sh
npm run typecheck
npm test
npm run build
(cd ../../rust && cargo build -p memobaton-server)
npm run test:integration
```

集成测试默认使用 macOS 的 Google Chrome，也可通过 `CHROME_BIN` 指定本机 Chrome。测试使用三个临时 Memo Core 数据目录、独立端口及临时身份。外部模型授权和远程探测使用拦截，回环模型配置另走真实 Memo Core 接口，不调用外部模型或远程实例。测试结束后关闭进程并清理本次创建的临时目录。
