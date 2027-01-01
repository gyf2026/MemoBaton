# 从源码构建和部署

从仓库根目录开始。使用当前 HEAD 或公开版本标签，记录 `git rev-parse HEAD`、锁文件和目标架构。每个代码块使用新终端，测试时指定空的数据目录和空闲端口。

## 依赖与双前端

准备 Git、Node.js 24 与 npm、稳定 Rust 与 Cargo、平台编译器和链接器。Unix 示例用 Bash、tar、unzip、curl 和 shasum。使用默认 Cargo 输出目录，若自设 `CARGO_TARGET_DIR`，同步调整二进制路径和打包参数。两套 Cargo 工作区独立。首次获取依赖需要网络或可信镜像。

```sh
npm --prefix frontend/web ci
npm --prefix frontend/mobile ci
npm --prefix frontend/shared run typecheck
npm --prefix frontend/shared test
for app in web mobile; do
  npm --prefix frontend/$app run typecheck &&
  npm --prefix frontend/$app test &&
  npm --prefix frontend/$app run build || exit 1
  test -s frontend/$app/dist/index.html || exit 1
done
cargo fetch --locked --manifest-path rust/Cargo.toml
cargo fetch --locked --manifest-path rust/desktop/Cargo.toml
cargo build --locked --release --manifest-path rust/Cargo.toml --bin memobaton-server
```

共享 SDK 使用 Web 的 TypeScript，未单独提供 npm 锁文件。离线时事先在相同平台准备 npm 包、对应 Rust 工具链和目标、Cargo 索引与源码、Gradle 发行版和依赖、SDK、NDK、平台运行库。可用 `npm ci --offline`、`CARGO_NET_OFFLINE=true` 和直接调用 Gradle 时的 `--offline` 检查缓存。打包脚本还有独立下载步骤，这些选项不封锁全部网络。缺缓存时先补齐，勿用跳过构建参数掩盖缺失产物。

## 中心与部署

```sh
cd rust
./target/release/memobaton-server --data-dir ./dev-data pair-local --json
./target/release/memobaton-server --data-dir ./dev-data --port 8766 --require-token --web-dir ../frontend/web/dist --mobile-dir ../frontend/mobile/dist
```

