#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "esp-hal types often rely on Drop to keep hardware state consistent."
)]

extern crate alloc;

use alloc::{format, string::String as AllocString, vec::Vec};
use core::{
    fmt::Write,
    sync::atomic::{AtomicI8, AtomicU8, AtomicU32, Ordering},
};

use cardputer_rs::{
    board::{Board, pins},
    display::build_cardputer_display,
    init_logging,
    sdcard::{SdSpiDevice, SdVolumeManager, new_volume_manager, prepare_sdcard},
};
use embassy_executor::Spawner;
use embassy_net::{Runner, Stack, StackResources, tcp::TcpSocket};
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, mutex::Mutex};
use embassy_time::{Duration, Instant, Timer};
use embedded_graphics::{
    mono_font::{MonoTextStyle, ascii::FONT_6X10, ascii::FONT_10X20},
    pixelcolor::Rgb565,
    prelude::*,
    primitives::{PrimitiveStyleBuilder, Rectangle},
    text::Text,
};
use embedded_sdmmc::{LfnBuffer, Mode as FileMode, RawVolume, ShortFileName, VolumeIdx};
use esp_backtrace as _;
use esp_hal::{delay::Delay, rng::Rng};
use esp_radio::wifi::{
    self, AuthenticationMethod, Config as WifiConfig, Interface, sta::StationConfig,
};
use heapless::String;
use log::{info, warn};
use static_cell::StaticCell;

esp_bootloader_esp_idf::esp_app_desc!();

macro_rules! mk_static {
    ($t:ty, $val:expr) => {{
        static CELL: StaticCell<$t> = StaticCell::new();
        CELL.init($val)
    }};
}

const WIFI_SSID: Option<&str> = option_env!("WIFI_SSID");
const WIFI_PASS: Option<&str> = option_env!("WIFI_PASS");
const HTTP_PORT: u16 = 80;
const REQUEST_BUF_BYTES: usize = 1024;
const FILE_CHUNK_BYTES: usize = 512;
const LFN_BUF_BYTES: usize = 256;
const HTTP_WORKERS: usize = 2;
const UNKNOWN_U8: u8 = u8::MAX;
const UNKNOWN_I8: i8 = i8::MIN;

static SD_LOCK: Mutex<CriticalSectionRawMutex, ()> = Mutex::new(());
static LAST_CHANNEL: AtomicU8 = AtomicU8::new(UNKNOWN_U8);
static LAST_AUTHMODE: AtomicU32 = AtomicU32::new(0);
static LAST_DISCONNECT_REASON: AtomicU8 = AtomicU8::new(UNKNOWN_U8);
static LAST_DISCONNECT_RSSI: AtomicI8 = AtomicI8::new(UNKNOWN_I8);

struct UiState {
    title: &'static str,
    status: AllocString,
    line1: AllocString,
    line2: AllocString,
    footer: AllocString,
    accent: Rgb565,
}

impl UiState {
    fn new(
        title: &'static str,
        status: impl Into<AllocString>,
        line1: impl Into<AllocString>,
        line2: impl Into<AllocString>,
        footer: impl Into<AllocString>,
        accent: Rgb565,
    ) -> Self {
        Self {
            title,
            status: status.into(),
            line1: line1.into(),
            line2: line2.into(),
            footer: footer.into(),
            accent,
        }
    }
}

struct RequestInfo {
    method: AllocString,
    path: AllocString,
}

struct FsEntry {
    short_name: AllocString,
    display_name: AllocString,
    is_dir: bool,
    size: u32,
}

struct ResponseMeta {
    status: &'static str,
    path: AllocString,
}

