//! Android 与 iOS 多方案扩展抓包控制与配置生成引擎。
//!
//! Android 支持 4 套方案：
//! 1. USB 一键系统代理（`adb reverse` + `settings put global http_proxy`，零手机 App）；
//! 2. VPN 全流量转发协同（SOCKS5/HTTP + 可选 `adb reverse` 隧道，专治 Flutter 与忽略系统代理 App）；
//! 3. Root 系统证书一键安装与卸载（兼容 Android <= 13 与 Android 14+ Conscrypt APEX tmpfs 挂载）；
//! 4. 免证书 Frida SSL/OkHttp/Flutter Hook 回传脚本 & eCapture (eBPF) 命令。
//!
//! iOS 支持 4 套方案：
//! 1. macOS Xcode iOS Simulator 一键注入根 CA（`xcrun simctl keychain add-root-cert`）；
//! 2. Wi-Fi 系统代理 / PAC 自动代理 + Safari 扫码一键装 `.mobileconfig` 描述文件；
//! 3. iOS VPN 代理客户端协同（Shadowrocket / Surge / Stash / Quantumult X / Clash，SOCKS5+HTTP）；
//! 4. 免证书透传 + `rvictl` 与越狱/Gadget Frida BoringSSL 回传脚本。

use super::CaInfo;
use crate::mirror;
use base64::{Engine, engine::general_purpose::STANDARD as BASE64_STD};
use serde::Serialize;
use std::process::Command;
use tauri::AppHandle;

/// Android 单台设备的抓包能力探测状态。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AndroidCaptureDeviceStatus {
    pub serial: String,
    pub model: String,
    pub api_level: Option<u32>,
    pub android_release: Option<String>,
    pub rooted: bool,
    pub root_method: Option<String>,
    pub global_http_proxy: Option<String>,
    pub reverse_active: bool,
    pub system_ca_installed: bool,
    pub system_ca_path: Option<String>,
}

/// Android 一键操作执行结果。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileActionResult {
    pub ok: bool,
    pub message: String,
    pub detail: Option<String>,
}

/// macOS 本机正在运行的 iOS Simulator 设备信息。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IosSimulatorInfo {
    pub udid: String,
    pub name: String,
    pub runtime: String,
    pub state: String,
}

/// iOS 抓包本机环境状态。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IosCaptureEnvironment {
    pub is_macos: bool,
    pub simctl_available: bool,
    pub rvictl_available: bool,
    pub booted_simulators: Vec<IosSimulatorInfo>,
}

/// 针对 Android 与 iOS 各方案生成的即用配置、二维码载荷与脚本。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MobileCaptureGuides {
    pub host: String,
    pub port: u16,
    pub portal_url: String,
    pub ios_mobileconfig_url: String,
    pub android_cer_url: String,
    pub android_system_ca_url: String,
    pub pac_url: String,
    pub ingest_url: String,
    pub socks5_uri: String,
    pub http_proxy_uri: String,
    pub android_vpn_config: String,
    pub ios_vpn_configs: IosVpnConfigSnippets,
    pub android_frida_script: String,
    pub android_ebpf_command: String,
    pub ios_frida_script: String,
    pub ios_rvictl_command: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IosVpnConfigSnippets {
    pub shadowrocket_uri: String,
    pub surge_stash_line: String,
    pub clash_yaml: String,
    pub quantumult_x_line: String,
}

