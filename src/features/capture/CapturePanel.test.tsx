import { describe, expect, it, vi, beforeEach } from "vitest";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import "../../lib/i18n";

const mockSnapshot = {
  running: false,
  host: "0.0.0.0",
  port: 8889,
  lanAddresses: ["192.168.1.88"],
  sessionId: null as string | null,
  rules: {
    mode: "passthrough" as "passthrough" | "mitm",
    includeHosts: [],
    excludeHosts: ["*.apple.com"],
    recordPassthrough: true,
    insecureUpstream: false,
  },
  stats: {
    totalRequests: 0,
    mitmSessions: 0,
    passthroughTunnels: 0,
    ingestedRequests: 0,
    activeConnections: 0,
  },
  ca: {
    commonName: "Peek Desktop Capture Root CA",
    sha256Fingerprint: "AA:BB:CC:DD",
    androidCertHash: "1a2b3c4d",
    androidSystemFilename: "1a2b3c4d.0",
    notBefore: "2026-01-01T00:00:00Z",
    notAfter: "2036-01-01T00:00:00Z",
    storageDir: "/tmp/ca",
    pemPath: "/tmp/ca/peek-root-ca.pem",
    cerPath: "/tmp/ca/peek-root-ca.cer",
    mobileconfigPath: "/tmp/ca/peek-root-ca.mobileconfig",
    androidFilePath: "/tmp/ca/1a2b3c4d.0",
  },
};

const mockGuides = {
  host: "192.168.1.88",
  port: 8889,
  portalUrl: "http://192.168.1.88:8889/ca",
  iosMobileconfigUrl: "http://192.168.1.88:8889/ca.mobileconfig",
  androidCerUrl: "http://192.168.1.88:8889/ca.cer",
  androidSystemCaUrl: "http://192.168.1.88:8889/1a2b3c4d.0",
  pacUrl: "http://192.168.1.88:8889/proxy.pac",
  ingestUrl: "http://192.168.1.88:8889/_peek/ingest",
  socks5Uri: "socks5://192.168.1.88:8889",
  httpProxyUri: "http://192.168.1.88:8889",
  androidVpnConfig: "SOCKS5 192.168.1.88:8889",
  iosVpnConfigs: {
    shadowrocketUri: "socks://Om5vbmU=",
    surgeStashLine: "PeekDesktop = socks5, 192.168.1.88, 8889",
    clashYaml: "proxies: []",
    quantumultXLine: "socks5=192.168.1.88:8889",
  },
  androidFridaScript: "// android frida",
  androidEbpfCommand: "ecapture tls",
  iosFridaScript: "// ios frida",
  iosRvictlCommand: "rvictl -s UDID",
};

const mocks = vi.hoisted(() => ({
  captureSnapshot: vi.fn(),
  startCaptureProxy: vi.fn(),
  stopCaptureProxy: vi.fn(),
  updateCaptureRules: vi.fn(),
  captureMobileGuides: vi.fn(),
  listAndroidDevices: vi.fn(),
  inspectAndroidCapture: vi.fn(),
  inspectIosCapture: vi.fn(),
  installIosSimulatorCa: vi.fn(),
  enableAndroidUsbProxy: vi.fn(),
  writeClipboard: vi.fn(),
}));

vi.mock("../../lib/ipc/client", () => ({
  desktop: true,
  api: {
    captureSnapshot: mocks.captureSnapshot,
    startCaptureProxy: mocks.startCaptureProxy,
    stopCaptureProxy: mocks.stopCaptureProxy,
    updateCaptureRules: mocks.updateCaptureRules,
    captureMobileGuides: mocks.captureMobileGuides,
    listAndroidDevices: mocks.listAndroidDevices,
    inspectAndroidCapture: mocks.inspectAndroidCapture,
    inspectIosCapture: mocks.inspectIosCapture,
    installIosSimulatorCa: mocks.installIosSimulatorCa,
    enableAndroidUsbProxy: mocks.enableAndroidUsbProxy,
    disableAndroidUsbProxy: vi.fn(),
    toggleAndroidVpnTunnel: vi.fn(),
    installAndroidRootCa: vi.fn(),
    uninstallAndroidRootCa: vi.fn(),
    regenerateCaptureCa: vi.fn(),
    exportCaptureCa: vi.fn(),
    revealPathInFolder: vi.fn(),
    writeClipboard: mocks.writeClipboard,
  },
}));