#[allow(
    clippy::large_stack_frames,
    reason = "main is a common place to stage board bring-up state."
)]
#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    init_logging();

    let Board {
        mut delay,
        display,
        lora_nss: _lora_nss,
        sd,
        ..
    } = Board::init();
    let cardputer_rs::board::DisplayParts {
        backlight: _backlight,
        rst,
        dc,
        cs,
        spi: lcd_spi,
    } = display;
    let cardputer_rs::board::SdParts {
        spi: sd_spi,
        cs: sd_cs,
    } = sd;

    esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: 64 * 1024);
    esp_alloc::heap_allocator!(size: 32 * 1024);

    let mut display_buf = [0u8; 512];
    let mut display = build_cardputer_display(lcd_spi, dc, cs, rst, &mut display_buf, &mut delay)
        .expect("failed to init display");

    let mut ui = UiState::new(
        "WiFi HTTP SD",
        "Booting",
        "",
        "",
        "Preparing display",
        Rgb565::CYAN,
    );
    draw_ui(&mut display, &ui).expect("failed to draw boot UI");

    ui = UiState::new(
        "WiFi HTTP SD",
        "Mounting SD",
        format!(
            "SPI {} {} {} {}",
            pins::SD_CS,
            pins::SD_MOSI,
            pins::SD_MISO,
            pins::SD_CLK
        ),
        "",
        "Opening FAT volume",
        Rgb565::YELLOW,
    );
    draw_ui(&mut display, &ui).expect("failed to draw SD UI");

    let sd_device =
        SdSpiDevice::new(sd_spi, sd_cs, Delay::new()).expect("failed to build SD SPI device");
    let sdcard = embedded_sdmmc::SdCard::new(sd_device, Delay::new());
    let card_size = prepare_sdcard(&sdcard).expect("failed to talk to SD card");
    let volume_mgr = mk_static!(SdVolumeManager<'static>, new_volume_manager(sdcard));
    let raw_volume = volume_mgr
        .open_volume(VolumeIdx(0))
        .expect("failed to open SD volume 0")
        .to_raw_volume();

    info!("sd ready: {} bytes", card_size);

    let (ssid, pass) = match (WIFI_SSID, WIFI_PASS) {
        (Some(ssid), Some(pass)) if !ssid.is_empty() => (ssid, pass),
        _ => {
            ui = UiState::new(
                "WiFi HTTP SD",
                "No credentials",
                "Set WIFI_SSID/WIFI_PASS",
                "",
                "Rebuild and flash",
                Rgb565::YELLOW,
            );
            draw_ui(&mut display, &ui).expect("failed to draw missing-credentials UI");
            loop {
                Timer::after(Duration::from_secs(1)).await;
            }
        }
    };

    let peripherals = unsafe { esp_hal::peripherals::Peripherals::steal() };
    let (mut controller, interfaces) =
        wifi::new(peripherals.WIFI, Default::default()).expect("failed to init wifi controller");

    let rng = Rng::new();
    let seed = (rng.random() as u64) << 32 | rng.random() as u64;
    let resources = mk_static!(StackResources<8>, StackResources::<8>::new());
    let (stack, runner) = embassy_net::new(
        interfaces.station,
        embassy_net::Config::dhcpv4(Default::default()),
        resources,
        seed,
    );
    let stack = mk_static!(Stack<'static>, stack);
    spawner.spawn(net_task(runner)).unwrap();

    let mut station_config = StationConfig::default()
        .with_ssid(AllocString::from(ssid))
        .with_password(AllocString::from(pass));
    if pass.is_empty() {
        station_config = station_config.with_auth_method(AuthenticationMethod::None);
    }
    controller
        .set_config(&WifiConfig::Station(station_config))
        .expect("failed to set wifi station config");

    ui = UiState::new(
        "WiFi HTTP SD",
        "Starting WiFi",
        format!("SSID: {ssid}"),
        format!("SD: {}", format_bytes(card_size)),
        "Waiting for STA start",
        Rgb565::CYAN,
    );
    draw_ui(&mut display, &ui).expect("failed to draw start UI");

    controller
        .start_async()
        .await
        .expect("failed to start wifi station");
    info!("wifi sta started");

    ui = UiState::new(
        "WiFi HTTP SD",
        "Connecting",
        format!("SSID: {ssid}"),
        format!("SD: {}", format_bytes(card_size)),
        "Waiting for DHCP",
        Rgb565::new(31, 45, 0),
    );
    draw_ui(&mut display, &ui).expect("failed to draw connecting UI");

    loop {
        match controller.connect_async().await {
            Ok(info) => {
                LAST_CHANNEL.store(info.channel, Ordering::Relaxed);
                LAST_AUTHMODE.store(auth_mode_code(info.authmode), Ordering::Relaxed);
                LAST_DISCONNECT_REASON.store(UNKNOWN_U8, Ordering::Relaxed);
                LAST_DISCONNECT_RSSI.store(UNKNOWN_I8, Ordering::Relaxed);
                info!(
                    "wifi connected ssid={} auth={} ch={}",
                    ssid,
                    auth_mode_label(LAST_AUTHMODE.load(Ordering::Relaxed)),
                    LAST_CHANNEL.load(Ordering::Relaxed)
                );
                stack.wait_config_up().await;
                let ip_str = current_ip_str_from_stack(&stack);
                info!("dhcp ready ip={}", ip_str);
                ui = UiState::new(
                    "WiFi HTTP SD",
                    "Listening",
                    format!("IP: {ip_str}:{HTTP_PORT}"),
                    format!("SD: {}", format_bytes(card_size)),
                    "GET / serves /sdcard",
                    Rgb565::GREEN,
                );
                draw_ui(&mut display, &ui).expect("failed to draw listening UI");

                for worker_id in 0..HTTP_WORKERS as u8 {
                    spawner
                        .spawn(http_worker(stack, volume_mgr, raw_volume, worker_id))
                        .expect("failed to spawn http worker");
                }

                ui = UiState::new(
                    "WiFi HTTP SD",
                    "Serving",
                    format!("IP: {ip_str}:{HTTP_PORT}"),
                    format!("Workers: {}", HTTP_WORKERS),
                    "GET / serves /sdcard",
                    Rgb565::GREEN,
                );
                draw_ui(&mut display, &ui).expect("failed to draw serving UI");

                loop {
                    Timer::after(Duration::from_secs(1)).await;
                    if !matches!(controller.is_connected(), Ok(true)) {
                        warn!(
                            "wifi link lost reason={} {} rssi={}",
                            LAST_DISCONNECT_REASON.load(Ordering::Relaxed),
                            disconnect_reason_label(LAST_DISCONNECT_REASON.load(Ordering::Relaxed)),
                            LAST_DISCONNECT_RSSI.load(Ordering::Relaxed)
                        );
                        ui = UiState::new(
                            "WiFi HTTP SD",
                            "Link lost",
                            format!("SSID: {ssid}"),
                            format!("SD: {}", format_bytes(card_size)),
                            "Reboot to restart workers",
                            Rgb565::RED,
                        );
                        draw_ui(&mut display, &ui).expect("failed to draw disconnect UI");
                        break;
                    }
                }
            }
            Err(err) => {
                if let wifi::WifiError::Disconnected(info) = err {
                    LAST_DISCONNECT_REASON
                        .store(disconnect_reason_code(info.reason), Ordering::Relaxed);
                    LAST_DISCONNECT_RSSI.store(info.rssi, Ordering::Relaxed);
                }
                warn!("wifi connect failed: {err:?}");
                ui = UiState::new(
                    "WiFi HTTP SD",
                    "WiFi failed",
                    format!("{err:?}"),
                    "",
                    "Retrying",
                    Rgb565::RED,
                );
                draw_ui(&mut display, &ui).expect("failed to draw wifi failure UI");
                Timer::after(Duration::from_secs(2)).await;
            }
        }
    }
}

#[embassy_executor::task]
async fn net_task(mut runner: Runner<'static, Interface<'static>>) {
    runner.run().await
}

#[embassy_executor::task(pool_size = 2)]
async fn http_worker(
    stack: &'static Stack<'static>,
    volume_mgr: &'static SdVolumeManager<'static>,
    raw_volume: RawVolume,
    worker_id: u8,
) {
    let mut rx_buffer = [0u8; 1024];
    let mut tx_buffer = [0u8; 1024];
    let mut socket = TcpSocket::new(*stack, &mut rx_buffer, &mut tx_buffer);
    socket.set_timeout(Some(Duration::from_secs(30)));
    socket.set_keep_alive(Some(Duration::from_secs(30)));
    socket.set_nagle_enabled(false);

    loop {
        let accept_started = Instant::now();
        info!("http worker {} waiting accept", worker_id);
        if let Err(err) = socket.accept(HTTP_PORT).await {
            warn!("http worker {} accept failed: {err:?}", worker_id);
            Timer::after(Duration::from_millis(100)).await;
            continue;
        }

        let peer = socket
            .remote_endpoint()
            .map(format_endpoint)
            .unwrap_or_else(|| AllocString::from("unknown"));
        info!(
            "http worker {} accepted peer={} after={}ms",
            worker_id,
            peer,
            accept_started.elapsed().as_millis()
        );

        let read_started = Instant::now();
        let meta = match read_request(&mut socket).await {
            Ok(request) => {
                info!(
                    "http worker {} request peer={} method={} path={} read={}ms",
                    worker_id,
                    peer,
                    request.method,
                    request.path,
                    read_started.elapsed().as_millis()
                );
                let lock_started = Instant::now();
                let _sd_guard = SD_LOCK.lock().await;
                let lock_wait_ms = lock_started.elapsed().as_millis();
                let handle_started = Instant::now();
                match handle_request(&mut socket, volume_mgr, raw_volume, request).await {
                    Ok(meta) => {
                        info!(
                            "http worker {} handled peer={} status={} path={} sd_wait={}ms handle={}ms",
                            worker_id,
                            peer,
                            meta.status,
                            meta.path,
                            lock_wait_ms,
                            handle_started.elapsed().as_millis()
                        );
                        meta
                    }
                    Err(err) => {
                        warn!(
                            "http worker {} request failed peer={} err={} sd_wait={}ms handle={}ms",
                            worker_id,
                            peer,
                            err,
                            lock_wait_ms,
                            handle_started.elapsed().as_millis()
                        );
                        let _ = send_error_response(
                            &mut socket,
                            "500 Internal Server Error",
                            "text/html; charset=utf-8",
                            "<!doctype html><html><body><h1>500</h1><p>Internal error</p></body></html>",
                        )
                        .await;
                        ResponseMeta {
                            status: "500",
                            path: AllocString::from("/"),
                        }
                    }
                }
            }
            Err(err) => {
                warn!(
                    "http worker {} parse failed peer={} err={} read={}ms",
                    worker_id,
                    peer,
                    err,
                    read_started.elapsed().as_millis()
                );
                let _ = send_error_response(
                    &mut socket,
                    "400 Bad Request",
                    "text/html; charset=utf-8",
                    "<!doctype html><html><body><h1>400</h1><p>Bad request.</p></body></html>",
                )
                .await;
                ResponseMeta {
                    status: "400",
                    path: AllocString::from("/"),
                }
            }
        };

        info!(
            "http worker {} done peer={} status={} path={}",
            worker_id, peer, meta.status, meta.path
        );

        socket.close();
        let _ = socket.flush().await;
        Timer::after(Duration::from_millis(5)).await;
    }
}

async fn read_request(socket: &mut TcpSocket<'_>) -> Result<RequestInfo, AllocString> {
    let mut buf = [0u8; REQUEST_BUF_BYTES];
    let mut len = 0usize;

    loop {
        if len == buf.len() {
            break;
        }

        let n = socket
            .read(&mut buf[len..])
            .await
            .map_err(|err| format!("read {err:?}"))?;
        if n == 0 {
            break;
        }
        len += n;

        if find_header_end(&buf[..len]).is_some() {
            break;
        }
    }

    let request = core::str::from_utf8(&buf[..len]).map_err(|_| AllocString::from("bad utf8"))?;
    parse_request(request)
}

fn parse_request(request: &str) -> Result<RequestInfo, AllocString> {
    let first_line = request
        .lines()
        .next()
        .ok_or_else(|| AllocString::from("empty request"))?;
    let mut parts = first_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| AllocString::from("missing method"))?;
    let path = parts
        .next()
        .ok_or_else(|| AllocString::from("missing path"))?;

    Ok(RequestInfo {
        method: AllocString::from(method),
        path: AllocString::from(path),
    })
}

