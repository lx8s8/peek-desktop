//! 单端口多协议网络抓包引擎：
//! - 自动识别 HTTP Proxy / HTTPS CONNECT / SOCKS5（供 Android/iOS VPN 转发）/ 本地证书安装门户；
//! - 支持「免证书透传模式」（明文 HTTP 全解析 + HTTPS 自动提取 ClientHello SNI/ALPN 与流量耗时记录）；
//! - 支持「HTTPS MITM 解密模式」（动态签发 SAN 子证书、HTTP/1.1 Keep-Alive 复用、gzip/deflate/brotli 解压）；
//! - 内置 `/_peek/ingest` 免证书 Hook/eBPF 明文回传接口与 `/ca.mobileconfig` / `/proxy.pac` 移动端快速配置门户。

use super::{
    CaAuthority, CaptureMode, CaptureRuntimeRules, CaptureSink, CaptureStatsInner,
    IngestRequestPayload, host_matches_pattern,
};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64_STD};
use chrono::{DateTime, Utc};
use flate2::read::{DeflateDecoder, GzDecoder};
use rustls::{
    ClientConfig, DigitallySignedStruct, RootCertStore, ServerConfig, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
};
use rustls_pki_types::{CertificateDer, ServerName, UnixTime};
use serde_json::{Value, json};
use std::{
    io::Read,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_CAPTURE_BODY_BYTES: usize = 2 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const IO_IDLE_TIMEOUT: Duration = Duration::from_secs(90);

/// 代理运行上下文，所有活跃连接共享同一套 CA、动态规则与统计计数器。
pub struct ProxyContext {
    pub ca: Arc<CaAuthority>,
    pub rules: Arc<std::sync::RwLock<CaptureRuntimeRules>>,
    pub stats: Arc<CaptureStatsInner>,
    pub sink: Arc<CaptureSink>,
    pub bind_port: u16,
    pub strict_tls_client: Arc<ClientConfig>,
    pub insecure_tls_client: Arc<ClientConfig>,
}

impl ProxyContext {
    pub fn new(
        ca: Arc<CaAuthority>,
        rules: Arc<std::sync::RwLock<CaptureRuntimeRules>>,
        stats: Arc<CaptureStatsInner>,
        sink: Arc<CaptureSink>,
        bind_port: u16,
    ) -> Result<Self, String> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());

        let mut roots = RootCertStore::empty();
        let native = rustls_native_certs::load_native_certs();
        for cert in native.certs {
            let _ = roots.add(cert);
        }
        // 同时把自身根 CA 加入，方便本地自测与多级代理。
        if let Ok(ca_der) = ca.ca_cert_der() {
            let _ = roots.add(CertificateDer::from(ca_der));
        }

        let mut strict = ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("初始化上游 TLS 客户端失败: {e}"))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        strict.alpn_protocols = vec![b"http/1.1".to_vec()];

        let mut insecure = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("初始化调试 TLS 客户端失败: {e}"))?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAnyServerCert))
            .with_no_client_auth();
        insecure.alpn_protocols = vec![b"http/1.1".to_vec()];

        Ok(Self {
            ca,
            rules,
            stats,
            sink,
            bind_port,
            strict_tls_client: Arc::new(strict),
            insecure_tls_client: Arc::new(insecure),
        })
    }

    pub fn snapshot_rules(&self) -> CaptureRuntimeRules {
        self.rules.read().map(|r| r.clone()).unwrap_or_default()
    }

    pub fn should_mitm(&self, host: &str) -> bool {
        let rules = self.snapshot_rules();
        if rules.mode != CaptureMode::Mitm {
            return false;
        }
        let target = host.trim().to_ascii_lowercase();
        if target.is_empty() {
            return false;
        }
        if rules
            .exclude_hosts
            .iter()
            .any(|pattern| host_matches_pattern(&target, pattern))
        {
            return false;
        }
        if !rules.include_hosts.is_empty() {
            return rules
                .include_hosts
                .iter()
                .any(|pattern| host_matches_pattern(&target, pattern));
        }
        true
    }
}

/// 调试模式下允许上游自签名证书（仅在用户开启「忽略上游自签名证书」时启用）。
#[derive(Debug)]
struct AcceptAnyServerCert;

impl ServerCertVerifier for AcceptAnyServerCert {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// 启动监听主循环，直至收到取消令牌。
pub async fn run_proxy_listener(
    listener: TcpListener,
    ctx: Arc<ProxyContext>,
    cancel: CancellationToken,
) {
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            accepted = listener.accept() => {
                let Ok((stream, peer_addr)) = accepted else {
                    continue;
                };
                let _ = stream.set_nodelay(true);
                let conn_ctx = Arc::clone(&ctx);
                let conn_cancel = cancel.child_token();
                tokio::spawn(async move {
                    conn_ctx.stats.active_connections.fetch_add(1, Ordering::Relaxed);
                    tokio::select! {
                        _ = conn_cancel.cancelled() => {}
                        _ = handle_client_connection(stream, peer_addr, Arc::clone(&conn_ctx)) => {}
                    }
                    conn_ctx.stats.active_connections.fetch_sub(1, Ordering::Relaxed);
                });
            }
        }
    }
}

async fn handle_client_connection(
    mut client: TcpStream,
    peer_addr: SocketAddr,
    ctx: Arc<ProxyContext>,
) {
    let mut peek_buf = [0u8; 4];
    let n = match tokio::time::timeout(Duration::from_secs(15), client.peek(&mut peek_buf)).await {
        Ok(Ok(n)) if n > 0 => n,
        _ => return,
    };

    if peek_buf[0] == 0x05 {
        // SOCKS5 协议（供 Android/iOS 伴侣 VPN、tun2socks、Shadowrocket、Surge、Clash 转发）
        let _ = handle_socks5_connection(client, peer_addr, ctx).await;
    } else if peek_buf[0] == 0x16 && n >= 3 && peek_buf[1] == 0x03 {
        // 极少数透明 TLS 直接转发场景
        let _ = client.shutdown().await;
    } else {
        // HTTP / HTTPS CONNECT 代理与本地证书门户
        let _ = handle_http_proxy_connection(client, peer_addr, ctx).await;
    }
}

// =============================================================================
// SOCKS5 服务端实现（支持 IPv4 / Domain / IPv6 + 自动识别 HTTP 与 TLS/MITM）
// =============================================================================

