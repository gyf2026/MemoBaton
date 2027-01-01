# Mac 手机批注工具

脚本归档指定提交的 frontend 和 rust，未提交修改不会进入预览，工具自身取当前工作树。默认端口一次只运行一份，退出用 Ctrl+C。

清理后按[构建指引](../../docs/BUILD.zh-CN.md)先准备两个前端的依赖和 Rust 缓存。脚本复用工作树的 node_modules，缺目录才执行 npm ci --offline。锁文件不同请在匹配的独立工作树准备依赖。Rust 使用 build/review-cargo，临时 build/review.* 在脚本退出时清理。离线缺包会失败。默认端口的批注独立保存，勿把批注文件放进公开包。

在仓库根目录运行 `bash tools/mobile-review/start.sh HEAD`，也可把 HEAD 换成要查看的本地提交。脚本需要 macOS 的 sandbox-exec、Node.js、npm、Rust 和离线依赖缓存。它会在缺少依赖目录时执行离线安装，使用所选提交构建移动页面和 Memo Core，并启动临时中心。依赖锁发生变化时请先核对依赖版本。

用 Chrome 打开 <http://127.0.0.1:19439/>。在「浏览」中操作手机页面，切到「批注」后双击留言。点编号或「全部意见」修改或删除。布局或滚动位置变化可能影响标记定位。刷新前请先保存草稿。

「配置目录」展示临时中心的设置和只读快照。Android 宿主、录音队列和网络地址由浏览器模拟。预览仅供可信本机使用，勿输入真实凭据、配对链接或个人资料。

每次启动都会在系统临时目录创建独立的 Core 数据目录。批注明文保存在 `~/Library/Application Support/MemophinReview/notes.json`，跨版本保留。需要隔离验证时，可使用独立的移动资源副本和空闲端口运行 `node tools/mobile-review/server.mjs DIST FULL_COMMIT CORE_BINARY 19442`。非默认端口的批注保存在该副本的 `test-notes.json` 中，勿提交或随包分发。
