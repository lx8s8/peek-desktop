//! Android 模拟器与真机单窗口内嵌投屏控制引擎：
//! 1. 自动探测本机 `adb` 并枚举在线 Android 模拟器/真机；
//! 2. 自动复用或从 Genymobile 官方 Release 下载并 SHA-256 验签 `scrcpy-server-v5.0.1`（完整兼容 Android 16/17）；
//! 3. 建立 `adb forward` 隧道连接视频流与控制流，并通过仅监听 `127.0.0.1` 的一次性 Token 鉴权 WebSocket
//!    将 H.264 视频帧、动态分辨率元信息与 scrcpy 二进制鼠键触控报文低延迟桥接至前端 `<canvas>`（WebCodecs 硬解）。

mod wireless;

pub use wireless::{
    WirelessActionResult, WirelessMdnsDevice, WirelessQrProgress, WirelessQrSession,
    open_local_network_settings,
};

use futures_util::{SinkExt, StreamExt};
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, Cursor, Read},
    path::{Path, PathBuf},
    process::{Child as StdChild, Command as StdCommand, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tauri::{AppHandle, Manager};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{Mutex as AsyncMutex, broadcast, watch},
};
use tokio_tungstenite::{
    accept_hdr_async,
    tungstenite::{
        Message,
        handshake::server::{ErrorResponse, Request, Response},
        http::StatusCode,
        protocol::{CloseFrame, frame::coding::CloseCode},
    },
};

const SCRCPY_VERSION: &str = "5.0.1";
const SCRCPY_SERVER_FILENAME: &str = "scrcpy-server-v5.0.1";
const SCRCPY_SERVER_URL: &str =
    "https://github.com/Genymobile/scrcpy/releases/download/v5.0.1/scrcpy-server-v5.0.1";
const SCRCPY_SERVER_SHA256: &str =
    "764eb6f79811d5211fe9df341120882ba9994c7a61b897d7bf3fb662e53bc536";
const SCRCPY_REMOTE_PATH: &str = "/data/local/tmp/peek-scrcpy-server.jar";
const MAX_SERVER_DOWNLOAD_BYTES: usize = 16 * 1024 * 1024;
const CODEC_ID_H264: u32 = 0x6832_3634;
/// scrcpy v5.x 视频包标志位（对应 Streamer.java 定义）。
const PACKET_FLAG_SESSION: u64 = 1u64 << 63;
const PACKET_FLAG_CONFIG: u64 = 1u64 << 62;
const PACKET_FLAG_KEY_FRAME: u64 = 1u64 << 61;
const MAX_VIDEO_PACKET_BYTES: usize = 16 * 1024 * 1024;
const MAX_SERVER_LOG_LINES: usize = 16;
const MAX_ADB_ARCHIVE_BYTES: usize = 64 * 1024 * 1024;
const MAX_ADB_EXTRACTED_FILE_BYTES: usize = 40 * 1024 * 1024;
const ADB_ZIP_URL_WINDOWS: &str =
    "https://dl.google.com/android/repository/platform-tools-latest-windows.zip";
const ADB_ZIP_URL_DARWIN: &str =
    "https://dl.google.com/android/repository/platform-tools-latest-darwin.zip";
const ADB_ZIP_URL_LINUX: &str =
    "https://dl.google.com/android/repository/platform-tools-latest-linux.zip";
const DEFAULT_ADB_PORT: u16 = 5037;

/// 发现到的 Android ADB 设备 / 模拟器信息。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AndroidDeviceInfo {
    pub serial: String,
    pub state: String,
    pub model: String,
    pub product: String,
    pub display_name: String,
    pub is_emulator: bool,
    pub is_wireless: bool,
    pub ready: bool,
    pub adb_port: u16,
}

/// 本机 Android 投屏环境检测快照。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AndroidMirrorEnvironment {
    pub adb_available: bool,
    pub adb_path: Option<String>,
    pub adb_managed: bool,
    pub adb_port: u16,
    pub server_ready: bool,
    pub devices: Vec<AndroidDeviceInfo>,
}

/// 一键自动安装精简 ADB 与 scrcpy-server 组件的实时进度事件。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AndroidMirrorSetupProgress {
    pub stage: String,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub detail: String,
}

/// 已建立的单窗口内嵌投屏会话信息。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AndroidMirrorSession {
    pub session_id: String,
    pub serial: String,
    pub device_name: String,
    pub ws_url: String,
    pub width: u32,
    pub height: u32,
    pub adb_port: u16,
}

struct RunningMirror {
    session: AndroidMirrorSession,
    adb_path: PathBuf,
    adb_port: u16,
    forward_port: u16,
    shutdown_tx: watch::Sender<bool>,
    server_child: Arc<Mutex<Option<StdChild>>>,
}

/// Android 投屏会话管理器，挂载于 Tauri AppState。
#[derive(Default)]
pub struct AndroidMirrorManager {
    active: Mutex<Option<RunningMirror>>,
    setup_lock: AsyncMutex<()>,
    active_qr: Arc<Mutex<Option<wireless::ActiveQrPairing>>>,
}

/// 为 Windows 子进程附加 `CREATE_NO_WINDOW`，防止执行 adb 命令时闪烁黑色终端窗。
#[cfg(target_os = "windows")]
pub(super) fn configure_no_window_std(cmd: &mut StdCommand) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(target_os = "windows"))]
pub(super) fn configure_no_window_std(_cmd: &mut StdCommand) {}

fn managed_adb_dir(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app
        .path()
        .app_data_dir()
        .map_err(|e| format!("无法定位应用数据目录: {e}"))?
        .join("adb"))
}

fn required_adb_entries() -> &'static [&'static str] {
    if cfg!(target_os = "windows") {
        &[
            "platform-tools/adb.exe",
            "platform-tools/AdbWinApi.dll",
            "platform-tools/AdbWinUsbApi.dll",
        ]
    } else {
        &["platform-tools/adb"]
    }
}

fn adb_zip_url() -> &'static str {
    if cfg!(target_os = "windows") {
        ADB_ZIP_URL_WINDOWS
    } else if cfg!(target_os = "macos") {
        ADB_ZIP_URL_DARWIN
    } else {
        ADB_ZIP_URL_LINUX
    }
}

/// 检查 Peek 管理的精简 ADB 目录是否已完整安装（Windows 额外核验两个必需 DLL）。
fn find_managed_adb(app: &AppHandle) -> Option<PathBuf> {
    let dir = managed_adb_dir(app).ok()?;
    for entry in required_adb_entries() {
        let fname = entry.rsplit('/').next()?;
        if !dir.join(fname).is_file() {
            return None;
        }
    }
    let exe = if cfg!(target_os = "windows") {
        "adb.exe"
    } else {
        "adb"
    };
    Some(dir.join(exe))
}

/// 跨平台自动查找可用 `adb`（优先复用系统已有，缺失时回落到 Peek 内置精简 ADB），并返回是否属于内置托管版本。
pub fn resolve_adb_binary(app: Option<&AppHandle>) -> Option<(PathBuf, bool)> {
    if let Some(sys) = find_adb_binary() {
        return Some((sys, false));
    }
    if let Some(handle) = app
        && let Some(managed) = find_managed_adb(handle)
    {
        return Some((managed, true));
    }
    None
}

/// 跨平台自动查找本机系统 `adb` 可执行文件路径。
pub fn find_adb_binary() -> Option<PathBuf> {
    let exe_name = if cfg!(target_os = "windows") {
        "adb.exe"
    } else {
        "adb"
    };

    // 1. 优先搜索 PATH
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    // 2. 搜索标准 Android SDK 环境变量
    for env_key in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Some(sdk) = std::env::var_os(env_key) {
            let candidate = PathBuf::from(sdk).join("platform-tools").join(exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    // 3. 搜索常见平台默认安装路径
    let mut fallbacks: Vec<PathBuf> = Vec::new();
    if cfg!(target_os = "macos") {
        if let Some(home) = std::env::var_os("HOME") {
            fallbacks.push(
                PathBuf::from(home)
                    .join("Library/Android/sdk/platform-tools")
                    .join(exe_name),
            );
        }
        fallbacks.push(PathBuf::from("/opt/homebrew/bin").join(exe_name));
        fallbacks.push(PathBuf::from("/usr/local/bin").join(exe_name));
    } else if cfg!(target_os = "windows") {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            fallbacks.push(
                PathBuf::from(local)
                    .join("Android\\Sdk\\platform-tools")
                    .join(exe_name),
            );
        }
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            fallbacks.push(
                PathBuf::from(profile)
                    .join("AppData\\Local\\Android\\Sdk\\platform-tools")
                    .join(exe_name),
            );
        }
    } else if let Some(home) = std::env::var_os("HOME") {
        fallbacks.push(
            PathBuf::from(home)
                .join("Android/Sdk/platform-tools")
                .join(exe_name),
        );
    }

    fallbacks.into_iter().find(|p| p.is_file())
}

/// 根据设备序列号判断其是否属于无线 ADB 连接（排除本机模拟器）。
pub fn is_wireless_serial(serial: &str) -> bool {
    if serial.starts_with("emulator-")
        || serial.starts_with("127.0.0.1:")
        || serial.starts_with("localhost:")
    {
        return false;
    }
    serial.contains("._adb-tls-connect._tcp") || serial.contains(':')
}

