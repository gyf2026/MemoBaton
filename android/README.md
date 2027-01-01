# MemoBaton Android · `rustOnly` 宿主

App 内置[移动界面](../frontend/mobile)与正式[桌面 Web UI](../frontend/web)，通过[共享 SDK](../frontend/shared)访问本机 Memo Core 服务或配置的远程后端。设备权限、录音、离线队列与生命周期由 Android 宿主处理。本机回环地址不能供其他设备直接使用。目标切换不等于数据库同步。

## 区分界面和后端

WebView 加载包内移动界面。选择远程后端时，设备权限与录音仍由当前手机处理。本机 Memo Core 服务通过 `--web-dir` 和 `--mobile-dir` 分别提供桌面 Web 和 `/mobile/`，默认仅监听手机回环地址。

[移动端桥接入口](../frontend/mobile/src/bridge/nativeBridge.ts) 在没有原生注入时使用浏览器同源连接。WebView 仅加载包内资源，通过异步代理访问所选实例。录音、声纹采集和本机服务由宿主提供。

## 从其他设备连接本机

选择本机中心后，进入「更多 → 网络管理」。外部访问默认关闭，切换到远程中心或宿主服务重建后需要重新开启。开关监听或更改组网域名会短暂重启本机 Memo Core 服务。

- 仅在可信 Wi-Fi 下开启局域网。现有 Rust 单监听器会绑定所有 IPv4 网卡的 8766 端口（隔离包为 18766），HTTP 流量为明文。宿主只展示经过本机实例校验的 Wi-Fi 私有地址，检测到私有地址变化会关闭该入口。离开可信网络前请主动关闭。
- 私网和 Funnel 使用内置 tsnet。选择私网后按提示登录，只有明确确认公网访问才会启动 Funnel。设备获取 HTTPS 证书且本机 Memo Core 接受该域名后才显示地址。本机运行中的地址与手动保存的地址可以并存。
- 在「更多 → 网络管理 → 其他公网 HTTPS」中填写已指向当前中心的反向代理或其他隧道地址，无需登录 Tailscale。保存只公布地址，不会创建隧道或验证公网可达性。填错时，点该地址旁的「移除」并确认，再填写正确地址。直接进入时保存后留在本页，从接入或设备页跳转时，中心回读匹配后返回原页。接入 Agent 仍需核对地址与权限并手动授权。
- 在另一台设备上使用显示的地址访问桌面页或 `/mobile/`，通过配对授权后验证实际业务读写。宿主的本机检查无法验证路由器隔离、私网策略或公网可达性。

## 运行与包内容

[构建配置](app/build.gradle)的 `rustOnly` 模式包含：
- `assets/mobile`：移动前端构建产物（`frontend/mobile/dist`）
- `assets/web`：正式桌面 Web 构建产物（`frontend/web/dist`），启动 Memo Core 服务时解压至 `filesDir/memobaton-rust-core/web`（带版本与 SHA-256 标记）并通过 `--web-dir` 传递给 `libmemobaton_rust_server.so`
- `lib/arm64-v8a/libmemobaton_rust_server.so`：ARM64 Memo Core 服务端（零 glibc / `libgcc` / `libstdc++` 依赖）
- Sherpa、ONNX Runtime 与组网依赖

`rustOnly` 排除可选的 `assets/models` 权重，且**不含任何 Chaquopy / Python 运行时**。APK 中存在原生库并不证明已加载模型、已获麦克风权限或已成功转写。

## 配对与深链

- 本地宿主通过 `pair-local` 准备本机身份，`loopback_url` 与对外 `advertised_urls` 严格分离，未配对时受保护接口 fail-closed 拒绝访问。
- 支持 `memobaton://pair` `ACTION_VIEW` 深链（`singleTop`，兼容旧版 `memophin://pair`）：校验 scheme / host / origin，拒绝向非当前活跃后端发送凭据，并在日志中自动脱敏 `#pair=`、`pair=`、`token=`、`code=`、`secret=` 与 `lk_*`。
- 换目标后积压片段仍须核对原实例及身份，不能改投新目标。

