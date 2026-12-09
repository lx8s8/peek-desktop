package dev.peek.companion.vpn

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Intent
import android.net.ProxyInfo
import android.net.VpnService
import android.os.Build
import android.os.ParcelFileDescriptor
import java.io.File
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Peek Desktop Android VPN 伴侣核心服务：
 * - 优先启用 `hev-socks5-tunnel` 将 TUN 文件描述符中的全量 TCP/UDP 包转发至桌面端 SOCKS5 单端口（完整捕获 Flutter 流量）；
 * - 若运行环境未加载原生库，则自动降级为 Android 10+ `VpnService.Builder.setHttpProxy` 代理模式保证可用性；
 * - 支持按目标 App 包名精准分流，并始终排除伴侣自身避免回环。
 */
class PeekVpnService : VpnService() {

    companion object {
        const val ACTION_START = "dev.peek.companion.vpn.START"
        const val ACTION_STOP = "dev.peek.companion.vpn.STOP"
        const val EXTRA_PROXY_HOST = "proxy_host"
        const val EXTRA_PROXY_PORT = "proxy_port"
        const val EXTRA_TARGET_PACKAGES = "target_packages"

        private const val CHANNEL_ID = "peek_vpn_capture"
        private const val NOTIFICATION_ID = 9889

        val isRunning = AtomicBoolean(false)
        @Volatile
        var activeEndpoint: String = ""
        @Volatile
        var activeEngine: String = ""
        @Volatile
        var lastError: String = ""

        fun readStats(): LongArray? {
            if (!isRunning.get() || !TProxyBridge.nativeLoaded) return null
            return runCatching { TProxyBridge.TProxyGetStats() }.getOrNull()
        }
    }

    private var tunInterface: ParcelFileDescriptor? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_STOP -> {
                stopTunnel()
                stopSelf()
                return START_NOT_STICKY
            }
            ACTION_START -> {
                val host = intent.getStringExtra(EXTRA_PROXY_HOST)?.trim().orEmpty()
                    .ifEmpty { "127.0.0.1" }
                val port = intent.getIntExtra(EXTRA_PROXY_PORT, 8889).coerceIn(1, 65535)
                val targetPackages =
                    intent.getStringArrayListExtra(EXTRA_TARGET_PACKAGES).orEmpty()
                startForeground(NOTIFICATION_ID, buildNotification(host, port))
                startTunnel(host, port, targetPackages)
            }
        }
        return START_STICKY
    }

    override fun onRevoke() {
        stopTunnel()
        super.onRevoke()
    }

    override fun onDestroy() {
        stopTunnel()
        super.onDestroy()
    }

    private fun startTunnel(host: String, port: Int, targetPackages: List<String>) {
        stopTunnel()
        lastError = ""
        try {
            val builder = Builder()
                .setSession("Peek Capture")
                .setMtu(8500)
                .addAddress("198.18.0.1", 30)
                .addRoute("0.0.0.0", 0)
                // 使用 hev-socks5-tunnel 内置 mapdns（本地虚拟 DNS），彻底解决 USB 隧道无法转发 UDP
                // 以及受限网络无法访问 8.8.8.8 导致的断网问题，并让桌面端直接拿到真实域名。
                .addDnsServer("198.18.0.2")

            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                builder.setMetered(false)
            }

            if (targetPackages.isNotEmpty()) {
                for (pkg in targetPackages) {
                    if (pkg != packageName) {
                        runCatching { builder.addAllowedApplication(pkg) }
                    }
                }
            } else {
                runCatching { builder.addDisallowedApplication(packageName) }
            }

            if (!TProxyBridge.nativeLoaded && Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                builder.setHttpProxy(ProxyInfo.buildDirectProxy(host, port))
            }

            val pfd = builder.establish()
                ?: throw IllegalStateException("未能建立 VPN 接口，请重新授权 VPN 权限")
            tunInterface = pfd

            if (TProxyBridge.nativeLoaded) {
                val configFile = File(cacheDir, "peek-tunnel.yml")
                configFile.writeText(
                    """
                    tunnel:
                      mtu: 8500
                      ipv4: 198.18.0.1
                    socks5:
                      port: $port
                      address: '$host'
                      udp: 'udp'
                    mapdns:
                      address: 198.18.0.2
                      port: 53
                      network: 100.64.0.0
                      netmask: 255.192.0.0
                      cache-size: 10000
                    misc:
                      task-stack-size: 86016
                      log-level: warn
                    """.trimIndent()
                )
                val ok = TProxyBridge.TProxyStartService(configFile.absolutePath, pfd.fd)
                if (!ok) {
                    throw IllegalStateException("启动转发引擎失败")
                }
                activeEngine = "SOCKS5 (mapdns)"
            } else {
                activeEngine = "HTTP Proxy"
            }

            activeEndpoint = "$host:$port"
            isRunning.set(true)
        } catch (err: Throwable) {
            lastError = err.message ?: err.toString()
            stopTunnel()
        }
    }

    private fun stopTunnel() {
        if (TProxyBridge.nativeLoaded) {
            runCatching { TProxyBridge.TProxyStopService() }
        }
        runCatching { tunInterface?.close() }
        tunInterface = null
        isRunning.set(false)
        activeEndpoint = ""
        activeEngine = ""
    }

    private fun buildNotification(host: String, port: Int): Notification {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val mgr = getSystemService(NotificationManager::class.java)
            val channel = NotificationChannel(
                CHANNEL_ID,
                "Peek Desktop 抓包隧道",
                NotificationManager.IMPORTANCE_LOW
            )
            mgr.createNotificationChannel(channel)
        }

        val openIntent = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        )

        val builder = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            Notification.Builder(this, CHANNEL_ID)
        } else {
            @Suppress("DEPRECATION")
            Notification.Builder(this)
        }
        return builder
            .setContentTitle("Peek 扩展抓包转发中")
            .setContentText("流量正经 SOCKS5 转发至 $host:$port")
            .setSmallIcon(android.R.drawable.stat_sys_upload)
            .setContentIntent(openIntent)
            .setOngoing(true)
            .build()
    }
}