/// 解析 `adb devices -l` 标准输出，识别设备序列号、型号、在线状态、模拟器标记及所属 ADB 端口。
pub fn parse_adb_devices_output(output: &str, adb_port: u16) -> Vec<AndroidDeviceInfo> {
    let mut devices = Vec::new();
    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.is_empty()
            || line.starts_with("List of devices")
            || line.starts_with('*')
            || line.starts_with("adb server")
        {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(serial) = parts.next() else {
            continue;
        };
        let Some(state) = parts.next() else {
            continue;
        };
        let mut model = String::new();
        let mut product = String::new();
        let mut device_code = String::new();
        for token in parts {
            if let Some(val) = token.strip_prefix("model:") {
                model = val.replace('_', " ");
            } else if let Some(val) = token.strip_prefix("product:") {
                product = val.to_string();
            } else if let Some(val) = token.strip_prefix("device:") {
                device_code = val.to_string();
            }
        }
        let is_emulator = serial.starts_with("emulator-")
            || serial.starts_with("127.0.0.1:")
            || serial.starts_with("localhost:")
            || product.to_ascii_lowercase().contains("sdk")
            || device_code.to_ascii_lowercase().contains("emu");
        let is_wireless = !is_emulator && is_wireless_serial(serial);
        let display_name = if !model.is_empty() {
            model.clone()
        } else if !device_code.is_empty() {
            device_code
        } else {
            serial.to_string()
        };
        devices.push(AndroidDeviceInfo {
            serial: serial.to_string(),
            state: state.to_string(),
            model,
            product,
            display_name,
            is_emulator,
            is_wireless,
            ready: state == "device",
            adb_port,
        });
    }
    devices.sort_by(|a, b| {
        b.ready
            .cmp(&a.ready)
            .then_with(|| b.is_emulator.cmp(&a.is_emulator))
            .then_with(|| a.display_name.cmp(&b.display_name))
            .then_with(|| a.serial.cmp(&b.serial))
    });
    devices
}

/// 从 `tcp:5038` / `tcp:localhost:5038` / `tcp:127.0.0.1:5038` 格式的 `ADB_SERVER_SOCKET` 提取端口。
fn parse_adb_socket_port(raw: &str) -> Option<u16> {
    let rest = raw.trim().strip_prefix("tcp:")?;
    let port_part = rest.rsplit(':').next()?;
    port_part.parse::<u16>().ok().filter(|&p| p > 0)
}

/// 从 Shell 配置文件文本中提取未注释的 `ANDROID_ADB_SERVER_PORT` 或 `ADB_SERVER_SOCKET` 端口配置（兼容 macOS GUI 不加载 ~/.zshrc）。
pub fn parse_adb_port_from_shell_text(content: &str) -> Option<u16> {
    let mut found = None;
    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        // 去掉行尾注释
        let active = trimmed.split('#').next().unwrap_or("").trim();
        let rest = active
            .strip_prefix("export")
            .map(str::trim_start)
            .unwrap_or(active);
        if let Some(val) = rest.strip_prefix("ANDROID_ADB_SERVER_PORT=") {
            let cleaned = val
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_matches(|c| c == '"' || c == '\'' || c == ';');
            if let Ok(port) = cleaned.parse::<u16>()
                && port > 0
            {
                found = Some(port);
            }
        } else if let Some(val) = rest.strip_prefix("ADB_SERVER_SOCKET=") {
            let cleaned = val
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_matches(|c| c == '"' || c == '\'' || c == ';');
            if let Some(port) = parse_adb_socket_port(cleaned) {
                found = Some(port);
            }
        }
    }
    found
}

/// 从 `ps` 命令输出中提取正在运行的 `adb` 服务端端口（如 `adb -L tcp:5038 fork-server`）。
pub fn parse_adb_ports_from_ps_output(output: &str) -> Vec<u16> {
    let mut ports = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if !trimmed.contains("adb") || !trimmed.contains("fork-server") {
            continue;
        }
        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        for (idx, tok) in tokens.iter().enumerate() {
            if let Some(port) = parse_adb_socket_port(tok) {
                if !ports.contains(&port) {
                    ports.push(port);
                }
            } else if *tok == "-P"
                && let Some(next) = tokens.get(idx + 1)
                && let Ok(port) = next.parse::<u16>()
                && port > 0
                && !ports.contains(&port)
            {
                ports.push(port);
            }
        }
    }
    ports
}

fn read_shell_configured_adb_port() -> Option<u16> {
    if cfg!(target_os = "windows") {
        return None;
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let mut found = None;
    for file in [
        ".zshenv",
        ".zprofile",
        ".zshrc",
        ".profile",
        ".bash_profile",
        ".bashrc",
    ] {
        let path = home.join(file);
        if let Ok(text) = std::fs::read_to_string(path)
            && let Some(port) = parse_adb_port_from_shell_text(&text)
        {
            found = Some(port);
        }
    }
    found
}

fn detect_running_adb_ports() -> Vec<u16> {
    if cfg!(target_os = "windows") {
        return Vec::new();
    }
    let mut cmd = StdCommand::new("ps");
    cmd.args(["-eo", "args="])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    match cmd.output() {
        Ok(out) if out.status.success() => {
            parse_adb_ports_from_ps_output(&String::from_utf8_lossy(&out.stdout))
        }
        _ => Vec::new(),
    }
}

fn is_loopback_port_listening(port: u16) -> bool {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(40)).is_ok()
}

/// 按优先级汇总本机所有候选 ADB Server 端口：
/// 用户显式指定 → 进程环境变量 → Shell 配置文件（~/.zshrc 等）→ 当前运行中的 adb 进程 → 默认 5037。
pub fn discover_candidate_adb_ports(custom_port: Option<u16>) -> (u16, Vec<u16>) {
    if let Some(p) = custom_port.filter(|&p| p > 0) {
        return (p, vec![p]);
    }
    let mut ports = Vec::new();
    let mut push_unique = |p: u16| {
        if p > 0 && !ports.contains(&p) {
            ports.push(p);
        }
    };

    if let Ok(socket_val) = std::env::var("ADB_SERVER_SOCKET")
        && let Some(p) = parse_adb_socket_port(&socket_val)
    {
        push_unique(p);
    }
    if let Ok(env_val) = std::env::var("ANDROID_ADB_SERVER_PORT")
        && let Ok(p) = env_val.trim().parse::<u16>()
    {
        push_unique(p);
    }
    if let Some(shell_port) = read_shell_configured_adb_port() {
        push_unique(shell_port);
    }
    for running_port in detect_running_adb_ports() {
        push_unique(running_port);
    }
    push_unique(DEFAULT_ADB_PORT);

    let primary = ports[0];
    (primary, ports)
}

/// 合并多端口扫描到的设备列表：按 serial 去重（若某端口上处于 ready 则优先保留），并保持稳定排序。
pub fn merge_adb_devices(lists: Vec<Vec<AndroidDeviceInfo>>) -> Vec<AndroidDeviceInfo> {
    let mut merged: Vec<AndroidDeviceInfo> = Vec::new();
    for group in lists {
        for dev in group {
            if let Some(existing) = merged.iter_mut().find(|item| item.serial == dev.serial) {
                if !existing.ready && dev.ready {
                    *existing = dev;
                }
            } else {
                merged.push(dev);
            }
        }
    }
    merged.sort_by(|a, b| {
        b.ready
            .cmp(&a.ready)
            .then_with(|| b.is_emulator.cmp(&a.is_emulator))
            .then_with(|| a.display_name.cmp(&b.display_name))
            .then_with(|| a.serial.cmp(&b.serial))
    });
    merged
}

pub(super) fn query_adb_devices_on_port(adb: &Path, port: u16) -> Vec<AndroidDeviceInfo> {
    let port_str = port.to_string();
    let mut cmd = StdCommand::new(adb);
    cmd.args(["-P", &port_str, "devices", "-l"])
        .env_remove("ADB_SERVER_SOCKET")
        .env("ANDROID_ADB_SERVER_PORT", &port_str)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_no_window_std(&mut cmd);
    match cmd.output() {
        Ok(out) if out.status.success() => {
            parse_adb_devices_output(&String::from_utf8_lossy(&out.stdout), port)
        }
        _ => Vec::new(),
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn server_cache_path(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("无法定位应用数据目录: {e}"))?
        .join("scrcpy");
    Ok(dir.join(SCRCPY_SERVER_FILENAME))
}

fn is_valid_cached_server(path: &Path) -> bool {
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    sha256_hex(&bytes) == SCRCPY_SERVER_SHA256
}

/// 远程 ZIP 中央目录定位条目（用于 HTTP Range 仅按需下载目标文件，跳过 fastboot/sqlite3 等冗余工具）。
#[derive(Clone, Debug)]
struct RemoteZipEntry {
    name: String,
    local_offset: u64,
    comp_size: u64,
    uncomp_size: u64,
    crc32: u32,
    cd_record: Vec<u8>,
}

/// 从 ZIP 尾部字节解析 EOCD 定位中央目录的 `(cd_offset, cd_size)`。
fn parse_zip_eocd(tail: &[u8]) -> Result<(u64, u64), String> {
    if tail.len() < 22 {
        return Err("ZIP 尾部数据不完整".into());
    }
    for i in (0..=tail.len() - 22).rev() {
        if &tail[i..i + 4] == b"PK\x05\x06" {
            let comment_len = u16::from_le_bytes([tail[i + 20], tail[i + 21]]) as usize;
            if i + 22 + comment_len == tail.len() {
                let cd_size =
                    u32::from_le_bytes([tail[i + 12], tail[i + 13], tail[i + 14], tail[i + 15]])
                        as u64;
                let cd_offset =
                    u32::from_le_bytes([tail[i + 16], tail[i + 17], tail[i + 18], tail[i + 19]])
                        as u64;
                if cd_size == u32::MAX as u64 || cd_offset == u32::MAX as u64 {
                    return Err("暂不支持 ZIP64 远程索引".into());
                }
                return Ok((cd_offset, cd_size));
            }
        }
    }
    Err("未在官方压缩包中找到 ZIP EOCD 索引".into())
}

/// 解析 ZIP 中央目录记录，提取所有文件名称、本地头偏移、压缩体积与原始 CD 条目。
fn parse_zip_central_directory(cd: &[u8]) -> Result<Vec<RemoteZipEntry>, String> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 46 <= cd.len() {
        if &cd[pos..pos + 4] != b"PK\x01\x02" {
            break;
        }
        let crc32 = u32::from_le_bytes([cd[pos + 16], cd[pos + 17], cd[pos + 18], cd[pos + 19]]);
        let comp_size =
            u32::from_le_bytes([cd[pos + 20], cd[pos + 21], cd[pos + 22], cd[pos + 23]]) as u64;
        let uncomp_size =
            u32::from_le_bytes([cd[pos + 24], cd[pos + 25], cd[pos + 26], cd[pos + 27]]) as u64;
        let name_len = u16::from_le_bytes([cd[pos + 28], cd[pos + 29]]) as usize;
        let extra_len = u16::from_le_bytes([cd[pos + 30], cd[pos + 31]]) as usize;
        let comment_len = u16::from_le_bytes([cd[pos + 32], cd[pos + 33]]) as usize;
        let local_offset =
            u32::from_le_bytes([cd[pos + 42], cd[pos + 43], cd[pos + 44], cd[pos + 45]]) as u64;
        let record_len = 46 + name_len + extra_len + comment_len;
        if pos + record_len > cd.len() {
            return Err("ZIP 中央目录记录被截断".into());
        }
        let name = String::from_utf8_lossy(&cd[pos + 46..pos + 46 + name_len]).into_owned();
        out.push(RemoteZipEntry {
            name,
            local_offset,
            comp_size,
            uncomp_size,
            crc32,
            cd_record: cd[pos..pos + record_len].to_vec(),
        });
        pos += record_len;
    }
    Ok(out)
}

