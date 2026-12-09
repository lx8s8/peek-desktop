//! 扩展网络抓包核心模块：
//! - 桌面端单端口多协议抓包引擎（HTTP Proxy / HTTPS MITM & 免证书 SNI 透传 / SOCKS5 VPN 隧道）；
//! - 自动管理 ECDSA P-256 根 CA、动态站点子证书、iOS `.mobileconfig` 与 Android `<hash>.0` 系统证书；
//! - 将捕获的请求/响应实时注入 `Remote` 会话存储，无缝复用请求表、JSON 树、连续日志流与 HAR 导出；
//! - 提供 Android（USB 代理 / VPN 转发 / Root 系统 CA / 免证书 Frida & eBPF）与 iOS（模拟器一键 CA / Wi-Fi PAC / VPN 转发 / 免证书回传）多方案能力。

pub mod ca;
pub mod mobile;
pub mod proxy;

pub use ca::{CaAuthority, CaInfo};
pub use mobile::{
    AndroidCaptureDeviceStatus, IosCaptureEnvironment, IosSimulatorInfo, IosVpnConfigSnippets,
    MobileActionResult, MobileCaptureGuides,
};

use crate::{
    remote::{addresses::local_addresses, server::Remote},
    session::StoredEntry,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::{net::TcpListener, sync::Mutex as AsyncMutex, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub const DEFAULT_CAPTURE_PORT: u16 = 8889;
pub const CAPTURE_DEVICE_ID: &str = "peek-capture-proxy";

/// 扩展抓包 HTTPS 处理模式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CaptureMode {
    /// 免证书透传：明文 HTTP 完整解析；HTTPS 提取 ClientHello SNI/ALPN 并记录连接元数据，不解密、不破坏 SSL Pinning。
    #[default]
    Passthrough,
    /// HTTPS MITM 解密：按域名动态签发子证书，完整解析 HTTPS 请求/响应 Headers 与正文（需目标设备信任 Peek 根 CA）。
    Mitm,
}

/// 抓包运行时可热更新的规则与模式。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CaptureRuntimeRules {
    pub mode: CaptureMode,
    /// 仅解密匹配的域名（留空表示除排除列表外全部解密）。支持 `*` 通配符如 `*.api.example.com`。
    pub include_hosts: Vec<String>,
    /// 跳过解密直接透传的域名（适合 SSL Pinning 或银行/系统更新域名）。
    pub exclude_hosts: Vec<String>,
    /// 免证书透传隧道是否记录为一条 `CONNECT` 概览条目。
    pub record_passthrough: bool,
    /// 连接上游 HTTPS 服务器时是否允许自签名/测试证书（开发环境友好）。
    pub insecure_upstream: bool,
}

impl Default for CaptureRuntimeRules {
    fn default() -> Self {
        Self {
            mode: CaptureMode::Passthrough,
            include_hosts: Vec::new(),
            exclude_hosts: vec![
                "*.apple.com".into(),
                "*.icloud.com".into(),
                "*.googleapis.com".into(),
                "*.gstatic.com".into(),
                "dns.google".into(),
                "cloudflare-dns.com".into(),
                "doh.pub".into(),
                "dns.alidns.com".into(),
            ],
            record_passthrough: true,
            insecure_upstream: false,
        }
    }
}

/// 启动抓包监听时的配置参数。
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CaptureStartConfig {
    pub host: String,
    pub port: u16,
    pub mode: CaptureMode,
    pub include_hosts: Vec<String>,
    pub exclude_hosts: Vec<String>,
    pub record_passthrough: bool,
    pub insecure_upstream: bool,
    pub session_name: Option<String>,
}

impl Default for CaptureStartConfig {
    fn default() -> Self {
        let rules = CaptureRuntimeRules::default();
        Self {
            host: "0.0.0.0".into(),
            port: DEFAULT_CAPTURE_PORT,
            mode: rules.mode,
            include_hosts: rules.include_hosts,
            exclude_hosts: rules.exclude_hosts,
            record_passthrough: rules.record_passthrough,
            insecure_upstream: rules.insecure_upstream,
            session_name: None,
        }
    }
}

