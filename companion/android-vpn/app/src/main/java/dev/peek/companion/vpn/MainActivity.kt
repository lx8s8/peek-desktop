package dev.peek.companion.vpn

import android.app.Activity
import android.app.AlertDialog
import android.content.Context
import android.content.Intent
import android.content.pm.ApplicationInfo
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.net.Uri
import android.net.VpnService
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.text.InputType
import android.view.Gravity
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import java.net.HttpURLConnection
import java.net.URL
import kotlin.concurrent.thread

/**
 * Peek Android VPN 伴侣主界面：
 * - 支持直接填写或解析 `socks5://host:port`（亦兼容桌面端扫码后通过系统 URI 拉起）；
 * - 支持一键切换 USB `127.0.0.1` 隧道模式（配合桌面端 `adb reverse`）；
 * - 支持可视化选择目标 App（只抓指定 Flutter/原生应用，不干扰其他 App）；
 * - 支持一键连通性探测 `/health` 与浏览器直达 `/ca` 安装根证书。
 */
class MainActivity : Activity() {

    companion object {
        private const val REQ_VPN_PERMISSION = 1001
        private const val PREFS_NAME = "peek_companion_prefs"
        private const val KEY_HOST = "host"
        private const val KEY_PORT = "port"
        private const val KEY_PACKAGES = "packages"
    }

    private lateinit var hostInput: EditText
    private lateinit var portInput: EditText
    private lateinit var statusLabel: TextView
    private lateinit var statsLabel: TextView
    private lateinit var appsLabel: TextView
    private lateinit var healthLabel: TextView
    private lateinit var toggleBtn: Button

    private val selectedPackages = linkedSetOf<String>()
    private val uiHandler = Handler(Looper.getMainLooper())
    private val statsTicker = object : Runnable {
        override fun run() {
            refreshStatusUi()
            uiHandler.postDelayed(this, 1000)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        loadPreferences()
        buildUi()
        handleIncomingUri(intent)
    }

    override fun onNewIntent(intent: Intent?) {
        super.onNewIntent(intent)
        handleIncomingUri(intent)
    }

    override fun onResume() {
        super.onResume()
        uiHandler.post(statsTicker)
    }

    override fun onPause() {
        uiHandler.removeCallbacks(statsTicker)
        super.onPause()
    }

    private fun handleIncomingUri(intent: Intent?) {
        val uri = intent?.data ?: return
        if (uri.scheme.equals("socks5", ignoreCase = true) ||
            uri.scheme.equals("http", ignoreCase = true)
        ) {
            uri.host?.takeIf { it.isNotBlank() }?.let { hostInput.setText(it) }
            if (uri.port in 1..65535) {
                portInput.setText(uri.port.toString())
            }
            savePreferences()
        }
    }

    private fun dp(v: Int): Int = (v * resources.displayMetrics.density).toInt()

    private fun buildUi() {
        val root = ScrollView(this).apply {
            setBackgroundColor(Color.parseColor("#0F172A"))
        }

        val container = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(20), dp(28), dp(20), dp(36))
        }

        val title = TextView(this).apply {
            text = "Peek VPN Companion"
            textSize = 22f
            setTypeface(null, Typeface.BOLD)
            setTextColor(Color.parseColor("#F8FAFC"))
        }
        val subtitle = TextView(this).apply {
            text = if (TProxyBridge.nativeLoaded) {
                "内核就绪：TUN → SOCKS5 全流量转发（支持 Flutter / 原生 Socket）"
            } else {
                "当前运行于 VPN HTTP Proxy 兼容模式"
            }
            textSize = 12.5f
            setTextColor(Color.parseColor("#94A3B8"))
            setPadding(0, dp(4), 0, dp(16))
        }
        container.addView(title)
        container.addView(subtitle)