/// 将单条目的本地头+压缩流与对应 CD 记录拼装成标准单文件 ZIP，交由 `zip::ZipArchive` 解压并校验 CRC-32。
fn extract_single_remote_entry(
    local_chunk: &[u8],
    entry: &RemoteZipEntry,
) -> Result<Vec<u8>, String> {
    if local_chunk.len() < 30 || &local_chunk[0..4] != b"PK\x03\x04" {
        return Err(format!("ZIP 条目 {} 本地头无效", entry.name));
    }
    let local_name_len = u16::from_le_bytes([local_chunk[26], local_chunk[27]]) as usize;
    let local_extra_len = u16::from_le_bytes([local_chunk[28], local_chunk[29]]) as usize;
    let data_start = 30 + local_name_len + local_extra_len;
    let entry_total_len = data_start
        .checked_add(entry.comp_size as usize)
        .ok_or_else(|| "ZIP 条目大小溢出".to_string())?;
    if local_chunk.len() < entry_total_len {
        return Err(format!("ZIP 条目 {} 数据不完整", entry.name));
    }

    let mut local_slice = local_chunk[..entry_total_len].to_vec();
    let mut cd_rec = entry.cd_record.clone();
    // 若原条目启用了 Data Descriptor (bit 3)，回填 CD 中精确的 CRC-32 与大小并清除该位
    if (local_slice[6] & 0x08) != 0 {
        local_slice[6] &= !0x08;
        local_slice[14..18].copy_from_slice(&entry.crc32.to_le_bytes());
        local_slice[18..22].copy_from_slice(&(entry.comp_size as u32).to_le_bytes());
        local_slice[22..26].copy_from_slice(&(entry.uncomp_size as u32).to_le_bytes());
        if cd_rec.len() >= 10 {
            cd_rec[8] &= !0x08;
        }
    }
    // 改写 CD 记录中的本地头偏移为 0
    cd_rec[42..46].copy_from_slice(&0u32.to_le_bytes());

    let cd_offset = local_slice.len() as u32;
    let cd_size = cd_rec.len() as u32;
    let mut mini_zip = Vec::with_capacity(local_slice.len() + cd_rec.len() + 22);
    mini_zip.extend_from_slice(&local_slice);
    mini_zip.extend_from_slice(&cd_rec);
    mini_zip.extend_from_slice(b"PK\x05\x06");
    mini_zip.extend_from_slice(&0u16.to_le_bytes());
    mini_zip.extend_from_slice(&0u16.to_le_bytes());
    mini_zip.extend_from_slice(&1u16.to_le_bytes());
    mini_zip.extend_from_slice(&1u16.to_le_bytes());
    mini_zip.extend_from_slice(&cd_size.to_le_bytes());
    mini_zip.extend_from_slice(&cd_offset.to_le_bytes());
    mini_zip.extend_from_slice(&0u16.to_le_bytes());

    let mut archive = zip::ZipArchive::new(Cursor::new(mini_zip))
        .map_err(|e| format!("解析精简 ZIP 条目 {} 失败: {e}", entry.name))?;
    let mut file = archive
        .by_index(0)
        .map_err(|e| format!("读取 ZIP 条目 {} 失败: {e}", entry.name))?;
    let mut extracted =
        Vec::with_capacity(entry.uncomp_size.min(MAX_ADB_EXTRACTED_FILE_BYTES as u64) as usize);
    file.by_ref()
        .take((MAX_ADB_EXTRACTED_FILE_BYTES + 1) as u64)
        .read_to_end(&mut extracted)
        .map_err(|e| format!("解压 {} 失败（CRC/Deflate 校验异常）: {e}", entry.name))?;
    if extracted.len() > MAX_ADB_EXTRACTED_FILE_BYTES {
        return Err(format!("解压后的 {} 体积超出安全限制", entry.name));
    }
    Ok(extracted)
}

/// 原子写入提取出来的 ADB 必需文件，并在 Unix 上赋予 `0o755` 可执行权限。
fn write_adb_file_atomic(dest_dir: &Path, filename: &str, bytes: &[u8]) -> Result<(), String> {
    std::fs::create_dir_all(dest_dir).map_err(|e| format!("创建内置 ADB 目录失败: {e}"))?;
    let target = dest_dir.join(filename);
    let tmp = dest_dir.join(format!(".{filename}.tmp"));
    std::fs::write(&tmp, bytes).map_err(|e| format!("写入 {filename} 失败: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755));
    }
    std::fs::rename(&tmp, &target).map_err(|e| format!("保存 {filename} 失败: {e}"))?;
    Ok(())
}

/// 兜底：当代理不支持 HTTP Range 时，从完整 ZIP 内存中仅提取必需的 1~3 个 ADB 文件（丢弃 fastboot 等冗余文件）。
fn extract_required_adb_from_full_zip(
    zip_bytes: &[u8],
    dest_dir: &Path,
    required: &[&str],
) -> Result<(), String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(zip_bytes))
        .map_err(|e| format!("解析官方 Platform-Tools ZIP 失败: {e}"))?;
    for req_name in required {
        let mut entry = archive
            .by_name(req_name)
            .map_err(|e| format!("官方压缩包缺少必需文件 {req_name}: {e}"))?;
        let mut data = Vec::new();
        entry
            .by_ref()
            .take((MAX_ADB_EXTRACTED_FILE_BYTES + 1) as u64)
            .read_to_end(&mut data)
            .map_err(|e| format!("解压 {req_name} 失败: {e}"))?;
        if data.len() > MAX_ADB_EXTRACTED_FILE_BYTES {
            return Err(format!("文件 {req_name} 超出安全大小限制"));
        }
        let fname = req_name
            .rsplit('/')
            .next()
            .ok_or_else(|| "无效的文件路径".to_string())?;
        write_adb_file_atomic(dest_dir, fname, &data)?;
    }
    Ok(())
}

