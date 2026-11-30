import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { WindowDockPickerDialog } from "./WindowDockPickerDialog";
import { api } from "../../lib/ipc/client";
import type {
  AndroidDeviceInfo,
  ExternalWindowInfo,
} from "../../lib/ipc/types";
import {
  DEFAULT_ANDROID_MIRROR_WIDTH,
  DEFAULT_WINDOW_DOCK_PREFS,
  MAX_ANDROID_MIRROR_WIDTH,
  MIN_ANDROID_MIRROR_WIDTH,
  readAndroidAdbPort,
  readAndroidMirrorWidth,
  readLastWirelessHost,
  readSidebarCollapsed,
  readWindowDockPrefs,
  writeAndroidAdbPort,
  writeAndroidMirrorWidth,
  writeLastWirelessHost,
  writeSidebarCollapsed,
  writeWindowDockPrefs,
} from "../../lib/preferences";

vi.mock("../../lib/ipc/client", () => ({
  desktop: true,
  api: {
    listExternalWindows: vi.fn(),
    requestWindowDockPermission: vi.fn(),
    listAndroidDevices: vi.fn(),
    prepareAndroidMirrorEnv: vi.fn(),
    startAndroidWirelessQr: vi.fn(),
    stopAndroidWirelessQr: vi.fn().mockResolvedValue(undefined),
    pairAndroidWireless: vi.fn(),
    connectAndroidWireless: vi.fn(),
    disconnectAndroidWireless: vi.fn(),
    switchAndroidUsbToWireless: vi.fn(),
    discoverAndroidWirelessServices: vi.fn().mockResolvedValue([]),
    restartAndroidAdbServer: vi.fn(),
    openLocalNetworkSettings: vi.fn().mockResolvedValue(true),
  },
}));

const emulatorWindow: ExternalWindowInfo = {
  id: "mac:1001:42",
  pid: 1001,
  appName: "Simulator",
  title: "iPhone 16 Pro — iOS 18.2",
  x: 100,
  y: 80,
  width: 390,
  height: 844,
  isEmulator: true,
};

const browserWindow: ExternalWindowInfo = {
  id: "mac:2002:99",
  pid: 2002,
  appName: "Google Chrome",
  title: "Peek Docs",
  x: 200,
  y: 120,
  width: 1280,
  height: 800,
  isEmulator: false,
};

const androidEmulator: AndroidDeviceInfo = {
  serial: "emulator-5554",
  state: "device",
  model: "Pixel 9 Pro",
  product: "sdk_gphone64_arm64",
  displayName: "Pixel 9 Pro",
  isEmulator: true,
  ready: true,
};

const unauthorizedPhone: AndroidDeviceInfo = {
  serial: "R5CW123456A",
  state: "unauthorized",
  model: "",
  product: "",
  displayName: "R5CW123456A",
  isEmulator: false,
  ready: false,
};

beforeEach(() => {
  vi.clearAllMocks();
  localStorage.clear();
});

describe("windowDock, mirror & sidebar preferences", () => {
  it("持久化并校验停靠方向、内嵌投屏宽度与会话栏折叠偏好", () => {
    expect(readWindowDockPrefs()).toEqual(DEFAULT_WINDOW_DOCK_PREFS);
    expect(DEFAULT_WINDOW_DOCK_PREFS).toEqual({
      mode: "sideLeft",
      collapseSidebar: true,
    });

    writeWindowDockPrefs({
      mode: "sideRight",
      collapseSidebar: false,
    });
    expect(readWindowDockPrefs()).toEqual({
      mode: "sideRight",
      collapseSidebar: false,
    });

    expect(readSidebarCollapsed()).toBe(false);
    writeSidebarCollapsed(true);
    expect(readSidebarCollapsed()).toBe(true);

    expect(readAndroidMirrorWidth()).toBe(DEFAULT_ANDROID_MIRROR_WIDTH);
    writeAndroidMirrorWidth(420);
    expect(readAndroidMirrorWidth()).toBe(420);
    writeAndroidMirrorWidth(100);
    expect(readAndroidMirrorWidth()).toBe(MIN_ANDROID_MIRROR_WIDTH);
    writeAndroidMirrorWidth(999);
    expect(readAndroidMirrorWidth()).toBe(MAX_ANDROID_MIRROR_WIDTH);

    expect(readAndroidAdbPort()).toBeNull();
    writeAndroidAdbPort(5038);
    expect(readAndroidAdbPort()).toBe(5038);
    writeAndroidAdbPort(0);
    expect(readAndroidAdbPort()).toBeNull();
    writeAndroidAdbPort(null);
    expect(readAndroidAdbPort()).toBeNull();

    expect(readLastWirelessHost()).toBe("");
    writeLastWirelessHost("192.168.1.25:37841");
    expect(readLastWirelessHost()).toBe("192.168.1.25");
    writeLastWirelessHost("[fe80::1]:40123");
    expect(readLastWirelessHost()).toBe("[fe80::1]");
  });
});

