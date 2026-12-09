package dev.peek.companion.vpn

/**
 * 与开源 `hev-socks5-tunnel` JNI 精确对应的桥接对象。
 * 编译原生库时通过 `APP_CFLAGS="-DPKGNAME=dev/peek/companion/vpn -DCLSNAME=TProxyBridge"` 绑定类路径。
 */
object TProxyBridge {
    val nativeLoaded: Boolean = try {
        System.loadLibrary("hev-socks5-tunnel")
        true
    } catch (_: Throwable) {
        false
    }

    @JvmStatic
    external fun TProxyStartService(configPath: String, fd: Int): Boolean

    @JvmStatic
    external fun TProxyStopService(): Boolean

    @JvmStatic
    external fun TProxyIsRunning(): Boolean

    @JvmStatic
    external fun TProxyGetStats(): LongArray
}