/// 优先通过 HTTP Range 从 Google 官方包中仅按需下载运行 ADB 必需的 1 个（macOS/Linux）或 3 个（Windows）文件；
/// 若网络代理不支持 HTTP 206 Range 则自动回退整包下载并同样仅释放最小文件集。
pub(super) async fn ensure_adb_installed<F>(app: &AppHandle, mut emit: F) -> Result<PathBuf, String>
where
    F: FnMut(AndroidMirrorSetupProgress),
{
    if let Some((path, _)) = resolve_adb_binary(Some(app)) {
        return Ok(path);
    }

    let dest_dir = managed_adb_dir(app)?;
    let required = required_adb_entries();
    let url = adb_zip_url();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(90))
        .user_agent(format!("PeekDesktop/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("初始化 HTTP 客户端失败: {e}"))?;

    emit(AndroidMirrorSetupProgress {
        stage: "adb".into(),
        downloaded_bytes: 0,
        total_bytes: None,
        detail: "正在探测精简 ADB 下载索引…".into(),
    });

    // 尝试 HTTP Range 最小化拉取（省去 ~50% 无关工具流量）
    let mut range_ok = false;
    if let Ok(head) = client.head(url).send().await
        && head.status().is_success()
        && let Some(total_len) = head
            .headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
        && total_len > 22
        && total_len <= MAX_ADB_ARCHIVE_BYTES as u64
    {
        let tail_len = total_len.min(65_536);
        let tail_start = total_len - tail_len;
        if let Ok(tail_resp) = client
            .get(url)
            .header(
                reqwest::header::RANGE,
                format!("bytes={tail_start}-{}", total_len - 1),
            )
            .send()
            .await
            && tail_resp.status() == reqwest::StatusCode::PARTIAL_CONTENT
            && let Ok(tail_bytes) = tail_resp.bytes().await
            && let Ok((cd_offset, cd_size)) = parse_zip_eocd(&tail_bytes)
        {
            let cd_bytes_opt = if cd_offset >= tail_start
                && ((cd_offset - tail_start) + cd_size) <= tail_bytes.len() as u64
            {
                let rel = (cd_offset - tail_start) as usize;
                Some(tail_bytes[rel..rel + cd_size as usize].to_vec())
            } else if cd_size <= 512 * 1024 {
                match client
                    .get(url)
                    .header(
                        reqwest::header::RANGE,
                        format!("bytes={cd_offset}-{}", cd_offset + cd_size - 1),
                    )
                    .send()
                    .await
                {
                    Ok(r) if r.status() == reqwest::StatusCode::PARTIAL_CONTENT => {
                        r.bytes().await.ok().map(|b| b.to_vec())
                    }
                    _ => None,
                }
            } else {
                None
            };

            if let Some(cd_bytes) = cd_bytes_opt
                && let Ok(all_entries) = parse_zip_central_directory(&cd_bytes)
            {
                let mut targets: Vec<RemoteZipEntry> = Vec::new();
                for req_name in required {
                    if let Some(found) = all_entries.iter().find(|e| e.name == *req_name) {
                        targets.push(found.clone());
                    }
                }
                if targets.len() == required.len() {
                    // 估算需拉取的精确字节总数（仅目标文件压缩大小）
                    let expected_total: u64 = targets
                        .iter()
                        .map(|e| e.comp_size + 30 + e.name.len() as u64)
                        .sum();
                    let mut downloaded: u64 = 0;
                    let mut all_extracted = true;

                    for entry in &targets {
                        // 预留 512B 覆盖 local_extra_len，确保单次 Range 即可拿到完整头+压缩流
                        let fetch_end = (entry.local_offset
                            + 30
                            + entry.name.len() as u64
                            + 512
                            + entry.comp_size)
                            .min(total_len)
                            .saturating_sub(1);
                        let fname = entry.name.rsplit('/').next().unwrap_or(&entry.name);
                        let resp_res = client
                            .get(url)
                            .header(
                                reqwest::header::RANGE,
                                format!("bytes={}-{fetch_end}", entry.local_offset),
                            )
                            .send()
                            .await;
                        let Ok(mut resp) = resp_res else {
                            all_extracted = false;
                            break;
                        };
                        if resp.status() != reqwest::StatusCode::PARTIAL_CONTENT {
                            all_extracted = false;
                            break;
                        }
                        let mut buf = Vec::with_capacity((entry.comp_size as usize) + 512);
                        while let Ok(Some(chunk)) = resp.chunk().await {
                            buf.extend_from_slice(&chunk);
                            downloaded += chunk.len() as u64;
                            emit(AndroidMirrorSetupProgress {
                                stage: "adb".into(),
                                downloaded_bytes: downloaded.min(expected_total),
                                total_bytes: Some(expected_total),
                                detail: format!("正在按需下载精简组件 {fname}…"),
                            });
                        }
                        match extract_single_remote_entry(&buf, entry) {
                            Ok(extracted) => {
                                write_adb_file_atomic(&dest_dir, fname, &extracted)?;
                            }
                            Err(_) => {
                                all_extracted = false;
                                break;
                            }
                        }
                    }
                    if all_extracted {
                        range_ok = true;
                    }
                }
            }
        }
    }

    // 兜底：网络不支持 Range 时整包下载但依然仅解压必需文件
    if !range_ok {
        let mut resp = client
            .get(url)
            .send()
            .await
            .map_err(|e| format!("下载官方 ADB 组件失败（请检查网络连接）: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("下载 ADB 组件返回异常状态码: {}", resp.status()));
        }
        let total = resp.content_length();
        let mut zip_buf =
            Vec::with_capacity(total.unwrap_or(0).min(MAX_ADB_ARCHIVE_BYTES as u64) as usize);
        let mut downloaded = 0u64;
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("读取 ADB 下载流失败: {e}"))?
        {
            if zip_buf.len() + chunk.len() > MAX_ADB_ARCHIVE_BYTES {
                return Err("下载的官方压缩包体积超出安全上限".into());
            }
            zip_buf.extend_from_slice(&chunk);
            downloaded += chunk.len() as u64;
            emit(AndroidMirrorSetupProgress {
                stage: "adb".into(),
                downloaded_bytes: downloaded,
                total_bytes: total,
                detail: "正在下载并精简提取 ADB…".into(),
            });
        }
        extract_required_adb_from_full_zip(&zip_buf, &dest_dir, required)?;
    }

    find_managed_adb(app).ok_or_else(|| "精简 ADB 安装校验未通过".into())
}

/// 准备经过 SHA-256 严格验签的 `scrcpy-server-v5.0.1` 文件（命中缓存直接复用，未命中自动流式下载并上报进度）。
async fn ensure_scrcpy_server_with_progress<F>(
    app: &AppHandle,
    mut emit: F,
) -> Result<PathBuf, String>
where
    F: FnMut(AndroidMirrorSetupProgress),
{
    let target_path = server_cache_path(app)?;
    if is_valid_cached_server(&target_path) {
        return Ok(target_path);
    }

    if let Some(parent) = target_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建 scrcpy 缓存目录失败: {e}"))?;
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(45))
        .user_agent(format!("PeekDesktop/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("初始化 HTTP 客户端失败: {e}"))?;

    emit(AndroidMirrorSetupProgress {
        stage: "scrcpy".into(),
        downloaded_bytes: 0,
        total_bytes: None,
        detail: format!("正在下载 {SCRCPY_SERVER_FILENAME}…"),
    });

    let mut resp = client
        .get(SCRCPY_SERVER_URL)
        .send()
        .await
        .map_err(|e| format!("下载 scrcpy-server 失败（请检查网络连接）: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "下载 scrcpy-server 返回异常状态码: {}",
            resp.status()
        ));
    }
    let total = resp.content_length();
    let mut bytes =
        Vec::with_capacity(total.unwrap_or(0).min(MAX_SERVER_DOWNLOAD_BYTES as u64) as usize);
    let mut downloaded = 0u64;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("读取 scrcpy-server 数据失败: {e}"))?
    {
        if bytes.len() + chunk.len() > MAX_SERVER_DOWNLOAD_BYTES {
            return Err("下载的 scrcpy-server 体积异常".into());
        }
        bytes.extend_from_slice(&chunk);
        downloaded += chunk.len() as u64;
        emit(AndroidMirrorSetupProgress {
            stage: "scrcpy".into(),
            downloaded_bytes: downloaded,
            total_bytes: total,
            detail: format!("正在下载 {SCRCPY_SERVER_FILENAME}…"),
        });
    }
    if bytes.is_empty() {
        return Err("下载的 scrcpy-server 体积异常".into());
    }
    let actual_sha = sha256_hex(&bytes);
    if actual_sha != SCRCPY_SERVER_SHA256 {
        return Err(format!(
            "scrcpy-server SHA-256 校验未通过（预期 {SCRCPY_SERVER_SHA256}，实际 {actual_sha}）"
        ));
    }

    let tmp_path = target_path.with_extension("tmp");
    std::fs::write(&tmp_path, &bytes).map_err(|e| format!("写入 scrcpy-server 缓存失败: {e}"))?;
    std::fs::rename(&tmp_path, &target_path)
        .map_err(|e| format!("保存 scrcpy-server 缓存失败: {e}"))?;
    Ok(target_path)
}

async fn ensure_scrcpy_server(app: &AppHandle) -> Result<PathBuf, String> {
    ensure_scrcpy_server_with_progress(app, |_| {}).await
}

pub(super) fn run_adb_blocking(
    adb: &Path,
    adb_port: u16,
    args: &[String],
    timeout: Duration,
) -> Result<String, String> {
    let port_str = adb_port.to_string();
    let mut cmd = StdCommand::new(adb);
    cmd.args(args)
        .env_remove("ADB_SERVER_SOCKET")
        .env("ANDROID_ADB_SERVER_PORT", &port_str)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_no_window_std(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| format!("启动 adb 失败: {e}"))?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("执行 adb {} 超时", args.join(" ")));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("等待 adb 退出失败: {e}"));
            }
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("读取 adb 输出失败: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(format!("adb {} 失败: {detail}", args.join(" ")));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub(super) async fn run_adb_checked(
    adb: &Path,
    adb_port: u16,
    args: &[&str],
) -> Result<String, String> {
    let adb_owned = adb.to_path_buf();
    let port_str = adb_port.to_string();
    let mut args_owned: Vec<String> = Vec::with_capacity(args.len() + 2);
    args_owned.push("-P".into());
    args_owned.push(port_str);
    args_owned.extend(args.iter().map(|s| (*s).to_string()));
    tokio::task::spawn_blocking(move || {
        run_adb_blocking(&adb_owned, adb_port, &args_owned, Duration::from_secs(12))
    })
    .await
    .map_err(|e| format!("执行 adb 任务中断: {e}"))?
}