import { CapturePanel } from "./CapturePanel";

describe("CapturePanel", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mocks.captureSnapshot.mockResolvedValue({ ...mockSnapshot });
    mocks.startCaptureProxy.mockResolvedValue({
      ...mockSnapshot,
      running: true,
      sessionId: "live-capture-1",
    });
    mocks.updateCaptureRules.mockImplementation(async (rules) => ({
      ...mockSnapshot,
      rules,
    }));
    mocks.captureMobileGuides.mockResolvedValue(mockGuides);
    mocks.listAndroidDevices.mockResolvedValue({
      adbAvailable: true,
      adbPath: "/usr/bin/adb",
      adbManaged: false,
      adbPort: 5037,
      serverReady: true,
      devices: [
        {
          serial: "emulator-5554",
          state: "device",
          displayName: "Pixel 9 Pro",
          model: "Pixel 9 Pro",
          product: "caiman",
          isEmulator: true,
          isWireless: false,
          ready: true,
          adbPort: 5037,
        },
      ],
    });
    mocks.inspectAndroidCapture.mockResolvedValue({
      serial: "emulator-5554",
      model: "Pixel 9 Pro",
      apiLevel: 35,
      androidRelease: "15",
      rooted: true,
      rootMethod: "adbd-root",
      globalHttpProxy: null,
      reverseActive: false,
      systemCaInstalled: false,
      systemCaPath: null,
    });
    mocks.inspectIosCapture.mockResolvedValue({
      isMacos: true,
      simctlAvailable: true,
      rvictlAvailable: true,
      bootedSimulators: [
        {
          udid: "SIM-001",
          name: "iPhone 16 Pro",
          runtime: "iOS 18 2",
          state: "Booted",
        },
      ],
    });
    mocks.installIosSimulatorCa.mockResolvedValue({
      ok: true,
      message: "已注入模拟器 CA",
      detail: null,
    });
    mocks.writeClipboard.mockResolvedValue(undefined);
  });

  it("opens dialog, switches mode, starts proxy, and displays Android & iOS multi-schemes", async () => {
    const user = userEvent.setup();
    const onSessionReady = vi.fn();
    const onChange = vi.fn().mockResolvedValue(undefined);

    render(
      <CapturePanel
        onSessionReady={onSessionReady}
        onChange={onChange}
        onNotice={vi.fn()}
        onError={vi.fn()}
      />,
    );

    await user.click(screen.getByRole("button", { name: "扩展抓包" }));
    expect(
      await screen.findByRole("dialog", { name: "扩展网络抓包中心" }),
    ).toBeTruthy();

    // 验证 Android 设备状态与 4 套方案加载
    await waitFor(() => {
      expect(screen.getByText(/已 Root \(adbd-root\)/)).toBeTruthy();
    });
    expect(screen.getByText(/方案 2 · Android VPN 全流量转发/)).toBeTruthy();

    // 启动抓包代理并验证会话回调
    await user.click(screen.getByRole("button", { name: "启动抓包代理" }));
    await waitFor(() => {
      expect(mocks.startCaptureProxy).toHaveBeenCalledTimes(1);
      expect(onSessionReady).toHaveBeenCalledWith("live-capture-1");
    });

    // 切换到 iOS 多方案并验证模拟器一键注入 CA
    await user.click(screen.getByRole("tab", { name: "iOS 多方案" }));
    expect(await screen.findByText("iPhone 16 Pro")).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "注入根 CA" }));
    await waitFor(() => {
      expect(mocks.installIosSimulatorCa).toHaveBeenCalledWith("SIM-001");
    });

    // 切换到证书与规则页签并验证根 CA 信息
    await user.click(screen.getByRole("tab", { name: "证书与解密规则" }));
    expect(await screen.findByText("AA:BB:CC:DD")).toBeTruthy();
  });
});
