import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { SettingsDialog } from "./SettingsDialog";
import { api } from "../../lib/ipc/client";
import {
  readAndroidScreenshotAutoSave,
  readAndroidScreenshotDir,
  readStreamAutoLoadBody,
  writeAndroidScreenshotAutoSave,
  writeAndroidScreenshotDir,
  writeStreamAutoLoadBody,
} from "../../lib/preferences";

vi.mock("../../lib/ipc/client", () => ({
  desktop: true,
  api: {
    defaultAndroidScreenshotDir: vi.fn(),
    pickDirectory: vi.fn(),
    revealPathInFolder: vi.fn(),
    restartAndroidAdbServer: vi.fn(),
    openLocalNetworkSettings: vi.fn(),
  },
}));

beforeEach(() => {
  vi.clearAllMocks();
  localStorage.clear();
  vi.mocked(api.defaultAndroidScreenshotDir).mockResolvedValue(
    "/Users/demo/Downloads",
  );
  vi.mocked(api.revealPathInFolder).mockResolvedValue(undefined);
  vi.mocked(api.openLocalNetworkSettings).mockResolvedValue(true);
  vi.mocked(api.restartAndroidAdbServer).mockResolvedValue({
    adbAvailable: true,
    adbPath: "/usr/local/bin/adb",
    adbPort: 5038,
    serverReady: true,
    devices: [],
  });
});

describe("SettingsDialog & screenshot/stream preferences", () => {
  it("持久化控制台自动拉取正文、截图自动保存与自定义目录偏好", () => {
    expect(readStreamAutoLoadBody()).toBe(true);
    writeStreamAutoLoadBody(false);
    expect(readStreamAutoLoadBody()).toBe(false);

    expect(readAndroidScreenshotAutoSave()).toBe(true);
    writeAndroidScreenshotAutoSave(false);
    expect(readAndroidScreenshotAutoSave()).toBe(false);

    expect(readAndroidScreenshotDir()).toBe("");
    writeAndroidScreenshotDir("/Users/demo/Pictures/Peek");
    expect(readAndroidScreenshotDir()).toBe("/Users/demo/Pictures/Peek");
  });

  it("在控制台与 Android 设置分组中管理长 JSON 折叠、默认下载目录、选择自定义目录及 ADB 端口", async () => {
    vi.mocked(api.pickDirectory).mockResolvedValue("/Users/demo/Desktop/shots");
    const onStreamAutoCollapseLinesChange = vi.fn();
    const onStreamAutoLoadBodyChange = vi.fn();
    const onScreenshotAutoSaveChange = vi.fn();
    const onScreenshotDirChange = vi.fn();
    const onAdbPortChange = vi.fn();
    const onNotice = vi.fn();

    render(
      <SettingsDialog
        initialSection="console"
        theme="dark"
        language="zh-CN"
        autoCheckUpdates={true}
        collapseSidebarOnCompanion={true}
        streamAutoCollapseLines={24}
        streamAutoLoadBody={true}
        screenshotAutoSave={true}
        screenshotDir=""
        adbPort={null}
        onThemeChange={vi.fn()}
        onLanguageChange={vi.fn()}
        onAutoCheckUpdatesChange={vi.fn()}
        onCollapseSidebarOnCompanionChange={vi.fn()}
        onStreamAutoCollapseLinesChange={onStreamAutoCollapseLinesChange}
        onStreamAutoLoadBodyChange={onStreamAutoLoadBodyChange}
        onScreenshotAutoSaveChange={onScreenshotAutoSaveChange}
        onScreenshotDirChange={onScreenshotDirChange}
        onAdbPortChange={onAdbPortChange}
        onNotice={onNotice}
        onClose={vi.fn()}
      />,
    );

    // 1. 控制台分组修改长 JSON 折叠行数
    const select = screen.getByLabelText("长 JSON 折叠") as HTMLSelectElement;
    expect(select.value).toBe("24");
    fireEvent.change(select, { target: { value: "40" } });
    expect(onStreamAutoCollapseLinesChange).toHaveBeenCalledWith(40);

    // 2. 切至 Android 与 ADB 分组，展示默认下载目录并支持选择自定义目录与打开目录
    fireEvent.click(screen.getByRole("button", { name: "Android 与 ADB" }));
    await waitFor(() =>
      expect(
        (screen.getByLabelText("截图保存目录") as HTMLInputElement).value,
      ).toBe("/Users/demo/Downloads"),
    );

    fireEvent.click(screen.getByRole("button", { name: "选择目录…" }));
    await waitFor(() =>
      expect(onScreenshotDirChange).toHaveBeenCalledWith(
        "/Users/demo/Desktop/shots",
      ),
    );

    fireEvent.click(screen.getByRole("button", { name: "打开目录" }));
    await waitFor(() =>
      expect(api.revealPathInFolder).toHaveBeenCalledWith(
        "/Users/demo/Downloads",
      ),
    );

    // 3. 输入自定义 ADB 端口并按回车生效，点击重启 ADB
    const portInput = screen.getByLabelText("ADB 端口");
    fireEvent.change(portInput, { target: { value: "5038" } });
    fireEvent.keyDown(portInput, { key: "Enter" });
    expect(onAdbPortChange).toHaveBeenCalledWith(5038);

    fireEvent.click(screen.getByRole("button", { name: "重启 ADB" }));
    await waitFor(() =>
      expect(api.restartAndroidAdbServer).toHaveBeenCalledWith(null),
    );
    expect(onNotice).toHaveBeenCalled();
  });

  it("在 macOS 下展示本地网络设置快捷入口并可直达系统设置", async () => {
    const originalPlatform = Object.getOwnPropertyDescriptor(
      window.navigator,
      "platform",
    );
    Object.defineProperty(window.navigator, "platform", {
      value: "MacIntel",
      configurable: true,
    });
    try {
      render(
        <SettingsDialog
          initialSection="android"
          theme="dark"
          language="zh-CN"
          autoCheckUpdates={true}
          collapseSidebarOnCompanion={true}
          streamAutoCollapseLines={24}
          streamAutoLoadBody={true}
          screenshotAutoSave={true}
          screenshotDir=""
          adbPort={null}
          onThemeChange={vi.fn()}
          onLanguageChange={vi.fn()}
          onAutoCheckUpdatesChange={vi.fn()}
          onCollapseSidebarOnCompanionChange={vi.fn()}
          onStreamAutoCollapseLinesChange={vi.fn()}
          onStreamAutoLoadBodyChange={vi.fn()}
          onScreenshotAutoSaveChange={vi.fn()}
          onScreenshotDirChange={vi.fn()}
          onAdbPortChange={vi.fn()}
          onNotice={vi.fn()}
          onClose={vi.fn()}
        />,
      );

      fireEvent.click(screen.getByRole("button", { name: "本地网络设置" }));
      await waitFor(() =>
        expect(api.openLocalNetworkSettings).toHaveBeenCalledOnce(),
      );
    } finally {
      if (originalPlatform) {
        Object.defineProperty(window.navigator, "platform", originalPlatform);
      }
    }
  });
});