async fn handle_request<'a>(
    socket: &mut TcpSocket<'_>,
    volume_mgr: &'a SdVolumeManager<'a>,
    raw_volume: RawVolume,
    request: RequestInfo,
) -> Result<ResponseMeta, AllocString> {
    if request.method.as_str() != "GET" {
        send_error_response(
            socket,
            "405 Method Not Allowed",
            "text/html; charset=utf-8",
            "<!doctype html><html><body><h1>405</h1><p>Only GET is supported.</p></body></html>",
        )
        .await?;
        return Ok(ResponseMeta {
            status: "405",
            path: request.path,
        });
    }

    if request.path.as_str() == "/favicon.ico" {
        write_headers(socket, "204 No Content", "image/x-icon", Some(0)).await?;
        return Ok(ResponseMeta {
            status: "204",
            path: request.path,
        });
    }

    let mut segments = normalize_path(request.path.as_str())?;
    let root_raw = volume_mgr
        .open_root_dir(raw_volume)
        .map_err(sd_err)?
        .to_directory(volume_mgr);
    let mut dir = root_raw;

    for segment in segments.iter().take(segments.len().saturating_sub(1)) {
        let entry = find_entry_in_dir(&dir, segment.as_str())?.ok_or_else(|| {
            format!(
                "segment not found: {}",
                truncate_view(request.path.as_str(), 48)
            )
        })?;
        if !entry.is_dir {
            send_error_response(
                socket,
                "404 Not Found",
                "text/html; charset=utf-8",
                "<!doctype html><html><body><h1>404</h1><p>Directory path is invalid.</p></body></html>",
            )
            .await?;
            return Ok(ResponseMeta {
                status: "404",
                path: request.path,
            });
        }
        dir.change_dir(entry.short_name.as_str()).map_err(sd_err)?;
    }

    if segments.is_empty() {
        if let Some(index) = try_index_file(&dir)? {
            stream_file_response(socket, &dir, &index).await?;
            return Ok(ResponseMeta {
                status: "200",
                path: AllocString::from("/index"),
            });
        }

        send_directory_listing(socket, &dir, "/").await?;
        return Ok(ResponseMeta {
            status: "200",
            path: AllocString::from("/"),
        });
    }

    let leaf = segments.pop().unwrap();
    let entry = match find_entry_in_dir(&dir, leaf.as_str())? {
        Some(entry) => entry,
        None => {
            send_error_response(
                socket,
                "404 Not Found",
                "text/html; charset=utf-8",
                "<!doctype html><html><body><h1>404</h1><p>File not found.</p></body></html>",
            )
            .await?;
            return Ok(ResponseMeta {
                status: "404",
                path: request.path,
            });
        }
    };

    if entry.is_dir {
        dir.change_dir(entry.short_name.as_str()).map_err(sd_err)?;
        if let Some(index) = try_index_file(&dir)? {
            stream_file_response(socket, &dir, &index).await?;
        } else {
            send_directory_listing(socket, &dir, request.path.as_str()).await?;
        }
    } else {
        stream_file_response(socket, &dir, &entry).await?;
    }

    Ok(ResponseMeta {
        status: "200",
        path: request.path,
    })
}