        // 状态卡片
        val statusCard = cardBox().apply {
            statusLabel = TextView(this@MainActivity).apply {
                textSize = 15f
                setTypeface(null, Typeface.BOLD)
                setTextColor(Color.parseColor("#E2E8F0"))
            }
            statsLabel = TextView(this@MainActivity).apply {
                textSize = 12f
                setTextColor(Color.parseColor("#94A3B8"))
                setPadding(0, dp(4), 0, 0)
            }
            addView(statusLabel)
            addView(statsLabel)
        }
        container.addView(statusCard)

        // 代理地址配置卡片
        val configCard = cardBox().apply {
            addView(sectionLabel("桌面端抓包地址（SOCKS5 / HTTP 同端口）"))
            val prefs = getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            hostInput = styledInput("例如 192.168.1.10 或 127.0.0.1（USB 隧道）").apply {
                setText(prefs.getString(KEY_HOST, "127.0.0.1"))
            }
            portInput = styledInput("端口（默认 8889）").apply {
                inputType = InputType.TYPE_CLASS_NUMBER
                setText(prefs.getInt(KEY_PORT, 8889).toString())
            }
            addView(hostInput)
            addView(portInput)

            val quickRow = LinearLayout(this@MainActivity).apply {
                orientation = LinearLayout.HORIZONTAL
                setPadding(0, dp(8), 0, 0)
            }
            val usbBtn = styledButton("切到 USB 隧道 (127.0.0.1)", "#334155").apply {
                setOnClickListener {
                    hostInput.setText("127.0.0.1")
                    savePreferences()
                }
            }
            val pingBtn = styledButton("测试桌面连通性", "#1E40AF").apply {
                setOnClickListener { probeDesktopHealth() }
            }
            quickRow.addView(usbBtn, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                marginEnd = dp(8)
            })
            quickRow.addView(pingBtn, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f))
            addView(quickRow)

            healthLabel = TextView(this@MainActivity).apply {
                text = "提示：手机与电脑在同一局域网填电脑 IP；插 USB 时在桌面端开启「USB VPN 隧道」并填 127.0.0.1。"
                textSize = 11.5f
                setTextColor(Color.parseColor("#94A3B8"))
                setPadding(0, dp(8), 0, 0)
            }
            addView(healthLabel)
        }
        container.addView(configCard)

        // 按 App 分流卡片
        val filterCard = cardBox().apply {
            addView(sectionLabel("目标应用分流（按 App 抓包）"))
            appsLabel = TextView(this@MainActivity).apply {
                textSize = 12.5f
                setTextColor(Color.parseColor("#CBD5E1"))
                setPadding(0, dp(2), 0, dp(8))
            }
            addView(appsLabel)
            val pickBtn = styledButton("选择要抓包的 App（留空=全机流量）", "#334155").apply {
                setOnClickListener { openAppPicker() }
            }
            addView(pickBtn)
        }
        container.addView(filterCard)

        // 主开关按钮
        toggleBtn = styledButton("启动 VPN 抓包转发", "#2563EB").apply {
            textSize = 15f
            setPadding(dp(16), dp(14), dp(16), dp(14))
            setOnClickListener {
                if (PeekVpnService.isRunning.get()) {
                    stopVpn()
                } else {
                    requestAndStartVpn()
                }
            }
        }
        container.addView(
            toggleBtn,
            LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
            ).apply {
                topMargin = dp(4)
                bottomMargin = dp(12)
            }
        )

        // 证书安装快捷按钮
        val certBtn = styledButton("浏览器打开根 CA 下载页 (/ca)", "#0F766E").apply {
            setOnClickListener {
                val (host, port) = currentHostPort()
                val url = "http://$host:$port/ca"
                runCatching { startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(url))) }
            }
        }
        container.addView(certBtn)

        root.addView(container)
        setContentView(root)
        updateAppsLabel()
        refreshStatusUi()
    }

    private fun cardBox(): LinearLayout {
        val bg = GradientDrawable().apply {
            setColor(Color.parseColor("#1E293B"))
            cornerRadius = dp(12).toFloat()
            setStroke(dp(1), Color.parseColor("#334155"))
        }
        return LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            background = bg
            setPadding(dp(14), dp(14), dp(14), dp(14))
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
            ).apply {
                bottomMargin = dp(12)
            }
        }
    }

    private fun sectionLabel(text: String): TextView =
        TextView(this).apply {
            this.text = text
            textSize = 13f
            setTypeface(null, Typeface.BOLD)
            setTextColor(Color.parseColor("#E2E8F0"))
            setPadding(0, 0, 0, dp(8))
        }

    private fun styledInput(hintText: String): EditText {
        val bg = GradientDrawable().apply {
            setColor(Color.parseColor("#0F172A"))
            cornerRadius = dp(8).toFloat()
            setStroke(dp(1), Color.parseColor("#334155"))
        }
        return EditText(this).apply {
            hint = hintText
            setHintTextColor(Color.parseColor("#64748B"))
            setTextColor(Color.parseColor("#F8FAFC"))
            textSize = 14f
            background = bg
            setSingleLine(true)
            setPadding(dp(12), dp(10), dp(12), dp(10))
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
            ).apply {
                bottomMargin = dp(8)
            }
        }
    }

    private fun styledButton(label: String, bgHex: String): Button {
        val bg = GradientDrawable().apply {
            setColor(Color.parseColor(bgHex))
            cornerRadius = dp(10).toFloat()
        }
        return Button(this).apply {
            text = label
            isAllCaps = false
            setTextColor(Color.WHITE)
            textSize = 13f
            gravity = Gravity.CENTER
            background = bg
            setPadding(dp(12), dp(10), dp(12), dp(10))
        }
    }

    private fun currentHostPort(): Pair<String, Int> {
        val host = hostInput.text.toString().trim().ifEmpty { "127.0.0.1" }
        val port = portInput.text.toString().trim().toIntOrNull()?.coerceIn(1, 65535) ?: 8889
        return host to port
    }

    private fun requestAndStartVpn() {
        savePreferences()
        val prepareIntent = VpnService.prepare(this)
        if (prepareIntent != null) {
            startActivityForResult(prepareIntent, REQ_VPN_PERMISSION)
        } else {
            launchVpnService()
        }
    }

    @Deprecated("Deprecated in Java")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode == REQ_VPN_PERMISSION && resultCode == RESULT_OK) {
            launchVpnService()
        }
    }

    private fun launchVpnService() {
        val (host, port) = currentHostPort()
        val intent = Intent(this, PeekVpnService::class.java).apply {
            action = PeekVpnService.ACTION_START
            putExtra(PeekVpnService.EXTRA_PROXY_HOST, host)
            putExtra(PeekVpnService.EXTRA_PROXY_PORT, port)
            putStringArrayListExtra(
                PeekVpnService.EXTRA_TARGET_PACKAGES,
                ArrayList(selectedPackages)
            )
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            startForegroundService(intent)
        } else {
            startService(intent)
        }
        uiHandler.postDelayed({ refreshStatusUi() }, 300)
    }

    private fun stopVpn() {
        val intent = Intent(this, PeekVpnService::class.java).apply {
            action = PeekVpnService.ACTION_STOP
        }
        startService(intent)
        uiHandler.postDelayed({ refreshStatusUi() }, 200)
    }

    private fun probeDesktopHealth() {
        savePreferences()
        val (host, port) = currentHostPort()
        healthLabel.text = "正在探测 http://$host:$port/health ..."
        thread {
            val result = try {
                val conn = (URL("http://$host:$port/health").openConnection() as HttpURLConnection).apply {
                    connectTimeout = 2500
                    readTimeout = 2500
                }
                val code = conn.responseCode
                val body = conn.inputStream.bufferedReader().use { it.readText() }
                conn.disconnect()
                "连接成功 (HTTP $code): $body"
            } catch (e: Throwable) {
                "连接失败: ${e.message ?: e.javaClass.simpleName}（请确认桌面端已启动扩展抓包，且防火墙放行端口）"
            }
            uiHandler.post { healthLabel.text = result }
        }
    }

    private fun openAppPicker() {
        val pm = packageManager
        val installed = pm.getInstalledApplications(0)
            .filter { it.packageName != packageName }
            .filter { (it.flags and ApplicationInfo.FLAG_SYSTEM) == 0 }
            .sortedBy { pm.getApplicationLabel(it).toString().lowercase() }

        if (installed.isEmpty()) {
            AlertDialog.Builder(this)
                .setTitle("未找到第三方应用")
                .setMessage("当前设备未列出用户安装应用，将默认转发全机流量。")
                .setPositiveButton("确定", null)
                .show()
            return
        }

        val labels = installed.map { "${pm.getApplicationLabel(it)}\n${it.packageName}" }.toTypedArray()
        val checked = BooleanArray(installed.size) { idx ->
            selectedPackages.contains(installed[idx].packageName)
        }

        AlertDialog.Builder(this)
            .setTitle("选择要抓包的应用")
            .setMultiChoiceItems(labels, checked) { _, which, isChecked ->
                val pkg = installed[which].packageName
                if (isChecked) selectedPackages.add(pkg) else selectedPackages.remove(pkg)
            }
            .setNeutralButton("清空（抓全机）") { _, _ ->
                selectedPackages.clear()
                savePreferences()
                updateAppsLabel()
            }
            .setPositiveButton("确定") { _, _ ->
                savePreferences()
                updateAppsLabel()
            }
            .show()
    }

    private fun updateAppsLabel() {
        appsLabel.text = if (selectedPackages.isEmpty()) {
            "当前范围：全机所有应用（排除 Peek VPN 自身）"
        } else {
            "仅转发已选 ${selectedPackages.size} 个应用：\n${selectedPackages.joinToString("\n")}"
        }
    }

    private fun refreshStatusUi() {
        val running = PeekVpnService.isRunning.get()
        if (running) {
            statusLabel.text = "● 正在转发 → ${PeekVpnService.activeEndpoint}"
            statusLabel.setTextColor(Color.parseColor("#4ADE80"))
            val stats = PeekVpnService.readStats()
            statsLabel.text = if (stats != null && stats.size >= 4) {
                "${PeekVpnService.activeEngine} · TX ${formatBytes(stats[1])} (${stats[0]}包) / RX ${formatBytes(stats[3])} (${stats[2]}包)"
            } else {
                PeekVpnService.activeEngine
            }
            toggleBtn.text = "停止 VPN 抓包转发"
            (toggleBtn.background as? GradientDrawable)?.setColor(Color.parseColor("#DC2626"))
        } else {
            statusLabel.text = "○ 未连接"
            statusLabel.setTextColor(Color.parseColor("#E2E8F0"))
            statsLabel.text = PeekVpnService.lastError.ifEmpty { "点击下方按钮即可建立本地 VPN 抓包隧道" }
            toggleBtn.text = "启动 VPN 抓包转发"
            (toggleBtn.background as? GradientDrawable)?.setColor(Color.parseColor("#2563EB"))
        }
    }

    private fun formatBytes(bytes: Long): String = when {
        bytes < 1024 -> "${bytes}B"
        bytes < 1024 * 1024 -> String.format("%.1fKB", bytes / 1024.0)
        else -> String.format("%.2fMB", bytes / (1024.0 * 1024.0))
    }

    private fun loadPreferences() {
        val prefs = getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        selectedPackages.clear()
        prefs.getStringSet(KEY_PACKAGES, emptySet())?.let { selectedPackages.addAll(it) }
    }

    private fun savePreferences() {
        val (host, port) = currentHostPort()
        getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .edit()
            .putString(KEY_HOST, host)
            .putInt(KEY_PORT, port)
            .putStringSet(KEY_PACKAGES, selectedPackages.toSet())
            .apply()
    }
}
