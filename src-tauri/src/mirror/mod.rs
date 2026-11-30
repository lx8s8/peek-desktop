//! Android 模拟器与真机单窗口内嵌投屏控制引擎：
//! 1. 自动探测本机 `adb` 并枚举在线 Android 模拟器/真机；
//! 2. 自动复用或从 Genymobile 官方 Release 下载并 SHA-256 验签 `scrcpy-server-v5.0.1`（完整兼容 Android 16/17）；
//! 3. 建立 `adb forward` 隧道连接视频流与控制流，并通过仅监听 `127.0.0.1` 的一次性 Token 鉴权 WebSocket
//!    将 H.264 视频帧、动态分辨率元信息与 scrcpy 二进制鼠键触控报文低延迟桥接至前端 `<canvas>`（WebCodecs 硬解）。

use futures_util::{SinkExt, StreamExt};
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    io::{BufRead, BufReader},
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
    pub ready: bool,
}

/// 本机 Android 投屏环境检测快照。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AndroidMirrorEnvironment {
    pub adb_available: bool,
    pub adb_path: Option<String>,
    pub server_ready: bool,
    pub devices: Vec<AndroidDeviceInfo>,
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
}

struct RunningMirror {
    session: AndroidMirrorSession,
    adb_path: PathBuf,
    forward_port: u16,
    shutdown_tx: watch::Sender<bool>,
    server_child: Arc<Mutex<Option<StdChild>>>,
}

/// Android 投屏会话管理器，挂载于 Tauri AppState。
#[derive(Default)]
pub struct AndroidMirrorManager {
    active: Mutex<Option<RunningMirror>>,
}

/// 为 Windows 子进程附加 `CREATE_NO_WINDOW`，防止执行 adb 命令时闪烁黑色终端窗。
#[cfg(target_os = "windows")]
fn configure_no_window_std(cmd: &mut StdCommand) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(target_os = "windows"))]
fn configure_no_window_std(_cmd: &mut StdCommand) {}

/// 跨平台自动查找本机 `adb` 可执行文件路径。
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