fn try_index_file(
    dir: &cardputer_rs::sdcard::SdDirectory<'_>,
) -> Result<Option<FsEntry>, AllocString> {
    if let Some(index) = find_entry_in_dir(dir, "index.html")? {
        return Ok(Some(index));
    }
    find_entry_in_dir(dir, "index.htm")
}

fn find_entry_in_dir(
    dir: &cardputer_rs::sdcard::SdDirectory<'_>,
    requested: &str,
) -> Result<Option<FsEntry>, AllocString> {
    let mut storage = [0u8; LFN_BUF_BYTES];
    let mut lfn = LfnBuffer::new(&mut storage);
    let mut found: Option<FsEntry> = None;
    let requested = requested.trim_matches('/');

    dir.iterate_dir_lfn(&mut lfn, |entry, long_name| {
        if found.is_some() {
            return;
        }
        if entry.name == ShortFileName::this_dir() || entry.name == ShortFileName::parent_dir() {
            return;
        }

        let short_name = format!("{}", entry.name);
        let display_name = AllocString::from(long_name.unwrap_or(short_name.as_str()));
        if !eq_ignore_ascii_case(display_name.as_str(), requested)
            && !eq_ignore_ascii_case(short_name.as_str(), requested)
        {
            return;
        }

        found = Some(FsEntry {
            short_name,
            display_name,
            is_dir: entry.attributes.is_directory(),
            size: entry.size,
        });
    })
    .map_err(sd_err)?;

    Ok(found)
}