/// 内部原子统计计数器。
#[derive(Default)]
pub struct CaptureStatsInner {
    pub total_requests: AtomicU64,
    pub mitm_sessions: AtomicU64,
    pub passthrough_tunnels: AtomicU64,
    pub ingested_requests: AtomicU64,
    pub active_connections: AtomicU64,
}

/// 对前端暴露的统计快照。
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureStats {
    pub total_requests: u64,
    pub mitm_sessions: u64,
    pub passthrough_tunnels: u64,
    pub ingested_requests: u64,
    pub active_connections: u64,
}

/// 对前端暴露的抓包引擎完整状态快照。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureSnapshot {
    pub running: bool,
    pub host: String,
    pub port: u16,
    pub lan_addresses: Vec<String>,
    pub session_id: Option<String>,
    pub rules: CaptureRuntimeRules,
    pub stats: CaptureStats,
    pub ca: Option<CaInfo>,
}

/// 外部免证书脚本（Frida / eBPF / 自定义工具）通过 `/_peek/ingest` 回传的明文网络记录格式。
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IngestRequestPayload {
    pub source: Option<String>,
    pub method: String,
    pub url: String,
    #[serde(default)]
    pub request_headers: Vec<(String, String)>,
    pub request_body: Option<String>,
    pub status: Option<i64>,
    #[serde(default)]
    pub response_headers: Vec<(String, String)>,
    pub response_body: Option<String>,
    pub error: Option<String>,
    pub duration_ms: Option<f64>,
}

/// 将抓包条目写入 `Remote` 实时会话的接收器。
pub struct CaptureSink {
    remote: Arc<Remote>,
    session_key: String,
    connection_id: String,
}

impl CaptureSink {
    pub fn record_entry(&self, entry_json: &Value) {
        let raw = entry_json.to_string();
        if let Ok(parsed) = StoredEntry::parse(&raw) {
            let _ = self
                .remote
                .upsert_local_entry(&self.session_key, &self.connection_id, parsed);
        }
    }

    pub fn ingest_external(&self, payload: IngestRequestPayload) -> String {
        let id = format!("ing-{}", Uuid::new_v4());
        let completed_time = DateTime::<Utc>::from(std::time::SystemTime::now());
        let duration_micros = payload
            .duration_ms
            .filter(|d| d.is_finite() && *d >= 0.0)
            .map(|d| (d * 1000.0) as i64)
            .unwrap_or(0);
        let started_time = completed_time - chrono::Duration::microseconds(duration_micros);
        let started_at = started_time.format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string();
        let completed_at = completed_time.format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string();

        let source = payload
            .source
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "nocert-hook".into());

        let req_headers: Vec<Value> = payload
            .request_headers
            .iter()
            .map(|(k, v)| json!([k, v]))
            .collect();
        let resp_headers: Vec<Value> = payload
            .response_headers
            .iter()
            .map(|(k, v)| json!([k, v]))
            .collect();

        let req_body = match payload.request_body {
            Some(ref s) if !s.is_empty() => json!({ "kind": "text", "text": s, "size": s.len() }),
            _ => json!({ "kind": "empty", "size": 0 }),
        };

        let mut entry = json!({
            "id": id,
            "source": source,
            "startedAt": started_at,
            "completedAt": completed_at,
            "request": {
                "method": payload.method.to_ascii_uppercase(),
                "url": payload.url,
                "headers": req_headers,
                "body": req_body,
                "extra": {
                    "captureChannel": "nocert-ingest",
                    "tlsDecrypted": true,
                }
            }
        });

        if let Some(err_msg) = payload.error.filter(|s| !s.trim().is_empty()) {
            entry["failure"] = json!({
                "kind": "hook",
                "message": err_msg,
            });
        } else {
            let resp_body = match payload.response_body {
                Some(ref s) if !s.is_empty() => {
                    json!({ "kind": "text", "text": s, "size": s.len() })
                }
                _ => json!({ "kind": "empty", "size": 0 }),
            };
            entry["response"] = json!({
                "status": payload.status.unwrap_or(200),
                "headers": resp_headers,
                "body": resp_body,
            });
        }

        self.record_entry(&entry);
        id
    }
}

