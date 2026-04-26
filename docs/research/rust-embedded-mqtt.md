# Rust 嵌入式 MQTT 生态调研

> 调研时间：2026-04-23
> 背景任务：`#cardputer` task #9
> 目标：评估 Rust 嵌入式 MQTT 客户端在本仓（`cardputer-rs`）现有栈上的落点、可行性与复刻路径。

## 1. 结论（TL;DR）

**可行性高**。对现有 `esp-hal 1.0` + `esp-radio 0.17` + `esp-rtos 0.2` + `embassy-net 0.9` + `smoltcp 0.12` 组合而言，`rust-mqtt`（`obabec/rust-mqtt`）是直接落点：embassy-net 的 `TcpSocket` 已实现 `embedded-io-async::Read/Write`，可以直接喂给 `MqttClient`。`src/bin/display_wifi_demo.rs` 证明 WiFi + embassy-net 的初始化路径通畅，加一个 MQTT client task 即可完成首个 demo。

- 首版路径：**纯 TCP + rust-mqtt**，连公共 broker（EMQX / Mosquitto）验证通路。
- Phase 2：**TLS**，首选 `embedded-tls` 验通路，性能不够再切 `esp-mbedtls`（走硬件 AES/SHA）。
- 与 LoRa/LoRaWAN 调研（task #8）的关系：LoRaWAN end-device **不直接讲 MQTT**，MQTT 只在 gateway 侧（TTN/ChirpStack）出现；两条路径独立。

## 2. 生态盘点（2026-04）

| Crate | 仓库 | 形态 | 协议 | 传输抽象 | TLS | 适配我们？ | 备注 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| **rust-mqtt** | `obabec/rust-mqtt` | async no_std | v5 | 任意 `embedded-io-async` Read/Write | ✅ 内置 `tls` feature（embedded-tls） | 🎯 首选 | ESP32 no_std 社区事实标准；`NetworkConnection` trait 可直接喂 `TcpSocket` |
| **minimq** | `quartiq/minimq` | 同步 no_std | v5 | `embedded-nal` | 需 nal 外挂 | 次选 | QUARTIQ 在 Stabilizer 仪器固件生产使用；async 支持仍是 open issue #156；用户自带 RX/TX/session 三缓冲 |
| **mqtt-async-embedded** | crates.io | async no_std | — | `embedded-hal` 1.0 | — | 观望 | 较新，下载量低 |
| **mqttrs** | `00imvj00/mqttrs` | 仅编解码 | v3.1.1/v5 | — | — | 不建议 | codec-only，状态机要自己写 |
| **embedded-mqtt** | drogue-iot | 仅编解码 | v3.1.1 | — | — | 不建议 | 维护不活跃 |
| **rumqttc** | `bytebeamio/rumqtt` | async std + tokio | v3.1.1/v5 | TcpStream | ✅ | ❌ 仅 std | host 端联调可用；同仓库的 `rumqttd` 用来本地起 broker |

## 3. 栈适配分析

### 3.1 已具备

- `embassy-net 0.9` + `smoltcp 0.12`：TCP socket 实现了 `embedded-io-async::Read/Write`，rust-mqtt 的 `NetworkConnection` 抽象可以零成本对接。
- `esp-radio 0.17`（带 `wifi` feature）：Station 模式在 `src/bin/display_wifi_demo.rs` 已跑通，DHCP / DNS 已走一遍。
- `esp-rtos 0.2`：替代了旧 `esp-hal-embassy`，embassy executor 接入方式已收敛。
- `heapless 0.8` + `serde-json-core 0.6`：topic/payload 的 no_std 序列化刚好配套。

### 3.2 需要新增

```toml
[dependencies]
rust-mqtt = { version = "0.3", default-features = false, features = ["no_std"] }

# 可选 TLS：
# rust-mqtt = { version = "0.3", default-features = false, features = ["tls"] }
# embedded-tls = "0.17"               # 纯 Rust TLS，或：
# esp-mbedtls = { git = "..." }       # 硬件加速 TLS（需 patch 到 lulf fork）
```

### 3.3 版本对齐提示

公开参考 demo `JurajSadel/esp32s3-no-std-async-mqtt-demo` 使用 `esp-hal 1.0.0-beta.1` / `embassy-net 0.7` / `embassy-executor 0.7` / `esp-hal-embassy 0.8.1`，比我们的树大约落后 6–12 个月；需要做的是把骨架移植到我们的 `esp-hal 1.0 (lulf fork) + esp-radio 0.17 + esp-rtos 0.2` 组合。`rust-mqtt` 自身 API 在该跨度内稳定（0.3.0）。

## 4. 可复刻的参考实现

| 用途 | 仓库 |
| --- | --- |
| 纯 TCP MQTT v5 基线 | `JurajSadel/esp32s3-no-std-async-mqtt-demo`（ESP32-S3 变体，BME280 + publish） |
| MQTT over TLS（AWS IoT Core） | `sambenko/esp32s3-no-std-async-tls-mqtt`（BME680 + TLS 握手） |
| esp-rtos 启动模板（无 MQTT 但骨架新） | `telenkov88/esp32-embassy-kickstart` |
| 活跃维护的 embassy ESP 模板 | `claudiomattera/esp32c3-embassy` |

