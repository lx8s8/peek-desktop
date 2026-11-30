//! Android 无线调试（Wireless Debugging）核心引擎：
//! 1. 生成符合 Android 11+ 标准的 `WIFI:T:ADB;S:<service>;P:<password>;;` 二维码，
//!    通过 `mdns-sd` 与 `adb mdns services` 双通道监听 `_adb-tls-pairing._tcp` / `_adb-tls-connect._tcp`，
//!    手机扫码后自动完成 `adb pair` 并自动发现调试端口执行 `adb connect`；
//! 2. 支持 Android 11+ 6 位配对码手动配对（配完自动发现连接或按指定调试端口连接）；
//! 3. 支持局域网 mDNS 发现可连设备一键直连、手动 `IP:端口` 直连（兼容 Android 10- 的 5555 端口）与无线设备断开；
//! 4. 全链路精确透传当前生效的自定义/自动探测 ADB Server 端口（`-P <port>`）。

use super::{
    AndroidMirrorEnvironment, AndroidMirrorManager, configure_no_window_std,
    discover_candidate_adb_ports, ensure_adb_installed, query_adb_devices_on_port,
    resolve_adb_binary, run_adb_blocking, run_adb_checked,
};
use mdns_sd::{ScopedIp, ServiceDaemon, ServiceEvent};
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    net::{IpAddr, Ipv4Addr},
    path::{Path, PathBuf},
    process::{Command as StdCommand, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tauri::AppHandle;
use tokio::sync::watch;

const MDNS_PAIRING_TYPE: &str = "_adb-tls-pairing._tcp.local.";
const MDNS_CONNECT_TYPE: &str = "_adb-tls-connect._tcp.local.";
const QR_SESSION_TIMEOUT_SECS: u64 = 180;
const POST_PAIR_CONNECT_WAIT_SECS: u64 = 7;

/// 无线扫码配对会话信息（用于前端渲染二维码）。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WirelessQrSession {
    pub session_id: String,
    pub service_name: String,
    pub password: String,
    pub qr_payload: String,
    pub adb_port: u16,
    pub expires_in_secs: u64,
}

/// 无线扫码配对过程中的实时状态推送事件。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WirelessQrProgress {
    pub session_id: String,
    pub stage: String,
    pub detail: String,
    pub endpoint: Option<String>,
    pub device_serial: Option<String>,
}

/// 局域网 mDNS 发现的无线 ADB 服务条目。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WirelessMdnsDevice {
    pub service_name: String,
    pub host: String,
    pub port: u16,
    pub endpoint: String,
    pub kind: String,
}

/// 配对码配对或直连 IP:端口 的操作结果快照。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WirelessActionResult {
    pub ok: bool,
    pub endpoint: String,
    pub adb_port: u16,
    pub message: String,
    pub connected: bool,
    pub env: AndroidMirrorEnvironment,
}

/// 当前正在后台监听的扫码配对会话句柄（同一时刻仅保留一个活跃监听）。
pub(super) struct ActiveQrPairing {
    pub(super) shutdown_tx: watch::Sender<bool>,
}

/// 生成不含特殊转义符的安全随机字母数字串（适用于 `WIFI:T:ADB;` 服务名与配对密码）。
fn random_alnum(len: usize, lowercase_only: bool) -> String {
    const LOWER: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    const MIXED: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    let alphabet = if lowercase_only { LOWER } else { MIXED };
    let mut rng = rand::rng();
    let mut out = String::with_capacity(len);
    for _ in 0..len {
        let idx = rng.random_range(0..alphabet.len());
        out.push(alphabet[idx] as char);
    }
    out
}

/// 构造 Android 11+ 官方规范的无线调试二维码载荷。
pub fn build_adb_wifi_qr_payload(service_name: &str, password: &str) -> String {
    format!("WIFI:T:ADB;S:{service_name};P:{password};;")
}

/// 校验并归一化无线端点地址（支持 `IPv4:port`、`[IPv6]:port` 或安全局域网主机名 `:port`）。
/// 当 `default_port` 为 `Some(p)` 且输入未显式包含端口时自动补全 `:p`。
pub fn normalize_wireless_endpoint(raw: &str, default_port: Option<u16>) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("请输入设备的 IP 地址和端口（例如 192.168.1.25:41235）".into());
    }
    if trimmed.starts_with('-')
        || trimmed.chars().any(|c| {
            c.is_whitespace() || c.is_control() || matches!(c, ';' | '&' | '|' | '$' | '`' | '\\')
        })
    {
        return Err("设备地址包含非法字符，请仅输入 IP 和端口".into());
    }

    // 处理 IPv6 形式 `[addr]:port`
    if let Some(rest) = trimmed.strip_prefix('[') {
        let Some((host, port_part)) = rest.split_once("]:") else {
            return Err("IPv6 地址需使用 [地址]:端口 格式".into());
        };
        let port = parse_valid_port(port_part)?;
        if host.parse::<IpAddr>().is_err() {
            return Err("IPv6 地址格式无效".into());
        }
        return Ok(format!("[{host}]:{port}"));
    }

    if let Some((host, port_part)) = trimmed.rsplit_once(':') {
        let port = parse_valid_port(port_part)?;
        validate_host_token(host)?;
        return Ok(format!("{host}:{port}"));
    }

    if let Some(fallback_port) = default_port {
        validate_host_token(trimmed)?;
        return Ok(format!("{trimmed}:{fallback_port}"));
    }

    Err("请同时输入 IP 地址和端口号（例如 192.168.1.25:37841）".into())
}

fn parse_valid_port(raw: &str) -> Result<u16, String> {
    let port: u16 = raw
        .trim()
        .parse()
        .map_err(|_| "端口号无效，请输入 1–65535 之间的数字".to_string())?;
    if port == 0 {
        return Err("端口号必须大于 0".into());
    }
    Ok(port)
}

fn validate_host_token(host: &str) -> Result<(), String> {
    if host.is_empty() || host.len() > 253 || host.starts_with('-') || host.starts_with('.') {
        return Err("主机地址或 IP 格式无效".into());
    }
    if host.parse::<Ipv4Addr>().is_ok() {
        return Ok(());
    }
    let valid_hostname = host
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'));
    if !valid_hostname {
        return Err("主机地址或 IP 格式无效".into());
    }
    Ok(())
}

/// 校验 6 位（或自定义）无线配对码，移除空白字符并阻断参数注入。
pub fn normalize_pairing_code(raw: &str) -> Result<String, String> {
    let cleaned: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    if cleaned.is_empty() {
        return Err("请输入手机上显示的 WLAN 配对码".into());
    }
    if cleaned.len() > 64 || cleaned.starts_with('-') {
        return Err("配对码格式无效".into());
    }
    if !cleaned
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err("配对码包含非法字符".into());
    }
    Ok(cleaned)
}

/// 从 `endpoint`（如 `192.168.1.25:37841` 或 `[fe80::1]:37841`）中提取主机 IP/域名部分。
fn extract_endpoint_host(endpoint: &str) -> &str {
    if let Some(rest) = endpoint.strip_prefix('[')
        && let Some((host, _)) = rest.split_once(']')
    {
        return host;
    }
    endpoint
        .rsplit_once(':')
        .map(|(h, _)| h)
        .unwrap_or(endpoint)
}