/// 解析 `adb devices -l` 标准输出，识别设备序列号、型号、在线状态与是否属于模拟器。
pub fn parse_adb_devices_output(output: &str) -> Vec<AndroidDeviceInfo> {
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
            ready: state == "device",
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

/// 准备经过 SHA-256 严格验签的 `scrcpy-server-v5.0.1` 文件（命中缓存直接复用，未命中自动从官方 Release 下载）。
async fn ensure_scrcpy_server(app: &AppHandle) -> Result<PathBuf, String> {
    let target_path = server_cache_path(app)?;
    if is_valid_cached_server(&target_path) {
        return Ok(target_path);
    }

    if let Some(parent) = target_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建 scrcpy 缓存目录失败: {e}"))?;
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent(format!("PeekDesktop/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("初始化 HTTP 客户端失败: {e}"))?;

    let resp = client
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
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("读取 scrcpy-server 数据失败: {e}"))?;
    if bytes.is_empty() || bytes.len() > MAX_SERVER_DOWNLOAD_BYTES {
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

fn run_adb_blocking(adb: &Path, args: &[String], timeout: Duration) -> Result<String, String> {
    let mut cmd = StdCommand::new(adb);
    cmd.args(args)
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

async fn run_adb_checked(adb: &Path, args: &[&str]) -> Result<String, String> {
    let adb_owned = adb.to_path_buf();
    let args_owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    tokio::task::spawn_blocking(move || {
        run_adb_blocking(&adb_owned, &args_owned, Duration::from_secs(12))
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
    serial: &str,
    forward_port: u16,
) {
    let holder = Arc::clone(server_child);
    let _ = tokio::task::spawn_blocking(move || kill_std_child(&holder)).await;
    let _ = run_adb_checked(
        adb_path,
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
    /// 检测本机 ADB 与 scrcpy-server 状态并枚举在线 Android 设备。
    pub fn list_devices(&self, app: &AppHandle) -> AndroidMirrorEnvironment {
        let adb_path = find_adb_binary();
        let server_ready = server_cache_path(app)
            .map(|p| is_valid_cached_server(&p))
            .unwrap_or(false);
        let Some(adb) = adb_path else {
            return AndroidMirrorEnvironment {
                adb_available: false,
                adb_path: None,
                server_ready,
                devices: Vec::new(),
            };
        };

        let mut cmd = StdCommand::new(&adb);
        cmd.args(["devices", "-l"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        configure_no_window_std(&mut cmd);

        let devices = match cmd.output() {
            Ok(out) if out.status.success() => {
                parse_adb_devices_output(&String::from_utf8_lossy(&out.stdout))
            }
            _ => Vec::new(),
        };

        AndroidMirrorEnvironment {
            adb_available: true,
            adb_path: Some(adb.to_string_lossy().into_owned()),
            server_ready,
            devices,
        }
    }

    /// 启动指定 Android 设备的单窗口内嵌投屏会话。
    pub async fn start(
        &self,
        app: &AppHandle,
        serial: String,
        max_size: u32,
        max_fps: u32,
        bit_rate: u32,
    ) -> Result<AndroidMirrorSession, String> {
        let serial = serial.trim().to_string();
        if serial.is_empty() {
            return Err("设备序列号不能为空".into());
        }
        let adb_path = find_adb_binary()
            .ok_or_else(|| "未找到 adb，请先安装 Android SDK Platform-Tools".to_string())?;

        // 先停止旧的投屏会话
        let old = self.active.lock().ok().and_then(|mut g| g.take());
        if let Some(prev) = old {
            teardown_running(prev).await;
        }

        let server_local = ensure_scrcpy_server(app).await?;
        let server_local_str = server_local.to_string_lossy().to_string();
        run_adb_checked(
            &adb_path,
            &["-s", &serial, "push", &server_local_str, SCRCPY_REMOTE_PATH],
        )
        .await?;

        let scid_num: u32 = rand::rng().random::<u32>() & 0x7fff_ffff;
        let scid_hex = format!("{scid_num:08x}");
        let abstract_socket = format!("localabstract:scrcpy_{scid_hex}");
        let forward_out = run_adb_checked(
            &adb_path,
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
            .args(["-s", &serial, "shell", &remote_cmd])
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
                cleanup_start_failure(&server_child, &adb_path, &serial, forward_port).await;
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
                cleanup_start_failure(&server_child, &adb_path, &serial, forward_port).await;
                return Err(format!("连接 scrcpy 控制通道失败: {e}"));
            }
        };
        let _ = control_stream.set_nodelay(true);

        // 读取 scrcpy v5.x 视频握手头：64B 设备名 + 4B codec_id + 首个 12B SessionMeta 分辨率包
        let mut dev_name_buf = [0u8; 64];
        if let Err(e) = video_stream.read_exact(&mut dev_name_buf).await {
            cleanup_start_failure(&server_child, &adb_path, &serial, forward_port).await;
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
            cleanup_start_failure(&server_child, &adb_path, &serial, forward_port).await;
            return Err(format!("读取 scrcpy 视频编码 ID 失败: {e}"));
        }
        let codec_id = u32::from_be_bytes(codec_buf);
        if codec_id != CODEC_ID_H264 {
            cleanup_start_failure(&server_child, &adb_path, &serial, forward_port).await;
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
                cleanup_start_failure(&server_child, &adb_path, &serial, forward_port).await;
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
                            cleanup_start_failure(&server_child, &adb_path, &serial, forward_port)
                                .await;
                            return Err("读取 scrcpy 视频包长度异常".into());
                        }
                        let mut payload = vec![0u8; packet_size];
                        if let Err(e) = video_stream.read_exact(&mut payload).await {
                            cleanup_start_failure(&server_child, &adb_path, &serial, forward_port)
                                .await;
                            return Err(format!("读取 scrcpy 首帧失败: {e}"));
                        }
                        initial_frames.push((pts_flags, payload));
                    }
                }
                _ => {
                    cleanup_start_failure(&server_child, &adb_path, &serial, forward_port).await;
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
        };
        let running = RunningMirror {
            session: session.clone(),
            adb_path,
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
        let running = self.active.lock().ok().and_then(|mut g| g.take());
        if let Some(r) = running {
            let _ = r.shutdown_tx.send(true);
            kill_std_child(&r.server_child);
            let adb = r.adb_path;
            let serial = r.session.serial;
            let port = format!("tcp:{}", r.forward_port);
            let mut cmd = StdCommand::new(adb);
            cmd.args(["-s", &serial, "forward", "--remove", &port])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            configure_no_window_std(&mut cmd);
            let _ = cmd.status();
        }
    }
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
        let list = parse_adb_devices_output(sample);
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].serial, "emulator-5554");
        assert!(list[0].ready);
        assert!(list[0].is_emulator);
        assert_eq!(list[1].serial, "192.168.1.9:5555");
        assert!(list[1].ready);
        assert!(!list[1].is_emulator);
        assert_eq!(list[2].serial, "R5CW123456A");
        assert!(!list[2].ready);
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
}