struct RunningCapture {
    host: String,
    port: u16,
    session_id: String,
    connection_id: String,
    remote: Arc<Remote>,
    cancel: CancellationToken,
    task: JoinHandle<()>,
}

/// 扩展抓包全局状态管理器（托管于 Tauri `AppState`）。
pub struct CaptureManager {
    ca_dir: Mutex<Option<PathBuf>>,
    ca: Mutex<Option<Arc<CaAuthority>>>,
    rules: Arc<RwLock<CaptureRuntimeRules>>,
    stats: Arc<CaptureStatsInner>,
    running: AsyncMutex<Option<RunningCapture>>,
    last_host: Mutex<String>,
    last_port: Mutex<u16>,
}

impl Default for CaptureManager {
    fn default() -> Self {
        Self {
            ca_dir: Mutex::new(None),
            ca: Mutex::new(None),
            rules: Arc::new(RwLock::new(CaptureRuntimeRules::default())),
            stats: Arc::new(CaptureStatsInner::default()),
            running: AsyncMutex::new(None),
            last_host: Mutex::new("0.0.0.0".into()),
            last_port: Mutex::new(DEFAULT_CAPTURE_PORT),
        }
    }
}

impl CaptureManager {
    /// 初始化根 CA 存储目录（在应用 `setup` 钩子中调用）。
    pub fn init_storage(&self, ca_dir: PathBuf) -> Result<CaInfo, String> {
        if let Ok(mut slot) = self.ca_dir.lock() {
            *slot = Some(ca_dir.clone());
        }
        let authority = Arc::new(CaAuthority::load_or_create(ca_dir)?);
        let info = authority.info()?;
        if let Ok(mut slot) = self.ca.lock() {
            *slot = Some(authority);
        }
        Ok(info)
    }

    pub fn ensure_ca(&self) -> Result<Arc<CaAuthority>, String> {
        if let Ok(guard) = self.ca.lock()
            && let Some(ca) = guard.as_ref()
        {
            return Ok(Arc::clone(ca));
        }
        let fallback_dir = self
            .ca_dir
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .unwrap_or_else(|| std::env::temp_dir().join("peek-desktop-capture-ca"));
        let authority = Arc::new(CaAuthority::load_or_create(fallback_dir)?);
        if let Ok(mut slot) = self.ca.lock() {
            *slot = Some(Arc::clone(&authority));
        }
        Ok(authority)
    }

    pub fn regenerate_ca(&self) -> Result<CaInfo, String> {
        self.ensure_ca()?.regenerate()
    }

    pub fn ca_info(&self) -> Result<CaInfo, String> {
        self.ensure_ca()?.info()
    }

    /// 热更新抓包模式与域名解密/跳过规则（运行中立即生效，无需重启代理）。
    pub fn update_rules(&self, next: CaptureRuntimeRules) -> Result<CaptureRuntimeRules, String> {
        let sanitized = CaptureRuntimeRules {
            mode: next.mode,
            include_hosts: clean_host_patterns(next.include_hosts),
            exclude_hosts: clean_host_patterns(next.exclude_hosts),
            record_passthrough: next.record_passthrough,
            insecure_upstream: next.insecure_upstream,
        };
        let mut guard = self.rules.write().map_err(|_| "internalError")?;
        *guard = sanitized.clone();
        Ok(sanitized)
    }