/// 解析 `adb mdns services` 命令输出，提取无线配对与无线连接服务列表。
pub fn parse_adb_mdns_services_output(output: &str) -> Vec<WirelessMdnsDevice> {
    let mut out = Vec::new();
    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.is_empty()
            || line.starts_with("List of")
            || line.starts_with('*')
            || line.starts_with("adb server")
            || line.starts_with("adb:")
        {
            continue;
        }
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 3 {
            continue;
        }
        let service_name = cols[0].trim().to_string();
        let service_type = cols[1].trim().trim_end_matches('.');
        let kind = if service_type.contains("_adb-tls-pairing") {
            "pairing"
        } else if service_type.contains("_adb-tls-connect") {
            "connect"
        } else {
            continue;
        };
        let endpoint_raw = cols[2].trim();
        let Ok(endpoint) = normalize_wireless_endpoint(endpoint_raw, None) else {
            continue;
        };
        let host = extract_endpoint_host(&endpoint).to_string();
        let Some(port_str) = endpoint.rsplit(':').next() else {
            continue;
        };
        let Ok(port) = port_str.parse::<u16>() else {
            continue;
        };
        out.push(WirelessMdnsDevice {
            service_name,
            host,
            port,
            endpoint,
            kind: kind.to_string(),
        });
    }
    out
}

/// 从 `mdns-sd` 的 `ScopedIp` 集合中优先选择局域网 IPv4 地址，其次合法 IPv6 地址。
fn pick_preferred_ip(addresses: &HashSet<ScopedIp>) -> Option<IpAddr> {
    let mut fallback_v4: Option<Ipv4Addr> = None;
    let mut fallback_v6: Option<IpAddr> = None;
    for scoped in addresses {
        match scoped {
            ScopedIp::V4(v4) => {
                let ip = *v4.addr();
                if !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified() {
                    return Some(IpAddr::V4(ip));
                }
                if fallback_v4.is_none() && !ip.is_loopback() {
                    fallback_v4 = Some(ip);
                }
            }
            ScopedIp::V6(v6) => {
                let ip = *v6.addr();
                if !ip.is_loopback() && !ip.is_unspecified() && fallback_v6.is_none() {
                    fallback_v6 = Some(IpAddr::V6(ip));
                }
            }
            _ => {}
        }
    }
    fallback_v4.map(IpAddr::V4).or(fallback_v6)
}

fn format_ip_port(ip: IpAddr, port: u16) -> String {
    match ip {
        IpAddr::V4(v4) => format!("{v4}:{port}"),
        IpAddr::V6(v6) => format!("[{v6}]:{port}"),
    }
}

/// 从 mDNS fullname（如 `peek-adb-abc._adb-tls-pairing._tcp.local.`）剥离服务后缀还原实例名。
fn extract_mdns_instance_name(fullname: &str, service_type: &str) -> String {
    let suffix = format!(".{service_type}");
    fullname
        .strip_suffix(&suffix)
        .or_else(|| fullname.split('.').next())
        .unwrap_or(fullname)
        .trim()
        .to_string()
}

/// 判断 `adb pair` 标准输出是否表示配对成功。
pub fn is_adb_pair_success(output: &str) -> bool {
    let lower = output.to_ascii_lowercase();
    lower.contains("successfully paired")
}

/// 从 `adb pair` 成功输出（如 `Successfully paired to 192.168.1.25:37841 [guid=adb-xxx]`）中提取设备 `guid`。
pub fn parse_adb_pair_guid(output: &str) -> Option<String> {
    let start = output.find("[guid=")? + "[guid=".len();
    let rest = &output[start..];
    let end = rest.find(']')?;
    let guid = rest[..end].trim();
    if guid.is_empty() {
        None
    } else {
        Some(guid.to_string())
    }
}

/// 从设备 `ip route` 或 `ip -f inet addr show wlan0` 输出中提取首个合法局域网 Wi-Fi IPv4 地址。
pub fn parse_android_wifi_ipv4(output: &str) -> Option<String> {
    let is_usable = |ip: Ipv4Addr| !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified();
    let mut fallback: Option<Ipv4Addr> = None;

    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        for (idx, tok) in tokens.iter().enumerate() {
            // 1. 匹配 `ip route` 中的 `src 192.168.x.x`（优先 wlan 接口行）
            if *tok == "src"
                && let Some(next) = tokens.get(idx + 1)
                && let Ok(ip) = next.parse::<Ipv4Addr>()
                && is_usable(ip)
            {
                if line.contains("wlan") {
                    return Some(ip.to_string());
                }
                fallback.get_or_insert(ip);
            }
            // 2. 匹配 `ip -f inet addr show wlan0` 中的 `inet 192.168.x.x/24`
            if *tok == "inet"
                && let Some(next) = tokens.get(idx + 1)
                && let Some(ip_str) = next.split('/').next()
                && let Ok(ip) = ip_str.parse::<Ipv4Addr>()
                && is_usable(ip)
            {
                return Some(ip.to_string());
            }
        }
    }
    fallback.map(|ip| ip.to_string())
}

/// 从 `adb-28191FDHNHXRST-xY12z3._adb-tls-connect._tcp` 提取稳定的设备前缀 `adb-28191FDHNHXRST-`。
fn extract_tls_device_prefix(serial: &str) -> Option<String> {
    let base = serial
        .split("._adb-tls-connect._tcp")
        .next()
        .unwrap_or(serial);
    if !base.starts_with("adb-") {
        return None;
    }
    let last_dash = base.rfind('-')?;
    if last_dash <= 4 {
        return None;
    }
    Some(base[..=last_dash].to_string())
}

/// 判断 `adb connect` 标准输出是否表示连接成功（注意 adb connect 失败时退出码常仍为 0）。
pub fn is_adb_connect_success(output: &str) -> bool {
    let lower = output.to_ascii_lowercase();
    if lower.contains("failed to connect")
        || lower.contains("cannot connect")
        || lower.contains("unable to connect")
        || lower.contains("connection refused")
        || lower.contains("no route to host")
        || lower.contains("cannot resolve")
        || lower.contains("empty host")
    {
        return false;
    }
    lower.contains("connected to ") || lower.contains("already connected to ")
}

fn query_adb_mdns_services(adb: &Path, adb_port: u16) -> Vec<WirelessMdnsDevice> {
    let port_str = adb_port.to_string();
    let mut cmd = StdCommand::new(adb);
    cmd.args(["-P", &port_str, "mdns", "services"])
        .env_remove("ADB_SERVER_SOCKET")
        .env("ANDROID_ADB_SERVER_PORT", &port_str)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_no_window_std(&mut cmd);
    match cmd.output() {
        Ok(out) if out.status.success() => {
            parse_adb_mdns_services_output(&String::from_utf8_lossy(&out.stdout))
        }
        _ => Vec::new(),
    }
}

/// 唤醒目标端口的 adb 守护进程（确保内置 openscreen mDNS 就绪）。
fn ensure_adb_server_started(adb: &Path, adb_port: u16) {
    let args = vec!["-P".into(), adb_port.to_string(), "start-server".into()];
    let _ = run_adb_blocking(adb, adb_port, &args, Duration::from_secs(6));
}

async fn resolve_adb_and_port(
    app: &AppHandle,
    custom_port: Option<u16>,
) -> Result<(PathBuf, u16), String> {
    let adb_path = match resolve_adb_binary(Some(app)) {
        Some((path, _)) => path,
        None => ensure_adb_installed(app, |_| {}).await?,
    };
    let (primary_port, _) = discover_candidate_adb_ports(custom_port);
    Ok((adb_path, primary_port))
}

