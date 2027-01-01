# Memophin ESP32-S3 录音固件

> 仅适用于本板型和文中接收端。固件验证不代表 [Rust 后端](../../rust/README.md)已完成设备联调。

本仓库只提供源码和移植参考。旧版镜像是按原应用名称、配置和协议编译的，不能作为记忆豚的固件发布。未在此仓库构建、验证或提供可刷写镜像。设备开发请另行核对板型、分区和授权。

[小智许可](LICENSE.xiaozhi) · [声纹采集协议](../../docs/esp32-voice-capture-protocol.md)

<a id="agent"></a>

### 模块移植参考

以下是基于 2.0.5 的方盒实现节选，需合入匹配板型源码。补丁来自不同开发阶段，不能按文件名顺序直接套用到官方源码。

| 上游位置 | Memophin 参考与适配要点 |
|---|---|
| `main/boards/common/board.h`、`main/application.cc` | 给 Board 增加默认返回 false 的 `virtual bool StartRecorder()`。初始化显示后，在启动对话音频链前调用 `if (board.StartRecorder()) return;`。保留首次热点配网及保存 OTA 配置的流程，避免两个任务同时读麦克风。 |
| `main/boards/<板型>/` | 参考[板级入口](reference/xingzhi-cube-1.54tft-wifi.cc)的 `StartRecorder`、按键和状态回调及[接口](reference/memophin_recorder.h)。使用目标板的 AudioCodec、屏幕和按键映射。字库及构建改动见[状态补丁](listening-and-backend.patch)。 |
| 录音与存储 | [录音模块](reference/memophin_recorder.cc)的 `Capture`、`Mount`、`Recover`、`Trim` 负责 VAD、分段和缓存。替换方盒专用 SPI 引脚，核实采样通道、PSRAM、文件系统及电源策略。参考 [SD 恢复](sd-recovery.patch)和[缓存恢复](cache-recovery.patch)。 |
| 配网与上传 | 参考 `LoadDestination`、`RefreshClock`、`RefreshCacheLimit`、`Send`、`Upload`。保留设备标识与令牌。固件从 NVS 的 websocket 地址推导 HTTP(S) 上传地址，无需建立对话连接。普通录音收到 204 后再清除，重试保留原 ID 和时间。声纹单独上传。 |

## 离线缓存无法自动补传

屏幕上的分、秒表示缓存音频的累计时长。保持设备供电，确认设备能访问 Memophin 的 `/xiaozhi/recording/time/`。同一计时会话录制的片段在成功校时后可以自动补传。若缓存接近上限，可按 BOOT 静音，暂停新增录音。

曾在离线录音后重启时，可以在电脑上使用本目录的 `recover_clock.py` 恢复旧固件的缓存。先备份整张 SD 卡，在备份副本上运行：

```text
python recover_clock.py LOCKREC
```

工具按计时会话列出首尾文件、待校时数量和累计时长。同一会话已有带时间的片段时，运行 `python recover_clock.py LOCKREC --output corrected`。若显示 `start time needed`，需要知道该会话中某个片段的实际开始时间。例如以下命令中的文件名、日期、时间和时区都必须替换为真实值：

```text
python recover_clock.py LOCKREC --clip R0000001.PCM --start 2026-12-07T12:00:00+08:00 --output corrected
```

输出目录必须是新目录。工具只生成已校时片段的副本，保留录音内容与上传 ID。核对结果后，在设备关机时将这些 PCM 文件按原名复制回原卡的 LOCKREC 目录，保留其他文件，再装卡开机联网。缺少时间依据的批次可以留在备份中，待确认后再恢复。