    /// 启动桌面端多协议抓包代理，并创建对应的实时会话。
    pub async fn start(
        &self,
        remote: Arc<Remote>,
        config: CaptureStartConfig,
    ) -> Result<CaptureSnapshot, String> {
        let host = match config.host.trim() {
            "127.0.0.1" => "127.0.0.1".to_owned(),
            "0.0.0.0" | "" => "0.0.0.0".to_owned(),
            other => {
                return Err(format!(
                    "不支持的监听地址: {other}（请使用 127.0.0.1 或 0.0.0.0）"
                ));
            }
        };
        if config.port == 0 {
            return Err("抓包端口必须在 1 ~ 65535 之间".into());
        }

        // 先停止可能正在运行的旧实例
        self.stop().await;

        let ca = self.ensure_ca()?;
        self.update_rules(CaptureRuntimeRules {
            mode: config.mode,
            include_hosts: config.include_hosts,
            exclude_hosts: config.exclude_hosts,
            record_passthrough: config.record_passthrough,
            insecure_upstream: config.insecure_upstream,
        })?;

        let bind_addr = format!("{host}:{}", config.port);
        let listener = TcpListener::bind(&bind_addr)
            .await
            .map_err(|e| format!("无法绑定抓包端口 {bind_addr}: {e}"))?;
        let actual_port = listener
            .local_addr()
            .map(|a| a.port())
            .unwrap_or(config.port);

        // 重置本次运行的统计计数
        self.stats.total_requests.store(0, Ordering::Relaxed);
        self.stats.mitm_sessions.store(0, Ordering::Relaxed);
        self.stats.passthrough_tunnels.store(0, Ordering::Relaxed);
        self.stats.ingested_requests.store(0, Ordering::Relaxed);
        self.stats.active_connections.store(0, Ordering::Relaxed);

        let network_id = format!("capture-{actual_port}-{}", Uuid::new_v4().simple());
        let connection_id = format!("cap-conn-{}", Uuid::new_v4().simple());
        let session_name = config
            .session_name
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("扩展抓包 :{actual_port}"));
        let header = json!({
            "peekVersion": env!("CARGO_PKG_VERSION"),
            "name": session_name,
            "platform": "proxy",
            "startedAt": DateTime::<Utc>::from(std::time::SystemTime::now())
                .format("%Y-%m-%dT%H:%M:%SZ")
                .to_string(),
        });
        let session_id =
            remote.begin_local_session(CAPTURE_DEVICE_ID, &network_id, &connection_id, header)?;

        let sink = Arc::new(CaptureSink {
            remote: Arc::clone(&remote),
            session_key: session_id.clone(),
            connection_id: connection_id.clone(),
        });

        let ctx = Arc::new(proxy::ProxyContext::new(
            ca,
            Arc::clone(&self.rules),
            Arc::clone(&self.stats),
            sink,
            actual_port,
        )?);

        let cancel = CancellationToken::new();
        let task = tokio::spawn(proxy::run_proxy_listener(listener, ctx, cancel.clone()));

        if let Ok(mut h) = self.last_host.lock() {
            *h = host.clone();
        }
        if let Ok(mut p) = self.last_port.lock() {
            *p = actual_port;
        }

        let mut running = self.running.lock().await;
        *running = Some(RunningCapture {
            host,
            port: actual_port,
            session_id,
            connection_id,
            remote,
            cancel,
            task,
        });
        drop(running);

        self.snapshot().await
    }

    /// 停止抓包代理并将关联会话标记为离线（历史记录保留供分析与导出）。
    pub async fn stop(&self) {
        let prev = self.running.lock().await.take();
        if let Some(active) = prev {
            active.cancel.cancel();
            let _ = active.task.await;
            active
                .remote
                .disconnect_local_session(&active.session_id, &active.connection_id);
        }
    }

    /// 退出应用时的同步清理钩子。
    pub fn stop_blocking(&self) {
        if let Ok(mut guard) = self.running.try_lock()
            && let Some(active) = guard.take()
        {
            active.cancel.cancel();
            active
                .remote
                .disconnect_local_session(&active.session_id, &active.connection_id);
        }
    }

    pub async fn snapshot(&self) -> Result<CaptureSnapshot, String> {
        let lan_addresses = local_addresses().unwrap_or_default();
        let rules = self.rules.read().map(|r| r.clone()).unwrap_or_default();
        let stats = CaptureStats {
            total_requests: self.stats.total_requests.load(Ordering::Relaxed),
            mitm_sessions: self.stats.mitm_sessions.load(Ordering::Relaxed),
            passthrough_tunnels: self.stats.passthrough_tunnels.load(Ordering::Relaxed),
            ingested_requests: self.stats.ingested_requests.load(Ordering::Relaxed),
            active_connections: self.stats.active_connections.load(Ordering::Relaxed),
        };
        let ca = self.ca_info().ok();
        let guard = self.running.lock().await;
        if let Some(active) = guard.as_ref() {
            Ok(CaptureSnapshot {
                running: true,
                host: active.host.clone(),
                port: active.port,
                lan_addresses,
                session_id: Some(active.session_id.clone()),
                rules,
                stats,
                ca,
            })
        } else {
            let host = self
                .last_host
                .lock()
                .map(|h| h.clone())
                .unwrap_or_else(|_| "0.0.0.0".into());
            let port = self
                .last_port
                .lock()
                .map(|p| *p)
                .unwrap_or(DEFAULT_CAPTURE_PORT);
            Ok(CaptureSnapshot {
                running: false,
                host,
                port,
                lan_addresses,
                session_id: None,
                rules,
                stats,
                ca,
            })
        }
    }

    /// 生成面向 Android 和 iOS 多方案的即用配置与无证书脚本。
    pub async fn mobile_guides(
        &self,
        preferred_host: Option<&str>,
    ) -> Result<MobileCaptureGuides, String> {
        let snap = self.snapshot().await?;
        let ca = snap.ca.ok_or("CA 尚未初始化")?;
        let host = preferred_host
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| snap.lan_addresses.first().cloned())
            .unwrap_or_else(|| "127.0.0.1".into());
        Ok(mobile::build_mobile_capture_guides(&host, snap.port, &ca))
    }
}

