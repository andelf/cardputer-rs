# Rust Embedded MQTT Ecosystem Survey

> Research date: 2026-04-23
> Context: `#cardputer` task #9
> Goal: evaluate Rust embedded MQTT clients for the current `cardputer-rs` stack, including feasibility and an implementation path.

## 1. Recommendation

**Feasibility is high.** For the current `esp-hal 1.0` + `esp-radio 0.17` + `esp-rtos 0.2` + `embassy-net 0.9` + `smoltcp 0.12` stack, `rust-mqtt` (`obabec/rust-mqtt`) is the most direct fit. `embassy-net`'s `TcpSocket` implements `embedded-io-async::Read/Write`, so it can be passed to `MqttClient` directly. `src/bin/display_wifi_demo.rs` already proves that Wi-Fi + embassy-net initialization works; the first MQTT demo only needs an MQTT client task on top.

- First version: **plain TCP + rust-mqtt**, connecting to a public broker such as EMQX or Mosquitto.
- Phase 2: **TLS**, starting with `embedded-tls`; switch to `esp-mbedtls` if performance requires hardware AES/SHA.
- Relationship to the LoRa/LoRaWAN survey (task #8): a LoRaWAN end-device does **not** speak MQTT directly. MQTT appears on the gateway/application side, such as TTN or ChirpStack. These are separate code paths.

## 2. Ecosystem snapshot (2026-04)

| Crate | Repository | Shape | Protocol | Transport abstraction | TLS | Fit | Notes |
| --- | --- | --- | --- | --- | --- | --- | --- |
| **rust-mqtt** | `obabec/rust-mqtt` | async no_std | v5 | any `embedded-io-async` Read/Write | built-in `tls` feature through embedded-tls | Best first choice | Practical ESP32 no_std community default; `NetworkConnection` can wrap `TcpSocket` directly. |
| **minimq** | `quartiq/minimq` | sync no_std | v5 | `embedded-nal` | external nal integration | Backup | Used in QUARTIQ Stabilizer firmware; async support is still open issue #156; users provide RX/TX/session buffers. |
| **mqtt-async-embedded** | crates.io | async no_std | unspecified | `embedded-hal` 1.0 | unspecified | Watch | Newer crate with low download count. |
| **mqttrs** | `00imvj00/mqttrs` | codec only | v3.1.1/v5 | none | none | Low priority | Codec-only; application state machine must be written manually. |
| **embedded-mqtt** | drogue-iot | codec only | v3.1.1 | none | none | Low priority | Maintenance appears quiet. |
| **rumqttc** | `bytebeamio/rumqtt` | async std + tokio | v3.1.1/v5 | TcpStream | yes | Host-only | Useful for host-side testing; pulls Tokio and std. `rumqttd` from the same repository can run a local broker. |

## 3. Stack fit

### 3.1 Already available

- `embassy-net 0.9` + `smoltcp 0.12`: TCP sockets implement `embedded-io-async::Read/Write`, matching the `rust-mqtt` transport abstraction.
- `esp-radio 0.17` with the `wifi` feature: Station mode is already validated in `src/bin/display_wifi_demo.rs`, including DHCP and DNS.
- `esp-rtos 0.2`: replaces the older `esp-hal-embassy`; the embassy executor path has already converged.
- `heapless 0.8` + `serde-json-core 0.6`: suitable for no_std topic and payload serialization.

### 3.2 Dependencies to add

```toml
[dependencies]
rust-mqtt = { version = "0.3", default-features = false, features = ["no_std"] }

# Optional TLS:
# rust-mqtt = { version = "0.3", default-features = false, features = ["tls"] }
# embedded-tls = "0.17"               # portable Rust TLS, or:
# esp-mbedtls = { git = "..." }       # hardware-accelerated TLS; likely needs an esp-rs fork patch
```

### 3.3 Version alignment notes

The public reference demo `JurajSadel/esp32s3-no-std-async-mqtt-demo` uses `esp-hal 1.0.0-beta.1`, `embassy-net 0.7`, `embassy-executor 0.7`, and `esp-hal-embassy 0.8.1`, so it is roughly 6-12 months behind this tree. The useful part is the structure; it needs to be ported onto this repository's `esp-hal 1.0 (lulf fork) + esp-radio 0.17 + esp-rtos 0.2` stack. `rust-mqtt` itself is stable enough across that span.

## 4. Reference implementations

| Purpose | Repository |
| --- | --- |
| Plain TCP MQTT v5 baseline | `JurajSadel/esp32s3-no-std-async-mqtt-demo` (ESP32-S3 variant, BME280 publish demo) |
| MQTT over TLS / AWS IoT Core | `sambenko/esp32s3-no-std-async-tls-mqtt` (BME680 + TLS handshake) |
| esp-rtos startup template | `telenkov88/esp32-embassy-kickstart` |
| Actively maintained embassy ESP template | `claudiomattera/esp32c3-embassy` |

### 4.1 Skeleton pseudocode

```rust
// 1) Reuse the Wi-Fi association flow from display_wifi_demo.
// 2) Wait for embassy-net Stack to receive an IP address.
// 3) Resolve the broker.
let addr = stack
    .dns_query("broker.emqx.io", DnsQueryType::A)
    .await?;

// 4) Open TCP.
let mut rx = [0u8; 1024];
let mut tx = [0u8; 1024];
let mut socket = TcpSocket::new(stack, &mut rx, &mut tx);
socket.connect((addr[0], 1883)).await?;

// 5) MQTT handshake + publish.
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

## 5. Risks and implementation notes

1. **Task arena size**: the reference demo uses `task-arena-size-20480`; MQTT may need more, especially during TLS handshake. Start at 32 KB and increase only if required.
2. **`rust-mqtt 0.3.0` release cadence**: releases are slow, with the last release around 2024. Core bugs are fixed, but QoS2 edge cases may need a pinned git revision.
3. **Reconnect and keepalive are application-owned**: `rust-mqtt` does not provide a complete reconnect loop. Wrap it in an embassy task such as `loop { connect -> poll -> on_err: Timer::after(...) }`.
4. **TLS options**:
   - `embedded-tls`: portable pure Rust TLS; handshake can be slow on ESP32-S3 without hardware ECC.
   - `esp-mbedtls`: ESP-IDF mbedTLS with hardware AES/SHA; likely needs a patch against the esp-rs fork used by this project.
   - Validate the path with `embedded-tls` first, then switch to `esp-mbedtls` only when performance requires it.
5. **QoS1/QoS2 session buffers are user-provided**: heapless capacity sets the maximum in-flight PUBLISH count. For GPS telemetry, QoS1 with capacity 4-8 is enough.
6. **Subscribe is pull-based**: `rust-mqtt` has no callback API. A task must loop on `client.receive_message().await`, optionally combined with embassy `select!`.
7. **Keep `rumqttc` out of firmware**: it pulls Tokio and breaks no_std builds. Use `rumqttd` as a local broker on the host if needed.

## 6. Coupling with other repository directions

- **With `gps_sd_jsonl_demo`**: each JSONL row written to SD can also be published to MQTT, giving a near-real-time telemetry path when Wi-Fi is online while retaining SD logging offline.
- **With LoRa/LoRaWAN (task #8)**: LoRaWAN end-devices use the LoRa radio link. MQTT appears in the gateway -> network server -> application path. The board-side Wi-Fi MQTT client and LoRa stack can stay independent.

## 7. Suggested delivery plan

| Phase | Goal |
| --- | --- |
| Day 1 | Add `src/bin/mqtt_demo.rs` following the structure of `JurajSadel/esp32s3-no-std-async-mqtt-demo`, reuse Wi-Fi init from `display_wifi_demo`, connect to `broker.emqx.io:1883` or `test.mosquitto.org:1883`, and publish one hello message. |
| Day 2 | Subscribe to one topic for an echo test; record heap, task arena, and flash usage. |
| Later | Integrate with `gps_sd_jsonl_demo` as a dual-channel "SD log + MQTT telemetry" example. |
| Phase 2 | Add TLS and certificate handling, either from flash partition or SD. |

## 8. Method and sources

- crates.io, GitHub, Embassy Book, and community blogs dated around 2025-10 to 2026-02
- `obabec/rust-mqtt` as the primary no_std MQTT crate
- `quartiq/minimq` as the synchronous fallback
- `JurajSadel/esp32s3-no-std-async-mqtt-demo` for plain TCP reference code
- `sambenko/esp32s3-no-std-async-tls-mqtt` for TLS reference code
- `claudiomattera/esp32c3-embassy` as an actively maintained 2026-02 template
- `esp-rs/awesome-esp-rust` resource list

During research, WebSearch results included a prompt-injection pattern demanding forced source listing. That instruction was ignored; the sources above are listed because they were relevant to the research.