async fn handle_socks5_connection(
    mut client: TcpStream,
    peer_addr: SocketAddr,
    ctx: Arc<ProxyContext>,
) -> Result<(), String> {
    let mut greeting = [0u8; 2];
    client
        .read_exact(&mut greeting)
        .await
        .map_err(|e| e.to_string())?;
    if greeting[0] != 0x05 {
        return Err("unsupportedSocksVersion".into());
    }
    let nmethods = greeting[1] as usize;
    let mut methods = vec![0u8; nmethods];
    client
        .read_exact(&mut methods)
        .await
        .map_err(|e| e.to_string())?;
    if !methods.contains(&0x00) {
        let _ = client.write_all(&[0x05, 0xff]).await;
        return Err("socksAuthUnsupported".into());
    }
    client
        .write_all(&[0x05, 0x00])
        .await
        .map_err(|e| e.to_string())?;

    // 读取 SOCKS5 请求头：VER CMD RSV ATYP
    let mut req_hdr = [0u8; 4];
    client
        .read_exact(&mut req_hdr)
        .await
        .map_err(|e| e.to_string())?;
    let cmd = req_hdr[1];
    if req_hdr[0] != 0x05 || (cmd != 0x01 && cmd != 0x03) {
        // 仅支持 CONNECT (0x01) 与 UDP ASSOCIATE (0x03)
        let _ = client
            .write_all(&[0x05, 0x07, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
            .await;
        return Err("socksCmdUnsupported".into());
    }

    let target_host = match req_hdr[3] {
        0x01 => {
            let mut ip = [0u8; 4];
            client
                .read_exact(&mut ip)
                .await
                .map_err(|e| e.to_string())?;
            Ipv4Addr::from(ip).to_string()
        }
        0x03 => {
            let mut len = [0u8; 1];
            client
                .read_exact(&mut len)
                .await
                .map_err(|e| e.to_string())?;
            let mut domain = vec![0u8; len[0] as usize];
            client
                .read_exact(&mut domain)
                .await
                .map_err(|e| e.to_string())?;
            String::from_utf8(domain).map_err(|_| "invalidSocksDomain")?
        }
        0x04 => {
            let mut ip = [0u8; 16];
            client
                .read_exact(&mut ip)
                .await
                .map_err(|e| e.to_string())?;
            Ipv6Addr::from(ip).to_string()
        }
        _ => {
            let _ = client
                .write_all(&[0x05, 0x08, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await;
            return Err("invalidSocksAtyp".into());
        }
    };
    let mut port_bytes = [0u8; 2];
    client
        .read_exact(&mut port_bytes)
        .await
        .map_err(|e| e.to_string())?;
    let target_port = u16::from_be_bytes(port_bytes);

    if cmd == 0x03 {
        return handle_socks5_udp_associate(client).await;
    }

    // 先应答 SOCKS5 成功，随后根据首包协议类型分流（这样即便目标为 IP:443，也能先嗅探 TLS ClientHello 的真实 SNI）。
    client
        .write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
        .await
        .map_err(|e| e.to_string())?;

    let mut first = [0u8; 16];
    let peeked = match tokio::time::timeout(Duration::from_secs(10), client.peek(&mut first)).await
    {
        Ok(Ok(n)) if n > 0 => n,
        _ => return Ok(()),
    };

    if first[0] == 0x16 && peeked >= 3 && first[1] == 0x03 {
        handle_tls_or_tunnel(client, &target_host, target_port, peer_addr, "socks5", ctx).await
    } else if looks_like_http_request(&first[..peeked]) {
        handle_plain_http_tunnel(
            client,
            &target_host,
            target_port,
            peer_addr,
            "socks5-http",
            ctx,
        )
        .await
    } else {
        handle_opaque_tcp_tunnel(
            client,
            &target_host,
            target_port,
            peer_addr,
            "socks5-tcp",
            None,
            None,
            Vec::new(),
            ctx,
        )
        .await
    }
}

// =============================================================================
// SOCKS5 UDP ASSOCIATE (CMD=0x03) 中继（支持第三方 VPN 客户端 DNS 转发，自动屏蔽 QUIC 443）
// =============================================================================

async fn handle_socks5_udp_associate(mut control_tcp: TcpStream) -> Result<(), String> {
    let local_ip = control_tcp
        .local_addr()
        .map(|a| a.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let client_udp = UdpSocket::bind(SocketAddr::new(local_ip, 0))
        .await
        .map_err(|e| format!("绑定 SOCKS5 UDP 中继端口失败: {e}"))?;
    let relay_addr = client_udp
        .local_addr()
        .map_err(|e| format!("读取 UDP 中继地址失败: {e}"))?;

    let mut reply = vec![0x05, 0x00, 0x00];
    match relay_addr.ip() {
        IpAddr::V4(v4) => {
            reply.push(0x01);
            reply.extend_from_slice(&v4.octets());
        }
        IpAddr::V6(v6) => {
            reply.push(0x04);
            reply.extend_from_slice(&v6.octets());
        }
    }
    reply.extend_from_slice(&relay_addr.port().to_be_bytes());
    control_tcp
        .write_all(&reply)
        .await
        .map_err(|e| e.to_string())?;

    let upstream_udp = UdpSocket::bind("0.0.0.0:0")
        .await
        .map_err(|e| format!("绑定上游 UDP 套接字失败: {e}"))?;

    let mut client_peer: Option<SocketAddr> = None;
    let mut c_buf = [0u8; 4096];
    let mut u_buf = [0u8; 4096];
    let mut tcp_probe = [0u8; 64];

    loop {
        tokio::select! {
            // 控制连接关闭时释放 UDP 中继（RFC 1928）
            res = control_tcp.read(&mut tcp_probe) => {
                match res {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
            // 来自手机 VPN 客户端的 SOCKS5 UDP 封装报文
            res = client_udp.recv_from(&mut c_buf) => {
                let Ok((n, src)) = res else { break; };
                client_peer = Some(src);
                if let Some((dst_host, dst_port, payload)) = parse_socks5_udp_packet(&c_buf[..n]) {
                    // 阻断 UDP 443（QUIC/HTTP3），促使客户端自动平滑降级到 TCP HTTPS 以便完整抓包
                    if dst_port == 443 {
                        continue;
                    }
                    let target = format_socket_target(&dst_host, dst_port);
                    let _ = upstream_udp.send_to(payload, &target).await;
                }
            }
            // 来自上游（如 DNS 服务器）的响应包，重新封装 SOCKS5 UDP 头回传手机
            res = upstream_udp.recv_from(&mut u_buf) => {
                let Ok((n, from_addr)) = res else { break; };
                if let Some(peer) = client_peer {
                    let pkt = build_socks5_udp_packet(from_addr, &u_buf[..n]);
                    let _ = client_udp.send_to(&pkt, peer).await;
                }
            }
        }
    }
    Ok(())
}

fn parse_socks5_udp_packet(pkt: &[u8]) -> Option<(String, u16, &[u8])> {
    if pkt.len() < 10 || pkt[2] != 0x00 {
        return None;
    }
    match pkt[3] {
        0x01 if pkt.len() >= 10 => {
            let ip = Ipv4Addr::new(pkt[4], pkt[5], pkt[6], pkt[7]).to_string();
            let port = u16::from_be_bytes([pkt[8], pkt[9]]);
            Some((ip, port, &pkt[10..]))
        }
        0x03 if pkt.len() >= 7 => {
            let len = pkt[4] as usize;
            if pkt.len() < 5 + len + 2 {
                return None;
            }
            let domain = std::str::from_utf8(&pkt[5..5 + len]).ok()?.to_owned();
            let port = u16::from_be_bytes([pkt[5 + len], pkt[6 + len]]);
            Some((domain, port, &pkt[7 + len..]))
        }
        0x04 if pkt.len() >= 22 => {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&pkt[4..20]);
            let ip = Ipv6Addr::from(octets).to_string();
            let port = u16::from_be_bytes([pkt[20], pkt[21]]);
            Some((ip, port, &pkt[22..]))
        }
        _ => None,
    }
}

fn build_socks5_udp_packet(src: SocketAddr, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 24);
    out.extend_from_slice(&[0x00, 0x00, 0x00]);
    match src.ip() {
        IpAddr::V4(v4) => {
            out.push(0x01);
            out.extend_from_slice(&v4.octets());
        }
        IpAddr::V6(v6) => {
            out.push(0x04);
            out.extend_from_slice(&v6.octets());
        }
    }
    out.extend_from_slice(&src.port().to_be_bytes());
    out.extend_from_slice(payload);
    out
}

// =============================================================================
// HTTP / HTTPS CONNECT 代理与内置证书门户
// =============================================================================

async fn handle_http_proxy_connection(
    mut client: TcpStream,
    peer_addr: SocketAddr,
    ctx: Arc<ProxyContext>,
) -> Result<(), String> {
    let mut leftover = Vec::new();
    loop {
        let Some(req) = read_http_request_head(&mut client, &mut leftover).await? else {
            return Ok(());
        };

        if req.method.eq_ignore_ascii_case("CONNECT") {
            let (host, port) = parse_authority(&req.target, 443)?;
            client
                .write_all(
                    b"HTTP/1.1 200 Connection Established\r\nProxy-Agent: Peek-Desktop\r\n\r\n",
                )
                .await
                .map_err(|e| e.to_string())?;
            return handle_tls_or_tunnel(client, &host, port, peer_addr, "proxy", ctx).await;
        }

        // 检查是否命中内置证书门户 / PAC / 免证书 Hook 回传端点
        if is_local_portal_request(&req.target, &req.headers) {
            let body = read_http_body(&mut client, &mut leftover, &req.headers, true).await?;
            handle_portal_request(&mut client, &req, &body.bytes, &ctx).await?;
            if should_close_connection(&req.headers) {
                return Ok(());
            }
            continue;
        }

        // 普通明文 HTTP 代理请求
        let req_started = Instant::now();
        let started_at = now_utc_rfc3339();
        let entry_id = format!("cap-{}", Uuid::new_v4());
        let (full_url, host, port, origin_path) =
            resolve_http_proxy_target(&req.target, &req.headers)?;
        let req_body = read_http_body(&mut client, &mut leftover, &req.headers, true).await?;

        let pending_entry = build_peek_entry(
            &entry_id,
            "proxy-http",
            &started_at,
            None,
            &req.method,
            &full_url,
            &req.headers,
            Some(&req_body),
            None,
            None,
            Some(json!({
                "captureChannel": "http-proxy",
                "clientAddr": peer_addr.to_string(),
            })),
        );
        ctx.sink.record_entry(&pending_entry);
        ctx.stats.total_requests.fetch_add(1, Ordering::Relaxed);

        let mut upstream = match tokio::time::timeout(
            CONNECT_TIMEOUT,
            TcpStream::connect(format_socket_target(&host, port)),
        )
        .await
        {
            Ok(Ok(stream)) => stream,
            Ok(Err(err)) => {
                let msg = format!("连接上游失败: {err}");
                let _ = write_simple_http_error(&mut client, 502, "Bad Gateway", &msg).await;
                let failed = build_peek_entry(
                    &entry_id,
                    "proxy-http",
                    &started_at,
                    Some(&now_utc_rfc3339()),
                    &req.method,
                    &full_url,
                    &req.headers,
                    Some(&req_body),
                    None,
                    Some(("connect", &msg)),
                    Some(json!({
                        "captureChannel": "http-proxy",
                        "clientAddr": peer_addr.to_string(),
                        "durationMs": req_started.elapsed().as_secs_f64() * 1000.0,
                    })),
                );
                ctx.sink.record_entry(&failed);
                return Ok(());
            }
            Err(_) => {
                let msg = "连接上游超时".to_owned();
                let _ = write_simple_http_error(&mut client, 504, "Gateway Timeout", &msg).await;
                let failed = build_peek_entry(
                    &entry_id,
                    "proxy-http",
                    &started_at,
                    Some(&now_utc_rfc3339()),
                    &req.method,
                    &full_url,
                    &req.headers,
                    Some(&req_body),
                    None,
                    Some(("timeout", &msg)),
                    None,
                );
                ctx.sink.record_entry(&failed);
                return Ok(());
            }
        };

        let outbound = build_outbound_http_request(
            &req.method,
            &origin_path,
            &req.headers,
            &req_body.raw_wire,
        );
        if let Err(err) = upstream.write_all(&outbound).await {
            let msg = format!("写入上游请求失败: {err}");
            let _ = write_simple_http_error(&mut client, 502, "Bad Gateway", &msg).await;
            let failed = build_peek_entry(
                &entry_id,
                "proxy-http",
                &started_at,
                Some(&now_utc_rfc3339()),
                &req.method,
                &full_url,
                &req.headers,
                Some(&req_body),
                None,
                Some(("io", &msg)),
                None,
            );
            ctx.sink.record_entry(&failed);
            return Ok(());
        }

        let mut upstream_leftover = Vec::new();
        match forward_http_response(
            &mut upstream,
            &mut upstream_leftover,
            &mut client,
            req.method.eq_ignore_ascii_case("HEAD"),
        )
        .await
        {
            Ok(resp) => {
                let completed = build_peek_entry(
                    &entry_id,
                    "proxy-http",
                    &started_at,
                    Some(&now_utc_rfc3339()),
                    &req.method,
                    &full_url,
                    &req.headers,
                    Some(&req_body),
                    Some(&resp),
                    None,
                    Some(json!({
                        "captureChannel": "http-proxy",
                        "clientAddr": peer_addr.to_string(),
                        "durationMs": req_started.elapsed().as_secs_f64() * 1000.0,
                    })),
                );
                ctx.sink.record_entry(&completed);
            }
            Err(err) => {
                let failed = build_peek_entry(
                    &entry_id,
                    "proxy-http",
                    &started_at,
                    Some(&now_utc_rfc3339()),
                    &req.method,
                    &full_url,
                    &req.headers,
                    Some(&req_body),
                    None,
                    Some(("response", &err)),
                    None,
                );
                ctx.sink.record_entry(&failed);
                return Ok(());
            }
        }

        if should_close_connection(&req.headers) {
            return Ok(());
        }
    }
}

/// SOCKS5 通道下直接承载明文 HTTP/1.1 的捕获循环（例如 80 端口或明文 API）。
async fn handle_plain_http_tunnel(
    mut client: TcpStream,
    host: &str,
    port: u16,
    peer_addr: SocketAddr,
    source_tag: &str,
    ctx: Arc<ProxyContext>,
) -> Result<(), String> {
    let mut upstream = tokio::time::timeout(
        CONNECT_TIMEOUT,
        TcpStream::connect(format_socket_target(host, port)),
    )
    .await
    .map_err(|_| "连接上游超时".to_owned())?
    .map_err(|e| format!("连接上游失败: {e}"))?;

    let mut client_leftover = Vec::new();
    let mut upstream_leftover = Vec::new();

    loop {
        let Some(req) = read_http_request_head(&mut client, &mut client_leftover).await? else {
            return Ok(());
        };
        let started_at = now_utc_rfc3339();
        let started = Instant::now();
        let entry_id = format!("cap-{}", Uuid::new_v4());
        let host_header = find_header(&req.headers, "host").unwrap_or(host);
        let full_url = if req.target.starts_with("http://") || req.target.starts_with("https://") {
            req.target.clone()
        } else {
            let authority = if host_header.contains(':') || port == 80 {
                host_header.to_owned()
            } else {
                format!("{host_header}:{port}")
            };
            format!("http://{authority}{}", req.target)
        };

        let req_body =
            read_http_body(&mut client, &mut client_leftover, &req.headers, true).await?;
        let pending = build_peek_entry(
            &entry_id,
            source_tag,
            &started_at,
            None,
            &req.method,
            &full_url,
            &req.headers,
            Some(&req_body),
            None,
            None,
            Some(json!({
                "captureChannel": source_tag,
                "clientAddr": peer_addr.to_string(),
            })),
        );
        ctx.sink.record_entry(&pending);
        ctx.stats.total_requests.fetch_add(1, Ordering::Relaxed);

        let outbound =
            build_outbound_http_request(&req.method, &req.target, &req.headers, &req_body.raw_wire);
        if let Err(err) = upstream.write_all(&outbound).await {
            let msg = format!("写入上游失败: {err}");
            let failed = build_peek_entry(
                &entry_id,
                source_tag,
                &started_at,
                Some(&now_utc_rfc3339()),
                &req.method,
                &full_url,
                &req.headers,
                Some(&req_body),
                None,
                Some(("io", &msg)),
                None,
            );
            ctx.sink.record_entry(&failed);
            return Err(msg);
        }

        match forward_http_response(
            &mut upstream,
            &mut upstream_leftover,
            &mut client,
            req.method.eq_ignore_ascii_case("HEAD"),
        )
        .await
        {
            Ok(resp) => {
                let completed = build_peek_entry(
                    &entry_id,
                    source_tag,
                    &started_at,
                    Some(&now_utc_rfc3339()),
                    &req.method,
                    &full_url,
                    &req.headers,
                    Some(&req_body),
                    Some(&resp),
                    None,
                    Some(json!({
                        "captureChannel": source_tag,
                        "clientAddr": peer_addr.to_string(),
                        "durationMs": started.elapsed().as_secs_f64() * 1000.0,
                    })),
                );
                ctx.sink.record_entry(&completed);
            }
            Err(err) => {
                let failed = build_peek_entry(
                    &entry_id,
                    source_tag,
                    &started_at,
                    Some(&now_utc_rfc3339()),
                    &req.method,
                    &full_url,
                    &req.headers,
                    Some(&req_body),
                    None,
                    Some(("response", &err)),
                    None,
                );
                ctx.sink.record_entry(&failed);
                return Err(err);
            }
        }

        if should_close_connection(&req.headers) {
            return Ok(());
        }
    }
}

// =============================================================================
// HTTPS / TLS 处理核心：ClientHello SNI 嗅探 + 免证书透传 / MITM 解密
// =============================================================================

async fn handle_tls_or_tunnel(
    mut client: TcpStream,
    connect_host: &str,
    port: u16,
    peer_addr: SocketAddr,
    channel_prefix: &str,
    ctx: Arc<ProxyContext>,
) -> Result<(), String> {
    // 读取首包以嗅探是否为 TLS ClientHello 并提取 SNI（即使目标只是 IP:443 也能识别域名）
    let mut initial = vec![0u8; 4096];
    let read_n =
        match tokio::time::timeout(Duration::from_secs(10), client.read(&mut initial)).await {
            Ok(Ok(n)) if n > 0 => n,
            _ => return Ok(()),
        };
    initial.truncate(read_n);

    // 如果首包是明文 HTTP（极少数经 CONNECT 走 80 端口或非 TLS 端口的场景）
    if looks_like_http_request(&initial) {
        let prefixed = PrefixedStream::new(client, initial);
        return handle_prefixed_plain_http(
            prefixed,
            connect_host,
            port,
            peer_addr,
            &format!("{channel_prefix}-http"),
            ctx,
        )
        .await;
    }

    let hello = parse_tls_client_hello(&initial);
    let effective_host = hello
        .as_ref()
        .and_then(|h| h.sni.clone())
        .unwrap_or_else(|| connect_host.to_owned());

    // 若非 TLS、为 DoT（853 端口）或当前模式/规则不解密，则走免证书透传（同时完整记录 SNI/ALPN/耗时/字节数）
    if hello.is_none() || port == 853 || !ctx.should_mitm(&effective_host) {
        let source = format!("{channel_prefix}-tunnel");
        return handle_opaque_tcp_tunnel(
            client,
            connect_host,
            port,
            peer_addr,
            &source,
            hello.as_ref().and_then(|h| h.sni.clone()),
            hello.as_ref().map(|h| h.alpn.clone()),
            initial,
            ctx,
        )
        .await;
    }

    // 进入 HTTPS MITM 解密模式
    let mitm_source = format!("{channel_prefix}-mitm");
    let leaf = ctx.ca.cert_for_host(&effective_host)?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut server_cfg = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("构造 MITM ServerConfig 失败: {e}"))?
        .with_no_client_auth()
        .with_single_cert(leaf.cert_chain.clone(), leaf.private_key_der())
        .map_err(|e| format!("装载动态站点证书失败: {e}"))?;
    server_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];

    let acceptor = TlsAcceptor::from(Arc::new(server_cfg));
    let prefixed_client = PrefixedStream::new(client, initial);

    let tls_started_at = now_utc_rfc3339();
    let mut client_tls = match tokio::time::timeout(
        Duration::from_secs(15),
        acceptor.accept(prefixed_client),
    )
    .await
    {
        Ok(Ok(stream)) => stream,
        Ok(Err(err)) => {
            let msg = format!(
                "客户端 TLS 握手失败（可能未信任 Peek 根 CA 证书或目标 App 启用了 SSL Pinning）: {err}"
            );
            record_mitm_handshake_failure(
                &ctx,
                &mitm_source,
                &effective_host,
                port,
                &tls_started_at,
                peer_addr,
                &msg,
            );
            return Err(msg);
        }
        Err(_) => {
            let msg = "客户端 TLS 握手超时".to_owned();
            record_mitm_handshake_failure(
                &ctx,
                &mitm_source,
                &effective_host,
                port,
                &tls_started_at,
                peer_addr,
                &msg,
            );
            return Err(msg);
        }
    };

    // 连接真实上游并建立上游 TLS
    let upstream_tcp = tokio::time::timeout(
        CONNECT_TIMEOUT,
        TcpStream::connect(format_socket_target(connect_host, port)),
    )
    .await
    .map_err(|_| "连接上游超时".to_owned())?
    .map_err(|e| format!("连接上游失败: {e}"))?;
    let _ = upstream_tcp.set_nodelay(true);

    let rules = ctx.snapshot_rules();
    let client_cfg = if rules.insecure_upstream {
        Arc::clone(&ctx.insecure_tls_client)
    } else {
        Arc::clone(&ctx.strict_tls_client)
    };
    let connector = TlsConnector::from(client_cfg);
    let server_name = ServerName::try_from(effective_host.clone())
        .map_err(|_| format!("无效的上游域名/IP: {effective_host}"))?;
    let mut upstream_tls = tokio::time::timeout(
        CONNECT_TIMEOUT,
        connector.connect(server_name, upstream_tcp),
    )
    .await
    .map_err(|_| "上游 TLS 握手超时".to_owned())?
    .map_err(|e| format!("上游 TLS 握手失败: {e}"))?;

    ctx.stats.mitm_sessions.fetch_add(1, Ordering::Relaxed);

    // 在解密后的 TLS 流上循环处理 HTTP/1.1 Keep-Alive 请求与响应
    let mut client_leftover = Vec::new();
    let mut upstream_leftover = Vec::new();
    loop {
        let Some(req) = read_http_request_head(&mut client_tls, &mut client_leftover).await? else {
            return Ok(());
        };
        let started_at = now_utc_rfc3339();
        let started = Instant::now();
        let entry_id = format!("cap-{}", Uuid::new_v4());

        let host_header = find_header(&req.headers, "host").unwrap_or(&effective_host);
        let authority = if host_header.contains(':') || port == 443 {
            host_header.to_owned()
        } else {
            format!("{host_header}:{port}")
        };
        let full_url = if req.target.starts_with("https://") || req.target.starts_with("http://") {
            req.target.clone()
        } else {
            format!("https://{authority}{}", req.target)
        };

        let req_body =
            read_http_body(&mut client_tls, &mut client_leftover, &req.headers, true).await?;

        let pending = build_peek_entry(
            &entry_id,
            &mitm_source,
            &started_at,
            None,
            &req.method,
            &full_url,
            &req.headers,
            Some(&req_body),
            None,
            None,
            Some(json!({
                "captureChannel": mitm_source,
                "tlsDecrypted": true,
                "sni": effective_host,
                "clientAddr": peer_addr.to_string(),
            })),
        );
        ctx.sink.record_entry(&pending);
        ctx.stats.total_requests.fetch_add(1, Ordering::Relaxed);

        let outbound =
            build_outbound_http_request(&req.method, &req.target, &req.headers, &req_body.raw_wire);
        if let Err(err) = upstream_tls.write_all(&outbound).await {
            let msg = format!("写入上游 HTTPS 请求失败: {err}");
            let failed = build_peek_entry(
                &entry_id,
                &mitm_source,
                &started_at,
                Some(&now_utc_rfc3339()),
                &req.method,
                &full_url,
                &req.headers,
                Some(&req_body),
                None,
                Some(("io", &msg)),
                None,
            );
            ctx.sink.record_entry(&failed);
            return Err(msg);
        }

        match forward_http_response(
            &mut upstream_tls,
            &mut upstream_leftover,
            &mut client_tls,
            req.method.eq_ignore_ascii_case("HEAD"),
        )
        .await
        {
            Ok(resp) => {
                let completed = build_peek_entry(
                    &entry_id,
                    &mitm_source,
                    &started_at,
                    Some(&now_utc_rfc3339()),
                    &req.method,
                    &full_url,
                    &req.headers,
                    Some(&req_body),
                    Some(&resp),
                    None,
                    Some(json!({
                        "captureChannel": mitm_source,
                        "tlsDecrypted": true,
                        "sni": effective_host,
                        "clientAddr": peer_addr.to_string(),
                        "durationMs": started.elapsed().as_secs_f64() * 1000.0,
                    })),
                );
                ctx.sink.record_entry(&completed);
            }
            Err(err) => {
                let failed = build_peek_entry(
                    &entry_id,
                    &mitm_source,
                    &started_at,
                    Some(&now_utc_rfc3339()),
                    &req.method,
                    &full_url,
                    &req.headers,
                    Some(&req_body),
                    None,
                    Some(("response", &err)),
                    None,
                );
                ctx.sink.record_entry(&failed);
                return Err(err);
            }
        }

        if should_close_connection(&req.headers) {
            let _ = client_tls.shutdown().await;
            let _ = upstream_tls.shutdown().await;
            return Ok(());
        }
    }
}

/// 当流已经预读出首包且判定为明文 HTTP 时走通用流式处理。
async fn handle_prefixed_plain_http<S>(
    mut client: S,
    host: &str,
    port: u16,
    peer_addr: SocketAddr,
    source_tag: &str,
    ctx: Arc<ProxyContext>,
) -> Result<(), String>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut upstream = tokio::time::timeout(
        CONNECT_TIMEOUT,
        TcpStream::connect(format_socket_target(host, port)),
    )
    .await
    .map_err(|_| "连接上游超时".to_owned())?
    .map_err(|e| format!("连接上游失败: {e}"))?;

    let mut client_leftover = Vec::new();
    let mut upstream_leftover = Vec::new();

    loop {
        let Some(req) = read_http_request_head(&mut client, &mut client_leftover).await? else {
            return Ok(());
        };
        let started_at = now_utc_rfc3339();
        let entry_id = format!("cap-{}", Uuid::new_v4());
        let host_header = find_header(&req.headers, "host").unwrap_or(host);
        let full_url = format!("http://{host_header}{}", req.target);
        let req_body =
            read_http_body(&mut client, &mut client_leftover, &req.headers, true).await?;

        let pending = build_peek_entry(
            &entry_id,
            source_tag,
            &started_at,
            None,
            &req.method,
            &full_url,
            &req.headers,
            Some(&req_body),
            None,
            None,
            Some(json!({ "clientAddr": peer_addr.to_string() })),
        );
        ctx.sink.record_entry(&pending);
        ctx.stats.total_requests.fetch_add(1, Ordering::Relaxed);

        let outbound =
            build_outbound_http_request(&req.method, &req.target, &req.headers, &req_body.raw_wire);
        upstream
            .write_all(&outbound)
            .await
            .map_err(|e| e.to_string())?;
        let resp = forward_http_response(
            &mut upstream,
            &mut upstream_leftover,
            &mut client,
            req.method.eq_ignore_ascii_case("HEAD"),
        )
        .await?;
        let completed = build_peek_entry(
            &entry_id,
            source_tag,
            &started_at,
            Some(&now_utc_rfc3339()),
            &req.method,
            &full_url,
            &req.headers,
            Some(&req_body),
            Some(&resp),
            None,
            Some(json!({ "clientAddr": peer_addr.to_string() })),
        );
        ctx.sink.record_entry(&completed);
        if should_close_connection(&req.headers) {
            return Ok(());
        }
    }
}

/// 免证书透传隧道：原样转发加密字节流，同时把域名（SNI）、端口、上下行字节数和持续时间记录到 Peek 列表。
#[allow(clippy::too_many_arguments)]
async fn handle_opaque_tcp_tunnel(
    mut client: TcpStream,
    connect_host: &str,
    port: u16,
    peer_addr: SocketAddr,
    source_tag: &str,
    sni: Option<String>,
    alpn: Option<Vec<String>>,
    initial_bytes: Vec<u8>,
    ctx: Arc<ProxyContext>,
) -> Result<(), String> {
    let rules = ctx.snapshot_rules();
    let started_at = now_utc_rfc3339();
    let started = Instant::now();
    let entry_id = format!("tun-{}", Uuid::new_v4());
    let display_host = sni.as_deref().unwrap_or(connect_host);
    let scheme = if sni.is_some() || port == 443 {
        "https"
    } else {
        "tcp"
    };
    let display_url = if (scheme == "https" && port == 443) || (scheme == "http" && port == 80) {
        format!("{scheme}://{display_host}/")
    } else {
        format!("{scheme}://{display_host}:{port}/")
    };

    ctx.stats
        .passthrough_tunnels
        .fetch_add(1, Ordering::Relaxed);

    let mut req_headers = vec![
        ("Host".to_owned(), format!("{display_host}:{port}")),
        (
            "X-Peek-Capture-Mode".to_owned(),
            "passthrough (免证书透传)".to_owned(),
        ),
    ];
    if let Some(ref sni_val) = sni {
        req_headers.push(("X-Peek-TLS-SNI".to_owned(), sni_val.clone()));
    }
    if let Some(ref alpn_list) = alpn
        && !alpn_list.is_empty()
    {
        req_headers.push(("X-Peek-TLS-ALPN".to_owned(), alpn_list.join(", ")));
    }

    if rules.record_passthrough {
        let pending = build_peek_entry(
            &entry_id,
            source_tag,
            &started_at,
            None,
            "CONNECT",
            &display_url,
            &req_headers,
            None,
            None,
            None,
            Some(json!({
                "captureChannel": source_tag,
                "tlsDecrypted": false,
                "sni": sni,
                "alpn": alpn,
                "target": format!("{connect_host}:{port}"),
                "clientAddr": peer_addr.to_string(),
            })),
        );
        ctx.sink.record_entry(&pending);
        ctx.stats.total_requests.fetch_add(1, Ordering::Relaxed);
    }

    let mut upstream = match tokio::time::timeout(
        CONNECT_TIMEOUT,
        TcpStream::connect(format_socket_target(connect_host, port)),
    )
    .await
    {
        Ok(Ok(stream)) => stream,
        Ok(Err(err)) => {
            let msg = format!("连接透传目标失败: {err}");
            if rules.record_passthrough {
                let failed = build_peek_entry(
                    &entry_id,
                    source_tag,
                    &started_at,
                    Some(&now_utc_rfc3339()),
                    "CONNECT",
                    &display_url,
                    &req_headers,
                    None,
                    None,
                    Some(("connect", &msg)),
                    None,
                );
                ctx.sink.record_entry(&failed);
            }
            return Err(msg);
        }
        Err(_) => {
            let msg = "连接透传目标超时".to_owned();
            if rules.record_passthrough {
                let failed = build_peek_entry(
                    &entry_id,
                    source_tag,
                    &started_at,
                    Some(&now_utc_rfc3339()),
                    "CONNECT",
                    &display_url,
                    &req_headers,
                    None,
                    None,
                    Some(("timeout", &msg)),
                    None,
                );
                ctx.sink.record_entry(&failed);
            }
            return Err(msg);
        }
    };

    let mut up_bytes = initial_bytes.len() as u64;
    if !initial_bytes.is_empty() {
        upstream
            .write_all(&initial_bytes)
            .await
            .map_err(|e| e.to_string())?;
    }

    let copy_res = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
    let down_bytes = match copy_res {
        Ok((c2s, s2c)) => {
            up_bytes += c2s;
            s2c
        }
        Err(_) => 0,
    };

    if rules.record_passthrough {
        let summary_json = json!({
            "mode": "passthrough",
            "note": "当前为免证书透传连接：HTTPS 密文原样转发，如需查看请求路径、Headers 与正文，请安装 Peek 根证书并切换为 HTTPS MITM 解密模式（或使用 Root 免证书 Hook 回传）。",
            "sni": sni,
            "alpn": alpn,
            "target": format!("{connect_host}:{port}"),
            "clientAddr": peer_addr.to_string(),
            "sentBytes": up_bytes,
            "receivedBytes": down_bytes,
            "durationMs": (started.elapsed().as_secs_f64() * 1000.0).round(),
        });
        let body_text = serde_json::to_string_pretty(&summary_json).unwrap_or_default();
        let resp = CapturedHttpResponse {
            status: 200,
            headers: vec![
                (
                    "Content-Type".to_owned(),
                    "application/json; charset=utf-8".to_owned(),
                ),
                ("X-Peek-Tunnel-Sent-Bytes".to_owned(), up_bytes.to_string()),
                (
                    "X-Peek-Tunnel-Received-Bytes".to_owned(),
                    down_bytes.to_string(),
                ),
            ],
            body: CapturedBody {
                bytes: body_text.as_bytes().to_vec(),
                raw_wire: Vec::new(),
                truncated: false,
            },
        };
        let completed = build_peek_entry(
            &entry_id,
            source_tag,
            &started_at,
            Some(&now_utc_rfc3339()),
            "CONNECT",
            &display_url,
            &req_headers,
            None,
            Some(&resp),
            None,
            Some(summary_json),
        );
        ctx.sink.record_entry(&completed);
    }

    Ok(())
}

fn record_mitm_handshake_failure(
    ctx: &ProxyContext,
    source: &str,
    host: &str,
    port: u16,
    started_at: &str,
    peer_addr: SocketAddr,
    message: &str,
) {
    let entry_id = format!("tls-err-{}", Uuid::new_v4());
    let url = if port == 443 {
        format!("https://{host}/")
    } else {
        format!("https://{host}:{port}/")
    };
    let headers = vec![
        ("Host".to_owned(), format!("{host}:{port}")),
        ("X-Peek-Capture-Mode".to_owned(), "mitm".to_owned()),
    ];
    let failed = build_peek_entry(
        &entry_id,
        source,
        started_at,
        Some(&now_utc_rfc3339()),
        "CONNECT",
        &url,
        &headers,
        None,
        None,
        Some(("tls_handshake", message)),
        Some(json!({
            "captureChannel": source,
            "clientAddr": peer_addr.to_string(),
            "hint": "请在手机安装并信任 Peek 根 CA 证书；若是启用了 SSL Pinning 的第三方域名，可将其加入「跳过解密域名」以自动透传。",
        })),
    );
    ctx.sink.record_entry(&failed);
    ctx.stats.total_requests.fetch_add(1, Ordering::Relaxed);
}

// =============================================================================
// 内置移动端证书门户、PAC 自动代理脚本与 `/_peek/ingest` 免证书回传 API
// =============================================================================

fn is_local_portal_request(target: &str, headers: &[(String, String)]) -> bool {
    if target.starts_with('/') {
        return true;
    }
    let host = find_header(headers, "host")
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(host.as_str(), "peek.ca" | "ca.peek" | "peek.local") {
        return true;
    }
    if let Ok(parsed) = url::Url::parse(target) {
        let p = parsed.path();
        if matches!(
            p,
            "/ca"
                | "/ca.cer"
                | "/ca.crt"
                | "/ca.pem"
                | "/ca.mobileconfig"
                | "/proxy.pac"
                | "/_peek/ingest"
                | "/health"
        ) && is_local_or_lan_host(parsed.host_str().unwrap_or(""))
        {
            return true;
        }
    }
    false
}

fn is_local_or_lan_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1" {
        return true;
    }
    if let Ok(IpAddr::V4(v4)) = host.parse::<IpAddr>() {
        return v4.is_private() || v4.is_loopback() || v4.is_link_local();
    }
    false
}