fn kill_std_child(holder: &Arc<Mutex<Option<StdChild>>>) {
    if let Ok(mut guard) = holder.lock()
        && let Some(mut child) = guard.take()
    {
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// 打包下发给前端 WebSocket 的视频二进制帧（适配 scrcpy v5.x 标志位）：
/// `[0x01, flags(bit0=config, bit1=keyframe), pts_us(u64 BE), h264_payload...]`
pub fn pack_ws_video_frame(pts_and_flags: u64, payload: &[u8]) -> Vec<u8> {
    let is_config = (pts_and_flags & PACKET_FLAG_CONFIG) != 0;
    let is_key = (pts_and_flags & PACKET_FLAG_KEY_FRAME) != 0;
    let pts = pts_and_flags & !(PACKET_FLAG_SESSION | PACKET_FLAG_CONFIG | PACKET_FLAG_KEY_FRAME);
    let flags = u8::from(is_config) | (u8::from(is_key) << 1);

    let mut out = Vec::with_capacity(10 + payload.len());
    out.push(0x01);
    out.push(flags);
    out.extend_from_slice(&pts.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// 打包下发给前端 WebSocket 的分辨率同步帧：
/// `[0x02, width(u32 BE), height(u32 BE)]`
pub fn pack_ws_session_meta(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(9);
    out.push(0x02);
    out.extend_from_slice(&width.to_be_bytes());
    out.extend_from_slice(&height.to_be_bytes());
    out
}

/// 解析 scrcpy v5.x 的 12 字节头是否属于 SessionMeta 分辨率变更包（最高位为 1）。
pub fn parse_v5_session_meta(hdr: &[u8; 12]) -> Option<(u32, u32)> {
    let flags = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    if (flags & 0x8000_0000) == 0 {
        return None;
    }
    let width = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
    let height = u32::from_be_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
    Some((width, height))
}

/// 解析 WebSocket 握手请求 query 中的 token 参数并进行常量时间对比。
fn verify_ws_token(uri: &str, expected_token: &str) -> bool {
    let Some((_, query)) = uri.split_once('?') else {
        return false;
    };
    for pair in query.split('&') {
        if let Some(val) = pair.strip_prefix("token=") {
            return val.as_bytes().ct_eq(expected_token.as_bytes()).into();
        }
    }
    false
}

/// 连接由 `adb forward` 暴露的 scrcpy 视频通道（含 dummy byte 握手校验），并在超时内重试。
async fn connect_scrcpy_video(port: u16) -> Result<TcpStream, String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(7);
    loop {
        if tokio::time::Instant::now() >= deadline {
            return Err("连接 scrcpy-server 视频流超时，请确认设备已解锁并允许 USB 调试".into());
        }
        if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)).await {
            let _ = stream.set_nodelay(true);
            let mut dummy = [0u8; 1];
            match tokio::time::timeout(Duration::from_millis(600), stream.read_exact(&mut dummy))
                .await
            {
                Ok(Ok(_)) => return Ok(stream),
                _ => {
                    drop(stream);
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(70)).await;
    }
}

fn generate_random_hex(byte_len: usize) -> String {
    let mut rng = rand::rng();
    let mut bytes = vec![0u8; byte_len];
    rng.fill(bytes.as_mut_slice());
    let mut out = String::with_capacity(byte_len * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn last_server_error_summary(logs: &Arc<Mutex<VecDeque<String>>>) -> String {
    let Ok(guard) = logs.lock() else {
        return String::new();
    };
    let interesting = guard
        .iter()
        .rev()
        .find(|line| line.contains("ERROR") || line.contains("Exception") || line.contains("Abort"))
        .or_else(|| guard.back())
        .cloned()
        .unwrap_or_default();
    let mut trimmed = interesting.trim().to_string();
    if trimmed.len() > 110 {
        let mut end = 110;
        while end > 0 && !trimmed.is_char_boundary(end) {
            end -= 1;
        }
        trimmed.truncate(end);
    }
    trimmed
}

async fn teardown_running(running: RunningMirror) {
    let _ = running.shutdown_tx.send(true);
    let child_holder = Arc::clone(&running.server_child);
    let _ = tokio::task::spawn_blocking(move || kill_std_child(&child_holder)).await;
    let forward_spec = format!("tcp:{}", running.forward_port);
    let _ = run_adb_checked(
        &running.adb_path,
        running.adb_port,
        &[
            "-s",
            &running.session.serial,
            "forward",
            "--remove",
            &forward_spec,
        ],
    )
    .await;
}

async fn cleanup_start_failure(
    server_child: &Arc<Mutex<Option<StdChild>>>,
    adb_path: &Path,
    adb_port: u16,
    serial: &str,
    forward_port: u16,
) {
    let holder = Arc::clone(server_child);
    let _ = tokio::task::spawn_blocking(move || kill_std_child(&holder)).await;
    let _ = run_adb_checked(
        adb_path,
        adb_port,
        &[
            "-s",
            serial,
            "forward",
            "--remove",
            &format!("tcp:{forward_port}"),
        ],
    )
    .await;
}

impl AndroidMirrorManager {
    /// 检测本机系统与内置托管的 ADB 及 scrcpy-server 状态，并跨活跃端口聚合枚举在线 Android 设备。
    pub fn list_devices(
        &self,
        app: &AppHandle,
        custom_port: Option<u16>,
    ) -> AndroidMirrorEnvironment {
        let (primary_port, candidate_ports) = discover_candidate_adb_ports(custom_port);
        let resolved_adb = resolve_adb_binary(Some(app));
        let server_ready = server_cache_path(app)
            .map(|p| is_valid_cached_server(&p))
            .unwrap_or(false);
        let Some((adb, adb_managed)) = resolved_adb else {
            return AndroidMirrorEnvironment {
                adb_available: false,
                adb_path: None,
                adb_managed: false,
                adb_port: primary_port,
                server_ready,
                devices: Vec::new(),
            };
        };

        // 首选端口允许按需唤醒 daemon；其余候选端口仅在确有服务监听时查询，避免误起多余 adb 进程
        let mut device_groups: Vec<Vec<AndroidDeviceInfo>> = Vec::new();
        let mut active_port: Option<u16> = None;
        for (idx, port) in candidate_ports.into_iter().enumerate() {
            if idx > 0 && !is_loopback_port_listening(port) {
                continue;
            }
            let found = query_adb_devices_on_port(&adb, port);
            if !found.is_empty() && active_port.is_none() {
                active_port = Some(port);
            }
            if !found.is_empty() {
                device_groups.push(found);
            }
        }
        let devices = merge_adb_devices(device_groups);
        let resolved_port = devices
            .iter()
            .find(|d| d.ready)
            .map(|d| d.adb_port)
            .or(active_port)
            .unwrap_or(primary_port);

        AndroidMirrorEnvironment {
            adb_available: true,
            adb_path: Some(adb.to_string_lossy().into_owned()),
            adb_managed,
            adb_port: resolved_port,
            server_ready,
            devices,
        }
    }

    /// 一键按需自动安装精简 ADB（跳过 fastboot 等冗余工具）与 SHA-256 验签的 scrcpy-server，完成后刷新设备列表。
    pub async fn prepare_environment<F>(
        &self,
        app: &AppHandle,
        custom_port: Option<u16>,
        mut on_progress: F,
    ) -> Result<AndroidMirrorEnvironment, String>
    where
        F: FnMut(AndroidMirrorSetupProgress),
    {
        let _guard = self.setup_lock.lock().await;
        on_progress(AndroidMirrorSetupProgress {
            stage: "checking".into(),
            downloaded_bytes: 0,
            total_bytes: None,
            detail: "正在检测本机 ADB 与投屏组件…".into(),
        });
        ensure_adb_installed(app, &mut on_progress).await?;
        ensure_scrcpy_server_with_progress(app, &mut on_progress).await?;
        on_progress(AndroidMirrorSetupProgress {
            stage: "done".into(),
            downloaded_bytes: 1,
            total_bytes: Some(1),
            detail: "组件已全部就绪，正在扫描设备…".into(),
        });
        Ok(self.list_devices(app, custom_port))
    }

    /// 启动指定 Android 设备的单窗口内嵌投屏会话（若组件缺失会自动按需安装，并精确透传设备所属 ADB 端口）。
    pub async fn start(
        &self,
        app: &AppHandle,
        serial: String,
        adb_port: Option<u16>,
        max_size: u32,
        max_fps: u32,
        bit_rate: u32,
    ) -> Result<AndroidMirrorSession, String> {
        let mut serial = serial.trim().to_string();
        if serial.is_empty() {
            return Err("设备序列号不能为空".into());
        }
        let adb_path = match resolve_adb_binary(Some(app)) {
            Some((path, _)) => path,
            None => ensure_adb_installed(app, |_| {}).await?,
        };
        let resolved_port = match adb_port.filter(|&p| p > 0) {
            Some(p) => p,
            None => {
                let env = self.list_devices(app, None);
                env.devices
                    .iter()
                    .find(|d| d.serial == serial)
                    .map(|d| d.adb_port)
                    .unwrap_or(env.adb_port)
            }
        };
        // 若无线设备因重新开关无线调试导致端口变化或休眠断开，启动/重连前自动尝试探测新端口恢复
        if is_wireless_serial(&serial)
            && let Some(recovered) = self
                .recover_wireless_serial(app, &adb_path, resolved_port, &serial)
                .await
        {
            serial = recovered;
        }
        let port_str = resolved_port.to_string();

        // 先停止旧的投屏会话
        let old = self.active.lock().ok().and_then(|mut g| g.take());
        if let Some(prev) = old {
            teardown_running(prev).await;
        }

        let server_local = ensure_scrcpy_server(app).await?;
        let server_local_str = server_local.to_string_lossy().to_string();
        run_adb_checked(
            &adb_path,
            resolved_port,
            &["-s", &serial, "push", &server_local_str, SCRCPY_REMOTE_PATH],
        )
        .await?;

        let scid_num: u32 = rand::rng().random::<u32>() & 0x7fff_ffff;
        let scid_hex = format!("{scid_num:08x}");
        let abstract_socket = format!("localabstract:scrcpy_{scid_hex}");
        let forward_out = run_adb_checked(
            &adb_path,
            resolved_port,
            &["-s", &serial, "forward", "tcp:0", &abstract_socket],
        )
        .await?;
        let forward_port: u16 = forward_out
            .trim()
            .parse()
            .map_err(|_| format!("解析 adb forward 端口失败: {forward_out}"))?;

        let clamped_size = max_size.clamp(480, 1920);
        let clamped_fps = max_fps.clamp(15, 60);
        let clamped_bitrate = bit_rate.clamp(1_000_000, 12_000_000);
        let remote_cmd = format!(
            "CLASSPATH={SCRCPY_REMOTE_PATH} app_process / com.genymobile.scrcpy.Server {SCRCPY_VERSION} \
             scid={scid_hex} tunnel_forward=true audio=false video_codec=h264 \
             max_size={clamped_size} max_fps={clamped_fps} video_bit_rate={clamped_bitrate} \
             send_device_meta=true send_frame_meta=true control=true cleanup=true"
        );

        let mut server_cmd = StdCommand::new(&adb_path);
        server_cmd
            .args(["-P", &port_str, "-s", &serial, "shell", &remote_cmd])
            .env_remove("ADB_SERVER_SOCKET")
            .env("ANDROID_ADB_SERVER_PORT", &port_str)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        configure_no_window_std(&mut server_cmd);
        let mut child = server_cmd
            .spawn()
            .map_err(|e| format!("启动设备端 scrcpy-server 失败: {e}"))?;

        // 后台收集最近几行 stderr，防止管道阻塞并在断连时返回清晰错误原因
        let server_logs: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
        if let Some(stderr) = child.stderr.take() {
            let logs_clone = Arc::clone(&server_logs);
            std::thread::spawn(move || {
                let reader = BufReader::new(stderr);
                for line in reader.lines().map_while(Result::ok) {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if let Ok(mut guard) = logs_clone.lock() {
                        if guard.len() >= MAX_SERVER_LOG_LINES {
                            guard.pop_front();
                        }
                        guard.push_back(trimmed.to_string());
                    }
                }
            });
        }
        let server_child = Arc::new(Mutex::new(Some(child)));

        // 连接视频通道与控制通道
        let mut video_stream = match connect_scrcpy_video(forward_port).await {
            Ok(s) => s,
            Err(err) => {
                cleanup_start_failure(
                    &server_child,
                    &adb_path,
                    resolved_port,
                    &serial,
                    forward_port,
                )
                .await;
                let extra = last_server_error_summary(&server_logs);
                return Err(if extra.is_empty() {
                    err
                } else {
                    format!("{err} ({extra})")
                });
            }
        };

        let control_stream = match TcpStream::connect(("127.0.0.1", forward_port)).await {
            Ok(s) => s,
            Err(e) => {
                cleanup_start_failure(
                    &server_child,
                    &adb_path,
                    resolved_port,
                    &serial,
                    forward_port,
                )
                .await;
                return Err(format!("连接 scrcpy 控制通道失败: {e}"));
            }
        };
        let _ = control_stream.set_nodelay(true);

        // 读取 scrcpy v5.x 视频握手头：64B 设备名 + 4B codec_id + 首个 12B SessionMeta 分辨率包
        let mut dev_name_buf = [0u8; 64];
        if let Err(e) = video_stream.read_exact(&mut dev_name_buf).await {
            cleanup_start_failure(
                &server_child,
                &adb_path,
                resolved_port,
                &serial,
                forward_port,
            )
            .await;
            return Err(format!("读取 scrcpy 设备元信息失败: {e}"));
        }
        let nul_pos = dev_name_buf
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(dev_name_buf.len());
        let device_name = String::from_utf8_lossy(&dev_name_buf[..nul_pos])
            .trim()
            .to_string();

        let mut codec_buf = [0u8; 4];
        if let Err(e) = video_stream.read_exact(&mut codec_buf).await {
            cleanup_start_failure(
                &server_child,
                &adb_path,
                resolved_port,
                &serial,
                forward_port,
            )
            .await;
            return Err(format!("读取 scrcpy 视频编码 ID 失败: {e}"));
        }
        let codec_id = u32::from_be_bytes(codec_buf);
        if codec_id != CODEC_ID_H264 {
            cleanup_start_failure(
                &server_child,
                &adb_path,
                resolved_port,
                &serial,
                forward_port,
            )
            .await;
            return Err(format!(
                "设备返回了不支持的视频编码 (codec=0x{codec_id:08x})"
            ));
        }

        // 读取首个 SessionMeta 包获取精确宽高，同时缓存若提前到达的首帧数据
        let mut initial_width = 0u32;
        let mut initial_height = 0u32;
        let mut initial_frames: Vec<(u64, Vec<u8>)> = Vec::new();
        let meta_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while initial_width == 0 || initial_height == 0 {
            let remaining = meta_deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                cleanup_start_failure(
                    &server_child,
                    &adb_path,
                    resolved_port,
                    &serial,
                    forward_port,
                )
                .await;
                let extra = last_server_error_summary(&server_logs);
                return Err(if extra.is_empty() {
                    "等待设备返回屏幕分辨率超时".into()
                } else {
                    format!("等待设备返回屏幕分辨率超时 ({extra})")
                });
            }
            let mut hdr = [0u8; 12];
            match tokio::time::timeout(remaining, video_stream.read_exact(&mut hdr)).await {
                Ok(Ok(_)) => {
                    if let Some((w, h)) = parse_v5_session_meta(&hdr) {
                        if w > 0 && h > 0 {
                            initial_width = w;
                            initial_height = h;
                            break;
                        }
                    } else {
                        let pts_flags = u64::from_be_bytes([
                            hdr[0], hdr[1], hdr[2], hdr[3], hdr[4], hdr[5], hdr[6], hdr[7],
                        ]);
                        let packet_size =
                            u32::from_be_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]) as usize;
                        if packet_size == 0 || packet_size > MAX_VIDEO_PACKET_BYTES {
                            cleanup_start_failure(
                                &server_child,
                                &adb_path,
                                resolved_port,
                                &serial,
                                forward_port,
                            )
                            .await;
                            return Err("读取 scrcpy 视频包长度异常".into());
                        }
                        let mut payload = vec![0u8; packet_size];
                        if let Err(e) = video_stream.read_exact(&mut payload).await {
                            cleanup_start_failure(
                                &server_child,
                                &adb_path,
                                resolved_port,
                                &serial,
                                forward_port,
                            )
                            .await;
                            return Err(format!("读取 scrcpy 首帧失败: {e}"));
                        }
                        initial_frames.push((pts_flags, payload));
                    }
                }
                _ => {
                    cleanup_start_failure(
                        &server_child,
                        &adb_path,
                        resolved_port,
                        &serial,
                        forward_port,
                    )
                    .await;
                    let extra = last_server_error_summary(&server_logs);
                    return Err(if extra.is_empty() {
                        "读取 scrcpy 视频分辨率元信息失败".into()
                    } else {
                        format!("读取 scrcpy 视频分辨率元信息失败 ({extra})")
                    });
                }
            }
        }

        // 启动仅限本机回环访问的二进制 WebSocket 桥接服务
        let ws_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| format!("启动本地投屏 WebSocket 失败: {e}"))?;
        let ws_port = ws_listener
            .local_addr()
            .map_err(|e| format!("读取本地 WebSocket 端口失败: {e}"))?
            .port();
        let ws_token = generate_random_hex(24);
        let session_id = generate_random_hex(12);
        let ws_url = format!("ws://127.0.0.1:{ws_port}/?token={ws_token}");

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (video_tx, _) = broadcast::channel::<Arc<Vec<u8>>>(96);
        let cached_meta: Arc<AsyncMutex<Option<Arc<Vec<u8>>>>> = Arc::new(AsyncMutex::new(Some(
            Arc::new(pack_ws_session_meta(initial_width, initial_height)),
        )));
        let cached_config: Arc<AsyncMutex<Option<Arc<Vec<u8>>>>> = Arc::new(AsyncMutex::new(None));
        let cached_keyframe: Arc<AsyncMutex<Option<Arc<Vec<u8>>>>> =
            Arc::new(AsyncMutex::new(None));

        // 预先把握手中已到达的首帧写入缓存
        for (pts_flags, payload) in initial_frames {
            let frame = Arc::new(pack_ws_video_frame(pts_flags, &payload));
            if (pts_flags & PACKET_FLAG_CONFIG) != 0 {
                *cached_config.lock().await = Some(frame);
            } else if (pts_flags & PACKET_FLAG_KEY_FRAME) != 0 {
                *cached_keyframe.lock().await = Some(frame);
            }
        }

        // 拆分控制流读写端：独立排空设备端回传的 DeviceMessage（如剪贴板事件），防止 TCP 缓冲区满阻塞服务
        let (mut ctrl_reader, ctrl_writer) = control_stream.into_split();
        let control_shared = Arc::new(AsyncMutex::new(ctrl_writer));
        {
            let mut rx_stop = shutdown_rx.clone();
            tokio::spawn(async move {
                let mut discard = [0u8; 4096];
                loop {
                    let read_res = tokio::select! {
                        _ = rx_stop.changed() => break,
                        res = ctrl_reader.read(&mut discard) => res,
                    };
                    match read_res {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                }
            });
        }

        // 任务 1：持续读取 scrcpy v5.x H.264 视频帧与动态 SessionMeta，异常断开时通知全局关闭
        {
            let video_tx_clone = video_tx.clone();
            let cached_meta_clone = Arc::clone(&cached_meta);
            let cached_cfg = Arc::clone(&cached_config);
            let cached_key = Arc::clone(&cached_keyframe);
            let mut rx_stop = shutdown_rx.clone();
            let stop_trigger = shutdown_tx.clone();
            tokio::spawn(async move {
                let mut hdr = [0u8; 12];
                loop {
                    let read_res = tokio::select! {
                        _ = rx_stop.changed() => break,
                        res = video_stream.read_exact(&mut hdr) => res,
                    };
                    if read_res.is_err() {
                        let _ = stop_trigger.send(true);
                        break;
                    }
                    if let Some((w, h)) = parse_v5_session_meta(&hdr) {
                        if w > 0 && h > 0 {
                            let meta_frame = Arc::new(pack_ws_session_meta(w, h));
                            *cached_meta_clone.lock().await = Some(Arc::clone(&meta_frame));
                            let _ = video_tx_clone.send(meta_frame);
                        }
                        continue;
                    }
                    let pts_flags = u64::from_be_bytes([
                        hdr[0], hdr[1], hdr[2], hdr[3], hdr[4], hdr[5], hdr[6], hdr[7],
                    ]);
                    let packet_size =
                        u32::from_be_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]) as usize;
                    if packet_size == 0 || packet_size > MAX_VIDEO_PACKET_BYTES {
                        let _ = stop_trigger.send(true);
                        break;
                    }
                    let mut payload = vec![0u8; packet_size];
                    let body_res = tokio::select! {
                        _ = rx_stop.changed() => break,
                        res = video_stream.read_exact(&mut payload) => res,
                    };
                    if body_res.is_err() {
                        let _ = stop_trigger.send(true);
                        break;
                    }
                    let frame = Arc::new(pack_ws_video_frame(pts_flags, &payload));
                    if (pts_flags & PACKET_FLAG_CONFIG) != 0 {
                        *cached_cfg.lock().await = Some(Arc::clone(&frame));
                    } else if (pts_flags & PACKET_FLAG_KEY_FRAME) != 0 {
                        *cached_key.lock().await = Some(Arc::clone(&frame));
                    }
                    let _ = video_tx_clone.send(frame);
                }
            });
        }

        // 任务 2：接收前端 WebSocket 连接（常量时间 Token 校验），双向转发视频帧与触控控制包
        {
            let mut rx_stop = shutdown_rx.clone();
            let token_expected = ws_token.clone();
            let logs_for_close = Arc::clone(&server_logs);
            tokio::spawn(async move {
                loop {
                    let accept_res = tokio::select! {
                        _ = rx_stop.changed() => break,
                        res = ws_listener.accept() => res,
                    };
                    let Ok((tcp, _)) = accept_res else {
                        break;
                    };
                    let _ = tcp.set_nodelay(true);
                    let expected = token_expected.clone();
                    let ws_res = accept_hdr_async(
                        tcp,
                        move |req: &Request, resp: Response| -> std::result::Result<Response, ErrorResponse> {
                            if verify_ws_token(&req.uri().to_string(), &expected) {
                                Ok(resp)
                            } else {
                                let mut err = ErrorResponse::new(Some("unauthorized".into()));
                                *err.status_mut() = StatusCode::UNAUTHORIZED;
                                Err(err)
                            }
                        },
                    )
                    .await;
                    let Ok(ws_stream) = ws_res else {
                        continue;
                    };

                    let (mut ws_sink, mut ws_source) = ws_stream.split();
                    let mut video_rx = video_tx.subscribe();
                    let mut stop_client = rx_stop.clone();
                    let ctrl = Arc::clone(&control_shared);
                    let meta_clone = Arc::clone(&cached_meta);
                    let cfg_clone = Arc::clone(&cached_config);
                    let key_clone = Arc::clone(&cached_keyframe);
                    let close_logs = Arc::clone(&logs_for_close);

                    tokio::spawn(async move {
                        // 首连补发最新分辨率元信息 + 已缓存 SPS/PPS 与关键帧，避免无谓重启编码器
                        if let Some(meta) = meta_clone.lock().await.clone()
                            && ws_sink
                                .send(Message::Binary((*meta).clone().into()))
                                .await
                                .is_err()
                        {
                            return;
                        }
                        if let Some(cfg) = cfg_clone.lock().await.clone()
                            && ws_sink
                                .send(Message::Binary((*cfg).clone().into()))
                                .await
                                .is_err()
                        {
                            return;
                        }
                        if let Some(key) = key_clone.lock().await.clone()
                            && ws_sink
                                .send(Message::Binary((*key).clone().into()))
                                .await
                                .is_err()
                        {
                            return;
                        }

                        loop {
                            tokio::select! {
                                _ = stop_client.changed() => {
                                    let reason = last_server_error_summary(&close_logs);
                                    let _ = ws_sink.send(Message::Close(Some(CloseFrame {
                                        code: CloseCode::Normal,
                                        reason: reason.into(),
                                    }))).await;
                                    let _ = ws_sink.close().await;
                                    break;
                                }
                                frame_res = video_rx.recv() => {
                                    match frame_res {
                                        Ok(frame) => {
                                            if ws_sink.send(Message::Binary((*frame).clone().into())).await.is_err() {
                                                break;
                                            }
                                        }
                                        Err(broadcast::error::RecvError::Lagged(_)) => {
                                            let mut guard = ctrl.lock().await;
                                            let _ = guard.write_all(&[17u8]).await;
                                        }
                                        Err(broadcast::error::RecvError::Closed) => break,
                                    }
                                }
                                msg_opt = ws_source.next() => {
                                    match msg_opt {
                                        Some(Ok(Message::Binary(bytes))) if !bytes.is_empty() && bytes.len() <= 65_536 => {
                                            let mut guard = ctrl.lock().await;
                                            if guard.write_all(&bytes).await.is_err() {
                                                break;
                                            }
                                        }
                                        Some(Ok(Message::Ping(p))) => {
                                            let _ = ws_sink.send(Message::Pong(p)).await;
                                        }
                                        Some(Ok(Message::Close(_))) | None => break,
                                        _ => {}
                                    }
                                }
                            }
                        }
                    });
                }
            });
        }

        let session = AndroidMirrorSession {
            session_id,
            serial: serial.clone(),
            device_name: if device_name.is_empty() {
                serial
            } else {
                device_name
            },
            ws_url,
            width: initial_width,
            height: initial_height,
            adb_port: resolved_port,
        };
        let running = RunningMirror {
            session: session.clone(),
            adb_path,
            adb_port: resolved_port,
            forward_port,
            shutdown_tx,
            server_child,
        };
        if let Ok(mut guard) = self.active.lock() {
            *guard = Some(running);
        }
        Ok(session)
    }

    /// 停止当前 Android 内嵌投屏并清理子进程与转发隧道。
    pub async fn stop(&self) {
        let running = self.active.lock().ok().and_then(|mut g| g.take());
        if let Some(r) = running {
            teardown_running(r).await;
        }
    }

    /// 应用退出前同步触发清理。
    pub fn cleanup_on_exit(&self) {
        self.stop_wireless_qr_pairing();
        let running = self.active.lock().ok().and_then(|mut g| g.take());
        if let Some(r) = running {
            let _ = r.shutdown_tx.send(true);
            kill_std_child(&r.server_child);
            let adb = r.adb_path;
            let serial = r.session.serial;
            let adb_port_str = r.adb_port.to_string();
            let port = format!("tcp:{}", r.forward_port);
            let mut cmd = StdCommand::new(adb);
            cmd.args([
                "-P",
                &adb_port_str,
                "-s",
                &serial,
                "forward",
                "--remove",
                &port,
            ])
            .env_remove("ADB_SERVER_SOCKET")
            .env("ANDROID_ADB_SERVER_PORT", &adb_port_str)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
            configure_no_window_std(&mut cmd);
            let _ = cmd.status();
        }
    }
}