## 隔离包网络诊断

只有可调试的 isolated 变体在服务 dump 带 `tsnet` 参数时输出 `tsnet_startup`。在已授权测试机可用 `adb shell dumpsys activity service org.memobaton.android.isolated/org.memobaton.android.MemoBatonHostService tsnet` 查看最近一次启动信号。未加载运行库可返回 null。读取不启动 Go 或隧道，不能据此证明外网可达。正式包无此诊断入口。

## 构建和单测

先看[从源码构建](../docs/BUILD.zh-CN.md)。使用 SDK Platform 36 和仓库内 tsnet AAR。

需要 JDK 17 或 21、Android SDK/NDK（默认查找 `27.2.12479018`）、Rust `aarch64-linux-android` 工具链以及前端构建依赖。构建脚本 [build_android_apk.sh](scripts/build_android_apk.sh) 会自动构建 `frontend/mobile` 与 `frontend/web`（可传 `--skip-frontend` 跳过），交叉编译并校验 ELF，最后验证 APK 内容（含 `assets/mobile/index.html`、`assets/web/index.html`、`lib/arm64-v8a/libmemobaton_rust_server.so`，且 `rustOnly` 下零 `chaquopy`/`libpython`）。

```sh
# 从仓库根目录执行
bash android/scripts/build_android_apk.sh --flavor rustOnly --build-type debug
# 可选：--flavor <rustOnly> --build-type <debug|isolated|release> --skip-frontend --skip-rust

# 与正式包并装，使用独立数据和端口
bash android/scripts/build_android_apk.sh --build-type isolated

# JVM 单元测试
cd android
./gradlew :app:testDebugUnitTest :app:testIsolatedUnitTest
```

产物输出为 `android/app/build/outputs/memobaton-rustOnly-debug.apk`（或 `memobaton-rustOnly-release.apk`，Release 签名需在外部使用 `apksigner` 或通过 CI 签名密钥完成）。

隔离测试包 `android/app/build/outputs/memobaton-rustOnly-isolated.apk` 适用于 Android 8.0 及以上的 ARM64 设备。包名为 `org.memobaton.android.isolated`，显示为「续记测试」，本机服务使用端口 `18766`，配对深链使用 `memobaton-isolated://pair`。请只连接测试中心。多次安装同一测试包会沿用该测试包的数据。

## 离线队列

[录音队列](app/src/main/java/org/memobaton/android/RecordingQueue.java)按时长滚动，12 小时为上限，实际可保留时长受可用空间影响。后端验证见 [Memo Core 工作区](../rust/README.md)。


[后台补传](app/src/main/java/org/memobaton/android/RecordingRetryJob.java)逐个解析队列原目标，即使当前切回本机，也按已保存的目标、实例和凭据指纹发送。远端不用手动点重试。多目标共用每轮 8 片及 20 秒软预算，已确认进展且仍有可传内容时申请至少 5 秒后续批。网络错误、408、429 和 5xx 请求系统按 30 秒起的指数退避重调。拒绝授权、原凭据丢失或替换时保留待核对，避免忙重试。系统拒绝注册任务时不打断录音收尾，不能保证立即再唤醒。

手动暂停或结束将尾片或空标记交给原目标，重放沿用同一标识。中心后续识别和整理见[录音指南](../docs/RECORDING.zh-CN.md)。录音中的声音状态由各面板共享读取。切页和同一会话恢复沿用[连接授权](../docs/remote-snapshots.md)。

## 录入声纹

独立声纹录制使用 16 kHz 单声道 PCM16，限 3 至 120 秒。未提交样本仅存在宿主内存中，关闭录入界面或切换中心会清除样本。试听和提交由用户主动发起。提交前核对目标、实例及录音凭据，使用独立的 `/api/recordings/voice-sample`，重复提交沿用相同录制 ID。收到待确认编号后，仍需在中心确认。