/// 从 `$TMPDIR/adb.<uid>.log` 尾部日志中提取针对指定 `endpoint` 的最近一次配对失败原因。
pub fn extract_adb_pair_failure_from_log(log_tail: &str, endpoint: &str) -> Option<String> {
    let mut matched_line: Option<String> = None;
    let mut fallback_handshake: Option<String> = None;
    for raw_line in log_tail.lines().rev().take(60) {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line.contains(endpoint)
            && (line.contains("failed to connect") || line.contains("Failed to start pairing"))
        {
            matched_line = Some(line.to_string());
            break;
        }
        if fallback_handshake.is_none()
            && (line.contains("Handshake failed")
                || line.contains("Failed to handshake")
                || line.contains("Unable to start PairingClient"))
        {
            fallback_handshake = Some(line.to_string());
        }
    }
    let line = matched_line.or(fallback_handshake)?;
    if let Some((_, detail)) = line.split_once("]: ") {
        return Some(detail.trim().to_string());
    }
    if let Some(pos) = line.find("failed to connect") {
        return Some(line[pos..].trim_end_matches(']').trim().to_string());
    }
    if let Some(pos) = line.find("Handshake failed") {
        return Some(line[pos..].trim().to_string());
    }
    Some(line)
}

/// 读取本机临时目录中最新的 `adb.<uid>.log` 末尾 32 KB 文本（仅在 `adb pair` 遇到 `protocol fault` 时用于还原真实原因）。
fn read_adb_server_log_tail() -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};

    let mut dirs = Vec::new();
    if let Some(tmp) = std::env::var_os("TMPDIR") {
        dirs.push(PathBuf::from(tmp));
    }
    dirs.push(std::env::temp_dir());
    if !cfg!(target_os = "windows") {
        dirs.push(PathBuf::from("/tmp"));
    }

    let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.starts_with("adb.") && name_str.ends_with(".log") {
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                if !meta.is_file() {
                    continue;
                }
                let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                if newest.as_ref().is_none_or(|(prev, _)| modified > *prev) {
                    newest = Some((modified, entry.path()));
                }
            }
        }
    }

    let (_, path) = newest?;
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(32 * 1024);
    let _ = file.seek(SeekFrom::Start(start));
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// 判断底层错误文本是否命中 macOS 本地网络权限拦截或局域网路由不可达特征。
pub fn is_local_network_blocked_error(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    lower.contains("no route to host")
        || lower.contains("host is down")
        || lower.contains("operation not permitted")
        || lower.contains("permission denied")
}

/// 强制重启目标端口上的 ADB 守护进程（阻塞版本，供手动重启与配对自救共用）。
fn restart_adb_server_blocking(adb: &Path, adb_port: u16) {
    let kill_args = vec!["-P".into(), adb_port.to_string(), "kill-server".into()];
    let _ = run_adb_blocking(adb, adb_port, &kill_args, Duration::from_secs(5));
    std::thread::sleep(Duration::from_millis(250));
    ensure_adb_server_started(adb, adb_port);
}

/// 在 macOS 上打开「系统设置 → 隐私与安全性 → 本地网络」授权面板；非 macOS 返回 `Ok(false)`。
pub fn open_local_network_settings() -> Result<bool, String> {
    #[cfg(target_os = "macos")]
    {
        StdCommand::new("open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_LocalNetwork")
            .status()
            .map_err(|e| format!("无法打开 macOS 本地网络系统设置：{e}"))?;
        Ok(true)
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(false)
    }
}

/// 检测当前进程（Peek Desktop 自身）是否能路由到达目标无线设备（收到连接成功或 ConnectionRefused 均说明局域网路由畅通）。
fn probe_endpoint_route_reachable(endpoint: &str) -> bool {
    let Ok(addr) = endpoint.parse::<std::net::SocketAddr>() else {
        return false;
    };
    match std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(600)) {
        Ok(_) => true,
        Err(err) => err.kind() == std::io::ErrorKind::ConnectionRefused,
    }
}

fn format_adb_pair_protocol_fault_message(
    adb_port: u16,
    endpoint: &str,
    raw_err: &str,
    log_detail: Option<&str>,
    is_macos: bool,
    self_route_reachable: bool,
    auto_recovered_attempted: bool,
) -> String {
    if let Some(detail) = log_detail {
        let lower = detail.to_ascii_lowercase();
        if is_local_network_blocked_error(detail) {
            if is_macos && self_route_reachable {
                if auto_recovered_attempted {
                    return format!(
                        "已自动重启后台 ADB（:{adb_port}），但配对仍被 macOS 本地网络拦截（No route to host）。请打开「系统设置 → 隐私与安全性 → 本地网络」重新开关 Peek Desktop 后重试。"
                    );
                }
                return format!(
                    "后台 ADB 服务（:{adb_port}）被 macOS 本地网络权限拦截（No route to host）。请打开「系统设置 → 隐私与安全性 → 本地网络」允许 Peek Desktop，然后点击「重启 ADB」重试。"
                );
            }
            if is_macos {
                return format!(
                    "无法连接设备 {endpoint}（{detail}）。请先在 macOS「系统设置 → 隐私与安全性 → 本地网络」中允许 Peek Desktop，并确认手机与电脑在同一 Wi-Fi 且未开启 AP 隔离。"
                );
            }
            return format!(
                "无法连接设备 {endpoint}（{detail}），请确认手机与电脑在同一局域网且未开启路由器 AP 隔离。"
            );
        }
        if lower.contains("connection refused") {
            return format!(
                "设备 {endpoint} 拒绝了配对连接（配对弹窗可能已关闭或端口已变更），请重新打开手机配对界面后重试。"
            );
        }
        return format!(
            "无线配对失败（{detail}），可尝试点击「重启 ADB」后重新扫码或核对配对端口。"
        );
    }
    if is_macos {
        return format!(
            "无线配对握手中断（{raw_err}）。请检查 macOS「隐私与安全性 → 本地网络」是否已允许 Peek Desktop，并点击「重启 ADB」重试。"
        );
    }
    format!(
        "无线配对握手中断（{raw_err}）。可尝试点击「重启 ADB」后重试，并确认手机与电脑在同一局域网。"
    )
}

struct PairFaultInspection {
    log_detail: Option<String>,
    self_route_reachable: bool,
    can_auto_recover: bool,
}

fn inspect_adb_pair_protocol_fault(endpoint: &str) -> PairFaultInspection {
    let log_detail = read_adb_server_log_tail()
        .as_deref()
        .and_then(|tail| extract_adb_pair_failure_from_log(tail, endpoint));
    let blocked = log_detail
        .as_deref()
        .is_some_and(is_local_network_blocked_error);
    let self_route_reachable = if cfg!(target_os = "macos") && blocked {
        probe_endpoint_route_reachable(endpoint)
    } else {
        false
    };
    let can_auto_recover = cfg!(target_os = "macos") && blocked && self_route_reachable;
    PairFaultInspection {
        log_detail,
        self_route_reachable,
        can_auto_recover,
    }
}