/// 截图自动保存到本地目录的结果信息。
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SavedScreenshotInfo {
    pub path: String,
    pub file_name: String,
    pub dir: String,
}

const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
const MAX_SCREENSHOT_PNG_BYTES: usize = 32 * 1024 * 1024;

/// 获取 Android 投屏截图默认保存目录（macOS / Windows / Linux 均优先系统「下载」目录）。
pub fn default_screenshot_dir(app: &AppHandle) -> Result<PathBuf, String> {
    if let Ok(dir) = app.path().download_dir() {
        return Ok(dir);
    }
    if let Ok(dir) = app.path().desktop_dir() {
        return Ok(dir);
    }
    app.path()
        .home_dir()
        .map_err(|e| format!("无法获取默认下载目录: {e}"))
}

/// 净化设备名用于文件名，剔除跨平台非法路径字符并限制长度。
pub fn sanitize_device_filename(name: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in name.trim().chars() {
        let forbidden = ch.is_control()
            || matches!(
                ch,
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | ' ' | '\t'
            );
        if forbidden {
            if !out.is_empty() && !prev_dash {
                out.push('-');
                prev_dash = true;
            }
        } else {
            out.push(ch);
            prev_dash = false;
            if out.chars().count() >= 36 {
                break;
            }
        }
    }
    let cleaned = out.trim_matches(|c| c == '-' || c == '.' || c == '_');
    if cleaned.is_empty() {
        "device".to_string()
    } else {
        cleaned.to_string()
    }
}