fn run_adb(
    app: Option<&AppHandle>,
    serial: &str,
    adb_port: Option<u16>,
    args: &[&str],
) -> Result<String, String> {
    let (adb_bin, _) = mirror::resolve_adb_binary(app).ok_or_else(|| {
        "未检测到本机 adb，请先在投屏设置或环境变量中配置 Android Platform Tools".to_owned()
    })?;
    let mut cmd = Command::new(adb_bin);
    if let Some(port) = adb_port {
        cmd.args(["-P", &port.to_string()]);
    }
    cmd.args(["-s", serial]);
    cmd.args(args);
    let output = cmd
        .output()
        .map_err(|e| format!("执行 adb 命令失败: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if output.status.success() {
        Ok(stdout)
    } else {
        let msg = if !stderr.is_empty() { stderr } else { stdout };
        Err(if msg.is_empty() {
            format!("adb 退出码 {:?}", output.status.code())
        } else {
            msg
        })
    }
}

/// 探测指定 Android 设备的 API 版本、Root 状态、当前代理配置与系统证书安装状态。
pub fn inspect_android_device(
    app: Option<&AppHandle>,
    serial: &str,
    adb_port: Option<u16>,
    proxy_port: u16,
    ca_info: &CaInfo,
) -> Result<AndroidCaptureDeviceStatus, String> {
    let model = run_adb(
        app,
        serial,
        adb_port,
        &["shell", "getprop", "ro.product.model"],
    )
    .unwrap_or_else(|_| serial.to_owned());
    let api_level = run_adb(
        app,
        serial,
        adb_port,
        &["shell", "getprop", "ro.build.version.sdk"],
    )
    .ok()
    .and_then(|s| s.trim().parse::<u32>().ok());
    let android_release = run_adb(
        app,
        serial,
        adb_port,
        &["shell", "getprop", "ro.build.version.release"],
    )
    .ok()
    .filter(|s| !s.is_empty());

    // 探测 Root 能力（优先直接 shell uid=0，其次 su -c id，再次 su 0 id）
    let (rooted, root_method) = detect_android_root(app, serial, adb_port);

    let global_http_proxy = run_adb(
        app,
        serial,
        adb_port,
        &["shell", "settings", "get", "global", "http_proxy"],
    )
    .ok()
    .map(|s| s.trim().to_owned())
    .filter(|s| !s.is_empty() && s != "null" && s != ":0");

    let reverse_list = run_adb(app, serial, adb_port, &["reverse", "--list"]).unwrap_or_default();
    let port_marker = format!("tcp:{proxy_port}");
    let reverse_active = reverse_list.contains(&port_marker);

    // 检查系统证书目录（兼容 Android 14+ Conscrypt APEX 与传统 /system/etc/security/cacerts）
    let ca_filename = &ca_info.android_system_filename;
    let apex_path = format!("/apex/com.android.conscrypt/cacerts/{ca_filename}");
    let system_path = format!("/system/etc/security/cacerts/{ca_filename}");
    let check_cmd = format!(
        "if [ -f '{apex_path}' ]; then echo '{apex_path}'; elif [ -f '{system_path}' ]; then echo '{system_path}'; fi"
    );
    let found_path = run_adb(app, serial, adb_port, &["shell", &check_cmd])
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    Ok(AndroidCaptureDeviceStatus {
        serial: serial.to_owned(),
        model,
        api_level,
        android_release,
        rooted,
        root_method,
        global_http_proxy,
        reverse_active,
        system_ca_installed: found_path.is_some(),
        system_ca_path: found_path,
    })
}

fn detect_android_root(
    app: Option<&AppHandle>,
    serial: &str,
    adb_port: Option<u16>,
) -> (bool, Option<String>) {
    if let Ok(id_out) = run_adb(app, serial, adb_port, &["shell", "id"])
        && id_out.contains("uid=0(")
    {
        return (true, Some("adbd-root".into()));
    }
    if let Ok(id_out) = run_adb(app, serial, adb_port, &["shell", "su", "-c", "id"])
        && id_out.contains("uid=0(")
    {
        return (true, Some("su -c".into()));
    }
    if let Ok(id_out) = run_adb(app, serial, adb_port, &["shell", "su", "0", "id"])
        && id_out.contains("uid=0(")
    {
        return (true, Some("su 0".into()));
    }
    (false, None)
}

fn run_adb_root_shell(
    app: Option<&AppHandle>,
    serial: &str,
    adb_port: Option<u16>,
    root_method: &str,
    script: &str,
) -> Result<String, String> {
    match root_method {
        "adbd-root" => run_adb(app, serial, adb_port, &["shell", script]),
        "su 0" => run_adb(
            app,
            serial,
            adb_port,
            &["shell", "su", "0", "sh", "-c", script],
        ),
        _ => run_adb(app, serial, adb_port, &["shell", "su", "-c", script]),
    }
}

/// 方案 A1：开启 Android USB 一键代理（建立 `adb reverse` 并写入全局 `http_proxy`）。
pub fn enable_android_usb_proxy(
    app: Option<&AppHandle>,
    serial: &str,
    adb_port: Option<u16>,
    proxy_port: u16,
) -> Result<MobileActionResult, String> {
    let spec = format!("tcp:{proxy_port}");
    run_adb(app, serial, adb_port, &["reverse", &spec, &spec])?;
    let proxy_val = format!("127.0.0.1:{proxy_port}");
    run_adb(
        app,
        serial,
        adb_port,
        &[
            "shell",
            "settings",
            "put",
            "global",
            "http_proxy",
            &proxy_val,
        ],
    )?;
    Ok(MobileActionResult {
        ok: true,
        message: format!("已为设备开启 USB 代理（127.0.0.1:{proxy_port}）并建立反向隧道"),
        detail: Some(
            "原生 Android / WebView / Chrome 流量将直接经 USB 转发到本机；若需抓取默认忽略系统代理的 Flutter 流量，请配合下方 VPN 伴侣方案。".into(),
        ),
    })
}

/// 方案 A1：关闭并清理 Android USB 代理与反向隧道。
pub fn disable_android_usb_proxy(
    app: Option<&AppHandle>,
    serial: &str,
    adb_port: Option<u16>,
    proxy_port: u16,
) -> Result<MobileActionResult, String> {
    let _ = run_adb(
        app,
        serial,
        adb_port,
        &["shell", "settings", "put", "global", "http_proxy", ":0"],
    );
    let _ = run_adb(
        app,
        serial,
        adb_port,
        &["shell", "settings", "delete", "global", "http_proxy"],
    );
    let spec = format!("tcp:{proxy_port}");
    let _ = run_adb(app, serial, adb_port, &["reverse", "--remove", &spec]);
    Ok(MobileActionResult {
        ok: true,
        message: "已还原 Android 全局系统代理并移除 USB 反向隧道".into(),
        detail: None,
    })
}

/// 方案 A2：为 Android 伴侣 VPN / 开源 VPN 客户端单独开启或关闭 `adb reverse` 隧道（不修改系统 http_proxy）。
pub fn toggle_android_vpn_tunnel(
    app: Option<&AppHandle>,
    serial: &str,
    adb_port: Option<u16>,
    proxy_port: u16,
    enable: bool,
) -> Result<MobileActionResult, String> {
    let spec = format!("tcp:{proxy_port}");
    if enable {
        run_adb(app, serial, adb_port, &["reverse", &spec, &spec])?;
        Ok(MobileActionResult {
            ok: true,
            message: format!("已建立 USB 隧道：手机 VPN 转发至 127.0.0.1:{proxy_port} 即可直达桌面端"),
            detail: Some(
                "手机侧 VPN 客户端（SOCKS5 或 HTTP 代理）地址填 127.0.0.1、端口填当前抓包端口，无需手机和电脑处于同一 Wi-Fi。".into(),
            ),
        })
    } else {
        let _ = run_adb(app, serial, adb_port, &["reverse", "--remove", &spec]);
        Ok(MobileActionResult {
            ok: true,
            message: "已关闭 Android USB VPN 反向隧道".into(),
            detail: None,
        })
    }
}

/// 方案 A3：将 Peek 根 CA 一键安装到已 Root Android 设备的系统信任存储（支持 Android 14+ Conscrypt tmpfs 无损挂载）。
pub fn install_android_root_ca(
    app: Option<&AppHandle>,
    serial: &str,
    adb_port: Option<u16>,
    ca_info: &CaInfo,
) -> Result<MobileActionResult, String> {
    let (rooted, root_method) = detect_android_root(app, serial, adb_port);
    let Some(method) = root_method.filter(|_| rooted) else {
        return Err("当前设备未检测到 Root 权限（uid=0 / su），无法写入系统证书区；非 Root 设备请使用应用内 network_security_config 配置信任用户证书或使用免证书透传模式。".into());
    };

    let api_level = run_adb(
        app,
        serial,
        adb_port,
        &["shell", "getprop", "ro.build.version.sdk"],
    )
    .ok()
    .and_then(|s| s.trim().parse::<u32>().ok())
    .unwrap_or(30);

    let filename = &ca_info.android_system_filename;
    let tmp_remote = format!("/data/local/tmp/{filename}");
    run_adb(
        app,
        serial,
        adb_port,
        &["push", &ca_info.android_file_path, &tmp_remote],
    )?;

    // 采用不破坏系统分区的 tmpfs overlay 思路（Android 14+ 挂载到 /apex/com.android.conscrypt/cacerts，低版本挂载到 /system/etc/security/cacerts）
    let target_dir = if api_level >= 34 {
        "/apex/com.android.conscrypt/cacerts"
    } else {
        "/system/etc/security/cacerts"
    };
    let script = format!(
        r#"set -e
TARGET_DIR="{target_dir}"
CERT_NAME="{filename}"
TMP_CERT="{tmp_remote}"
STAGE="/data/local/tmp/peek-cacerts-stage"
rm -rf "$STAGE"
mkdir -p "$STAGE"
cp -a "$TARGET_DIR"/. "$STAGE"/
cp "$TMP_CERT" "$STAGE/$CERT_NAME"
chmod 644 "$STAGE/$CERT_NAME"
chown root:root "$STAGE/$CERT_NAME" 2>/dev/null || true
if ! mount | grep -q " $TARGET_DIR "; then
  mount -t tmpfs tmpfs "$TARGET_DIR"
fi
cp -a "$STAGE"/. "$TARGET_DIR"/
chmod 644 "$TARGET_DIR/$CERT_NAME"
chcon u:object_r:system_file:s0 "$TARGET_DIR/$CERT_NAME" 2>/dev/null || true
rm -rf "$STAGE" "$TMP_CERT"
echo "INSTALLED:$TARGET_DIR/$CERT_NAME"
"#
    );

    let out = run_adb_root_shell(app, serial, adb_port, &method, &script)?;
    Ok(MobileActionResult {
        ok: true,
        message: format!("已以无损 tmpfs 方式注入系统根证书至 {target_dir}/{filename}"),
        detail: Some(format!(
            "API {api_level}（{method}）。重启手机后系统分区自动恢复纯净；请重启待抓包的目标 App 以加载新系统证书。\n{out}"
        )),
    })
}

/// 方案 A3：从已 Root Android 设备的系统信任目录移除 Peek 根证书。
pub fn uninstall_android_root_ca(
    app: Option<&AppHandle>,
    serial: &str,
    adb_port: Option<u16>,
    ca_info: &CaInfo,
) -> Result<MobileActionResult, String> {
    let (rooted, root_method) = detect_android_root(app, serial, adb_port);
    let Some(method) = root_method.filter(|_| rooted) else {
        return Err("当前设备未检测到 Root 权限，无法卸载系统证书".into());
    };
    let filename = &ca_info.android_system_filename;
    let script = format!(
        r#"rm -f "/apex/com.android.conscrypt/cacerts/{filename}" "/system/etc/security/cacerts/{filename}" 2>/dev/null || true
echo "REMOVED"
"#
    );
    let _ = run_adb_root_shell(app, serial, adb_port, &method, &script)?;
    Ok(MobileActionResult {
        ok: true,
        message: format!("已移除系统证书 {filename}（重启目标 App 后生效）"),
        detail: None,
    })
}

/// 探测 iOS 抓包环境（macOS 下的 Xcode Simulator 与 `rvictl`）。
pub fn inspect_ios_environment() -> IosCaptureEnvironment {
    #[cfg(not(target_os = "macos"))]
    {
        return IosCaptureEnvironment {
            is_macos: false,
            simctl_available: false,
            rvictl_available: false,
            booted_simulators: Vec::new(),
        };
    }

    #[cfg(target_os = "macos")]
    {
        let rvictl_available = Command::new("which")
            .arg("rvictl")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);

        let sim_output = Command::new("xcrun")
            .args(["simctl", "list", "devices", "booted", "-j"])
            .output();

        let Ok(output) = sim_output else {
            return IosCaptureEnvironment {
                is_macos: true,
                simctl_available: false,
                rvictl_available,
                booted_simulators: Vec::new(),
            };
        };

        if !output.status.success() {
            return IosCaptureEnvironment {
                is_macos: true,
                simctl_available: false,
                rvictl_available,
                booted_simulators: Vec::new(),
            };
        }

        let booted_simulators = parse_simctl_booted_devices(&output.stdout);
        IosCaptureEnvironment {
            is_macos: true,
            simctl_available: true,
            rvictl_available,
            booted_simulators,
        }
    }
}