/// 执行 `adb pair`，当 macOS 上旧后台 ADB 进程被本地网络拦截而当前 Peek 进程本身路由畅通时，自动重启 ADB 并重试一次。
async fn run_adb_pair_with_recovery<F>(
    adb: &Path,
    adb_port: u16,
    endpoint: &str,
    code: &str,
    on_recovering: F,
) -> Result<String, String>
where
    F: Fn(),
{
    let first_res = run_adb_checked(adb, adb_port, &["pair", endpoint, code]).await;
    let out = match first_res {
        Ok(text) => text,
        Err(raw_err) => {
            if !raw_err.to_ascii_lowercase().contains("protocol fault") {
                return Err(raw_err);
            }
            let endpoint_owned = endpoint.to_string();
            let inspection = tokio::task::spawn_blocking(move || {
                inspect_adb_pair_protocol_fault(&endpoint_owned)
            })
            .await
            .map_err(|_| raw_err.clone())?;

            if inspection.can_auto_recover {
                on_recovering();
                let adb_owned = adb.to_path_buf();
                let _ = tokio::task::spawn_blocking(move || {
                    restart_adb_server_blocking(&adb_owned, adb_port);
                })
                .await;

                match run_adb_checked(adb, adb_port, &["pair", endpoint, code]).await {
                    Ok(retry_text) => retry_text,
                    Err(retry_err) => {
                        if retry_err.to_ascii_lowercase().contains("protocol fault") {
                            let ep2 = endpoint.to_string();
                            let raw2 = retry_err.clone();
                            let msg = tokio::task::spawn_blocking(move || {
                                let second = inspect_adb_pair_protocol_fault(&ep2);
                                format_adb_pair_protocol_fault_message(
                                    adb_port,
                                    &ep2,
                                    &raw2,
                                    second.log_detail.as_deref(),
                                    cfg!(target_os = "macos"),
                                    second.self_route_reachable,
                                    true,
                                )
                            })
                            .await
                            .unwrap_or(retry_err);
                            return Err(msg);
                        }
                        return Err(retry_err);
                    }
                }
            } else {
                let msg = format_adb_pair_protocol_fault_message(
                    adb_port,
                    endpoint,
                    &raw_err,
                    inspection.log_detail.as_deref(),
                    cfg!(target_os = "macos"),
                    inspection.self_route_reachable,
                    false,
                );
                return Err(msg);
            }
        }
    };
    let trimmed = out.trim().to_string();
    if !is_adb_pair_success(&trimmed) {
        return Err(if trimmed.is_empty() {
            format!("无线配对 {endpoint} 失败，请核对配对码及设备是否在同一 Wi-Fi")
        } else {
            format!("无线配对失败：{trimmed}")
        });
    }
    Ok(trimmed)
}

async fn run_adb_connect_once(adb: &Path, adb_port: u16, endpoint: &str) -> Result<String, String> {
    let out = run_adb_checked(adb, adb_port, &["connect", endpoint]).await?;
    let trimmed = out.trim().to_string();
    if !is_adb_connect_success(&trimmed) {
        return Err(if trimmed.is_empty() {
            format!("连接无线设备 {endpoint} 失败，请确认设备已开启无线调试且在同一局域网")
        } else {
            format!("连接无线设备失败：{trimmed}")
        });
    }
    Ok(trimmed)
}

/// 面向用户手动直连的 `adb connect`：在 macOS 遇到旧 ADB 本地网络拦截时自动重启 ADB 重试一次，
/// 若应用自身亦未获本地网络权限则附带明确的权限引导文案。
async fn run_adb_connect_with_recovery(
    adb: &Path,
    adb_port: u16,
    endpoint: &str,
) -> Result<String, String> {
    match run_adb_connect_once(adb, adb_port, endpoint).await {
        Ok(ok) => Ok(ok),
        Err(first_err) => {
            if !cfg!(target_os = "macos") || !is_local_network_blocked_error(&first_err) {
                return Err(first_err);
            }
            let ep = endpoint.to_string();
            let reachable =
                tokio::task::spawn_blocking(move || probe_endpoint_route_reachable(&ep))
                    .await
                    .unwrap_or(false);
            if reachable {
                let adb_owned = adb.to_path_buf();
                let _ = tokio::task::spawn_blocking(move || {
                    restart_adb_server_blocking(&adb_owned, adb_port);
                })
                .await;
                match run_adb_connect_once(adb, adb_port, endpoint).await {
                    Ok(ok) => Ok(ok),
                    Err(retry_err) => {
                        if is_local_network_blocked_error(&retry_err) {
                            Err(format!(
                                "已自动重启 ADB（:{adb_port}），但连接 {endpoint} 仍被 macOS 本地网络拦截。请在「系统设置 → 隐私与安全性 → 本地网络」重新开关 Peek Desktop 后重试。"
                            ))
                        } else {
                            Err(retry_err)
                        }
                    }
                }
            } else {
                Err(format!(
                    "无法连接设备 {endpoint}（No route to host）。请先在 macOS「系统设置 → 隐私与安全性 → 本地网络」允许 Peek Desktop，并确认手机与电脑在同一 Wi-Fi。"
                ))
            }
        }
    }
}

struct PostPairConnectCtx<'a> {
    adb: &'a Path,
    adb_port: u16,
    target_host: &'a str,
    paired_guid: Option<&'a str>,
    baseline_serials: &'a HashSet<String>,
    mdns_connect_cache: Option<&'a Arc<Mutex<HashMap<String, WirelessMdnsDevice>>>>,
    shutdown_rx: Option<&'a watch::Receiver<bool>>,
    timeout: Duration,
}

/// 配对成功后，在短时间窗口内自动捕获同设备（优先按 `guid` 匹配，其次同主机 IP）的 `_adb-tls-connect._tcp` 服务并完成连接。
async fn wait_and_auto_connect_after_pair(
    ctx: PostPairConnectCtx<'_>,
) -> Option<(String, Option<String>)> {
    let deadline = tokio::time::Instant::now() + ctx.timeout;
    let mut attempted_endpoints: HashSet<String> = HashSet::new();

    while tokio::time::Instant::now() < deadline {
        if let Some(rx) = ctx.shutdown_rx
            && *rx.borrow()
        {
            return None;
        }

        // 1. 先检查新版 adb 是否已通过内置 mDNS 自动挂载新在线无线设备
        let adb_clone = ctx.adb.to_path_buf();
        let adb_port = ctx.adb_port;
        let current_devices =
            tokio::task::spawn_blocking(move || query_adb_devices_on_port(&adb_clone, adb_port))
                .await
                .unwrap_or_default();
        if let Some(new_dev) = current_devices.iter().find(|d| {
            if !d.ready {
                return false;
            }
            if let Some(guid) = ctx.paired_guid
                && d.serial.starts_with(guid)
            {
                return true;
            }
            !ctx.baseline_serials.contains(&d.serial)
                || d.serial.starts_with(&format!("{}:", ctx.target_host))
        }) {
            return Some((new_dev.serial.clone(), Some(new_dev.serial.clone())));
        }

        // 2. 汇集 mdns-sd 缓存 + `adb mdns services` 里的 `_adb-tls-connect._tcp` 服务
        let mut connect_candidates: Vec<WirelessMdnsDevice> = Vec::new();
        if let Some(cache) = ctx.mdns_connect_cache
            && let Ok(guard) = cache.lock()
        {
            connect_candidates.extend(guard.values().cloned());
        }
        let adb_clone = ctx.adb.to_path_buf();
        let adb_mdns =
            tokio::task::spawn_blocking(move || query_adb_mdns_services(&adb_clone, adb_port))
                .await
                .unwrap_or_default();
        for item in adb_mdns {
            if item.kind == "connect" {
                connect_candidates.push(item);
            }
        }

        // 优先尝试与配对返回 guid 完全匹配的服务，其次匹配同一主机 IP（兼容双栈与多机环境）
        let mut matched: Vec<WirelessMdnsDevice> = connect_candidates
            .into_iter()
            .filter(|s| {
                s.kind == "connect"
                    && (ctx.paired_guid.is_some_and(|guid| s.service_name == guid)
                        || s.host == ctx.target_host)
            })
            .collect();
        if let Some(guid) = ctx.paired_guid {
            matched.sort_by_key(|s| usize::from(s.service_name != guid));
        }

        for svc in matched {
            if !attempted_endpoints.insert(svc.endpoint.clone()) {
                continue;
            }
            if run_adb_connect_once(ctx.adb, adb_port, &svc.endpoint)
                .await
                .is_ok()
            {
                let adb_verify = ctx.adb.to_path_buf();
                let verified = tokio::task::spawn_blocking(move || {
                    query_adb_devices_on_port(&adb_verify, adb_port)
                })
                .await
                .unwrap_or_default();
                let serial = verified
                    .iter()
                    .find(|d| {
                        d.ready
                            && (d.serial == svc.endpoint
                                || ctx.paired_guid.is_some_and(|g| d.serial.starts_with(g))
                                || !ctx.baseline_serials.contains(&d.serial))
                    })
                    .map(|d| d.serial.clone())
                    .or_else(|| Some(svc.endpoint.clone()));
                return Some((svc.endpoint, serial));
            }
        }

        tokio::time::sleep(Duration::from_millis(350)).await;
    }

    None
}