describe("WindowDockPickerDialog", () => {
  it("默认进入 Android 内嵌屏幕标签，展示在线与未授权设备并支持启动回调及切换至外部窗口", async () => {
    vi.mocked(api.listAndroidDevices).mockResolvedValue({
      adbAvailable: true,
      adbPath: "/opt/homebrew/bin/adb",
      serverReady: true,
      devices: [androidEmulator, unauthorizedPhone],
    });
    vi.mocked(api.listExternalWindows).mockResolvedValue({
      supported: true,
      platform: "macos",
      permissionGranted: true,
      windows: [emulatorWindow],
    });
    const onStartAndroidMirror = vi.fn().mockResolvedValue(undefined);
    const onClose = vi.fn();

    render(
      <WindowDockPickerDialog
        mode="sideLeft"
        attachedWindowId={null}
        onModeChange={vi.fn()}
        onSelectWindow={vi.fn()}
        onDetach={vi.fn()}
        onStartAndroidMirror={onStartAndroidMirror}
        onClose={onClose}
      />,
    );

    expect(await screen.findByText("Pixel 9 Pro")).toBeTruthy();
    const unauthBtn = screen.getByText("R5CW123456A").closest("button");
    expect(unauthBtn?.disabled).toBe(true);

    // 点击在线模拟器触发内嵌投屏并关闭弹窗
    fireEvent.click(screen.getByText("Pixel 9 Pro"));
    await waitFor(() =>
      expect(onStartAndroidMirror).toHaveBeenCalledWith(androidEmulator),
    );
    expect(onClose).toHaveBeenCalled();
  });

  it("未检测到本机 ADB 时支持一键自动安装精简组件并刷新在线设备", async () => {
    vi.mocked(api.listAndroidDevices).mockResolvedValue({
      adbAvailable: false,
      adbPath: null,
      adbManaged: false,
      serverReady: false,
      devices: [],
    });
    vi.mocked(api.prepareAndroidMirrorEnv).mockImplementation(
      async (onProgress) => {
        onProgress({
          stage: "adb",
          downloadedBytes: 2 * 1024 * 1024,
          totalBytes: 4 * 1024 * 1024,
          detail: "正在按需下载精简组件 adb.exe…",
        });
        return {
          adbAvailable: true,
          adbPath: "/app-data/adb/adb",
          adbManaged: true,
          serverReady: true,
          devices: [androidEmulator],
        };
      },
    );

    render(
      <WindowDockPickerDialog
        mode="sideLeft"
        attachedWindowId={null}
        onModeChange={vi.fn()}
        onSelectWindow={vi.fn()}
        onDetach={vi.fn()}
        onStartAndroidMirror={vi.fn()}
        onClose={vi.fn()}
      />,
    );

    const installBtn = await screen.findByRole("button", {
      name: "安装 ADB 组件",
    });
    fireEvent.click(installBtn);

    expect(await screen.findByText("Pixel 9 Pro")).toBeTruthy();
    expect(screen.getByText("内置 ADB 已就绪")).toBeTruthy();
    expect(api.prepareAndroidMirrorEnv).toHaveBeenCalledOnce();
  });

  it("自动识别并展示非默认 ADB 端口，并支持手动覆盖端口持久化刷新", async () => {
    const customPortPhone: AndroidDeviceInfo = {
      serial: "28191FDHNHXRST",
      state: "device",
      model: "Pixel 7",
      product: "panther",
      displayName: "Pixel 7",
      isEmulator: false,
      ready: true,
      adbPort: 5038,
    };
    vi.mocked(api.listAndroidDevices).mockResolvedValue({
      adbAvailable: true,
      adbPath: "/Users/test/Library/Android/sdk/platform-tools/adb",
      adbManaged: false,
      adbPort: 5038,
      serverReady: true,
      devices: [customPortPhone],
    });
    const onStartAndroidMirror = vi.fn().mockResolvedValue(undefined);

    render(
      <WindowDockPickerDialog
        mode="sideLeft"
        attachedWindowId={null}
        onModeChange={vi.fn()}
        onSelectWindow={vi.fn()}
        onDetach={vi.fn()}
        onStartAndroidMirror={onStartAndroidMirror}
        onClose={vi.fn()}
      />,
    );

    expect(await screen.findByText("Pixel 7")).toBeTruthy();
    expect(screen.getByText("系统 ADB 已就绪 (:5038)")).toBeTruthy();
    expect(screen.getByText(/ADB :5038/)).toBeTruthy();
    expect(api.listAndroidDevices).toHaveBeenCalledWith(null);

    const portInput = screen.getByLabelText("ADB 端口");
    fireEvent.change(portInput, { target: { value: "5040" } });
    fireEvent.keyDown(portInput, { key: "Enter" });

    await waitFor(() =>
      expect(api.listAndroidDevices).toHaveBeenLastCalledWith(5040),
    );
    expect(readAndroidAdbPort()).toBe(5040);

    fireEvent.click(screen.getByText("Pixel 7"));
    await waitFor(() =>
      expect(onStartAndroidMirror).toHaveBeenCalledWith(customPortPhone),
    );
  });

  it("支持无线 ADB 扫码配对实时回调、6 位配对码配对、局域网直连与断开无线设备", async () => {
    const wirelessPhone: AndroidDeviceInfo = {
      serial: "192.168.1.25:41235",
      state: "device",
      model: "Pixel 8 Pro",
      product: "husky",
      displayName: "Pixel 8 Pro",
      isEmulator: false,
      isWireless: true,
      ready: true,
      adbPort: 5038,
    };
    vi.mocked(api.listAndroidDevices)
      .mockResolvedValueOnce({
        adbAvailable: true,
        adbPath: "/usr/local/bin/adb",
        adbManaged: false,
        adbPort: 5038,
        serverReady: true,
        devices: [],
      })
      .mockResolvedValueOnce({
        adbAvailable: true,
        adbPath: "/usr/local/bin/adb",
        adbManaged: false,
        adbPort: 5038,
        serverReady: true,
        devices: [wirelessPhone],
      });
    let qrEmit:
      | ((evt: {
          sessionId: string;
          stage: string;
          detail: string;
          endpoint: string | null;
          deviceSerial: string | null;
        }) => void)
      | null = null;
    vi.mocked(api.startAndroidWirelessQr).mockImplementation(async (onEvt) => {
      qrEmit = onEvt;
      return {
        sessionId: "qr-sess-1",
        serviceName: "peek-adb-test123456",
        password: "PassWord123456",
        qrPayload: "WIFI:T:ADB;S:peek-adb-test123456;P:PassWord123456;;",
        adbPort: 5038,
        expiresInSecs: 180,
      };
    });
    vi.mocked(api.pairAndroidWireless).mockResolvedValue({
      ok: true,
      endpoint: "192.168.1.25:41235",
      adbPort: 5038,
      message: "配对并自动连接成功：192.168.1.25:41235",
      connected: true,
      env: {
        adbAvailable: true,
        adbPath: "/usr/local/bin/adb",
        adbManaged: false,
        adbPort: 5038,
        serverReady: true,
        devices: [wirelessPhone],
      },
    });
    vi.mocked(api.discoverAndroidWirelessServices).mockResolvedValue([
      {
        serviceName: "adb-pixel8",
        host: "192.168.1.88",
        port: 43210,
        endpoint: "192.168.1.88:43210",
        kind: "connect",
      },
    ]);
    vi.mocked(api.connectAndroidWireless).mockResolvedValue({
      ok: true,
      endpoint: "192.168.1.88:43210",
      adbPort: 5038,
      message: "connected to 192.168.1.88:43210",
      connected: true,
      env: {
        adbAvailable: true,
        adbPath: "/usr/local/bin/adb",
        adbManaged: false,
        adbPort: 5038,
        serverReady: true,
        devices: [wirelessPhone],
      },
    });
    vi.mocked(api.disconnectAndroidWireless).mockResolvedValue({
      adbAvailable: true,
      adbPath: "/usr/local/bin/adb",
      adbManaged: false,
      adbPort: 5038,
      serverReady: true,
      devices: [],
    });

    const onStartAndroidMirror = vi.fn().mockResolvedValue(undefined);
    render(
      <WindowDockPickerDialog
        mode="sideLeft"
        attachedWindowId={null}
        onModeChange={vi.fn()}
        onSelectWindow={vi.fn()}
        onDetach={vi.fn()}
        onStartAndroidMirror={onStartAndroidMirror}
        onClose={vi.fn()}
      />,
    );

    // 1. 空列表状态下点击无线连接入口，自动启动扫码配对并渲染二维码与倒计时
    const cta = await screen.findByRole("button", {
      name: "使用无线 ADB 连接",
    });
    fireEvent.click(cta);

    expect(
      await screen.findByRole("img", { name: "Android 无线调试配对二维码" }),
    ).toBeTruthy();
    expect(screen.getByText("有效 180s")).toBeTruthy();
    expect(api.startAndroidWirelessQr).toHaveBeenCalledOnce();

    // 编辑 ADB 端口草稿但未按回车时，不应误触发二维码重建
    const portInput = screen.getByLabelText("ADB 端口");
    fireEvent.change(portInput, { target: { value: "5" } });
    fireEvent.change(portInput, { target: { value: "503" } });
    expect(api.startAndroidWirelessQr).toHaveBeenCalledOnce();

    // 2. 模拟后端扫码配对并自动连接成功事件，触发设备列表刷新并出现无线徽标与「立即内嵌投屏」
    qrEmit!({
      sessionId: "qr-sess-1",
      stage: "connected",
      detail: "无线设备已配对并连接就绪（192.168.1.25:41235）",
      endpoint: "192.168.1.25:41235",
      deviceSerial: "192.168.1.25:41235",
    });
    expect(await screen.findByText("Pixel 8 Pro")).toBeTruthy();
    expect(screen.getByText("无线")).toBeTruthy();
    expect(screen.getByRole("button", { name: "立即内嵌投屏" })).toBeTruthy();

    // 3. 切至 6 位配对码配对并提交
    fireEvent.click(screen.getByRole("tab", { name: "配对码" }));
    fireEvent.change(screen.getByLabelText("配对 IP 与端口"), {
      target: { value: "192.168.1.25:37841" },
    });
    fireEvent.change(screen.getByLabelText("6 位配对码"), {
      target: { value: "482916" },
    });
    fireEvent.click(screen.getByRole("button", { name: "配对并连接" }));
    await waitFor(() =>
      expect(api.pairAndroidWireless).toHaveBeenCalledWith(
        "192.168.1.25:37841",
        "482916",
        { connectEndpoint: null, customPort: null },
      ),
    );
    expect(readLastWirelessHost()).toBe("192.168.1.25");

    // 4. 切至直连 IP，发现局域网设备并一键连接
    fireEvent.click(screen.getByRole("tab", { name: "直连 IP" }));
    expect(await screen.findByText("192.168.1.88:43210")).toBeTruthy();
    const lanRow = screen
      .getByText("192.168.1.88:43210")
      .closest(".dock-wireless-lan-item")!;
    fireEvent.click(lanRow.querySelector("button")!);
    await waitFor(() =>
      expect(api.connectAndroidWireless).toHaveBeenCalledWith(
        "192.168.1.88:43210",
        null,
      ),
    );

    // 5. 点击无线设备断开按钮精确透传设备所属 adbPort 5038，点击「重启 ADB」调用后端重启
    fireEvent.click(screen.getByRole("button", { name: "断开无线连接" }));
    await waitFor(() =>
      expect(api.disconnectAndroidWireless).toHaveBeenCalledWith(
        "192.168.1.25:41235",
        { devicePort: 5038, customPort: null },
      ),
    );

    vi.mocked(api.restartAndroidAdbServer).mockResolvedValueOnce({
      adbAvailable: true,
      adbPath: "/usr/local/bin/adb",
      adbManaged: false,
      adbPort: 5038,
      serverReady: true,
      devices: [],
    });
    fireEvent.click(screen.getByRole("button", { name: "重启 ADB" }));
    await waitFor(() =>
      expect(api.restartAndroidAdbServer).toHaveBeenCalledWith(null),
    );
  });

  it("在 macOS 遇到本地网络拦截错误时展示「打开本地网络设置」按钮并可一键直达", async () => {
    const originalPlatform = Object.getOwnPropertyDescriptor(
      window.navigator,
      "platform",
    );
    Object.defineProperty(window.navigator, "platform", {
      value: "MacIntel",
      configurable: true,
    });
    try {
      vi.mocked(api.listAndroidDevices).mockResolvedValue({
        adbAvailable: true,
        adbPath: "/usr/local/bin/adb",
        adbManaged: false,
        adbPort: 5038,
        serverReady: true,
        devices: [],
      });
      let qrEmit:
        | ((evt: {
            sessionId: string;
            stage: string;
            detail: string;
            endpoint: string | null;
            deviceSerial: string | null;
          }) => void)
        | null = null;
      vi.mocked(api.startAndroidWirelessQr).mockImplementation(
        async (onEvt) => {
          qrEmit = onEvt;
          return {
            sessionId: "qr-mac-net",
            serviceName: "peek-adb-macnet1234",
            password: "PassWord123456",
            qrPayload: "WIFI:T:ADB;S:peek-adb-macnet1234;P:PassWord123456;;",
            adbPort: 5038,
            expiresInSecs: 180,
          };
        },
      );

      render(
        <WindowDockPickerDialog
          mode="sideLeft"
          attachedWindowId={null}
          onModeChange={vi.fn()}
          onSelectWindow={vi.fn()}
          onDetach={vi.fn()}
          onStartAndroidMirror={vi.fn()}
          onClose={vi.fn()}
        />,
      );

      fireEvent.click(
        await screen.findByRole("button", { name: "使用无线 ADB 连接" }),
      );
      await screen.findByRole("img", { name: "Android 无线调试配对二维码" });

      // 头部快捷入口可直接打开本地网络设置
      fireEvent.click(screen.getByRole("button", { name: "本地网络设置" }));
      await waitFor(() =>
        expect(api.openLocalNetworkSettings).toHaveBeenCalledTimes(1),
      );

      // 收到本地网络拦截报错时，状态条内直接展示「打开本地网络设置」按钮
      qrEmit!({
        sessionId: "qr-mac-net",
        stage: "error",
        detail:
          "无法连接设备 192.168.13.128:40255（No route to host）。请先在 macOS「系统设置 → 隐私与安全性 → 本地网络」中允许 Peek Desktop。",
        endpoint: "192.168.13.128:40255",
        deviceSerial: null,
      });

      const openBtn = await screen.findByRole("button", {
        name: "打开本地网络设置",
      });
      fireEvent.click(openBtn);
      await waitFor(() =>
        expect(api.openLocalNetworkSettings).toHaveBeenCalledTimes(2),
      );
    } finally {
      if (originalPlatform) {
        Object.defineProperty(window.navigator, "platform", originalPlatform);
      }
    }
  });

  it("支持在线 USB 真机一键转无线，且本机无 ADB 时点无线连接会先走带进度条精简安装", async () => {
    const usbPhone: AndroidDeviceInfo = {
      serial: "28191FDHNHXRST",
      state: "device",
      model: "Pixel 7",
      product: "panther",
      displayName: "Pixel 7",
      isEmulator: false,
      isWireless: false,
      ready: true,
      adbPort: 5038,
    };
    const wifiPhone: AndroidDeviceInfo = {
      serial: "192.168.1.25:5555",
      state: "device",
      model: "Pixel 7",
      product: "panther",
      displayName: "Pixel 7",
      isEmulator: false,
      isWireless: true,
      ready: true,
      adbPort: 5038,
    };
    vi.mocked(api.listAndroidDevices).mockResolvedValueOnce({
      adbAvailable: true,
      adbPath: "/usr/local/bin/adb",
      adbManaged: false,
      adbPort: 5038,
      serverReady: true,
      devices: [usbPhone],
    });
    vi.mocked(api.switchAndroidUsbToWireless).mockResolvedValue({
      ok: true,
      endpoint: "192.168.1.25:5555",
      adbPort: 5038,
      message:
        "已切换为无线连接 192.168.1.25:5555，现在可以安全拔掉 USB 线继续调试",
      connected: true,
      env: {
        adbAvailable: true,
        adbPath: "/usr/local/bin/adb",
        adbManaged: false,
        adbPort: 5038,
        serverReady: true,
        devices: [usbPhone, wifiPhone],
      },
    });

    const { unmount } = render(
      <WindowDockPickerDialog
        mode="sideLeft"
        attachedWindowId={null}
        onModeChange={vi.fn()}
        onSelectWindow={vi.fn()}
        onDetach={vi.fn()}
        onStartAndroidMirror={vi.fn()}
        onClose={vi.fn()}
      />,
    );

    const switchBtn = await screen.findByRole("button", { name: "转无线" });
    fireEvent.click(switchBtn);
    await waitFor(() =>
      expect(api.switchAndroidUsbToWireless).toHaveBeenCalledWith(
        "28191FDHNHXRST",
        { adbPort: 5038, customPort: null },
      ),
    );
    expect(
      await screen.findByText(
        "已切换为无线连接 192.168.1.25:5555，现在可以安全拔掉 USB 线继续调试",
      ),
    ).toBeTruthy();
    unmount();

    // 本机无 ADB 时点无线连接：先自动安装精简 ADB 再打开无线扫码面板
    vi.mocked(api.listAndroidDevices).mockResolvedValueOnce({
      adbAvailable: false,
      adbPath: null,
      adbManaged: false,
      adbPort: 5037,
      serverReady: false,
      devices: [],
    });
    vi.mocked(api.prepareAndroidMirrorEnv).mockResolvedValueOnce({
      adbAvailable: true,
      adbPath: "/app-data/adb/adb",
      adbManaged: true,
      adbPort: 5037,
      serverReady: true,
      devices: [],
    });
    vi.mocked(api.startAndroidWirelessQr).mockResolvedValueOnce({
      sessionId: "qr-after-install",
      serviceName: "peek-adb-ready12345",
      password: "PassWord123456",
      qrPayload: "WIFI:T:ADB;S:peek-adb-ready12345;P:PassWord123456;;",
      adbPort: 5037,
      expiresInSecs: 180,
    });

    render(
      <WindowDockPickerDialog
        mode="sideLeft"
        attachedWindowId={null}
        onModeChange={vi.fn()}
        onSelectWindow={vi.fn()}
        onDetach={vi.fn()}
        onStartAndroidMirror={vi.fn()}
        onClose={vi.fn()}
      />,
    );

    const wirelessBtn = await screen.findByRole("button", { name: "无线连接" });
    fireEvent.click(wirelessBtn);
    expect(
      await screen.findByRole("img", { name: "Android 无线调试配对二维码" }),
    ).toBeTruthy();
    expect(api.prepareAndroidMirrorEnv).toHaveBeenCalledOnce();
  });

  it("在外部窗口贴合标签展示窗口列表、支持搜索过滤、防误关蒙层、方向切换与选中回调", async () => {
    vi.mocked(api.listExternalWindows).mockResolvedValue({
      supported: true,
      platform: "macos",
      permissionGranted: true,
      windows: [emulatorWindow, browserWindow],
    });
    const onModeChange = vi.fn();
    const onSelectWindow = vi.fn();
    const onDetach = vi.fn();
    const onClose = vi.fn();

    render(
      <WindowDockPickerDialog
        mode="sideLeft"
        initialTab="external"
        attachedWindowId={null}
        onModeChange={onModeChange}
        onSelectWindow={onSelectWindow}
        onDetach={onDetach}
        onClose={onClose}
      />,
    );

    expect(await screen.findByText("iPhone 16 Pro — iOS 18.2")).toBeTruthy();
    expect(screen.getByText("模拟器")).toBeTruthy();
    expect(screen.getByText("Peek Docs")).toBeTruthy();

    // 切换停靠方向
    fireEvent.click(screen.getByRole("radio", { name: "停靠右侧" }));
    expect(onModeChange).toHaveBeenCalledWith("sideRight");

    // 关键词过滤仅保留模拟器
    fireEvent.change(
      screen.getByPlaceholderText(
        "搜索窗口标题或应用名（如 Simulator、Emulator、MuMu）…",
      ),
      { target: { value: "iphone" } },
    );
    expect(screen.queryByText("Peek Docs")).toBeNull();

    // 在弹窗内部按下并拖到蒙层外松开，不应误关配置弹窗
    const backdrop = document.querySelector(".dialog-backdrop")!;
    fireEvent.mouseDown(screen.getByText("iPhone 16 Pro — iOS 18.2"));
    fireEvent.mouseUp(backdrop);
    expect(onClose).not.toHaveBeenCalled();

    // 点击窗口项完成选择并关闭弹窗
    fireEvent.click(screen.getByText("iPhone 16 Pro — iOS 18.2"));
    expect(onSelectWindow).toHaveBeenCalledWith(emulatorWindow, "sideLeft");
    expect(onClose).toHaveBeenCalled();
  });

  it("未授辅助功能权限时展示引导并禁用直接停靠，授权成功后自动刷新", async () => {
    vi.mocked(api.listExternalWindows)
      .mockResolvedValueOnce({
        supported: true,
        platform: "macos",
        permissionGranted: false,
        windows: [emulatorWindow],
      })
      .mockResolvedValueOnce({
        supported: true,
        platform: "macos",
        permissionGranted: true,
        windows: [emulatorWindow],
      });
    vi.mocked(api.requestWindowDockPermission).mockResolvedValue(true);

    render(
      <WindowDockPickerDialog
        mode="sideLeft"
        initialTab="external"
        attachedWindowId={null}
        onModeChange={vi.fn()}
        onSelectWindow={vi.fn()}
        onDetach={vi.fn()}
        onClose={vi.fn()}
      />,
    );

    await screen.findByText("需要授予 macOS 辅助功能权限");
    const targetBtn = screen
      .getByText("iPhone 16 Pro — iOS 18.2")
      .closest("button");
    expect(targetBtn?.disabled).toBe(true);

    fireEvent.click(screen.getByRole("button", { name: "打开辅助功能设置" }));
    await waitFor(() =>
      expect(screen.queryByText("需要授予 macOS 辅助功能权限")).toBeNull(),
    );
    expect(
      screen.getByText("iPhone 16 Pro — iOS 18.2").closest("button")?.disabled,
    ).toBe(false);
  });
});