首行配对仅用于新实例，私下保存凭据。Windows 使用同路径的 .exe。检查回环地址上的 `/`、`/mobile/`、两套 JS/CSS 与 `/api/instance`，再用测试身份验证授权读取。仅编译中心不会自动打包推理库或模型。Linux x64/arm64 可在仓库根运行 `bash rust/scripts/stage-linux-runtime.sh rust/target/release`，脚本需获取并核验运行库。安装与 Docker 命令见[快速开始](../README.zh-CN.md#快速开始)。Unix 安装包需 web-dist、mobile-dist 和对应平台运行库。Windows 服务安装脚本也要求 web-dist 和 mobile-dist。容器构建需要基础镜像、系统包和依赖源，先在同一卷初始化主人，默认 Compose 仅向宿主回环发布。

## macOS arm64

安装 Xcode 命令行工具、bzip2、ditto 和 codesign。先完成双前端。脚本编译中心与桌面宿主，缺库时下载 Sherpa ONNX v1.12.7。离线需在 `rust/desktop/target/vendor-sherpa-v1.12.7/` 预置可信的 `sherpa-onnx-v1.12.7-osx-universal2-shared-no-tts.tar.bz2` 或同名解压目录 lib 下的 `libsherpa-onnx-c-api.dylib` 与 `libonnxruntime.dylib`。清理 target 后须重新准备。

```sh
bash rust/desktop/scripts/package-macos.sh --zip --arch arm64 --version 0.1.0
cd rust/desktop/dist
codesign --verify --deep --strict MemoBaton.app
shasum -a 256 -c SHA256SUMS
unzip -t MemoBaton-macos-arm64.zip
```

默认临时签名，未公证。架构参数不能替代对应架构的编译环境。

## Windows x64

在 Windows 上准备 PowerShell、Visual Studio C++ Build Tools、Windows SDK、x64 MSVC Rust 与 tar。先构建两套前端。默认脚本下载校验 Sherpa 1.12.7，并从工具链复制 CRT。离线显式传入 `-RuntimeDir`，目录须含 x64 的 `sherpa-onnx-c-api.dll`、`onnxruntime.dll`、`onnxruntime_providers_shared.dll`、`msvcp140.dll`、`vcruntime140.dll`、`vcruntime140_1.dll`。仅有旧 ZIP 的摘要或空目录不够。

```powershell
./rust/desktop/scripts/package-windows.ps1 -Arch x64 -Version 0.1.0
$zip = "rust/desktop/dist/MemoBaton-windows-0.1.0-x64.zip"
if ((Get-FileHash $zip -Algorithm SHA256).Hash -ne ((Get-Content "$zip.sha256" -Raw).Trim() -split '\s+')[0]) { throw "ZIP digest mismatch" }
```

复用交叉构建时需要独立准备 PowerShell、目标工具链及链接器、同版两个 x64 EXE 和上述六库。将 `-SkipBuild -ServerBin ... -DesktopBin ... -RuntimeDir ...` 与真实路径传给脚本，仍需 web 和 mobile 的 dist。解压核对内部 SHA256SUMS.txt、两个程序、双前端与 DLL，再在 Windows 实机检查启动、托盘、凭据和录音。交叉打包不证明这些通过。以下示例要求已装 MinGW-w64、目标 Rust 标准库及可用的交叉 C/C++ 编译器，PowerShell 可执行文件为 pwsh，当前目录为仓库根，RUNTIME_DIR 指向预备好的六库。

```sh
rustup target add x86_64-pc-windows-gnu
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc
export CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc
export CXX_x86_64_pc_windows_gnu=x86_64-w64-mingw32-g++
export AR_x86_64_pc_windows_gnu=x86_64-w64-mingw32-ar
cargo build --manifest-path rust/Cargo.toml --release --locked --target x86_64-pc-windows-gnu --bin memobaton-server
cargo build --manifest-path rust/desktop/Cargo.toml --release --locked --target x86_64-pc-windows-gnu --bin memobaton-desktop
pwsh -File rust/desktop/scripts/package-windows.ps1 -SkipBuild -Arch x64 -Version 0.1.0 -RuntimeDir "${RUNTIME_DIR:?}" -ServerBin "$PWD/rust/target/x86_64-pc-windows-gnu/release/memobaton-server.exe" -DesktopBin "$PWD/rust/desktop/target/x86_64-pc-windows-gnu/release/memobaton-desktop.exe"
```

## Android ARM64

准备 JDK 17、Android SDK Platform 36、Build Tools、NDK 27.2.12479018，设置 JAVA_HOME、ANDROID_HOME 和 ANDROID_NDK_HOME。Gradle wrapper 和 tsnet AAR 已入库。Gradle 需要 内含 ONNX Runtime 的 Sherpa 1.12.40 AAR，见[校验配置](../android/app/build.gradle)。仅重建 tsnet 时另备 Go（版本见 [go.mod](../android/tsnet-bridge/go.mod)）、gomobile、gobind、Python 3 与模块缓存，运行 `bash android/scripts/build_tsnet_aar.sh`，脚本在临时目录校验模块、裁剪路径并检查原生库后替换 AAR。

```sh
rustup target add aarch64-linux-android
bash android/scripts/build_android_apk.sh --flavor rustOnly --build-type isolated
(cd android && ./gradlew :app:testDebugUnitTest :app:testIsolatedUnitTest)
apk=android/app/build/outputs/memobaton-rustOnly-isolated.apk
unzip -t "$apk"
python3 android/scripts/check_package.py android/app/libs/memophin-tsnet.aar "$apk"
shasum -a 256 "$apk"
apksigner verify --verbose "$apk"
zipalign -c -P 16 -v 4 "$apk"
```

把 Build Tools 加入 PATH。脚本重建双前端、交叉编译中心并核对 APK 内容。检查两个 HTML、arm64-v8a 下的中心和依赖库，另用 NDK llvm-readelf 检查每个 ELF 的 LOAD 段对齐。ZIP 对齐不能替代 ELF 检查。debug、release 替换构建类型与文件名，未签名 release 需另行签名后验签。隔离包安装与系统实际调度需另验。

## 留证

记录提交、工具链和各包摘要。解包后分别核对桌面和移动网页资源。若发行目录内提供 SHA256SUMS，可运行 `shasum -a 256 -c SHA256SUMS` 核对。见[版本记录](../CHANGELOG.md)和 [Mac 批注工具](../tools/mobile-review/README.md)。
