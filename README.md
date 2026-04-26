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
- IMU：
  - `BMI270` 初始化
  - 加速度、陀螺仪、温度读取
  - 原始值显示和基础姿态可视化
  - `Kalman` 滤波示例
- 电池：
  - `GPIO10 / ADC1` 电池电压读取
  - 与官方一致的百分比换算
  - framebuffer 版无闪动 UI
- 蓝牙：
  - `BLE HID` 键盘广播和连接
  - 板载键盘到标准 8-byte HID report 转发
  - 基础连接状态 UI
- 录音：
  - 波形监视
  - 录到 RAM 再保存 WAV
  - 按键开始/结束录音
  - 双缓冲持续写入单个 WAV
  - RAM 一体化录音回放
  - SD 一体化录音、浏览、回放
- 播放：
  - 连续正弦波播放
  - WAV 文件解析和基本播放链路
  - 音量调节
  - 录音文件回放链路

当前 Wi‑Fi 状态：

- 屏幕链路已经稳定
- 新增 `display_wifi_demo`，先完成 STA 配置和连接状态展示
- 当前示例先做连接 bring-up，后续再接入网络协议和业务流

完整外设进度见 [docs/peripherals-progress.md](/docs/peripherals-progress.md)。

## Board references

本机资料路径：

- 板级文档：`<local-board-docs>/m5stack-cardputer-adv.md`
- 官方 Arduino 参考：`<local-reference>/M5Cardputer`
- 官方 factory firmware：`<local-reference>/M5Cardputer-UserDemo`
- 其他本机参考见 [AGENTS.md](/AGENTS.md)

常用引脚：

- LCD: `GPIO33/34/35/36/37/38`
- I2C shared bus: `GPIO8/9`
- Keyboard interrupt: `GPIO11`
- Audio I2S: `GPIO41/43/42/46`
- Battery ADC: `GPIO10`
- microSD CS: `GPIO12`
- IR TX: `GPIO44`

## Official LoRa + GPS Cap

`Cardputer-Adv` 官方支持 `Cap LoRa-1262 / Cap LoRa868` 扩展模块，SKU `U201`。

官方确认的扩展芯片：

- LoRa: `SX1262`
- GPS / GNSS: `ATGM336H-6N @ AT6668`

官方确认的主通信接口：

- LoRa: `SPI`
- GPS: `UART`, 默认 `115200 8N1`
- GPS data: `NMEA 0183 v4.1`

按官方 `Cardputer-Adv` 映射，扩展接口占用如下：

- LoRa reset: `GPIO3`
- LoRa irq: `GPIO4`
- LoRa nss / cs: `GPIO5`
- LoRa busy: `GPIO6`
- LoRa SPI SCK: `GPIO40`
- LoRa SPI MOSI: `GPIO14`
- LoRa SPI MISO: `GPIO39`
- GPS UART TX from board: `GPIO13`
- GPS UART RX to board: `GPIO15`

与当前仓库的关系：

- `GPS` 适合先做 bring-up，因为它是独立 `UART` 路径
- `LoRa` 需要额外处理共享 `SPI` 总线
- 当前仓库里 `SD` 已经占用 `SPI2 + GPIO40/14/39`，后续要把这一层收敛成共享 `SPI bus + 多从设备`
- `SD` 使用 `CS = GPIO12`
- `LoRa` 使用 `NSS = GPIO5`
- 所以后续正确的软件模型是：一条共享 `SPI` 总线，同时挂 `SD` 和 `SX1262`
- `SX1262 NSS` 是低有效；只使用 `SD` 时也要显式把 `GPIO5` 拉高，避免 LoRa 扩展板干扰 SD 初始化。详见 `docs/pitfalls/sd-lora-shared-spi-nss.md`

当前仓库还没有暴露的扩展引脚：

- `GPIO3`
- `GPIO4`
- `GPIO5`
- `GPIO6`
- `GPIO13`
- `GPIO15`

推荐接入顺序：

1. 先在 `src/board.rs` 里暴露 `GPIO13/15/3/4/5/6`
2. 先写 `gps_nmea_demo`，验证 `UART` 路径和 GNSS 数据输出
3. 再重构 `SPI2` 为共享总线模型
4. 最后接 `SX1262` 的 LoRa bring-up demo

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

传感器与电源：

- `imu_demo`
- `imu_demo_kalman`
- `battery_demo`

蓝牙：

- `ble_keyboard_demo`

录音与播放：

- `audio_record_demo`
- `audio_record_wav`
- `audio_record_wav_key`
- `audio_record_wav_stream`
- `audio_record_play_ram`
- `audio_record_stream_play_sd`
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
espflash flash --chip esp32s3 --baud 1500000 --before default-reset --after hard-reset --port /dev/tty.usbmodemXXXX target/xtensa-esp32s3-none-elf/debug/audio_record_wav
```

串口监视：

```bash
espflash monitor --chip esp32s3 --port /dev/cu.usbmodemXXXX --monitor-baud 115200 --log-format serial --non-interactive
```

Cardputer 走的是 ESP32-S3 原生 USB `USB JTAG/serial debug unit`。本机验证稳定的烧录参数是 `--before default-reset --after hard-reset --baud 1500000`；端口名因机器而异，执行 `ls /dev/tty.usbmodem*` 后把示例里的 `/dev/tty.usbmodemXXXX` 替换为实际端口。

默认 `cargo run` 只负责编译 + 烧录。串口监视单独执行，这样可以避开板子重启后 USB 重新枚举带来的 monitor 失败。

如果烧录时报串口占用，先结束已有监视会话，再重新执行 `espflash flash`。

如果板子当前固件把 USB 口搞挂了，或者自动 reset 没能进下载模式，按 M5 官方流程手动进 bootloader：

1. 关掉 Cardputer 侧边电源开关。
2. 按住顶侧 `G0`。
3. 接上 USB 或重新上电。
4. 松开 `G0` 后重新执行烧录命令。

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

- 当前仓库的板载核心外设已经覆盖：显示、键盘、SD、音频、IMU、电池 ADC、BLE 键盘首个例子。
- 仍然缺少的板载方向主要是 `IR TX`，以及更完整的 `Bluetooth` 配对、bonding、UART 等后续例子。
- 当前最值得继续沉淀的是共享 bring-up / session API，把 `src/bin/*` 进一步收成 thin frontend。