/// 校验 PNG 数据并原子写入指定目录（同秒碰撞自动递增序号，避免覆盖旧截图）。
pub fn write_png_screenshot_to_dir(
    dir: &Path,
    device_name: &str,
    png_bytes: &[u8],
) -> Result<SavedScreenshotInfo, String> {
    if png_bytes.len() < PNG_MAGIC.len() || png_bytes.len() > MAX_SCREENSHOT_PNG_BYTES {
        return Err("截图图片体积异常".into());
    }
    if png_bytes[..PNG_MAGIC.len()] != PNG_MAGIC {
        return Err("截图数据不是有效的 PNG 格式".into());
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("无法创建截图保存目录: {e}"))?;

    let safe_device = sanitize_device_filename(device_name);
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let stamp = chrono::DateTime::from_timestamp(now_secs, 0)
        .map(|dt| dt.format("%Y%m%d-%H%M%S").to_string())
        .unwrap_or_else(|| now_secs.to_string());
    let mut candidate_name = format!("peek-android-{safe_device}-{stamp}.png");
    let mut target_path = dir.join(&candidate_name);
    let mut suffix = 1u32;
    while target_path.exists() && suffix < 100 {
        candidate_name = format!("peek-android-{safe_device}-{stamp}-{suffix}.png");
        target_path = dir.join(&candidate_name);
        suffix += 1;
    }

    std::fs::write(&target_path, png_bytes).map_err(|e| format!("保存截图文件失败: {e}"))?;
    Ok(SavedScreenshotInfo {
        path: target_path.to_string_lossy().into_owned(),
        file_name: candidate_name,
        dir: dir.to_string_lossy().into_owned(),
    })
}