async fn stream_file_response(
    socket: &mut TcpSocket<'_>,
    dir: &cardputer_rs::sdcard::SdDirectory<'_>,
    entry: &FsEntry,
) -> Result<(), AllocString> {
    let file = dir
        .open_file_in_dir(entry.short_name.as_str(), FileMode::ReadOnly)
        .map_err(sd_err)?;

    write_headers(
        socket,
        "200 OK",
        content_type(entry.display_name.as_str()),
        Some(entry.size),
    )
    .await?;

    let mut chunk = [0u8; FILE_CHUNK_BYTES];
    loop {
        let read_len = file.read(&mut chunk).map_err(sd_err)?;
        if read_len == 0 {
            break;
        }
        write_all(socket, &chunk[..read_len])
            .await
            .map_err(|err| format!("write {err:?}"))?;
    }
    Ok(())
}

async fn send_directory_listing(
    socket: &mut TcpSocket<'_>,
    dir: &cardputer_rs::sdcard::SdDirectory<'_>,
    request_path: &str,
) -> Result<(), AllocString> {
    write_headers(socket, "200 OK", "text/html; charset=utf-8", None).await?;

    write_all(
        socket,
        b"<!doctype html><html><head><meta charset=\"utf-8\"><title>Cardputer SD</title></head><body style=\"font:14px monospace;max-width:720px;margin:24px auto;padding:0 12px\"><h1>Cardputer SD</h1>",
    )
    .await
    .map_err(|err| format!("write {err:?}"))?;

    let mut title = AllocString::new();
    let _ = write!(
        title,
        "<p>Directory: <code>{}</code></p><ul>",
        escape_html(request_path)
    );
    write_all(socket, title.as_bytes())
        .await
        .map_err(|err| format!("write {err:?}"))?;

    let mut storage = [0u8; LFN_BUF_BYTES];
    let mut lfn = LfnBuffer::new(&mut storage);
    let mut listing = AllocString::new();

    dir.iterate_dir_lfn(&mut lfn, |entry, long_name| {
        if entry.name == ShortFileName::this_dir() || entry.name == ShortFileName::parent_dir() {
            return;
        }

        let short_name = format!("{}", entry.name);
        let display_name = long_name.unwrap_or(short_name.as_str());
        let href = if request_path == "/" {
            format!("/{}", display_name)
        } else {
            format!("{}/{}", request_path.trim_end_matches('/'), display_name)
        };
        let marker = if entry.attributes.is_directory() {
            "/"
        } else {
            ""
        };
        let _ = write!(
            listing,
            "<li><a href=\"{}\">{}{}</a> {}</li>",
            escape_html(href.as_str()),
            escape_html(display_name),
            marker,
            format_bytes(entry.size.into())
        );
    })
    .map_err(sd_err)?;

    write_all(socket, listing.as_bytes())
        .await
        .map_err(|err| format!("write {err:?}"))?;
    write_all(socket, b"</ul><p>Served from SD card.</p></body></html>")
        .await
        .map_err(|err| format!("write {err:?}"))?;
    Ok(())
}