fn clean_host_patterns(raw: Vec<String>) -> Vec<String> {
    raw.into_iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

/// 通配符域名匹配（支持 `*.example.com`、`example.com`、`.example.com` 与 `*`）。
pub fn host_matches_pattern(host: &str, pattern: &str) -> bool {
    let h = host.trim().to_ascii_lowercase();
    let p = pattern.trim().to_ascii_lowercase();
    if p.is_empty() {
        return false;
    }
    if p == "*" {
        return true;
    }
    if let Some(suffix) = p.strip_prefix("*.") {
        return h == suffix || h.ends_with(&format!(".{suffix}"));
    }
    if let Some(suffix) = p.strip_prefix('.') {
        return h == suffix || h.ends_with(&format!(".{suffix}"));
    }
    if !p.contains('*') {
        return h == p;
    }
    wildcard_match(h.as_bytes(), p.as_bytes())
}

fn wildcard_match(text: &[u8], pattern: &[u8]) -> bool {
    let (mut ti, mut pi) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None, 0usize);
    while ti < text.len() {
        if pi < pattern.len() && pattern[pi] == text[ti] {
            ti += 1;
            pi += 1;
        } else if pi < pattern.len() && pattern[pi] == b'*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < pattern.len() && pattern[pi] == b'*' {
        pi += 1;
    }
    pi == pattern.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::pairing::SecretVault;
    use rustls::RootCertStore;
    use rustls_pki_types::{CertificateDer, ServerName};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };
    use tokio_rustls::{TlsAcceptor, TlsConnector};

    struct MemoryVault;
    impl SecretVault for MemoryVault {
        fn read(&self) -> crate::protocol::session::Result<Option<String>> {
            Ok(None)
        }
        fn write(&self, _value: &str) -> crate::protocol::session::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn host_wildcard_matching_works() {
        assert!(host_matches_pattern("api.apple.com", "*.apple.com"));
        assert!(host_matches_pattern("apple.com", "*.apple.com"));
        assert!(!host_matches_pattern("badapple.com", "*.apple.com"));
        assert!(host_matches_pattern("pay.example.org", "pay.*.org"));
    }

    async fn spawn_mock_http_upstream() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    if sock.read(&mut buf).await.unwrap_or(0) > 0 {
                        let body = r#"{"ok":true,"from":"mock-upstream"}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    }
                });
            }
        });
        port
    }

    #[tokio::test]
    async fn end_to_end_http_proxy_socks5_portal_and_ingest() {
        let dir = tempfile::tempdir().unwrap();
        let remote = Arc::new(Remote::with_vault(Arc::new(MemoryVault)));
        let manager = CaptureManager::default();
        manager.init_storage(dir.path().to_path_buf()).unwrap();

        let upstream_port = spawn_mock_http_upstream().await;

        // 绑定随机空闲端口（先找空闲端口再启动）
        let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_port = probe.local_addr().unwrap().port();
        drop(probe);

        let snap = manager
            .start(
                Arc::clone(&remote),
                CaptureStartConfig {
                    host: "127.0.0.1".into(),
                    port: proxy_port,
                    mode: CaptureMode::Mitm,
                    exclude_hosts: Vec::new(),
                    insecure_upstream: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let session_id = snap.session_id.clone().unwrap();

        // 1) 普通 HTTP 代理抓包
        let mut c1 = TcpStream::connect(format!("127.0.0.1:{proxy_port}"))
            .await
            .unwrap();
        let req1 = format!(
            "GET http://127.0.0.1:{upstream_port}/v1/ping HTTP/1.1\r\nHost: 127.0.0.1:{upstream_port}\r\nConnection: close\r\n\r\n"
        );
        c1.write_all(req1.as_bytes()).await.unwrap();
        let mut resp1 = String::new();
        c1.read_to_string(&mut resp1).await.unwrap();
        assert!(resp1.contains("mock-upstream"));

        // 2) SOCKS5 协议透明抓包（模拟 Android/iOS VPN tun2socks 转发）
        let mut c2 = TcpStream::connect(format!("127.0.0.1:{proxy_port}"))
            .await
            .unwrap();
        c2.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
        let mut s_rep = [0u8; 2];
        c2.read_exact(&mut s_rep).await.unwrap();
        assert_eq!(s_rep, [0x05, 0x00]);
        let mut s_req = vec![0x05, 0x01, 0x00, 0x01, 127, 0, 0, 1];
        s_req.extend_from_slice(&upstream_port.to_be_bytes());
        c2.write_all(&s_req).await.unwrap();
        let mut s_conn_rep = [0u8; 10];
        c2.read_exact(&mut s_conn_rep).await.unwrap();
        assert_eq!(s_conn_rep[1], 0x00);
        let req2 = format!(
            "GET /v1/from-socks5 HTTP/1.1\r\nHost: 127.0.0.1:{upstream_port}\r\nConnection: close\r\n\r\n"
        );
        c2.write_all(req2.as_bytes()).await.unwrap();
        let mut resp2 = String::new();
        c2.read_to_string(&mut resp2).await.unwrap();
        assert!(resp2.contains("mock-upstream"));

        // 3) 内置证书门户（.mobileconfig 与 PAC）
        let mut c3 = TcpStream::connect(format!("127.0.0.1:{proxy_port}"))
            .await
            .unwrap();
        c3.write_all(
            b"GET /ca.mobileconfig HTTP/1.1\r\nHost: peek.ca\r\nConnection: close\r\n\r\n",
        )
        .await
        .unwrap();
        let mut resp3 = String::new();
        c3.read_to_string(&mut resp3).await.unwrap();
        assert!(resp3.contains("com.apple.security.root"));

        // 4) 免证书 Hook 回传接口 /_peek/ingest
        let ingest_body = r#"{"source":"frida-android","method":"POST","url":"https://pinned.example.com/login","status":200,"responseBody":"{\"token\":\"abc\"}","durationMs":42}"#;
        let mut c4 = TcpStream::connect(format!("127.0.0.1:{proxy_port}"))
            .await
            .unwrap();
        let req4 = format!(
            "POST /_peek/ingest HTTP/1.1\r\nHost: 127.0.0.1:{proxy_port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ingest_body}",
            ingest_body.len()
        );
        c4.write_all(req4.as_bytes()).await.unwrap();
        let mut resp4 = String::new();
        c4.read_to_string(&mut resp4).await.unwrap();
        assert!(resp4.contains("\"ok\":true"));

        // 5) 真实端到端 HTTPS MITM 解密（CONNECT -> 动态子证书 -> 解密 HTTPS 明文）
        let ca = manager.ensure_ca().unwrap();
        let upstream_leaf = ca.cert_for_host("mitm.example.test").unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let upstream_tls_cfg = rustls::ServerConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                upstream_leaf.cert_chain.clone(),
                upstream_leaf.private_key_der(),
            )
            .unwrap();
        let tls_acceptor = TlsAcceptor::from(Arc::new(upstream_tls_cfg));
        let tls_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tls_port = tls_listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            if let Ok((sock, _)) = tls_listener.accept().await
                && let Ok(mut tls_stream) = tls_acceptor.accept(sock).await
            {
                let mut buf = [0u8; 4096];
                if tls_stream.read(&mut buf).await.unwrap_or(0) > 0 {
                    let body = r#"{"decrypted":true,"secret":"hello-mitm"}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = tls_stream.write_all(resp.as_bytes()).await;
                    let _ = tls_stream.shutdown().await;
                }
            }
        });

        let mut c5 = TcpStream::connect(format!("127.0.0.1:{proxy_port}"))
            .await
            .unwrap();
        let connect_req =
            format!("CONNECT 127.0.0.1:{tls_port} HTTP/1.1\r\nHost: 127.0.0.1:{tls_port}\r\n\r\n");
        c5.write_all(connect_req.as_bytes()).await.unwrap();
        let mut conn_hdr = [0u8; 128];
        let n = c5.read(&mut conn_hdr).await.unwrap();
        assert!(std::str::from_utf8(&conn_hdr[..n]).unwrap().contains("200"));

        let mut client_roots = RootCertStore::empty();
        client_roots
            .add(CertificateDer::from(ca.ca_cert_der().unwrap()))
            .unwrap();
        let client_tls_cfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(client_roots)
            .with_no_client_auth();
        let connector = TlsConnector::from(Arc::new(client_tls_cfg));
        let mut tls_client = connector
            .connect(ServerName::try_from("mitm.example.test").unwrap(), c5)
            .await
            .expect("客户端信任 Peek CA 后必须完成 MITM TLS 握手");
        tls_client
            .write_all(
                b"GET /v1/secret HTTP/1.1\r\nHost: mitm.example.test\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        let mut mitm_resp = String::new();
        tls_client.read_to_string(&mut mitm_resp).await.unwrap();
        assert!(mitm_resp.contains("hello-mitm"));

        // 等待异步入库完成并校验 Remote 会话包含所有 4 条捕获记录
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        let page = remote.query(&session_id, "", "all", 0, 50, 1).unwrap();
        assert!(
            page.total >= 4,
            "期望至少记录 4 条请求（HTTP + SOCKS5 + Ingest + HTTPS MITM），实际为 {}",
            page.total
        );
        assert!(page.rows.iter().any(|r| r.url.contains("/v1/ping")));
        assert!(page.rows.iter().any(|r| r.url.contains("/v1/from-socks5")));
        assert!(
            page.rows
                .iter()
                .any(|r| r.url.contains("pinned.example.com/login"))
        );
        assert!(
            page.rows.iter().any(
                |r| r.url.contains("https://mitm.example.test") && r.url.contains("/v1/secret")
            )
        );

        // 6) SOCKS5 UDP ASSOCIATE 转发验证（确保第三方 VPN 客户端 DNS UDP 正常回包）
        let udp_echo = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let udp_echo_port = udp_echo.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut buf = [0u8; 256];
            if let Ok((n, from)) = udp_echo.recv_from(&mut buf).await {
                let _ = udp_echo.send_to(&buf[..n], from).await;
            }
        });
        let mut c6 = TcpStream::connect(format!("127.0.0.1:{proxy_port}"))
            .await
            .unwrap();
        c6.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
        let mut g6 = [0u8; 2];
        c6.read_exact(&mut g6).await.unwrap();
        assert_eq!(g6, [0x05, 0x00]);
        c6.write_all(&[0x05, 0x03, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
            .await
            .unwrap();
        let mut r6 = [0u8; 10];
        c6.read_exact(&mut r6).await.unwrap();
        assert_eq!(r6[1], 0x00);
        let relay_port = u16::from_be_bytes([r6[8], r6[9]]);
        let client_udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut req_pkt = vec![0x00, 0x00, 0x00, 0x01, 127, 0, 0, 1];
        req_pkt.extend_from_slice(&udp_echo_port.to_be_bytes());
        req_pkt.extend_from_slice(b"dns-query-ok");
        client_udp
            .send_to(&req_pkt, format!("127.0.0.1:{relay_port}"))
            .await
            .unwrap();
        let mut resp_pkt = [0u8; 256];
        let (rn, _) = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            client_udp.recv_from(&mut resp_pkt),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(&resp_pkt[10..rn], b"dns-query-ok");
        drop(c6);

        manager.stop().await;
    }
}