pub fn parse_simctl_booted_devices(json_bytes: &[u8]) -> Vec<IosSimulatorInfo> {
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(json_bytes) else {
        return Vec::new();
    };
    let Some(devices_map) = val["devices"].as_object() else {
        return Vec::new();
    };
    let mut list = Vec::new();
    for (runtime_key, items) in devices_map {
        let runtime = runtime_key
            .rsplit('.')
            .next()
            .unwrap_or(runtime_key)
            .replace('-', " ");
        let Some(arr) = items.as_array() else {
            continue;
        };
        for item in arr {
            let state = item["state"].as_str().unwrap_or("");
            if !state.eq_ignore_ascii_case("Booted") {
                continue;
            }
            let Some(udid) = item["udid"].as_str() else {
                continue;
            };
            let name = item["name"].as_str().unwrap_or("iOS Simulator").to_owned();
            list.push(IosSimulatorInfo {
                udid: udid.to_owned(),
                name,
                runtime: runtime.clone(),
                state: state.to_owned(),
            });
        }
    }
    list.sort_by(|a, b| a.name.cmp(&b.name));
    list
}

/// 方案 I1（macOS）：向运行中的 iOS 模拟器一键注入根 CA 证书。
pub fn install_ios_simulator_ca(
    udid: &str,
    ca_info: &CaInfo,
) -> Result<MobileActionResult, String> {
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (udid, ca_info);
        return Err("iOS 模拟器证书注入仅支持在 macOS 上运行".into());
    }

    #[cfg(target_os = "macos")]
    {
        let target = if udid.trim().is_empty() {
            "booted"
        } else {
            udid.trim()
        };
        let output = Command::new("xcrun")
            .args([
                "simctl",
                "keychain",
                target,
                "add-root-cert",
                &ca_info.cer_path,
            ])
            .output()
            .map_err(|e| format!("执行 xcrun simctl 失败: {e}"))?;
        if output.status.success() {
            Ok(MobileActionResult {
                ok: true,
                message: format!("已将 Peek 根 CA 注入到 iOS 模拟器 ({target}) 信任钥匙串"),
                detail: Some(
                    "iOS 模拟器自动复用宿主机 macOS 系统网络；如果抓包模拟器 HTTPS，请将 macOS 系统代理指向当前端口或在 Flutter 中配置代理即可。".into(),
                ),
            })
        } else {
            let err = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            Err(if err.is_empty() {
                "simctl add-root-cert 执行失败".into()
            } else {
                err
            })
        }
    }
}