async fn send_error_response(
    socket: &mut TcpSocket<'_>,
    status: &'static str,
    content_type: &'static str,
    body: &'static str,
) -> Result<(), AllocString> {
    write_headers(socket, status, content_type, Some(body.len() as u32)).await?;
    write_all(socket, body.as_bytes())
        .await
        .map_err(|err| format!("write {err:?}"))
}

async fn write_headers(
    socket: &mut TcpSocket<'_>,
    status: &'static str,
    content_type: &'static str,
    content_length: Option<u32>,
) -> Result<(), AllocString> {
    let mut headers = String::<192>::new();
    let _ = write!(
        headers,
        "HTTP/1.0 {}\r\nContent-Type: {}\r\nConnection: close\r\n",
        status, content_type
    );
    if let Some(length) = content_length {
        let _ = write!(headers, "Content-Length: {}\r\n", length);
    }
    let _ = headers.push_str("\r\n");

    write_all(socket, headers.as_bytes())
        .await
        .map_err(|err| format!("write {err:?}"))
}

async fn write_all(
    socket: &mut TcpSocket<'_>,
    mut buf: &[u8],
) -> Result<(), embassy_net::tcp::Error> {
    while !buf.is_empty() {
        let written = socket.write(buf).await?;
        if written == 0 {
            break;
        }
        buf = &buf[written..];
    }
    socket.flush().await
}