/// 解码前端上传的 PNG base64 截图并写入目标目录（未指定目录时默认写入系统下载目录）。
pub fn save_screenshot_base64(
    app: &AppHandle,
    png_base64: &str,
    device_name: Option<&str>,
    directory: Option<&str>,
) -> Result<SavedScreenshotInfo, String> {
    use base64::Engine;
    let raw = png_base64.trim();
    let payload = raw.strip_prefix("data:image/png;base64,").unwrap_or(raw);
    let png_bytes = base64::engine::general_purpose::STANDARD
        .decode(payload)
        .map_err(|e| format!("解码截图数据失败: {e}"))?;

    let target_dir = match directory.map(str::trim).filter(|s| !s.is_empty()) {
        Some(custom) => PathBuf::from(custom),
        None => default_screenshot_dir(app)?,
    };
    write_png_screenshot_to_dir(&target_dir, device_name.unwrap_or("device"), &png_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_adb_devices_and_prioritizes_ready_emulators() {
        let sample = "\
List of devices attached
R5CW123456A            unauthorized usb:1-1 transport_id:4
emulator-5554          device product:sdk_gphone64_arm64 model:sdk_gphone64_arm64 device:emu64a transport_id:2
192.168.1.9:5555       device product:kalama model:SM_S9280 device:dm3q transport_id:3
";
        let list = parse_adb_devices_output(sample, 5038);
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].serial, "emulator-5554");
        assert_eq!(list[0].adb_port, 5038);
        assert!(list[0].ready);
        assert!(list[0].is_emulator);
        assert!(!list[0].is_wireless);
        assert_eq!(list[1].serial, "192.168.1.9:5555");
        assert!(list[1].ready);
        assert!(!list[1].is_emulator);
        assert!(list[1].is_wireless);
        assert_eq!(list[2].serial, "R5CW123456A");
        assert!(!list[2].ready);
        assert!(!list[2].is_wireless);
    }

    #[test]
    fn parses_custom_adb_ports_from_shell_config_and_running_processes() {
        let zshrc = "\
# export ANDROID_ADB_SERVER_PORT=9999
export PATH=$PATH:/usr/local/bin
export ANDROID_ADB_SERVER_PORT=5038 # 自定义端口
";
        assert_eq!(parse_adb_port_from_shell_text(zshrc), Some(5038));

        let socket_rc = "export ADB_SERVER_SOCKET=\"tcp:localhost:5042\"\n";
        assert_eq!(parse_adb_port_from_shell_text(socket_rc), Some(5042));

        let ps = "\
adb -L tcp:5038 fork-server server --reply-fd 4
adb -L tcp:localhost:5040 fork-server server --reply-fd 4
adb -L tcp:5037 fork-server server --reply-fd 4
/usr/bin/ssh localhost
";
        assert_eq!(parse_adb_ports_from_ps_output(ps), vec![5038, 5040, 5037]);

        // 合并多端口扫描结果：同 serial 优先保留在线实例，并保留各自所属端口
        let offline_on_5037 = parse_adb_devices_output("28191FDHNHXRST offline\n", 5037);
        let ready_on_5038 = parse_adb_devices_output(
            "28191FDHNHXRST device product:panther model:Pixel_7 device:panther\n",
            5038,
        );
        let merged = merge_adb_devices(vec![offline_on_5037, ready_on_5038]);
        assert_eq!(merged.len(), 1);
        assert!(merged[0].ready);
        assert_eq!(merged[0].adb_port, 5038);
        assert_eq!(merged[0].display_name, "Pixel 7");
    }

    #[test]
    fn packs_v5_video_frame_session_meta_and_verifies_tokens() {
        let payload = [0x00, 0x00, 0x00, 0x01, 0x67, 0x64];
        let packed =
            pack_ws_video_frame(PACKET_FLAG_CONFIG | PACKET_FLAG_KEY_FRAME | 12345, &payload);
        assert_eq!(packed[0], 0x01);
        assert_eq!(packed[1], 0x03);
        let pts = u64::from_be_bytes(packed[2..10].try_into().unwrap());
        assert_eq!(pts, 12345);
        assert_eq!(&packed[10..], &payload);

        let mut hdr = [0u8; 12];
        hdr[0..4].copy_from_slice(&0x8000_0000u32.to_be_bytes());
        hdr[4..8].copy_from_slice(&486u32.to_be_bytes());
        hdr[8..12].copy_from_slice(&1080u32.to_be_bytes());
        assert_eq!(parse_v5_session_meta(&hdr), Some((486, 1080)));

        let meta = pack_ws_session_meta(486, 1080);
        assert_eq!(meta.len(), 9);
        assert_eq!(meta[0], 0x02);
        assert_eq!(u32::from_be_bytes(meta[1..5].try_into().unwrap()), 486);
        assert_eq!(u32::from_be_bytes(meta[5..9].try_into().unwrap()), 1080);

        assert!(verify_ws_token("/?token=secret123", "secret123"));
        assert!(!verify_ws_token("/?token=wrong", "secret123"));
        assert!(!verify_ws_token("/", "secret123"));
    }

    #[test]
    fn extracts_only_required_adb_entry_via_remote_zip_range_parser() {
        use std::io::Write;
        use zip::write::SimpleFileOptions;

        let mut buf = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut buf);
            let opts =
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            writer.start_file("platform-tools/fastboot", opts).unwrap();
            writer.write_all(&vec![0x55u8; 64 * 1024]).unwrap();
            writer.start_file("platform-tools/adb", opts).unwrap();
            writer
                .write_all(b"synthetic-adb-binary-payload-v1")
                .unwrap();
            writer.finish().unwrap();
        }
        let zip_bytes = buf.into_inner();
        let (cd_off, cd_size) = parse_zip_eocd(&zip_bytes).unwrap();
        let entries =
            parse_zip_central_directory(&zip_bytes[cd_off as usize..(cd_off + cd_size) as usize])
                .unwrap();
        let adb_entry = entries
            .iter()
            .find(|e| e.name == "platform-tools/adb")
            .expect("应定位到 platform-tools/adb");
        let start = adb_entry.local_offset as usize;
        let end = (start + 30 + adb_entry.name.len() + 512 + adb_entry.comp_size as usize)
            .min(zip_bytes.len());
        let extracted = extract_single_remote_entry(&zip_bytes[start..end], adb_entry).unwrap();
        assert_eq!(extracted, b"synthetic-adb-binary-payload-v1");
    }

    #[test]
    fn saves_valid_png_screenshot_with_safe_filename_and_deduplication() {
        let dir = tempfile::tempdir().unwrap();
        let mut fake_png = PNG_MAGIC.to_vec();
        fake_png.extend_from_slice(&[0u8; 32]);

        assert!(write_png_screenshot_to_dir(dir.path(), "Pixel 7", b"not-a-png").is_err());
        assert_eq!(
            sanitize_device_filename("Pixel 7 Pro / Test:01*?"),
            "Pixel-7-Pro-Test-01"
        );
        assert_eq!(sanitize_device_filename("   ///  "), "device");

        let first = write_png_screenshot_to_dir(dir.path(), "Pixel 7", &fake_png).unwrap();
        let second = write_png_screenshot_to_dir(dir.path(), "Pixel 7", &fake_png).unwrap();
        assert!(first.file_name.starts_with("peek-android-Pixel-7-"));
        assert!(first.file_name.ends_with(".png"));
        assert_ne!(first.path, second.path);
        assert_eq!(std::fs::read(&first.path).unwrap(), fake_png);
        assert_eq!(std::fs::read(&second.path).unwrap(), fake_png);
    }

    #[test]
    #[ignore = "在宿主本机实测无环境变量时的 ADB 端口自动发现与设备扫描"]
    fn host_probe_custom_adb_port_without_env() {
        let adb = find_adb_binary().expect("应能自动找到系统 adb");
        let (primary, candidates) = discover_candidate_adb_ports(None);
        eprintln!("adb={adb:?}, primary={primary}, candidates={candidates:?}");
        assert!(!candidates.is_empty());
        for (idx, port) in candidates.iter().copied().enumerate() {
            if idx == 0 || is_loopback_port_listening(port) {
                let devs = query_adb_devices_on_port(&adb, port);
                eprintln!("port={port} listening=true devices={devs:?}");
            }
        }
    }
}
