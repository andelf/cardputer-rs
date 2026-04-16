# Cardputer-Adv Device List

基于 `/Users/mono/Elec/boards/m5stack-cardputer-adv.md` 整理。

## Core

| Device | Model | Bus / Interface | Pins | Notes |
| --- | --- | --- | --- | --- |
| SoC | ESP32-S3FN8 | MCU | - | 双核 Xtensa LX7，最高 240MHz，8MB Flash |
| Core module | Stamp-S3A | Module | - | 主控核心模块 |

## Display

| Device | Model | Bus / Interface | Pins | Notes |
| --- | --- | --- | --- | --- |
| LCD panel | ST7789V2 | SPI-like 4-wire | `GPIO35` DAT, `GPIO36` SCK, `GPIO37` CS, `GPIO34` RS, `GPIO33` RST, `GPIO38` BL | 1.14 inch, `240x135` |

## Input

| Device | Model | Bus / Interface | Pins | Notes |
| --- | --- | --- | --- | --- |
| Keyboard controller | TCA8418RTWR | I2C + INT | `GPIO8` SDA, `GPIO9` SCL, `GPIO11` INT | 56-key keyboard, 4x14 |
| IMU | BMI270 | I2C | `GPIO8` SDA, `GPIO9` SCL | 6-axis sensor |

## Audio

| Device | Model | Bus / Interface | Pins | Notes |
| --- | --- | --- | --- | --- |
| Audio codec | ES8311 | I2C + I2S | I2C: `GPIO8` SDA, `GPIO9` SCL; I2S: `GPIO41` SCLK, `GPIO43` LRCK, `GPIO42` DSDIN, `GPIO46` ASDOUT | 编解码器 |
| Speaker amp | NS4150B | Analog from codec | board internal | 8 ohm / 1W speaker |
| Microphone | MEMS mic | into codec | board internal | 板载麦克风 |
| Headphone jack | 3.5mm jack | analog out | board internal | 插入后板载扬声器禁用 |

## Storage

| Device | Model | Bus / Interface | Pins | Notes |
| --- | --- | --- | --- | --- |
| microSD slot | unknown | SPI | `GPIO12` CS, `GPIO14` MOSI, `GPIO39` MISO, `GPIO40` CLK | 本地资源和日志存储 |

## Misc

| Device | Model | Bus / Interface | Pins | Notes |
| --- | --- | --- | --- | --- |
| User LED | not confirmed | - | - | 当前资料没有明确给出独立用户 LED |
| LCD backlight | panel backlight | GPIO output | `GPIO38` | 当前最适合作为首个“点灯”目标 |
| IR transmitter | unknown | GPIO / RMT candidate | `GPIO44` TX | 红外发射 |
| Battery ADC | unknown | ADC | `GPIO10` | 电池电压检测 |

## External Connectors

| Connector | Interface | Pins | Notes |
| --- | --- | --- | --- |
| HY2.0-4P Grove | power + GPIO | `5V`, `GND`, `G2`, `G1` | 外接 Grove 模块 |
| EXT 2.54-14P | SPI / I2C / UART / control | SPI: `GPIO40/14/39/5`, I2C: `GPIO8/9`, UART: `GPIO13/15`, plus `RESET/INT/BUSY/5VIN/5VOUT/GND` | 扩展主接口 |

## Shared Buses

### I2C bus on `GPIO8/GPIO9`

- `TCA8418RTWR` keyboard controller
- `BMI270` IMU
- `ES8311` audio codec

这个总线是板内共享总线。后续扩展 I2C 外设前，先确认设备地址和上拉条件。

## Driver Bring-up Order

1. LCD `ST7789V2`
2. I2C bus scan on `GPIO8/GPIO9`
3. Keyboard controller `TCA8418RTWR`
4. IMU `BMI270`
5. Battery ADC on `GPIO10`
6. microSD SPI
7. IR TX
8. Audio codec `ES8311` and I2S path