fn normalize_path(path: &str) -> Result<Vec<AllocString>, AllocString> {
    let raw = path
        .split(['?', '#'])
        .next()
        .ok_or_else(|| AllocString::from("bad path"))?;
    if raw.is_empty() || raw == "/" {
        return Ok(Vec::new());
    }

    let mut segments = Vec::new();
    for segment in raw.split('/') {
        if segment.is_empty() {
            continue;
        }
        if segment == "." || segment == ".." {
            return Err(AllocString::from("path traversal blocked"));
        }
        let decoded = decode_url_segment(segment)?;
        if decoded.is_empty() {
            return Err(AllocString::from("empty path segment"));
        }
        segments.push(decoded);
    }

    Ok(segments)
}

fn decode_url_segment(input: &str) -> Result<AllocString, AllocString> {
    let mut out = AllocString::new();
    let bytes = input.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        match bytes[idx] {
            b'%' if idx + 2 < bytes.len() => {
                let high = hex_val(bytes[idx + 1]).ok_or_else(|| AllocString::from("bad %"))?;
                let low = hex_val(bytes[idx + 2]).ok_or_else(|| AllocString::from("bad %"))?;
                out.push((high << 4 | low) as char);
                idx += 3;
            }
            b'+' => {
                out.push(' ');
                idx += 1;
            }
            byte => {
                out.push(byte as char);
                idx += 1;
            }
        }
    }
    Ok(out)
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|window| window == b"\r\n\r\n")
}

fn current_ip_str_from_stack(stack: &Stack<'_>) -> AllocString {
    if let Some(cfg) = stack.config_v4() {
        let octets = cfg.address.address().octets();
        format!("{}.{}.{}.{}", octets[0], octets[1], octets[2], octets[3])
    } else {
        AllocString::from("no IP")
    }
}

fn auth_mode_code(mode: AuthenticationMethod) -> u32 {
    match mode {
        AuthenticationMethod::None => 0,
        AuthenticationMethod::Wep => 1,
        AuthenticationMethod::Wpa => 2,
        AuthenticationMethod::Wpa2Personal => 3,
        AuthenticationMethod::WpaWpa2Personal => 4,
        AuthenticationMethod::Wpa3Personal
        | AuthenticationMethod::Wpa3ExtPsk
        | AuthenticationMethod::Wpa3ExtPskMixed => 6,
        AuthenticationMethod::Wpa2Wpa3Personal => 7,
        _ => 255,
    }
}

fn disconnect_reason_code(reason: wifi::DisconnectReason) -> u8 {
    match reason {
        wifi::DisconnectReason::BeaconTimeout => 200,
        wifi::DisconnectReason::NoAccessPointFound => 201,
        wifi::DisconnectReason::AuthenticationFailed => 202,
        wifi::DisconnectReason::AssociationFailed => 203,
        wifi::DisconnectReason::HandshakeTimeout => 204,
        wifi::DisconnectReason::ConnectionFailed => 205,
        wifi::DisconnectReason::NoAccessPointFoundWithCompatibleSecurity => 210,
        wifi::DisconnectReason::NoAccessPointFoundInAuthmodeThreshold => 211,
        wifi::DisconnectReason::NoAccessPointFoundInRssiThreshold => 212,
        _ => UNKNOWN_U8,
    }
}

fn auth_mode_label(mode: u32) -> &'static str {
    match mode {
        0 => "open",
        1 => "wep",
        2 => "wpa",
        3 => "wpa2",
        4 => "wpa/wpa2",
        6 => "wpa3",
        7 => "wpa2/wpa3",
        _ => "auth?",
    }
}