impl AndroidMirrorManager {
    /// 取消当前正在运行的无线扫码配对监听任务。
    pub fn stop_wireless_qr_pairing(&self) {
        if let Ok(mut guard) = self.active_qr.lock()
            && let Some(prev) = guard.take()
        {
            let _ = prev.shutdown_tx.send(true);
        }
    }

    /// 启动 Android 11+ 无线调试扫码配对会话：生成标准二维码并双通道监听局域网 mDNS 广播，
    /// 手机扫码后自动完成 `adb pair` 并自动连接调试端口。
    pub async fn start_wireless_qr_pairing<F>(
        &self,
        app: &AppHandle,
        custom_port: Option<u16>,
        on_progress: F,
    ) -> Result<WirelessQrSession, String>
    where
        F: Fn(WirelessQrProgress) + Send + Sync + 'static,
    {
        self.stop_wireless_qr_pairing();

        let (adb_path, adb_port) = resolve_adb_and_port(app, custom_port).await?;
        let adb_for_start = adb_path.clone();
        let _ = tokio::task::spawn_blocking(move || {
            ensure_adb_server_started(&adb_for_start, adb_port)
        })
        .await;

        let session_id = random_alnum(12, true);
        let service_name = format!("peek-adb-{}", random_alnum(10, true));
        let password = random_alnum(14, false);
        let qr_payload = build_adb_wifi_qr_payload(&service_name, &password);

        let session = WirelessQrSession {
            session_id: session_id.clone(),
            service_name: service_name.clone(),
            password: password.clone(),
            qr_payload,
            adb_port,
            expires_in_secs: QR_SESSION_TIMEOUT_SECS,
        };

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        if let Ok(mut guard) = self.active_qr.lock() {
            *guard = Some(ActiveQrPairing {
                shutdown_tx: shutdown_tx.clone(),
            });
        }

        let baseline_adb = adb_path.clone();
        let baseline_serials: HashSet<String> =
            tokio::task::spawn_blocking(move || query_adb_devices_on_port(&baseline_adb, adb_port))
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|d| d.serial)
                .collect();

        let emit = Arc::new(on_progress);
        emit(WirelessQrProgress {
            session_id: session_id.clone(),
            stage: "waiting".into(),
            detail: "等待手机扫描二维码（设置 → 开发者选项 → 无线调试 → 使用二维码配对设备）…"
                .into(),
            endpoint: None,
            device_serial: None,
        });

        let active_qr_ref = Arc::clone(&self.active_qr);
        tokio::spawn(async move {
            run_qr_pairing_background(
                adb_path,
                adb_port,
                session_id,
                service_name,
                password,
                baseline_serials,
                shutdown_rx,
                emit,
            )
            .await;
            if let Ok(mut guard) = active_qr_ref.lock()
                && guard
                    .as_ref()
                    .is_some_and(|item| item.shutdown_tx.same_channel(&shutdown_tx))
            {
                *guard = None;
            }
        });

