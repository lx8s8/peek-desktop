# Peek iOS VPN 伴侣（无签名 IPA / Xcode 源码工程）

本目录提供与 `peek-desktop` 扩展抓包引擎协同的 iOS 伴侣 App（SwiftUI + `NEPacketTunnelProvider` Network Extension）。

## 功能特点
- 一键通过 iOS 系统 VPN（`NEPacketTunnelProvider` + `NEProxySettings`）将设备网络流量转发至 `peek-desktop` 抓包端口，无需手动反复修改 Wi-Fi 代理；
- 内置一键连通性测试（`GET /health`）与一键 Safari 跳转安装 `.mobileconfig` 根证书描述文件；
- 支持 `socks5://host:port` 链接自动填充与自定义跳过域名列表（如 Apple / iCloud 系统域名）。

## 安装方式（Release 产物为无签名 IPA）
GitHub Actions 发布的 `Peek-Companion_<version>_ios-arm64-unsigned.ipa` 未包含 Apple 商业开发者分发签名，可按设备环境选择以下任一方式安装：
1. **TrollStore（巨魔）**：直接导入 `.ipa` 即可永久生效（支持 Network Extension）；
2. **Xcode 个人/企业证书签名**：在 macOS 上进入本目录运行 `xcodegen generate`，用 Xcode 打开 `PeekCompanion.xcodeproj`，将两个 Target 的 Signing Team 与 Bundle ID / App Group 改为你的开发者账号即可真机部署；
3. **Sideloadly / AltStore**：若使用免费 Apple ID 个人签名，Apple 限制免费账号无法签发 `packet-tunnel-provider` 权限；此时可直接使用桌面端内置的「iOS Wi-Fi PAC 自动代理」或「Shadowrocket / Surge / Stash / Clash」协同方案。