fn disconnect_reason_label(reason: u8) -> &'static str {
    match reason {
        2 => "auth expire",
        4 => "assoc expire",
        15 => "4way timeout",
        16 => "group key timeout",
        39 => "timeout",
        200 => "beacon timeout",
        201 => "no ap found",
        202 => "auth fail",
        203 => "assoc fail",
        204 => "handshake timeout",
        205 => "connection fail",
        210 => "security mismatch",
        211 => "auth threshold",
        212 => "rssi threshold",
        _ => "wifi event",
    }
}

fn format_endpoint(endpoint: embassy_net::IpEndpoint) -> AllocString {
    let embassy_net::IpAddress::Ipv4(ip) = endpoint.addr;
    let octets = ip.octets();
    format!(
        "{}.{}.{}.{}:{}",
        octets[0], octets[1], octets[2], octets[3], endpoint.port
    )
}

fn draw_ui<D>(display: &mut D, ui: &UiState) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let title_style = MonoTextStyle::new(&FONT_10X20, Rgb565::BLACK);
    let status_style = MonoTextStyle::new(&FONT_6X10, ui.accent);
    let body_style = MonoTextStyle::new(&FONT_6X10, Rgb565::new(18, 58, 14));
    let footer_style = MonoTextStyle::new(&FONT_6X10, Rgb565::WHITE);

    let panel_style = PrimitiveStyleBuilder::new()
        .stroke_color(Rgb565::new(10, 28, 10))
        .stroke_width(1)
        .fill_color(Rgb565::BLACK)
        .build();

    display.clear(Rgb565::BLACK)?;

    Rectangle::new(Point::new(6, 8), Size::new(228, 119))
        .into_styled(panel_style)
        .draw(display)?;
    Rectangle::new(Point::new(10, 12), Size::new(220, 26))
        .into_styled(PrimitiveStyleBuilder::new().fill_color(ui.accent).build())
        .draw(display)?;

    Text::new(ui.title, Point::new(16, 30), title_style).draw(display)?;
    Text::new(&ui.status, Point::new(14, 52), status_style).draw(display)?;
    Text::new(&ui.line1, Point::new(14, 70), body_style).draw(display)?;
    Text::new(&ui.line2, Point::new(14, 84), body_style).draw(display)?;
    Text::new(&ui.footer, Point::new(14, 112), footer_style).draw(display)?;

    Ok(())
}

fn escape_html(text: &str) -> AllocString {
    let mut out = AllocString::new();
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn eq_ignore_ascii_case(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

fn content_type(name: &str) -> &'static str {
    let lower = lower_ascii(name);
    if lower.ends_with(".html") || lower.ends_with(".htm") {
        "text/html; charset=utf-8"
    } else if lower.ends_with(".txt") || lower.ends_with(".log") {
        "text/plain; charset=utf-8"
    } else if lower.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if lower.ends_with(".js") {
        "application/javascript; charset=utf-8"
    } else if lower.ends_with(".json") {
        "application/json; charset=utf-8"
    } else if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else if lower.ends_with(".gif") {
        "image/gif"
    } else if lower.ends_with(".svg") {
        "image/svg+xml"
    } else if lower.ends_with(".ico") {
        "image/x-icon"
    } else if lower.ends_with(".wav") {
        "audio/wav"
    } else {
        "application/octet-stream"
    }
}

fn lower_ascii(text: &str) -> AllocString {
    let mut out = AllocString::with_capacity(text.len());
    for ch in text.chars() {
        out.push(ch.to_ascii_lowercase());
    }
    out
}

fn truncate_view(text: &str, max_len: usize) -> &str {
    if text.len() <= max_len {
        return text;
    }

    let mut end = 0usize;
    for (idx, _) in text.char_indices() {
        if idx <= max_len {
            end = idx;
        } else {
            break;
        }
    }
    if end == 0 { "" } else { &text[..end] }
}

fn format_bytes(bytes: u64) -> AllocString {
    if bytes >= 1024 * 1024 {
        format!("{} MB", bytes / (1024 * 1024))
    } else if bytes >= 1024 {
        format!("{} KB", bytes / 1024)
    } else {
        format!("{} B", bytes)
    }
}

fn sd_err<E: core::fmt::Debug>(err: embedded_sdmmc::Error<E>) -> AllocString {
    format!("sd {err:?}")
}