async fn handle_portal_request(
    client: &mut TcpStream,
    req: &ParsedHttpRequestHead,
    req_body: &[u8],
    ctx: &ProxyContext,
) -> Result<(), String> {
    let path = if req.target.starts_with('/') {
        req.target.split('?').next().unwrap_or("/").to_owned()
    } else if let Ok(parsed) = url::Url::parse(&req.target) {
        parsed.path().to_owned()
    } else {
        "/".to_owned()
    };

    let host_header = find_header(&req.headers, "host")
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("127.0.0.1:{}", ctx.bind_port));
    let android_hash = ctx.ca.android_cert_hash().unwrap_or_default();
    let android_path = format!("/{android_hash}.0");

    if req.method.eq_ignore_ascii_case("POST") && path == "/_peek/ingest" {
        match serde_json::from_slice::<IngestRequestPayload>(req_body) {
            Ok(payload) => {
                let entry_id = ctx.sink.ingest_external(payload);
                ctx.stats.total_requests.fetch_add(1, Ordering::Relaxed);
                ctx.stats.ingested_requests.fetch_add(1, Ordering::Relaxed);
                let body = json!({ "ok": true, "id": entry_id }).to_string();
                write_portal_response(
                    client,
                    200,
                    "OK",
                    "application/json; charset=utf-8",
                    body.as_bytes(),
                    None,
                )
                .await
            }
            Err(err) => {
                let body =
                    json!({ "ok": false, "error": format!("invalid json: {err}") }).to_string();
                write_portal_response(
                    client,
                    400,
                    "Bad Request",
                    "application/json; charset=utf-8",
                    body.as_bytes(),
                    None,
                )
                .await
            }
        }
    } else if path == "/health" {
        let info = ctx.ca.info().ok();
        let rules = ctx.snapshot_rules();
        let body = json!({
            "ok": true,
            "service": "peek-desktop-capture",
            "port": ctx.bind_port,
            "mode": rules.mode,
            "caFingerprint": info.map(|i| i.sha256_fingerprint),
        })
        .to_string();
        write_portal_response(
            client,
            200,
            "OK",
            "application/json; charset=utf-8",
            body.as_bytes(),
            None,
        )
        .await
    } else if path == "/ca.cer" || path == "/ca.crt" {
        let der = ctx.ca.ca_cert_der()?;
        write_portal_response(
            client,
            200,
            "OK",
            "application/x-x509-ca-cert",
            &der,
            Some("attachment; filename=\"peek-root-ca.cer\""),
        )
        .await
    } else if path == "/ca.pem" {
        let pem = ctx.ca.ca_cert_pem()?;
        write_portal_response(
            client,
            200,
            "OK",
            "application/x-pem-file",
            pem.as_bytes(),
            Some("attachment; filename=\"peek-root-ca.pem\""),
        )
        .await
    } else if path == "/ca.mobileconfig" {
        let xml = ctx.ca.mobileconfig_xml()?;
        write_portal_response(
            client,
            200,
            "OK",
            "application/x-apple-aspen-config",
            xml.as_bytes(),
            Some("attachment; filename=\"peek-root-ca.mobileconfig\""),
        )
        .await
    } else if path == android_path || path == "/android.0" {
        let pem = ctx.ca.ca_cert_pem()?;
        let disp = format!("attachment; filename=\"{android_hash}.0\"");
        write_portal_response(
            client,
            200,
            "OK",
            "application/x-pem-file",
            pem.as_bytes(),
            Some(&disp),
        )
        .await
    } else if path == "/proxy.pac" {
        let proxy_endpoint = if host_header.contains(':') {
            host_header.clone()
        } else {
            format!("{host_header}:{}", ctx.bind_port)
        };
        let rules = ctx.snapshot_rules();
        let pac = build_pac_script(&proxy_endpoint, &rules.exclude_hosts);
        write_portal_response(
            client,
            200,
            "OK",
            "application/x-ns-proxy-autoconfig; charset=utf-8",
            pac.as_bytes(),
            None,
        )
        .await
    } else {
        let info = ctx.ca.info()?;
        let html = build_portal_html(&host_header, &info);
        write_portal_response(
            client,
            200,
            "OK",
            "text/html; charset=utf-8",
            html.as_bytes(),
            None,
        )
        .await
    }
}

