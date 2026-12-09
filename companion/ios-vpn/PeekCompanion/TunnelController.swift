import Foundation
import NetworkExtension

/// 管理 iOS 系统 `NETunnelProviderManager` 生命周期与配置持久化。
@MainActor
final class TunnelController: ObservableObject {
    @Published var status: NEVPNStatus = .disconnected
    @Published var errorMessage: String = ""
    @Published var healthMessage: String = ""
    @Published var isBusy: Bool = false

    private var manager: NETunnelProviderManager?
    private var statusObserver: NSObjectProtocol?

    private static let tunnelBundleID = "local.peek.companion.PeekCompanion.PacketTunnel"

    init() {
        Task { await reloadManager() }
        statusObserver = NotificationCenter.default.addObserver(
            forName: .NEVPNStatusDidChange,
            object: nil,
            queue: .main
        ) { [weak self] notification in
            guard let self,
                  let connection = notification.object as? NEVPNConnection
            else { return }
            Task { @MainActor in
                self.status = connection.status
            }
        }
    }

    deinit {
        if let observer = statusObserver {
            NotificationCenter.default.removeObserver(observer)
        }
    }

    var isActive: Bool {
        status == .connected || status == .connecting || status == .reasserting
    }

    var statusText: String {
        switch status {
        case .connected: return "已连接 · 抓包转发中"
        case .connecting: return "正在建立 VPN 隧道…"
        case .reasserting: return "正在重连…"
        case .disconnecting: return "正在断开…"
        case .disconnected: return "未连接"
        case .invalid: return "未配置"
        @unknown default: return "未知状态"
        }
    }

    func reloadManager() async {
        do {
            let list = try await NETunnelProviderManager.loadAllFromPreferences()
            if let existing = list.first {
                manager = existing
                status = existing.connection.status
            } else {
                manager = NETunnelProviderManager()
                status = .disconnected
            }
        } catch {
            errorMessage = "读取 VPN 配置失败（需支持 Network Extension 的签名权限）: \(error.localizedDescription)"
        }
    }

    func toggle(host: String, port: Int, bypassDomains: [String]) async {
        if isActive {
            manager?.connection.stopVPNTunnel()
            return
        }
        await start(host: host, port: port, bypassDomains: bypassDomains)
    }

    func start(host: String, port: Int, bypassDomains: [String]) async {
        isBusy = true
        errorMessage = ""
        defer { isBusy = false }

        do {
            let mgr = manager ?? NETunnelProviderManager()
            let proto = NETunnelProviderProtocol()
            proto.providerBundleIdentifier = Self.tunnelBundleID
            proto.serverAddress = "\(host):\(port)"
            proto.providerConfiguration = [
                "host": host,
                "port": port,
                "bypassDomains": bypassDomains,
            ]
            mgr.protocolConfiguration = proto
            mgr.localizedDescription = "Peek Desktop Capture"
            mgr.isEnabled = true

            try await mgr.saveToPreferences()
            try await mgr.loadFromPreferences()
            manager = mgr

            try mgr.connection.startVPNTunnel()
            status = mgr.connection.status
        } catch {
            errorMessage = "启动 VPN 隧道失败: \(error.localizedDescription)"
        }
    }

    func probeHealth(host: String, port: Int) async {
        healthMessage = "正在探测 http://\(host):\(port)/health ..."
        guard let url = URL(string: "http://\(host):\(port)/health") else {
            healthMessage = "地址格式无效"
            return
        }
        var request = URLRequest(url: url)
        request.timeoutInterval = 3.0
        do {
            let (data, response) = try await URLSession.shared.data(for: request)
            let code = (response as? HTTPURLResponse)?.statusCode ?? 0
            let body = String(data: data, encoding: .utf8) ?? ""
            healthMessage = "连接成功 (HTTP \(code)): \(body)"
        } catch {
            healthMessage = "无法连接桌面端: \(error.localizedDescription)"
        }
    }
}
