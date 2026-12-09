# Peek Android VPN 伴侣模板（对标 Reqable 协同模式）

本目录提供与 `peek-desktop` 扩展抓包单端口代理（HTTP + HTTPS MITM + SOCKS5）直连协同的 Android `VpnService` 参考实现。

## 为什么需要 VPN 伴侣？
- **捕获 Flutter 默认流量**：Dart `HttpClient` 默认忽略 Android 系统 Wi-Fi `http_proxy`，只有通过 `VpnService` 创建 TUN 虚拟网卡将 L3/L4 流量经 SOCKS5 转发到桌面端，才能完整捕获未接入 SDK 的 Flutter App、原生 Socket 与第三方 SDK 流量。
- **按 App 精准分流**：利用 `VpnService.Builder.addAllowedApplication(packageName)`，仅抓取指定测试 App，不干扰微信、浏览器或其它业务软件。
- **USB 零 Wi-Fi 隔离**：在桌面端开启「USB VPN 隧道」（`adb reverse tcp:8889 tcp:8889`）后，伴侣 App 将目标 SOCKS5 地址指向 `127.0.0.1:8889` 即可通过数据线直连桌面。

## 关于 HTTPS 证书说明
- **免证书透传模式**：无需在手机安装任何证书，桌面端可查看全部明文 HTTP 请求，以及 HTTPS 的真实域名（ClientHello SNI）、ALPN、耗时与上下行字节数。
- **HTTPS MITM 明文解密模式**：手机需信任 `peek-desktop` 根 CA（可通过桌面端「Root 系统 CA 一键无损注入」或在自研 Debug 包配置 `network_security_config.xml` 信任用户证书）。

## 集成 `tun2socks` 原生内核
推荐直接引入轻量开源 `hev-socks5-tunnel`（C 实现、MIT/GPL 友好、低耗电，支持单 FD 启动）：
1. 从 `https://github.com/heiher/hev-socks5-tunnel/releases` 获取 `libhev-socks5-tunnel.so`（`arm64-v8a` / `armeabi-v7a` / `x86_64`）放入 `app/src/main/jniLibs/`；
2. 将本目录的 `PeekVpnService.kt` 与 `AndroidManifest.xml` 声明合并进 Android 伴侣工程；
3. 从主页面扫描桌面端「SOCKS5 协同二维码」（`socks5://<host>:<port>`）即可一键拉起。