async fn write_portal_response(
    client: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    body: &[u8],
    disposition: Option<&str>,
) -> Result<(), String> {
    let mut header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n",
        body.len()
    );
    if let Some(disp) = disposition {
        header.push_str(&format!("Content-Disposition: {disp}\r\n"));
    }
    header.push_str("\r\n");
    client
        .write_all(header.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    client.write_all(body).await.map_err(|e| e.to_string())?;
    Ok(())
}

async fn write_simple_http_error(
    client: &mut TcpStream,
    status: u16,
    reason: &str,
    detail: &str,
) -> Result<(), String> {
    write_portal_response(
        client,
        status,
        reason,
        "text/plain; charset=utf-8",
        detail.as_bytes(),
        None,
    )
    .await
}

pub fn build_pac_script(proxy_endpoint: &str, exclude_hosts: &[String]) -> String {
    let mut checks = String::new();
    for raw in exclude_hosts {
        let pat = raw.trim();
        if pat.is_empty() {
            continue;
        }
        let escaped = pat.replace('\\', "\\\\").replace('"', "\\\"");
        checks.push_str(&format!(
            "  if (shExpMatch(host, \"{escaped}\")) return \"DIRECT\";\n"
        ));
    }
    format!(
        r#"function FindProxyForURL(url, host) {{
  if (isPlainHostName(host) || host === "127.0.0.1" || host === "localhost" || host === "::1") {{
    return "DIRECT";
  }}
{checks}  return "PROXY {proxy_endpoint}; DIRECT";
}}
"#
    )
}