        Ok(session)
    }

    /// 使用 Android 11+ 6 位配对码手动配对无线调试设备，配对成功后自动连接（或使用可选调试端点连接）。
    pub async fn pair_wireless_with_code(
        &self,
        app: &AppHandle,
        pairing_endpoint: String,
        pairing_code: String,
        connect_endpoint: Option<String>,
        custom_port: Option<u16>,
    ) -> Result<WirelessActionResult, String> {
        let normalized_pair = normalize_wireless_endpoint(&pairing_endpoint, None)?;
        let normalized_code = normalize_pairing_code(&pairing_code)?;
        let normalized_connect = match connect_endpoint.as_deref().map(str::trim) {
            Some(s) if !s.is_empty() => Some(normalize_wireless_endpoint(s, None)?),
            _ => None,
        };

        let (adb_path, adb_port) = resolve_adb_and_port(app, custom_port).await?;
        let adb_for_base = adb_path.clone();
        let baseline_serials: HashSet<String> = tokio::task::spawn_blocking(move || {
            ensure_adb_server_started(&adb_for_base, adb_port);
            query_adb_devices_on_port(&adb_for_base, adb_port)
        })
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|d| d.serial)
        .collect();

        let pair_output = run_adb_pair_with_recovery(
            &adb_path,
            adb_port,
            &normalized_pair,
            &normalized_code,
            || {},
        )
        .await?;
        let paired_guid = parse_adb_pair_guid(&pair_output);

        let (connected, final_endpoint, message) = if let Some(conn_ep) = normalized_connect {
            match run_adb_connect_once(&adb_path, adb_port, &conn_ep).await {
                Ok(_) => (true, conn_ep.clone(), format!("配对并连接成功：{conn_ep}")),
                Err(err) => (
                    false,
                    normalized_pair.clone(),
                    format!("配对成功，但连接 {conn_ep} 失败：{err}"),
                ),
            }
        } else {
            let target_host = extract_endpoint_host(&normalized_pair).to_string();
            if let Some((conn_ep, _)) = wait_and_auto_connect_after_pair(PostPairConnectCtx {
                adb: &adb_path,
                adb_port,
                target_host: &target_host,
                paired_guid: paired_guid.as_deref(),
                baseline_serials: &baseline_serials,
                mdns_connect_cache: None,
                shutdown_rx: None,
                timeout: Duration::from_secs(4),
            })
            .await
            {
                (
                    true,
                    conn_ep.clone(),
                    format!("配对并自动连接成功：{conn_ep}"),
                )
            } else {
                (
                    false,
                    normalized_pair.clone(),
                    format!(
                        "配对成功（{normalized_pair}）！请在「直连 IP:端口」填入手机无线调试主页面显示的 IP 和调试端口完成连接"
                    ),
                )
            }
        };

        let env = self.list_devices(app, custom_port);
        Ok(WirelessActionResult {
            ok: true,
            endpoint: final_endpoint,
            adb_port,
            message,
            connected,
            env,
        })
    }

    /// 直接连接指定 `IP:端口` 的无线 ADB 设备（仅填 IP 默认补 `:5555`）。
    pub async fn connect_wireless_endpoint(
        &self,
        app: &AppHandle,
        endpoint: String,
        custom_port: Option<u16>,
    ) -> Result<WirelessActionResult, String> {
        let normalized = normalize_wireless_endpoint(&endpoint, Some(5555))?;
        let (adb_path, adb_port) = resolve_adb_and_port(app, custom_port).await?;
        let output = run_adb_connect_with_recovery(&adb_path, adb_port, &normalized).await?;
        let env = self.list_devices(app, custom_port);
        Ok(WirelessActionResult {
            ok: true,
            endpoint: normalized.clone(),
            adb_port,
            message: if output.is_empty() {
                format!("已连接无线设备 {normalized}")
            } else {
                output
            },
            connected: true,
            env,
        })
    }

    /// 重启目标端口上的 ADB 守护进程（常用于解除 macOS 本地网络策略拦截或异常僵死状态）并刷新设备列表。
    pub async fn restart_adb_server(
        &self,
        app: &AppHandle,
        custom_port: Option<u16>,
    ) -> Result<AndroidMirrorEnvironment, String> {
        let (adb_path, adb_port) = resolve_adb_and_port(app, custom_port).await?;
        let adb_clone = adb_path.clone();
        tokio::task::spawn_blocking(move || {
            restart_adb_server_blocking(&adb_clone, adb_port);
        })
        .await
        .map_err(|e| format!("重启 ADB 服务任务中断: {e}"))?;
        Ok(self.list_devices(app, custom_port))
    }

    /// 断开指定的无线 ADB 设备（优先在设备所属 ADB 端口上执行）并刷新设备列表。
    pub async fn disconnect_wireless_device(
        &self,
        app: &AppHandle,
        serial: String,
        device_port: Option<u16>,
        custom_port: Option<u16>,
    ) -> Result<AndroidMirrorEnvironment, String> {
        let target = serial.trim().to_string();
        if target.is_empty() || target.starts_with('-') {
            return Err("无效的设备序列号".into());
        }
        let target_port = device_port.filter(|&p| p > 0).or(custom_port);
        let (adb_path, adb_port) = resolve_adb_and_port(app, target_port).await?;
        let _ = run_adb_checked(&adb_path, adb_port, &["disconnect", &target]).await;
        Ok(self.list_devices(app, custom_port))
    }

    /// 将当前已连接的 USB 设备一键切换为 TCP/IP 无线调试（`adb tcpip 5555` + 读取 Wi-Fi IP + `adb connect`），
    /// 适用于 USB 接口接触不良或 Android 10 及以下老机子。
    pub async fn switch_usb_to_wireless(
        &self,
        app: &AppHandle,
        serial: String,
        adb_port: Option<u16>,
        custom_port: Option<u16>,
        tcp_port: u16,
    ) -> Result<WirelessActionResult, String> {
        let target = serial.trim().to_string();
        if target.is_empty() || target.starts_with('-') {
            return Err("无效的设备序列号".into());
        }
        let safe_tcp_port = if tcp_port < 1024 { 5555 } else { tcp_port };
        let (adb_path, fallback_port) = resolve_adb_and_port(app, custom_port).await?;
        let resolved_port = match adb_port.filter(|&p| p > 0) {
            Some(p) => p,
            None => self
                .list_devices(app, custom_port)
                .devices
                .iter()
                .find(|d| d.serial == target)
                .map(|d| d.adb_port)
                .unwrap_or(fallback_port),
        };

        // 先在重启 adbd 前读取手机当前 Wi-Fi IPv4 地址
        let mut wifi_ip = None;
        if let Ok(route_out) = run_adb_checked(
            &adb_path,
            resolved_port,
            &["-s", &target, "shell", "ip", "route"],
        )
        .await
        {
            wifi_ip = parse_android_wifi_ipv4(&route_out);
        }
        if wifi_ip.is_none()
            && let Ok(addr_out) = run_adb_checked(
                &adb_path,
                resolved_port,
                &[
                    "-s", &target, "shell", "ip", "-f", "inet", "addr", "show", "wlan0",
                ],
            )
            .await
        {
            wifi_ip = parse_android_wifi_ipv4(&addr_out);
        }
        let Some(ip) = wifi_ip else {
            return Err(
                "未检测到设备 Wi-Fi IP，请先将手机连接到与电脑同一局域网 Wi-Fi 后重试".into(),
            );
        };

        let tcp_port_str = safe_tcp_port.to_string();
        run_adb_checked(
            &adb_path,
            resolved_port,
            &["-s", &target, "tcpip", &tcp_port_str],
        )
        .await?;

        let endpoint = format!("{ip}:{safe_tcp_port}");
        let mut last_err = String::new();
        let mut connected = false;
        for attempt in 0..6 {
            tokio::time::sleep(Duration::from_millis(if attempt == 0 { 550 } else { 450 })).await;
            match run_adb_connect_once(&adb_path, resolved_port, &endpoint).await {
                Ok(_) => {
                    connected = true;
                    break;
                }
                Err(err) => {
                    last_err = err;
                }
            }
        }
        if !connected {
            return Err(format!(
                "已开启设备无线端口 {endpoint}，但自动连接失败（{last_err}），请确认手机与电脑在同一 Wi-Fi 后手动直连"
            ));
        }

        let env = self.list_devices(app, custom_port);
        Ok(WirelessActionResult {
            ok: true,
            endpoint: endpoint.clone(),
            adb_port: resolved_port,
            message: format!("已切换为无线连接 {endpoint}，现在可以安全拔掉 USB 线继续调试"),
            connected: true,
            env,
        })
    }

    /// 无线设备断线重连时自动尝试恢复或通过 mDNS 查找该设备变化后的新调试端口。
    pub(super) async fn recover_wireless_serial(
        &self,
        app: &AppHandle,
        adb: &Path,
        adb_port: u16,
        serial: &str,
    ) -> Option<String> {
        let adb_check = adb.to_path_buf();
        let current =
            tokio::task::spawn_blocking(move || query_adb_devices_on_port(&adb_check, adb_port))
                .await
                .unwrap_or_default();
        if current.iter().any(|d| d.serial == serial && d.ready) {
            return Some(serial.to_string());
        }

        // 1. 若旧 serial 本身就是 IP:端口，先尝试直接重连一次（兼容端口未变的短暂休眠断连）
        if !serial.contains("._adb-tls-connect._tcp")
            && run_adb_connect_once(adb, adb_port, serial).await.is_ok()
        {
            return Some(serial.to_string());
        }

        // 2. 若手机重新开关过无线调试导致随机端口变化，先检查在线列表中同前缀或同 IP 的新设备
        let prefix = extract_tls_device_prefix(serial);
        let old_host = (!serial.contains("._adb-tls-connect._tcp"))
            .then(|| extract_endpoint_host(serial).to_string());
        if let Some(found) = current.iter().find(|d| {
            d.ready
                && (prefix.as_deref().is_some_and(|p| d.serial.starts_with(p))
                    || old_host
                        .as_deref()
                        .is_some_and(|h| d.serial.starts_with(&format!("{h}:"))))
        }) {
            return Some(found.serial.clone());
        }

        // 3. 扫描局域网 mDNS `_adb-tls-connect._tcp` 查找同设备的新随机端口并主动连接
        let discovered = self
            .discover_wireless_services(app, Some(adb_port))
            .await
            .unwrap_or_default();
        for svc in discovered {
            let matched = prefix
                .as_deref()
                .is_some_and(|p| svc.service_name.starts_with(p))
                || old_host.as_deref().is_some_and(|h| svc.host == h);
            if matched
                && run_adb_connect_once(adb, adb_port, &svc.endpoint)
                    .await
                    .is_ok()
            {
                return Some(svc.endpoint);
            }
        }
        None
    }

    /// 短窗口扫描局域网 mDNS 中已广播的无线 ADB 服务（`_adb-tls-connect._tcp`），供一键直连。
    pub async fn discover_wireless_services(
        &self,
        app: &AppHandle,
        custom_port: Option<u16>,
    ) -> Result<Vec<WirelessMdnsDevice>, String> {
        let adb_opt = resolve_adb_binary(Some(app)).map(|(p, _)| p);
        let (adb_port, _) = discover_candidate_adb_ports(custom_port);

        tokio::task::spawn_blocking(move || {
            let mut by_endpoint: HashMap<String, WirelessMdnsDevice> = HashMap::new();

            // 1. 通过 mdns-sd 主动 browse 约 1.1 秒捕获局域网广播
            if let Ok(daemon) = ServiceDaemon::new() {
                if let Ok(rx) = daemon.browse(MDNS_CONNECT_TYPE) {
                    let deadline = Instant::now() + Duration::from_millis(1100);
                    while Instant::now() < deadline {
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        match rx.recv_timeout(remaining.min(Duration::from_millis(120))) {
                            Ok(ServiceEvent::ServiceResolved(info)) => {
                                if let Some(ip) = pick_preferred_ip(&info.addresses) {
                                    let endpoint = format_ip_port(ip, info.port);
                                    let service_name = extract_mdns_instance_name(
                                        &info.fullname,
                                        MDNS_CONNECT_TYPE,
                                    );
                                    by_endpoint.insert(
                                        endpoint.clone(),
                                        WirelessMdnsDevice {
                                            service_name,
                                            host: ip.to_string(),
                                            port: info.port,
                                            endpoint,
                                            kind: "connect".into(),
                                        },
                                    );
                                }
                            }
                            Ok(_) => {}
                            Err(_) => {}
                        }
                    }
                    let _ = daemon.stop_browse(MDNS_CONNECT_TYPE);
                }
                let _ = daemon.shutdown();
            }

            // 2. 合并 `adb mdns services` 结果（互补特殊网络路由）
            if let Some(adb) = adb_opt {
                for item in query_adb_mdns_services(&adb, adb_port) {
                    if item.kind == "connect" {
                        by_endpoint.entry(item.endpoint.clone()).or_insert(item);
                    }
                }
            }

            let mut list: Vec<WirelessMdnsDevice> = by_endpoint.into_values().collect();
            list.sort_by(|a, b| a.endpoint.cmp(&b.endpoint));
            list
        })
        .await
        .map_err(|e| format!("扫描局域网无线设备中断: {e}"))
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_qr_pairing_background<F>(
    adb_path: PathBuf,
    adb_port: u16,
    session_id: String,
    service_name: String,
    password: String,
    baseline_serials: HashSet<String>,
    mut shutdown_rx: watch::Receiver<bool>,
    emit: Arc<F>,
) where
    F: Fn(WirelessQrProgress) + Send + Sync + 'static,
{
    let pairing_cache: Arc<Mutex<HashMap<String, WirelessMdnsDevice>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let connect_cache: Arc<Mutex<HashMap<String, WirelessMdnsDevice>>> =
        Arc::new(Mutex::new(HashMap::new()));

    // 启动后台阻塞线程持续接收 mdns-sd 的配对与连接广播
    let mdns_stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mdns_stop_worker = Arc::clone(&mdns_stop);
    let pairing_cache_worker = Arc::clone(&pairing_cache);
    let connect_cache_worker = Arc::clone(&connect_cache);
    let mdns_thread = std::thread::spawn(move || {
        let Ok(daemon) = ServiceDaemon::new() else {
            return;
        };
        let pair_rx = daemon.browse(MDNS_PAIRING_TYPE).ok();
        let conn_rx = daemon.browse(MDNS_CONNECT_TYPE).ok();
        while !mdns_stop_worker.load(std::sync::atomic::Ordering::Relaxed) {
            if let Some(ref rx) = pair_rx {
                while let Ok(evt) = rx.try_recv() {
                    if let ServiceEvent::ServiceResolved(info) = evt
                        && let Some(ip) = pick_preferred_ip(&info.addresses)
                    {
                        let name = extract_mdns_instance_name(&info.fullname, MDNS_PAIRING_TYPE);
                        let endpoint = format_ip_port(ip, info.port);
                        if let Ok(mut guard) = pairing_cache_worker.lock() {
                            guard.insert(
                                name.clone(),
                                WirelessMdnsDevice {
                                    service_name: name,
                                    host: ip.to_string(),
                                    port: info.port,
                                    endpoint,
                                    kind: "pairing".into(),
                                },
                            );
                        }
                    }
                }
            }
            if let Some(ref rx) = conn_rx {
                while let Ok(evt) = rx.try_recv() {
                    if let ServiceEvent::ServiceResolved(info) = evt
                        && let Some(ip) = pick_preferred_ip(&info.addresses)
                    {
                        let name = extract_mdns_instance_name(&info.fullname, MDNS_CONNECT_TYPE);
                        let endpoint = format_ip_port(ip, info.port);
                        if let Ok(mut guard) = connect_cache_worker.lock() {
                            guard.insert(
                                endpoint.clone(),
                                WirelessMdnsDevice {
                                    service_name: name,
                                    host: ip.to_string(),
                                    port: info.port,
                                    endpoint,
                                    kind: "connect".into(),
                                },
                            );
                        }
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(120));
        }
        let _ = daemon.stop_browse(MDNS_PAIRING_TYPE);
        let _ = daemon.stop_browse(MDNS_CONNECT_TYPE);
        let _ = daemon.shutdown();
    });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(QR_SESSION_TIMEOUT_SECS);
    let mut last_adb_mdns_poll = tokio::time::Instant::now() - Duration::from_secs(5);
    let mut matched_pairing: Option<WirelessMdnsDevice> = None;

    while tokio::time::Instant::now() < deadline {
        if *shutdown_rx.borrow() {
            mdns_stop.store(true, std::sync::atomic::Ordering::Relaxed);
            let _ = tokio::task::spawn_blocking(move || {
                let _ = mdns_thread.join();
            })
            .await;
            emit(WirelessQrProgress {
                session_id,
                stage: "cancelled".into(),
                detail: "已取消无线扫码配对".into(),
                endpoint: None,
                device_serial: None,
            });
            return;
        }

        // 1. 先检查 mdns-sd 缓存
        if let Ok(guard) = pairing_cache.lock()
            && let Some(found) = guard.get(&service_name)
        {
            matched_pairing = Some(found.clone());
            break;
        }

        // 2. 每 1.2 秒兜底轮询一次 `adb mdns services`
        if last_adb_mdns_poll.elapsed() >= Duration::from_millis(1200) {
            last_adb_mdns_poll = tokio::time::Instant::now();
            let adb_clone = adb_path.clone();
            let services =
                tokio::task::spawn_blocking(move || query_adb_mdns_services(&adb_clone, adb_port))
                    .await
                    .unwrap_or_default();
            for item in services {
                if item.kind == "connect" {
                    if let Ok(mut guard) = connect_cache.lock() {
                        guard.insert(item.endpoint.clone(), item);
                    }
                } else if item.kind == "pairing" && item.service_name == service_name {
                    matched_pairing = Some(item);
                    break;
                }
            }
            if matched_pairing.is_some() {
                break;
            }
        }

        tokio::select! {
            _ = shutdown_rx.changed() => {}
            _ = tokio::time::sleep(Duration::from_millis(200)) => {}
        }
    }

    let Some(target) = matched_pairing else {
        mdns_stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = tokio::task::spawn_blocking(move || {
            let _ = mdns_thread.join();
        })
        .await;
        emit(WirelessQrProgress {
            session_id,
            stage: "expired".into(),
            detail:
                "二维码已超时，请点击「刷新二维码」重试；若局域网禁用了组播，可切换「配对码配对」"
                    .into(),
            endpoint: None,
            device_serial: None,
        });
        return;
    };

    emit(WirelessQrProgress {
        session_id: session_id.clone(),
        stage: "pairing".into(),
        detail: format!("已发现设备 {}，正在建立加密配对…", target.endpoint),
        endpoint: Some(target.endpoint.clone()),
        device_serial: None,
    });

    let pair_output =
        match run_adb_pair_with_recovery(&adb_path, adb_port, &target.endpoint, &password, || {
            emit(WirelessQrProgress {
                session_id: session_id.clone(),
                stage: "pairing".into(),
                detail: format!(
                    "检测到后台 ADB（:{adb_port}）被本地网络拦截，正在自动重启 ADB 并重试配对…"
                ),
                endpoint: Some(target.endpoint.clone()),
                device_serial: None,
            });
        })
        .await
        {
            Ok(out) => out,
            Err(err) => {
                mdns_stop.store(true, std::sync::atomic::Ordering::Relaxed);
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = mdns_thread.join();
                })
                .await;
                emit(WirelessQrProgress {
                    session_id,
                    stage: "error".into(),
                    detail: err,
                    endpoint: Some(target.endpoint),
                    device_serial: None,
                });
                return;
            }
        };
    let paired_guid = parse_adb_pair_guid(&pair_output);

    emit(WirelessQrProgress {
        session_id: session_id.clone(),
        stage: "connecting".into(),
        detail: format!("配对成功（{}），正在自动连接无线调试端口…", target.host),
        endpoint: Some(target.endpoint.clone()),
        device_serial: None,
    });

    let connected = wait_and_auto_connect_after_pair(PostPairConnectCtx {
        adb: &adb_path,
        adb_port,
        target_host: &target.host,
        paired_guid: paired_guid.as_deref(),
        baseline_serials: &baseline_serials,
        mdns_connect_cache: Some(&connect_cache),
        shutdown_rx: Some(&shutdown_rx),
        timeout: Duration::from_secs(POST_PAIR_CONNECT_WAIT_SECS),
    })
    .await;

    mdns_stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = tokio::task::spawn_blocking(move || {
        let _ = mdns_thread.join();
    })
    .await;

    if *shutdown_rx.borrow() {
        return;
    }

    if let Some((conn_endpoint, serial)) = connected {
        emit(WirelessQrProgress {
            session_id,
            stage: "connected".into(),
            detail: format!("无线设备已配对并连接就绪（{conn_endpoint}）"),
            endpoint: Some(conn_endpoint),
            device_serial: serial,
        });
    } else {
        emit(WirelessQrProgress {
            session_id,
            stage: "paired_manual_connect".into(),
            detail: format!(
                "配对已成功（{}），但未自动捕获调试连接端口；请在「直连 IP:端口」输入手机无线调试主页面显示的 IP 和端口即可连接",
                target.host
            ),
            endpoint: Some(target.host),
            device_serial: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_standard_adb_wifi_qr_payload_and_validates_endpoints() {
        assert_eq!(
            build_adb_wifi_qr_payload("peek-adb-12345abcde", "PassWord9988"),
            "WIFI:T:ADB;S:peek-adb-12345abcde;P:PassWord9988;;"
        );

        assert_eq!(
            normalize_wireless_endpoint(" 192.168.1.25:37841 ", None).unwrap(),
            "192.168.1.25:37841"
        );
        assert_eq!(
            normalize_wireless_endpoint("192.168.1.25", Some(5555)).unwrap(),
            "192.168.1.25:5555"
        );
        assert_eq!(
            normalize_wireless_endpoint("[fe80::1]:40123", None).unwrap(),
            "[fe80::1]:40123"
        );
        assert!(normalize_wireless_endpoint("192.168.1.25", None).is_err());
        assert!(normalize_wireless_endpoint("-s evil:5555", Some(5555)).is_err());
        assert!(normalize_wireless_endpoint("192.168.1.25:0", None).is_err());
        assert!(normalize_wireless_endpoint("192.168.1.25:70000", None).is_err());

        assert_eq!(normalize_pairing_code("482 916").unwrap(), "482916");
        assert!(normalize_pairing_code("-bad").is_err());
        assert!(normalize_pairing_code("123;rm").is_err());
    }

    #[test]
    fn parses_adb_mdns_services_and_command_outcomes() {
        let sample = "\
List of discovered mdns services
peek-adb-k8x2m4q9w3\t_adb-tls-pairing._tcp\t192.168.1.25:37841
adb-28191FDHNHXRST-abc123\t_adb-tls-connect._tcp.\t192.168.1.25:41235
other-service\t_http._tcp\t192.168.1.2:80
";
        let list = parse_adb_mdns_services_output(sample);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].service_name, "peek-adb-k8x2m4q9w3");
        assert_eq!(list[0].kind, "pairing");
        assert_eq!(list[0].host, "192.168.1.25");
        assert_eq!(list[0].port, 37841);
        assert_eq!(list[1].kind, "connect");
        assert_eq!(list[1].endpoint, "192.168.1.25:41235");

        assert!(is_adb_pair_success(
            "Successfully paired to 192.168.1.25:37841 [guid=adb-28191FDHNHXRST-abc123]"
        ));
        assert_eq!(
            parse_adb_pair_guid(
                "Successfully paired to 192.168.1.25:37841 [guid=adb-28191FDHNHXRST-abc123]"
            ),
            Some("adb-28191FDHNHXRST-abc123".into())
        );
        assert!(!is_adb_pair_success(
            "Failed: Wrong password or connection was dropped."
        ));

        let route_sample = "\
10.0.0.0/24 dev rmnet0 proto kernel scope link src 10.0.0.8
192.168.31.0/24 dev wlan0 proto kernel scope link src 192.168.31.88
";
        assert_eq!(
            parse_android_wifi_ipv4(route_sample),
            Some("192.168.31.88".into())
        );
        let addr_sample = "\
23: wlan0: <BROADCAST,MULTICAST,UP,LOWER_UP>
    inet 192.168.1.42/24 brd 192.168.1.255 scope global wlan0
";
        assert_eq!(
            parse_android_wifi_ipv4(addr_sample),
            Some("192.168.1.42".into())
        );
        assert_eq!(
            parse_android_wifi_ipv4("inet 127.0.0.1/8 scope host lo\n"),
            None
        );
        assert_eq!(
            extract_tls_device_prefix("adb-28191FDHNHXRST-abc123._adb-tls-connect._tcp"),
            Some("adb-28191FDHNHXRST-".into())
        );

        let adb_log = "\
11-30 16:10:12.870 2501 W adb : network.cpp:149 failed to connect to '192.168.13.128:40255': No route to host
11-30 16:10:12.871 2501 E adb : pairing_client.cpp:133 Failed to start pairing connection client [failed to connect to '192.168.13.128:40255': No route to host]
";
        assert_eq!(
            extract_adb_pair_failure_from_log(adb_log, "192.168.13.128:40255"),
            Some("failed to connect to '192.168.13.128:40255': No route to host".into())
        );

        assert!(is_local_network_blocked_error(
            "failed to connect to '192.168.13.128:40255': No route to host"
        ));
        assert!(is_local_network_blocked_error("Host is down"));
        assert!(is_local_network_blocked_error("Operation not permitted"));
        assert!(!is_local_network_blocked_error("Connection refused"));

        let mac_self_blocked = format_adb_pair_protocol_fault_message(
            5038,
            "192.168.13.128:40255",
            "protocol fault",
            Some("failed to connect to '192.168.13.128:40255': No route to host"),
            true,
            false,
            false,
        );
        assert!(mac_self_blocked.contains("本地网络"));
        let mac_retry_still_blocked = format_adb_pair_protocol_fault_message(
            5038,
            "192.168.13.128:40255",
            "protocol fault",
            Some("failed to connect to '192.168.13.128:40255': No route to host"),
            true,
            true,
            true,
        );
        assert!(mac_retry_still_blocked.contains("已自动重启后台 ADB"));
        assert!(mac_retry_still_blocked.contains("本地网络"));

        assert!(is_adb_connect_success("connected to 192.168.1.25:41235"));
        assert!(is_adb_connect_success(
            "already connected to 192.168.1.25:41235"
        ));
        assert!(!is_adb_connect_success(
            "failed to connect to '192.168.1.25:41235': Connection refused"
        ));
        assert!(!is_adb_connect_success(
            "cannot connect to 192.168.1.25:5555"
        ));
    }
}
