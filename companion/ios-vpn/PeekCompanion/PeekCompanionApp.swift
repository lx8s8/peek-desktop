import SwiftUI

@main
struct PeekCompanionApp: App {
    @StateObject private var controller = TunnelController()

    var body: some Scene {
        WindowGroup {
            ContentView()
                .environmentObject(controller)
        }
    }
}

struct ContentView: View {
    @EnvironmentObject private var controller: TunnelController
    @AppStorage("peek_proxy_host") private var host: String = ""
    @AppStorage("peek_proxy_port") private var portText: String = "8889"
    @AppStorage("peek_bypass_domains") private var bypassText: String = "*.apple.com,*.icloud.com"
    @Environment(\.openURL) private var openURL

    private var parsedPort: Int {
        let p = Int(portText.trimmingCharacters(in: .whitespaces)) ?? 8889
        return min(max(p, 1), 65535)
    }

    private var trimmedHost: String {
        host.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    var body: some View {
        NavigationView {
            Form {
                Section(header: Text("隧道状态")) {
                    HStack {
                        Circle()
                            .fill(controller.isActive ? Color.green : Color.gray)
                            .frame(width: 10, height: 10)
                        Text(controller.statusText)
                            .font(.headline)
                    }
                    if !controller.errorMessage.isEmpty {
                        Text(controller.errorMessage)
                            .font(.caption)
                            .foregroundColor(.red)
                    }
                }

                Section(header: Text("Peek Desktop 抓包代理")) {
                    TextField("桌面端局域网 IP（如 192.168.1.10）", text: $host)
                        .keyboardType(.URL)
                        .autocapitalization(.none)
                        .disableAutocorrection(true)
                    TextField("端口（默认 8889）", text: $portText)
                        .keyboardType(.numberPad)
                    TextField("跳过域名（逗号分隔）", text: $bypassText)
                        .autocapitalization(.none)
                        .disableAutocorrection(true)

                    Button("测试桌面连通性 (/health)") {
                        guard !trimmedHost.isEmpty else { return }
                        Task { await controller.probeHealth(host: trimmedHost, port: parsedPort) }
                    }
                    .disabled(trimmedHost.isEmpty)

                    if !controller.healthMessage.isEmpty {
                        Text(controller.healthMessage)
                            .font(.caption2)
                            .foregroundColor(.secondary)
                    }
                }

                Section {
                    Button(action: {
                        let domains = bypassText
                            .split(separator: ",")
                            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
                            .filter { !$0.isEmpty }
                        Task {
                            await controller.toggle(
                                host: trimmedHost,
                                port: parsedPort,
                                bypassDomains: domains
                            )
                        }
                    }) {
                        HStack {
                            Spacer()
                            Text(controller.isActive ? "停止 VPN 抓包转发" : "启动 VPN 抓包转发")
                                .fontWeight(.semibold)
                            Spacer()
                        }
                    }
                    .foregroundColor(controller.isActive ? .red : .accentColor)
                    .disabled(controller.isBusy || (!controller.isActive && trimmedHost.isEmpty))
                }

                Section(header: Text("HTTPS 根证书与快速配置")) {
                    Button("Safari 安装 .mobileconfig 描述文件") {
                        if let url = URL(string: "http://\(trimmedHost):\(parsedPort)/ca.mobileconfig") {
                            openURL(url)
                        }
                    }
                    .disabled(trimmedHost.isEmpty)

                    Button("打开证书门户页 (/ca)") {
                        if let url = URL(string: "http://\(trimmedHost):\(parsedPort)/ca") {
                            openURL(url)
                        }
                    }
                    .disabled(trimmedHost.isEmpty)

                    Text("安装描述文件后，请前往「设置 → 通用 → 关于本机 → 证书信任设置」开启完全信任即可解密 HTTPS；若桌面端处于免证书透传模式，则无需安装描述文件。")
                        .font(.caption)
                        .foregroundColor(.secondary)
                }
            }
            .navigationTitle("Peek VPN")
            .onOpenURL { url in
                if let urlHost = url.host, !urlHost.isEmpty {
                    host = urlHost
                }
                if let urlPort = url.port, (1...65535).contains(urlPort) {
                    portText = String(urlPort)
                }
            }
        }
    }
}