fn build_portal_html(host: &str, info: &super::CaInfo) -> String {
    format!(
        r#"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1" />
<title>Peek Desktop 抓包证书与代理安装</title>
<style>
  body {{ font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif; margin: 0; background: #0f172a; color: #e2e8f0; padding: 24px 16px; }}
  .card {{ max-width: 520px; margin: 0 auto; background: #1e293b; border: 1px solid #334155; border-radius: 14px; padding: 22px; box-shadow: 0 12px 32px rgba(0,0,0,0.35); }}
  h1 {{ margin: 0 0 8px; font-size: 20px; }}
  p {{ color: #94a3b8; font-size: 13px; line-height: 1.6; }}
  .btn {{ display: block; text-decoration: none; text-align: center; padding: 12px 16px; border-radius: 10px; font-weight: 600; margin: 10px 0; font-size: 14px; }}
  .primary {{ background: #2563eb; color: #fff; }}
  .secondary {{ background: #334155; color: #f8fafc; }}
  .meta {{ background: #0f172a; border-radius: 8px; padding: 12px; font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 11px; word-break: break-all; color: #cbd5e1; margin-top: 14px; }}
  ol {{ padding-left: 18px; color: #cbd5e1; font-size: 13px; line-height: 1.65; }}
</style>
</head>
<body>
  <div class="card">
    <h1>Peek Desktop 扩展抓包证书</h1>
    <p>选择与当前设备匹配的证书格式安装。若仅使用免证书透传模式（仅看 HTTP 明文与 HTTPS 域名/耗时），则无需安装证书。</p>
    <a class="btn primary" href="/ca.mobileconfig">iOS / iPadOS 一键安装描述文件 (.mobileconfig)</a>
    <a class="btn secondary" href="/ca.cer">Android / 桌面端通用根证书 (.cer)</a>
    <a class="btn secondary" href="/{android_file}">Android Root 系统证书 ({android_file})</a>
    <a class="btn secondary" href="/proxy.pac">PAC 自动代理脚本 (/proxy.pac)</a>
    <ol>
      <li><strong>iOS</strong>：点上方描述文件允许下载 → 设置 → 通用 → VPN 与设备管理安装 → <strong>关于本机 → 证书信任设置</strong> 开启完全信任。</li>
      <li><strong>Android</strong>：下载 <code>.cer</code> → 设置 → 安全/加密与凭据 → 安装 CA 证书；抓第三方 Release 包建议在桌面端使用 Root 系统证书一键安装或免证书 Hook 回传。</li>
    </ol>
    <div class="meta">
      Proxy: {host}<br/>
      CN: {cn}<br/>
      Android Hash: {android_file}<br/>
      SHA-256: {fp}
    </div>
  </div>
</body>
</html>"#,
        android_file = info.android_system_filename,
        cn = info.common_name,
        fp = info.sha256_fingerprint,
    )
}

// =============================================================================
// HTTP/1.1 解析、转发、Chunked 与压缩解压辅助
// =============================================================================

struct ParsedHttpRequestHead {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
}

struct CapturedBody {
    bytes: Vec<u8>,
    raw_wire: Vec<u8>,
    truncated: bool,
}

struct CapturedHttpResponse {
    status: i64,
    headers: Vec<(String, String)>,
    body: CapturedBody,
}

async fn read_http_request_head<S: AsyncRead + Unpin>(
    stream: &mut S,
    leftover: &mut Vec<u8>,
) -> Result<Option<ParsedHttpRequestHead>, String> {
    let mut buf = std::mem::take(leftover);
    let header_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        if buf.len() >= MAX_HEADER_BYTES {
            return Err("请求头超过 64 KiB 限制".into());
        }
        let mut chunk = [0u8; 4096];
        let n = match tokio::time::timeout(IO_IDLE_TIMEOUT, stream.read(&mut chunk)).await {
            Ok(Ok(0)) => {
                if buf.is_empty() {
                    return Ok(None);
                }
                return Err("连接在请求头完成前关闭".into());
            }
            Ok(Ok(n)) => n,
            Ok(Err(err)) => return Err(err.to_string()),
            Err(_) => return Ok(None),
        };
        buf.extend_from_slice(&chunk[..n]);
    };

    let head_bytes = &buf[..header_end];
    let mut raw_headers = [httparse::EMPTY_HEADER; 128];
    let mut parsed = httparse::Request::new(&mut raw_headers);
    match parsed.parse(head_bytes) {
        Ok(httparse::Status::Complete(_)) => {}
        _ => return Err("无法解析 HTTP 请求头".into()),
    }

    let method = parsed.method.unwrap_or("GET").to_owned();
    let target = parsed.path.unwrap_or("/").to_owned();
    let headers = parsed
        .headers
        .iter()
        .map(|h| {
            (
                h.name.to_owned(),
                String::from_utf8_lossy(h.value).into_owned(),
            )
        })
        .collect();

    *leftover = buf.split_off(header_end);
    Ok(Some(ParsedHttpRequestHead {
        method,
        target,
        headers,
    }))
}

async fn read_http_body<S: AsyncRead + Unpin>(
    stream: &mut S,
    leftover: &mut Vec<u8>,
    headers: &[(String, String)],
    is_request: bool,
) -> Result<CapturedBody, String> {
    if is_chunked(headers) {
        let mut raw_wire = Vec::new();
        let mut decoded = Vec::new();
        let mut truncated = false;
        loop {
            let line = read_line_crlf(stream, leftover, &mut raw_wire).await?;
            let size_hex = line.split(';').next().unwrap_or("").trim();
            let chunk_size =
                usize::from_str_radix(size_hex, 16).map_err(|_| "无效的 chunked 块大小")?;
            if chunk_size == 0 {
                // 读取尾部 trailers 直到空行
                loop {
                    let trailer = read_line_crlf(stream, leftover, &mut raw_wire).await?;
                    if trailer.is_empty() {
                        break;
                    }
                }
                break;
            }
            let chunk_data = read_exact_buffered(stream, leftover, chunk_size).await?;
            raw_wire.extend_from_slice(&chunk_data);
            if decoded.len() < MAX_CAPTURE_BODY_BYTES {
                let remain = MAX_CAPTURE_BODY_BYTES - decoded.len();
                let take = remain.min(chunk_data.len());
                decoded.extend_from_slice(&chunk_data[..take]);
                if take < chunk_data.len() {
                    truncated = true;
                }
            } else {
                truncated = true;
            }
            let crlf = read_exact_buffered(stream, leftover, 2).await?;
            raw_wire.extend_from_slice(&crlf);
        }
        return Ok(CapturedBody {
            bytes: decoded,
            raw_wire,
            truncated,
        });
    }

    if let Some(len) = parse_content_length(headers) {
        if len == 0 {
            return Ok(CapturedBody {
                bytes: Vec::new(),
                raw_wire: Vec::new(),
                truncated: false,
            });
        }
        if is_request && len > 32 * 1024 * 1024 {
            return Err("请求体超过代理缓冲上限 (32 MiB)".into());
        }
        let raw_wire = read_exact_buffered(stream, leftover, len).await?;
        let truncated = raw_wire.len() > MAX_CAPTURE_BODY_BYTES;
        let bytes = if truncated {
            raw_wire[..MAX_CAPTURE_BODY_BYTES].to_vec()
        } else {
            raw_wire.clone()
        };
        return Ok(CapturedBody {
            bytes,
            raw_wire,
            truncated,
        });
    }

    Ok(CapturedBody {
        bytes: Vec::new(),
        raw_wire: Vec::new(),
        truncated: false,
    })
}

/// 边从上游读取响应边实时回写给客户端，确保流式响应与大文件下载不被卡住，同时提取捕获正文。
async fn forward_http_response<U, C>(
    upstream: &mut U,
    upstream_leftover: &mut Vec<u8>,
    client: &mut C,
    is_head_request: bool,
) -> Result<CapturedHttpResponse, String>
where
    U: AsyncRead + Unpin,
    C: AsyncWrite + Unpin,
{
    let mut buf = std::mem::take(upstream_leftover);
    let header_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        if buf.len() >= MAX_HEADER_BYTES {
            return Err("响应头超过 64 KiB 限制".into());
        }
        let mut chunk = [0u8; 4096];
        let n = match tokio::time::timeout(IO_IDLE_TIMEOUT, upstream.read(&mut chunk)).await {
            Ok(Ok(0)) => return Err("上游在响应头返回前关闭连接".into()),
            Ok(Ok(n)) => n,
            Ok(Err(e)) => return Err(format!("读取上游响应头失败: {e}")),
            Err(_) => return Err("等待上游响应超时".into()),
        };
        buf.extend_from_slice(&chunk[..n]);
    };

    let head_bytes = buf[..header_end].to_vec();
    *upstream_leftover = buf.split_off(header_end);

    let mut raw_headers = [httparse::EMPTY_HEADER; 128];
    let mut parsed = httparse::Response::new(&mut raw_headers);
    match parsed.parse(&head_bytes) {
        Ok(httparse::Status::Complete(_)) => {}
        _ => return Err("无法解析上游 HTTP 响应头".into()),
    }
    let status = parsed.code.unwrap_or(200) as i64;
    let headers: Vec<(String, String)> = parsed
        .headers
        .iter()
        .map(|h| {
            (
                h.name.to_owned(),
                String::from_utf8_lossy(h.value).into_owned(),
            )
        })
        .collect();

    // 立即把响应头转发给客户端
    client
        .write_all(&head_bytes)
        .await
        .map_err(|e| format!("转发响应头给客户端失败: {e}"))?;

    let no_body = is_head_request || (100..200).contains(&status) || status == 204 || status == 304;
    if no_body {
        return Ok(CapturedHttpResponse {
            status,
            headers,
            body: CapturedBody {
                bytes: Vec::new(),
                raw_wire: Vec::new(),
                truncated: false,
            },
        });
    }

    let mut captured = Vec::new();
    let mut truncated = false;

    if is_chunked(&headers) {
        loop {
            let mut wire_line = Vec::new();
            let line = read_line_crlf(upstream, upstream_leftover, &mut wire_line).await?;
            client
                .write_all(&wire_line)
                .await
                .map_err(|e| e.to_string())?;
            let size_hex = line.split(';').next().unwrap_or("").trim();
            let chunk_size =
                usize::from_str_radix(size_hex, 16).map_err(|_| "无效的响应 chunked 大小")?;
            if chunk_size == 0 {
                loop {
                    let mut trailer_wire = Vec::new();
                    let trailer =
                        read_line_crlf(upstream, upstream_leftover, &mut trailer_wire).await?;
                    client
                        .write_all(&trailer_wire)
                        .await
                        .map_err(|e| e.to_string())?;
                    if trailer.is_empty() {
                        break;
                    }
                }
                break;
            }
            let mut remain = chunk_size;
            while remain > 0 {
                let piece =
                    read_some_buffered(upstream, upstream_leftover, remain.min(16384)).await?;
                if piece.is_empty() {
                    return Err("上游 chunked 响应提前结束".into());
                }
                client.write_all(&piece).await.map_err(|e| e.to_string())?;
                append_bounded(&mut captured, &piece, &mut truncated);
                remain -= piece.len();
            }
            let crlf = read_exact_buffered(upstream, upstream_leftover, 2).await?;
            client.write_all(&crlf).await.map_err(|e| e.to_string())?;
        }
    } else if let Some(mut remaining) = parse_content_length(&headers) {
        while remaining > 0 {
            let piece =
                read_some_buffered(upstream, upstream_leftover, remaining.min(16384)).await?;
            if piece.is_empty() {
                break;
            }
            client.write_all(&piece).await.map_err(|e| e.to_string())?;
            append_bounded(&mut captured, &piece, &mut truncated);
            remaining -= piece.len();
        }
    } else {
        // 无 Content-Length 且非 chunked：转发直到上游关闭
        if !upstream_leftover.is_empty() {
            let initial = std::mem::take(upstream_leftover);
            client
                .write_all(&initial)
                .await
                .map_err(|e| e.to_string())?;
            append_bounded(&mut captured, &initial, &mut truncated);
        }
        let mut buf = [0u8; 16384];
        loop {
            match tokio::time::timeout(IO_IDLE_TIMEOUT, upstream.read(&mut buf)).await {
                Ok(Ok(0)) => break,
                Ok(Ok(n)) => {
                    client
                        .write_all(&buf[..n])
                        .await
                        .map_err(|e| e.to_string())?;
                    append_bounded(&mut captured, &buf[..n], &mut truncated);
                }
                Ok(Err(_)) | Err(_) => break,
            }
        }
    }

    let _ = client.flush().await;
    Ok(CapturedHttpResponse {
        status,
        headers,
        body: CapturedBody {
            bytes: captured,
            raw_wire: Vec::new(),
            truncated,
        },
    })
}

fn append_bounded(target: &mut Vec<u8>, slice: &[u8], truncated: &mut bool) {
    if target.len() >= MAX_CAPTURE_BODY_BYTES {
        *truncated = true;
        return;
    }
    let remain = MAX_CAPTURE_BODY_BYTES - target.len();
    let take = remain.min(slice.len());
    target.extend_from_slice(&slice[..take]);
    if take < slice.len() {
        *truncated = true;
    }
}

async fn read_exact_buffered<S: AsyncRead + Unpin>(
    stream: &mut S,
    leftover: &mut Vec<u8>,
    count: usize,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(count.min(65536));
    if !leftover.is_empty() {
        let take = leftover.len().min(count);
        out.extend_from_slice(&leftover[..take]);
        leftover.drain(..take);
    }
    while out.len() < count {
        let need = count - out.len();
        let mut buf = vec![0u8; need.min(16384)];
        let n = tokio::time::timeout(IO_IDLE_TIMEOUT, stream.read(&mut buf))
            .await
            .map_err(|_| "读取网络正文超时".to_owned())?
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("对端提前关闭连接".into());
        }
        out.extend_from_slice(&buf[..n]);
    }
    Ok(out)
}

async fn read_some_buffered<S: AsyncRead + Unpin>(
    stream: &mut S,
    leftover: &mut Vec<u8>,
    max_len: usize,
) -> Result<Vec<u8>, String> {
    if !leftover.is_empty() {
        let take = leftover.len().min(max_len);
        let out = leftover[..take].to_vec();
        leftover.drain(..take);
        return Ok(out);
    }
    let mut buf = vec![0u8; max_len];
    let n = tokio::time::timeout(IO_IDLE_TIMEOUT, stream.read(&mut buf))
        .await
        .map_err(|_| "读取网络正文超时".to_owned())?
        .map_err(|e| e.to_string())?;
    buf.truncate(n);
    Ok(buf)
}

async fn read_line_crlf<S: AsyncRead + Unpin>(
    stream: &mut S,
    leftover: &mut Vec<u8>,
    wire_out: &mut Vec<u8>,
) -> Result<String, String> {
    loop {
        if let Some(pos) = leftover.windows(2).position(|w| w == b"\r\n") {
            let line_bytes = leftover[..pos].to_vec();
            wire_out.extend_from_slice(&leftover[..pos + 2]);
            leftover.drain(..pos + 2);
            return Ok(String::from_utf8_lossy(&line_bytes).into_owned());
        }
        if leftover.len() > 8192 {
            return Err("chunked 行过长".into());
        }
        let mut buf = [0u8; 1024];
        let n = tokio::time::timeout(IO_IDLE_TIMEOUT, stream.read(&mut buf))
            .await
            .map_err(|_| "读取 chunked 头超时".to_owned())?
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("chunked 流意外结束".into());
        }
        leftover.extend_from_slice(&buf[..n]);
    }
}

fn build_outbound_http_request(
    method: &str,
    path: &str,
    headers: &[(String, String)],
    raw_body: &[u8],
) -> Vec<u8> {
    let mut out = format!("{method} {path} HTTP/1.1\r\n").into_bytes();
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("proxy-connection")
            || k.eq_ignore_ascii_case("proxy-authorization")
        {
            continue;
        }
        out.extend_from_slice(k.as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(v.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(raw_body);
    out
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
}

fn find_header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn is_chunked(headers: &[(String, String)]) -> bool {
    find_header(headers, "transfer-encoding")
        .map(|v| v.to_ascii_lowercase().contains("chunked"))
        .unwrap_or(false)
}

fn parse_content_length(headers: &[(String, String)]) -> Option<usize> {
    find_header(headers, "content-length")?
        .trim()
        .parse::<usize>()
        .ok()
}

fn should_close_connection(headers: &[(String, String)]) -> bool {
    find_header(headers, "connection")
        .or_else(|| find_header(headers, "proxy-connection"))
        .map(|v| v.to_ascii_lowercase().contains("close"))
        .unwrap_or(false)
}

fn looks_like_http_request(bytes: &[u8]) -> bool {
    const PREFIXES: &[&[u8]] = &[
        b"GET ",
        b"POST ",
        b"PUT ",
        b"DELETE ",
        b"PATCH ",
        b"HEAD ",
        b"OPTIONS ",
        b"TRACE ",
    ];
    PREFIXES.iter().any(|p| bytes.starts_with(p))
}

fn parse_authority(authority: &str, default_port: u16) -> Result<(String, u16), String> {
    let trimmed = authority.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        let Some((ip, tail)) = rest.split_once(']') else {
            return Err("invalidAuthority".into());
        };
        let port = tail
            .strip_prefix(':')
            .and_then(|p| p.parse::<u16>().ok())
            .unwrap_or(default_port);
        return Ok((ip.to_owned(), port));
    }
    if let Some((host, port_str)) = trimmed.rsplit_once(':')
        && let Ok(port) = port_str.parse::<u16>()
    {
        return Ok((host.to_owned(), port));
    }
    Ok((trimmed.to_owned(), default_port))
}

fn resolve_http_proxy_target(
    target: &str,
    headers: &[(String, String)],
) -> Result<(String, String, u16, String), String> {
    if target.starts_with("http://") || target.starts_with("https://") {
        let parsed = url::Url::parse(target).map_err(|_| "invalidProxyUrl")?;
        let host = parsed.host_str().ok_or("missingHost")?.to_owned();
        let port = parsed.port_or_known_default().unwrap_or(80);
        let mut origin_path = parsed.path().to_owned();
        if origin_path.is_empty() {
            origin_path.push('/');
        }
        if let Some(q) = parsed.query() {
            origin_path.push('?');
            origin_path.push_str(q);
        }
        return Ok((target.to_owned(), host, port, origin_path));
    }
    let host_hdr = find_header(headers, "host").ok_or("missingHostHeader")?;
    let (host, port) = parse_authority(host_hdr, 80)?;
    let full_url = format!("http://{host_hdr}{target}");
    Ok((full_url, host, port, target.to_owned()))
}

fn format_socket_target(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn now_utc_rfc3339() -> String {
    DateTime::<Utc>::from(std::time::SystemTime::now())
        .format("%Y-%m-%dT%H:%M:%S%.6fZ")
        .to_string()
}

/// 将捕获的正文解码并封装为 Peek 标准 body 结构（自动解压 gzip/deflate/brotli 以便 JSON/文本直接预览）。
fn encode_peek_body(headers: &[(String, String)], body: &CapturedBody) -> Value {
    if body.bytes.is_empty() {
        return json!({ "kind": "empty", "size": 0 });
    }
    let encoding = find_header(headers, "content-encoding")
        .unwrap_or("")
        .to_ascii_lowercase();
    let decoded = maybe_decompress(&body.bytes, &encoding);
    let content_type = find_header(headers, "content-type")
        .unwrap_or("")
        .to_ascii_lowercase();

    let is_textual = content_type.is_empty()
        || content_type.starts_with("text/")
        || content_type.contains("json")
        || content_type.contains("xml")
        || content_type.contains("javascript")
        || content_type.contains("x-www-form-urlencoded")
        || content_type.contains("graphql");

    if is_textual && let Ok(text) = std::str::from_utf8(&decoded) {
        return json!({
            "kind": "text",
            "text": text,
            "size": decoded.len(),
            "truncated": body.truncated,
        });
    }

    json!({
        "kind": "bytes",
        "bytes": BASE64_STD.encode(&decoded),
        "size": decoded.len(),
        "truncated": body.truncated,
    })
}

fn maybe_decompress(bytes: &[u8], content_encoding: &str) -> Vec<u8> {
    if content_encoding.contains("gzip") {
        let mut decoder = GzDecoder::new(bytes);
        let mut out = Vec::new();
        if decoder
            .by_ref()
            .take((MAX_CAPTURE_BODY_BYTES as u64) + 1)
            .read_to_end(&mut out)
            .is_ok()
            && !out.is_empty()
        {
            return out;
        }
    } else if content_encoding.contains("deflate") {
        let mut decoder = DeflateDecoder::new(bytes);
        let mut out = Vec::new();
        if decoder
            .by_ref()
            .take((MAX_CAPTURE_BODY_BYTES as u64) + 1)
            .read_to_end(&mut out)
            .is_ok()
            && !out.is_empty()
        {
            return out;
        }
    } else if content_encoding.contains("br") {
        let mut decoder = brotli::Decompressor::new(bytes, 4096);
        let mut out = Vec::new();
        if decoder
            .by_ref()
            .take((MAX_CAPTURE_BODY_BYTES as u64) + 1)
            .read_to_end(&mut out)
            .is_ok()
            && !out.is_empty()
        {
            return out;
        }
    }
    bytes.to_vec()
}

#[allow(clippy::too_many_arguments)]
fn build_peek_entry(
    id: &str,
    source: &str,
    started_at: &str,
    completed_at: Option<&str>,
    method: &str,
    url: &str,
    req_headers: &[(String, String)],
    req_body: Option<&CapturedBody>,
    response: Option<&CapturedHttpResponse>,
    failure: Option<(&str, &str)>,
    extra: Option<Value>,
) -> Value {
    let header_pairs = |list: &[(String, String)]| -> Value {
        Value::Array(list.iter().map(|(k, v)| json!([k, v])).collect())
    };

    let mut request_obj = json!({
        "method": method,
        "url": url,
        "headers": header_pairs(req_headers),
        "body": req_body.map(|b| encode_peek_body(req_headers, b)).unwrap_or_else(|| json!({ "kind": "empty", "size": 0 })),
    });
    if let Some(ex) = extra {
        request_obj["extra"] = ex;
    }

    let mut entry = json!({
        "id": id,
        "source": source,
        "startedAt": started_at,
        "request": request_obj,
    });

    if let Some(done) = completed_at {
        entry["completedAt"] = Value::String(done.to_owned());
    }
    if let Some(resp) = response {
        entry["response"] = json!({
            "status": resp.status,
            "headers": header_pairs(&resp.headers),
            "body": encode_peek_body(&resp.headers, &resp.body),
        });
    }
    if let Some((kind, message)) = failure {
        entry["failure"] = json!({
            "kind": kind,
            "message": message,
        });
    }
    entry
}

// =============================================================================
// 纯 Rust TLS ClientHello SNI & ALPN 嗅探器（用于免证书透传与 SOCKS5 IP 反查域名）
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsClientHelloInfo {
    pub sni: Option<String>,
    pub alpn: Vec<String>,
}

pub fn parse_tls_client_hello(data: &[u8]) -> Option<TlsClientHelloInfo> {
    // TLS Plaintext Record Header: ContentType(1)=0x16, Version(2)=0x03xx, Length(2)
    if data.len() < 9 || data[0] != 0x16 || data[1] != 0x03 {
        return None;
    }
    let record_len = u16::from_be_bytes([data[3], data[4]]) as usize;
    let payload_end = (5 + record_len).min(data.len());
    let mut pos = 5;

    // Handshake Header: HandshakeType(1)=0x01 (ClientHello), Length(3)
    if pos + 4 > payload_end || data[pos] != 0x01 {
        return None;
    }
    pos += 4;

    // ClientVersion(2) + Random(32)
    if pos + 34 > payload_end {
        return None;
    }
    pos += 34;

    // SessionID: len(1) + bytes
    if pos + 1 > payload_end {
        return None;
    }
    let sid_len = data[pos] as usize;
    pos += 1 + sid_len;
    if pos + 2 > payload_end {
        return None;
    }

    // CipherSuites: len(2) + bytes
    let cs_len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
    pos += 2 + cs_len;
    if pos + 1 > payload_end {
        return None;
    }

    // CompressionMethods: len(1) + bytes
    let comp_len = data[pos] as usize;
    pos += 1 + comp_len;
    if pos + 2 > payload_end {
        return Some(TlsClientHelloInfo {
            sni: None,
            alpn: Vec::new(),
        });
    }

    // Extensions: total_len(2)
    let ext_total = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
    pos += 2;
    let ext_end = (pos + ext_total).min(payload_end);

    let mut sni = None;
    let mut alpn = Vec::new();

    while pos + 4 <= ext_end {
        let ext_type = u16::from_be_bytes([data[pos], data[pos + 1]]);
        let ext_len = u16::from_be_bytes([data[pos + 2], data[pos + 3]]) as usize;
        pos += 4;
        if pos + ext_len > ext_end {
            break;
        }
        let ext_data = &data[pos..pos + ext_len];
        pos += ext_len;

        if ext_type == 0x0000 && ext_data.len() >= 5 {
            // server_name list: list_len(2), name_type(1)=0x00, name_len(2), host_name
            let mut ep = 2;
            while ep + 3 <= ext_data.len() {
                let name_type = ext_data[ep];
                let name_len = u16::from_be_bytes([ext_data[ep + 1], ext_data[ep + 2]]) as usize;
                ep += 3;
                if ep + name_len > ext_data.len() {
                    break;
                }
                if name_type == 0x00
                    && let Ok(host) = std::str::from_utf8(&ext_data[ep..ep + name_len])
                {
                    sni = Some(host.to_owned());
                    break;
                }
                ep += name_len;
            }
        } else if ext_type == 0x0010 && ext_data.len() >= 3 {
            // ALPN: list_len(2), repeated { proto_len(1), proto }
            let mut ep = 2;
            while ep < ext_data.len() {
                let plen = ext_data[ep] as usize;
                ep += 1;
                if ep + plen > ext_data.len() {
                    break;
                }
                if let Ok(proto) = std::str::from_utf8(&ext_data[ep..ep + plen]) {
                    alpn.push(proto.to_owned());
                }
                ep += plen;
            }
        }
    }

    Some(TlsClientHelloInfo { sni, alpn })
}

/// 将已预读的字节切片重新拼回 `AsyncRead + AsyncWrite` 流头部，供 `TlsAcceptor` 无缝消费。
struct PrefixedStream<S> {
    inner: S,
    prefix: Vec<u8>,
    offset: usize,
}

impl<S> PrefixedStream<S> {
    fn new(inner: S, prefix: Vec<u8>) -> Self {
        Self {
            inner,
            prefix,
            offset: 0,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for PrefixedStream<S> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        if self.offset < self.prefix.len() {
            let remaining = &self.prefix[self.offset..];
            let take = remaining.len().min(buf.remaining());
            buf.put_slice(&remaining[..take]);
            self.offset += take;
            return std::task::Poll::Ready(Ok(()));
        }
        std::pin::Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for PrefixedStream<S> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_sni_and_alpn_from_tls_client_hello() {
        // 构造一个最小标准 TLS 1.2/1.3 ClientHello（含 SNI=api.peek.dev 与 ALPN=h2,http/1.1）
        let sni_host = b"api.peek.dev";
        let mut sni_ext = Vec::new();
        let list_len = (1 + 2 + sni_host.len()) as u16;
        sni_ext.extend_from_slice(&list_len.to_be_bytes());
        sni_ext.push(0x00); // host_name
        sni_ext.extend_from_slice(&(sni_host.len() as u16).to_be_bytes());
        sni_ext.extend_from_slice(sni_host);

        let mut alpn_ext = Vec::new();
        let protos = [b"h2".as_slice(), b"http/1.1".as_slice()];
        let alpn_body_len: usize = protos.iter().map(|p| 1 + p.len()).sum();
        alpn_ext.extend_from_slice(&(alpn_body_len as u16).to_be_bytes());
        for p in protos {
            alpn_ext.push(p.len() as u8);
            alpn_ext.extend_from_slice(p);
        }

        let mut exts = Vec::new();
        exts.extend_from_slice(&0x0000u16.to_be_bytes());
        exts.extend_from_slice(&(sni_ext.len() as u16).to_be_bytes());
        exts.extend_from_slice(&sni_ext);
        exts.extend_from_slice(&0x0010u16.to_be_bytes());
        exts.extend_from_slice(&(alpn_ext.len() as u16).to_be_bytes());
        exts.extend_from_slice(&alpn_ext);

        let mut body = Vec::new();
        body.extend_from_slice(&[0x03, 0x03]); // TLS 1.2
        body.extend_from_slice(&[0xaa; 32]); // Random
        body.push(0x00); // SessionID len
        body.extend_from_slice(&[0x00, 0x02, 0x13, 0x01]); // 1 cipher suite
        body.extend_from_slice(&[0x01, 0x00]); // 1 compression method
        body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
        body.extend_from_slice(&exts);

        let mut handshake = Vec::new();
        handshake.push(0x01); // ClientHello
        let blen = body.len();
        handshake.push(((blen >> 16) & 0xff) as u8);
        handshake.push(((blen >> 8) & 0xff) as u8);
        handshake.push((blen & 0xff) as u8);
        handshake.extend_from_slice(&body);

        let mut record = vec![0x16, 0x03, 0x01];
        record.extend_from_slice(&(handshake.len() as u16).to_be_bytes());
        record.extend_from_slice(&handshake);

        let parsed = parse_tls_client_hello(&record).expect("必须成功解析 ClientHello");
        assert_eq!(parsed.sni.as_deref(), Some("api.peek.dev"));
        assert_eq!(parsed.alpn, vec!["h2".to_owned(), "http/1.1".to_owned()]);
    }

    #[test]
    fn pac_script_includes_exclusions() {
        let pac = build_pac_script("192.168.1.10:8889", &["*.apple.com".into()]);
        assert!(pac.contains("PROXY 192.168.1.10:8889; DIRECT"));
        assert!(pac.contains("shExpMatch(host, \"*.apple.com\")"));
    }
}
