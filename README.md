# cardputer-rs

`M5Stack Cardputer-Adv` 的 Rust-only 初始化工程，目标芯片是 `ESP32-S3FN8`，框架使用 `esp-hal + embassy`。

当前工程包含：

- `esp-hal 1.0` 基础初始化
- `esp-rtos` 提供的 `embassy` 运行时入口
- `espflash` runner
- `esp-backtrace` panic/backtrace 支持
- `esp-println` 日志输出

开发板资料来自 `/Users/mono/Elec/boards/m5stack-cardputer-adv.md`。

已知后续常用引脚：

- LCD: `GPIO33/34/35/36/37/38`
- I2C shared bus: `GPIO8/9`
- Keyboard interrupt: `GPIO11`
- IR TX: `GPIO44`
- microSD CS: `GPIO12`

常用命令：

```bash
cargo build
cargo run
```