/// 生成面向 Android 和 iOS 多方案的即用配置、URI、Frida 无证书回传脚本与 eBPF 命令。
pub fn build_mobile_capture_guides(
    lan_host: &str,
    port: u16,
    ca_info: &CaInfo,
) -> MobileCaptureGuides {
    let host = if lan_host.trim().is_empty() {
        "127.0.0.1"
    } else {
        lan_host.trim()
    };
    let portal_url = format!("http://{host}:{port}/ca");
    let ios_mobileconfig_url = format!("http://{host}:{port}/ca.mobileconfig");
    let android_cer_url = format!("http://{host}:{port}/ca.cer");
    let android_system_ca_url = format!("http://{host}:{port}/{}", ca_info.android_system_filename);
    let pac_url = format!("http://{host}:{port}/proxy.pac");
    let ingest_url = format!("http://{host}:{port}/_peek/ingest");
    let socks5_uri = format!("socks5://{host}:{port}");
    let http_proxy_uri = format!("http://{host}:{port}");

    // Shadowrocket 通用 socks://base64(user:pass@host:port)#remark 链接格式
    let sr_b64 = BASE64_STD.encode(format!(":{host}:{port}"));
    let shadowrocket_uri = format!("socks://{sr_b64}#PeekDesktop");
    let surge_stash_line = format!("PeekDesktop = socks5, {host}, {port}");
    let quantumult_x_line =
        format!("socks5={host}:{port}, fast-open=false, udp-relay=false, tag=PeekDesktop");
    let clash_yaml = format!(
        r#"proxies:
  - name: "PeekDesktop"
    type: socks5
    server: {host}
    port: {port}

proxy-groups:
  - name: "Capture"
    type: select
    proxies:
      - "PeekDesktop"
      - DIRECT

rules:
  - MATCH,Capture"#
    );

    let android_vpn_config = format!(
        r#"# 方式一（推荐 - 局域网全流量 / Flutter VPN 转发）
# 适用于：Peek Android VPN 伴侣 / NekoBox / Sing-box / Clash Meta / SocksDroid
协议类型: SOCKS5（也兼容 HTTP）
服务器地址: {host}
端口: {port}
认证: 无

# 方式二（USB 零 Wi-Fi 隔离模式）
# 先点击上方「开启 USB VPN 隧道」(adb reverse tcp:{port} tcp:{port})
服务器地址: 127.0.0.1
端口: {port}

# Sing-box / NekoBox 出站 JSON 片段:
{{
  "type": "socks",
  "tag": "peek-desktop",
  "server": "{host}",
  "server_port": {port},
  "version": "5"
}}"#
    );

    let android_frida_script = format!(
        r#"// Peek Desktop Android 免证书抓包回传脚本（Frida）
// 用法：
//   1. 先在 Peek 桌面端开启「USB 反向隧道」（adb reverse tcp:{port} tcp:{port}）或填局域网地址
//   2. 运行: frida -U -f <目标包名> -l peek-android-nocert.js
// 原理：直接 Hook 应用进程内的 OkHttp3 / HttpURLConnection 明文请求并 POST 至 Peek 本地回传接口，无需安装任何 CA 证书、免疫 SSL Pinning。

const INGEST_ENDPOINT = "http://127.0.0.1:{port}/_peek/ingest"; // 无线环境可改为 "{ingest_url}"

function postToPeek(record) {{
  try {{
    const URL = Java.use("java.net.URL");
    const OutputStreamWriter = Java.use("java.io.OutputStreamWriter");
    const conn = Java.cast(URL.$new(INGEST_ENDPOINT).openConnection(), Java.use("java.net.HttpURLConnection"));
    conn.setRequestMethod("POST");
    conn.setConnectTimeout(1500);
    conn.setReadTimeout(1500);
    conn.setDoOutput(true);
    conn.setRequestProperty("Content-Type", "application/json; charset=utf-8");
    const writer = OutputStreamWriter.$new(conn.getOutputStream(), "UTF-8");
    writer.write(JSON.stringify(record));
    writer.flush();
    writer.close();
    conn.getResponseCode();
    conn.disconnect();
  }} catch (e) {{
    console.log("[PeekIngest] send failed:", e);
  }}
}}

Java.perform(function () {{
  try {{
    const RealCall = Java.use("okhttp3.internal.connection.RealCall");
    const Buffer = Java.use("okio.Buffer");
    const origExec = RealCall.getResponseWithInterceptorChain$okhttp;
    origExec.implementation = function () {{
      const start = Date.now();
      const req = this.request();
      const url = req.url().toString();
      if (url.indexOf("/_peek/ingest") !== -1) {{
        return origExec.call(this);
      }}
      const method = req.method();
      const reqHeaders = [];
      const h = req.headers();
      for (let i = 0; i < h.size(); i++) {{
        reqHeaders.push([h.name(i), h.value(i)]);
      }}
      let reqBody = "";
      try {{
        if (req.body() !== null) {{
          const buf = Buffer.$new();
          req.body().writeTo(buf);
          reqBody = buf.readUtf8();
        }}
      }} catch (_) {{}}

      const resp = origExec.call(this);
      const durationMs = Date.now() - start;
      const respHeaders = [];
      const rh = resp.headers();
      for (let i = 0; i < rh.size(); i++) {{
        respHeaders.push([rh.name(i), rh.value(i)]);
      }}
      let respBody = "";
      try {{
        respBody = resp.peekBody(512 * 1024).string();
      }} catch (_) {{}}

      postToPeek({{
        source: "frida-android",
        method: method,
        url: url,
        requestHeaders: reqHeaders,
        requestBody: reqBody,
        status: resp.code(),
        responseHeaders: respHeaders,
        responseBody: respBody,
        durationMs: durationMs
      }});
      return resp;
    }};
    console.log("[PeekIngest] OkHttp3 免证书 Hook 已挂载 -> " + INGEST_ENDPOINT);
  }} catch (e) {{
    console.log("[PeekIngest] 未检测到 OkHttp3（可改用 eCapture / BoringSSL Hook）:", e);
  }}
}});
"#
    );

    let android_ebpf_command =
        r#"# Android Root 免证书 eBPF 抓包（基于开源 eCapture，无需 CA 证书与改包）
# 前置：已 Root Android 手机 + 内核 >= 5.4（支持 BTF/uprobe）
# 1) 推送 arm64 版 ecapture 到设备：
adb push ecapture /data/local/tmp/ecapture && adb shell chmod +x /data/local/tmp/ecapture

# 2) 免证书直接捕获系统 BoringSSL / OpenSSL 明文 HTTPS：
adb shell "su -c '/data/local/tmp/ecapture tls --androidver=14 -m text'"

# 3) 或导出 SSLKEYLOG / PCAPNG 离线分析：
adb shell "su -c '/data/local/tmp/ecapture tls -m pcap -i wlan0 -w /data/local/tmp/capture.pcapng'"
adb pull /data/local/tmp/capture.pcapng ."#
            .to_owned();

    let ios_frida_script = format!(
        r#"// Peek Desktop iOS 免证书抓包回传脚本（Frida - NSURLSession / CFNetwork）
// 用法：frida -U -f <BundleID> -l peek-ios-nocert.js
// 原理：直接拦截 Objective-C NSURLSession 请求与响应回调并回传到 Peek 桌面端，无需安装描述文件、免疫 SSL Pinning。

const INGEST_ENDPOINT = "{ingest_url}";

function sendToPeek(payload) {{
  try {{
    const NSURL = ObjC.classes.NSURL;
    const NSMutableURLRequest = ObjC.classes.NSMutableURLRequest;
    const NSString = ObjC.classes.NSString;
    const NSURLSession = ObjC.classes.NSURLSession;
    const url = NSURL.URLWithString_(INGEST_ENDPOINT);
    const req = NSMutableURLRequest.requestWithURL_(url);
    req.setHTTPMethod_("POST");
    req.setValue_forHTTPHeaderField_("application/json; charset=utf-8", "Content-Type");
    const jsonStr = NSString.stringWithString_(JSON.stringify(payload));
    req.setHTTPBody_(jsonStr.dataUsingEncoding_(4));
    const task = NSURLSession.sharedSession().dataTaskWithRequest_(req);
    task.resume();
  }} catch (e) {{
    console.log("[PeekIngest] iOS send failed:", e);
  }}
}}

if (ObjC.available) {{
  const NSURLSession = ObjC.classes.NSURLSession;
  const hook = NSURLSession["- dataTaskWithRequest:completionHandler:"];
  if (hook) {{
    Interceptor.attach(hook.implementation, {{
      onEnter(args) {{
        const req = new ObjC.Object(args[2]);
        const url = req.URL().absoluteString().toString();
        if (url.indexOf("/_peek/ingest") !== -1) return;
        const method = req.HTTPMethod() ? req.HTTPMethod().toString() : "GET";
        const started = Date.now();
        const reqHeaders = [];
        const dict = req.allHTTPHeaderFields();
        if (dict) {{
          const keys = dict.allKeys();
          for (let i = 0; i < keys.count(); i++) {{
            const k = keys.objectAtIndex_(i).toString();
            reqHeaders.push([k, dict.objectForKey_(k).toString()]);
          }}
        }}
        let reqBody = "";
        const bodyData = req.HTTPBody();
        if (bodyData) {{
          const s = ObjC.classes.NSString.alloc().initWithData_encoding_(bodyData, 4);
          if (s) reqBody = s.toString();
        }}
        const block = new ObjC.Block(args[3]);
        const origImpl = block.implementation;
        block.implementation = function (data, response, error) {{
          let status = 0;
          let respBody = "";
          if (response && response.respondsToSelector_(ObjC.selector("statusCode"))) {{
            status = Number(response.statusCode());
          }}
          if (data) {{
            const s = ObjC.classes.NSString.alloc().initWithData_encoding_(data, 4);
            if (s) respBody = s.toString();
          }}
          sendToPeek({{
            source: "frida-ios",
            method,
            url,
            requestHeaders: reqHeaders,
            requestBody: reqBody,
            status: status || undefined,
            responseBody: respBody,
            error: error ? error.localizedDescription().toString() : undefined,
            durationMs: Date.now() - started
          }});
          return origImpl(data, response, error);
        }};
      }}
    }});
    console.log("[PeekIngest] iOS NSURLSession 免证书 Hook 已挂载 -> " + INGEST_ENDPOINT);
  }}
}}
"#
    );

    let ios_rvictl_command =
        r#"# macOS 原生 iOS USB 全网卡抓包（rvictl，无需越狱与描述文件，可捕获 L3/L4 与 SNI）
# 1) 查询通过 USB 连接的 iPhone UDID：
xcrun xctrace list devices

# 2) 为该设备创建虚拟网卡 rvi0：
rvictl -s <IPHONE_UDID>

# 3) 抓取 HTTP/TLS 握手流量（可用 Wireshark 或 tcpdump 查看）：
sudo tcpdump -i rvi0 -n -w ios-capture.pcap

# 4) 结束抓包后卸载虚拟网卡：
rvictl -x <IPHONE_UDID>"#
            .to_owned();

    MobileCaptureGuides {
        host: host.to_owned(),
        port,
        portal_url,
        ios_mobileconfig_url,
        android_cer_url,
        android_system_ca_url,
        pac_url,
        ingest_url,
        socks5_uri,
        http_proxy_uri,
        android_vpn_config,
        ios_vpn_configs: IosVpnConfigSnippets {
            shadowrocket_uri,
            surge_stash_line,
            clash_yaml,
            quantumult_x_line,
        },
        android_frida_script,
        android_ebpf_command,
        ios_frida_script,
        ios_rvictl_command,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_simctl_booted_devices_json() {
        let raw = br#"{
          "devices": {
            "com.apple.CoreSimulator.SimRuntime.iOS-18-2": [
              { "udid": "AAA-111", "name": "iPhone 16 Pro", "state": "Booted" },
              { "udid": "BBB-222", "name": "iPhone SE", "state": "Shutdown" }
            ]
          }
        }"#;
        let list = parse_simctl_booted_devices(raw);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].udid, "AAA-111");
        assert_eq!(list[0].name, "iPhone 16 Pro");
        assert_eq!(list[0].runtime, "iOS 18 2");
    }
}