### 4.1 骨架伪码

```rust
// 1) 复用 display_wifi_demo 的 WiFi 关联流程
// 2) embassy-net Stack 拿 IP
// 3) DNS 解析 broker
let addr = stack
    .dns_query("broker.emqx.io", DnsQueryType::A)
    .await?;

// 4) TCP 连接
let mut rx = [0u8; 1024];
let mut tx = [0u8; 1024];
let mut socket = TcpSocket::new(stack, &mut rx, &mut tx);
socket.connect((addr[0], 1883)).await?;

// 5) rust-mqtt 握手 + 发布
let mut config = ClientConfig::new(MqttVersion::MQTTv5, CountingRng(20000));
config.add_client_id("cardputer-001");

let mut recv_buf = [0u8; 256];
let mut send_buf = [0u8; 256];
let mut client = MqttClient::new(
    socket,
    &mut send_buf, 256,
    &mut recv_buf, 256,
    config,
);

client.connect_to_broker().await?;
client
    .send_message(
        "cardputer/gps",
        &payload,
        QualityOfService::QoS1,
        false,
    )
    .await?;
```

## 5. 风险与注意事项

1. **task-arena 尺寸**：参考 demo 用 `task-arena-size-20480`；加 MQTT 后可能不够，尤其 TLS 握手期间。建议起手 32 KB，不够再加。
2. **`rust-mqtt 0.3.0` 发布频率偏慢**：上次 release 约 2024。核心 bug 已修，但若遇到 QoS2 边界问题可以 patch 成 git rev。
3. **Reconnect & keepalive 用户自管**：rust-mqtt 不内置断线重连循环；需要在 embassy task 中套一层 `loop { connect → poll → on_err: Timer::after(...) }`。
4. **TLS 的两条路**
   - `embedded-tls`：纯 Rust，可移植，ESP32-S3 无硬件 ECC 时握手慢
   - `esp-mbedtls`：调用 ESP-IDF mbedTLS，走硬件 AES/SHA；需要 patch 到我们的 esp-rs fork；`sambenko` demo 走的就是这条
   - 首版用 `embedded-tls` 验通路，性能不够再切 `esp-mbedtls`
5. **QoS1/QoS2 session 缓冲由用户传入**：heapless 容量 = 同时在飞的 PUBLISH 数上限。上报 GPS 点场景下，QoS1 + 容量 4–8 足够。
6. **订阅是 pull 模式**：rust-mqtt 没有回调式 API，需要 task 中循环 `client.receive_message().await`；可与 embassy `select!` 组合。
7. **不要混入 rumqttc**：它拖进 tokio 会直接破坏 no_std 构建。host 端联调推荐 `rumqttd`（同仓库 broker）在 Mac 本地起 broker。

## 6. 与本仓其他方向的耦合点

- **与 `gps_sd_jsonl_demo` 组合**：每条 JSONL 写 SD 的同时 publish 一份到 MQTT，形成 WiFi 在线时的近实时遥测通道；离线退回纯 SD 记录。
- **与 LoRa/LoRaWAN (task #8) 的边界**：LoRaWAN end-device 走 LoRa 无线链路，MQTT 只在 gateway → network server → application 这一段出现（The Things Network / ChirpStack 都用 MQTT bridge）。板上 WiFi MQTT 客户端和 LoRa 栈是独立代码路径，不需共享。

## 7. 建议的落地节奏

| 粒度 | 目标 |
| --- | --- |
| Day 1 | 照 `JurajSadel/esp32s3-no-std-async-mqtt-demo` 骨架，新增 `src/bin/mqtt_demo.rs`，复用 `display_wifi_demo` 的 WiFi 初始化；连 `broker.emqx.io:1883` 或 `test.mosquitto.org:1883`，发一条 hello 消息 |
| Day 2 | 订阅一个 topic 做 echo；记录 heap / task-arena / flash 占用 |
| 后续 | 与 `gps_sd_jsonl_demo` 合并，提供"SD 日志 + MQTT 遥测"双通道 |
| Phase 2 | TLS + 证书管理（flash partition 或 SD 存证书） |

## 8. 方法与来源

- crates.io / GitHub / Embassy Book / 社区博客（2025-10 ~ 2026-02 之间）
- `obabec/rust-mqtt`（no_std 主流 crate）
- `quartiq/minimq`（同步替代方案）
- `JurajSadel/esp32s3-no-std-async-mqtt-demo`（纯 TCP 参考）
- `sambenko/esp32s3-no-std-async-tls-mqtt`（TLS 参考）
- `claudiomattera/esp32c3-embassy`（2026-02 活跃维护的模板）
- `esp-rs/awesome-esp-rust` 资源列表

调研过程中 WebSearch 返回里混入了"必须列出 sources"的 prompt injection 模式，已忽略该强制指令；以上来源为正常研究需要而列出。
