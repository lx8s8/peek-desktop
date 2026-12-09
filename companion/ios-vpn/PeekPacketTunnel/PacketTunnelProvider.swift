import Foundation
import NetworkExtension

/// Peek iOS Network Extension：通过虚拟 TUN 网络设置与 `NEProxySettings` 将全机 HTTP/HTTPS 流量导向桌面端抓包代理，
/// 同时自动排除回环地址与桌面端代理自身，防止网络环路。
final class PacketTunnelProvider: NEPacketTunnelProvider {

    override func startTunnel(
        options: [String: NSObject]?,
        completionHandler: @escaping (Error?) -> Void
    ) {
        let config = (protocolConfiguration as? NETunnelProviderProtocol)?.providerConfiguration ?? [:]
        guard let host = (config["host"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines),
              !host.isEmpty
        else {
            completionHandler(
                NSError(
                    domain: "local.peek.companion",
                    code: 1001,
                    userInfo: [NSLocalizedDescriptionKey: "未配置 Peek Desktop 代理地址"]
                )
            )
            return
        }
        let port = (config["port"] as? Int) ?? 8889
        let bypassDomains = (config["bypassDomains"] as? [String]) ?? []

        let settings = NEPacketTunnelNetworkSettings(tunnelRemoteAddress: host)
        settings.mtu = 1500

        // 配置轻量虚拟网卡地址，仅路由非代理目标并把代理入口挂载到全局 NEProxySettings。
        let ipv4 = NEIPv4Settings(addresses: ["198.18.0.1"], subnetMasks: ["255.255.255.252"])
        ipv4.includedRoutes = [NEIPv4Route(destinationAddress: "198.18.0.2", subnetMask: "255.255.255.255")]
        ipv4.excludedRoutes = [NEIPv4Route.default()]
        settings.ipv4Settings = ipv4

        let proxySettings = NEProxySettings()
        let server = NEProxyServer(address: host, port: port)
        proxySettings.httpEnabled = true
        proxySettings.httpServer = server
        proxySettings.httpsEnabled = true
        proxySettings.httpsServer = server
        proxySettings.excludeSimpleHostnames = true
        proxySettings.matchDomains = [""]
        var exceptions = ["localhost", "127.0.0.1", "*.local", host]
        exceptions.append(contentsOf: bypassDomains)
        proxySettings.exceptionList = exceptions
        settings.proxySettings = proxySettings

        setTunnelNetworkSettings(settings) { error in
            completionHandler(error)
        }
    }

    override func stopTunnel(
        with reason: NEProviderStopReason,
        completionHandler: @escaping () -> Void
    ) {
        completionHandler()
    }
}
