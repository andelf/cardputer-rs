# cardputer-rs

`M5Stack Cardputer-Adv` 的 Rust-only 初始化工程，目标芯片是 `ESP32-S3FN8`，框架使用 `esp-hal + embassy`。

## Project layout

- `src/lib.rs`: 库入口
- `src/board.rs`: 板级 bring-up 和引脚分组
- `src/display.rs`: 共享显示初始化
- `src/audio.rs`: `ES8311` 和 WAV 相关辅助
- `src/keyboard.rs`: `TCA8418` 键盘驱动
- `src/sdcard.rs`: `FAT32 / embedded-sdmmc` 支持
- `src/bin/*`: 各类可执行示例
- `docs/`: 踩坑、进度、backlog

## Current status

已验证能力：

- 显示：
  - 背光控制
  - 纯色轮播
  - 文字和图形绘制
- I2C：
  - 总线扫描
  - 板载设备地址确认
- 键盘：
  - `TCA8418` 初始化
  - 轮询按键事件
  - Cardputer 键位映射
- SD 卡：
  - `FAT32` 挂载
  - 根目录遍历
  - 创建、追加、删除文件
- 录音：
  - 波形监视
  - 录到 RAM 再保存 WAV
  - 按键开始/结束录音
  - 双缓冲持续写入单个 WAV
- 播放：
  - 连续正弦波播放
  - WAV 文件解析和基本播放链路

当前重点问题：

- WAV 语音播放可以出声，语速正常，失真严重
- 该问题已经记录在 [docs/backlog.md](/Users/mono/Elec/ESP/cardputer-rs/docs/backlog.md:1)
- 当前判断更偏向播放链路，而不是 WAV 容器格式

当前 Wi‑Fi 状态：

- 屏幕链路已经稳定
- 新增 `display_wifi_demo`，先完成 STA 配置和连接状态展示
- 当前示例先做连接 bring-up，后续再接入网络协议和业务流

完整外设进度见 [docs/peripherals-progress.md](/Users/mono/Elec/ESP/cardputer-rs/docs/peripherals-progress.md:1)。

## Board references

本机资料路径：

- 板级文档：`/Users/mono/Elec/boards/m5stack-cardputer-adv.md`
- 官方 Arduino 参考：`/tmp/M5Cardputer`
- 官方 factory firmware：`/tmp/M5Cardputer-UserDemo`
- 其他本机参考见 [AGENTS.md](/Users/mono/Elec/ESP/cardputer-rs/AGENTS.md:1)

常用引脚：

- LCD: `GPIO33/34/35/36/37/38`
- I2C shared bus: `GPIO8/9`
- Keyboard interrupt: `GPIO11`
- Audio I2S: `GPIO41/43/42/46`
- microSD CS: `GPIO12`
- IR TX: `GPIO44`

## Examples

显示与输入：

- `backlight_blink`
- `display_colors`
- `display_demo`
- `display_wifi_demo`
- `wifi_httpd_sd_demo`
- `wifi_terminal_demo`
- `wifi_telnet_demo`
- `i2c_scan`
- `keyboard_demo`

录音与播放：

- `audio_record_demo`
- `audio_record_wav`
- `audio_record_wav_key`
- `audio_record_wav_stream`
- `audio_play_tone`
- `audio_play_wav`
- `audio_inspect_wav`
- `audio_inspect_rec0052`

存储：

- `sdcard_demo`
- `sdcard_info`

## Build and flash

基础命令：

```bash
cargo build --bins
```

构建单个例子：

```bash
cargo build --bin audio_record_wav
```

带 Wi‑Fi 凭据构建屏幕 + Wi‑Fi 示例：

```bash
WIFI_SSID="your-ssid" WIFI_PASS="your-pass" cargo run --bin display_wifi_demo
```

Telnet server demo:

```bash
WIFI_SSID="your-ssid" WIFI_PASS="your-pass" cargo run --bin wifi_telnet_demo
```

HTTP server from SD card:

```bash
WIFI_SSID="your-ssid" WIFI_PASS="your-pass" cargo run --bin wifi_httpd_sd_demo
```

Terminal UI demo:

```bash
WIFI_SSID="your-ssid" WIFI_PASS="your-pass" cargo run --bin wifi_terminal_demo
```

直接烧录当前例子：

```bash
cargo run --bin audio_record_wav
```

显式用 `espflash` 烧录：

```bash
espflash flash --chip esp32s3 target/xtensa-esp32s3-none-elf/debug/audio_record_wav
```

串口监视：

```bash
espflash monitor --chip esp32s3 --port /dev/cu.usbmodem101 --monitor-baud 115200 --log-format serial --non-interactive
```

如果烧录时报串口占用，先结束已有监视会话，再重新执行 `espflash flash`。

## Development method

当前工程的开发约定：

- 先保硬件等价，再做结构重构
- 已验证可工作的底层链路保持不变
- 显示链路当前固定使用稳定实现：
  - `display-interface-spi::SPIInterface`
  - `embedded-hal-bus::spi::ExclusiveDevice`
  - `mipidsi08`
- 新例子优先放到 `src/bin/`
- 通用能力沉淀到库层，再逐步收口示例中的重复逻辑

开发时常用流程：

1. 先选一个单独示例做 bring-up。
2. 在板子上确认行为正常。
3. 再把重复逻辑提到库里。
4. 重构之后重新烧录确认行为一致。
5. 把踩坑记录写入 `docs/pitfalls` 或 `docs/backlog.md`。

## Notes

- 当前 `audio_play_wav` 和若干检查例子仍处于迭代阶段。
- 录音链路已经比播放链路更稳定。
- 当前工作区里还保留未提交的调试与检查例子，提交前需要再做一次整理。
