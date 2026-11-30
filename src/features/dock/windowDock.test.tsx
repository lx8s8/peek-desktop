import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { WindowDockPickerDialog } from "./WindowDockPickerDialog";
import { api } from "../../lib/ipc/client";
import type { ExternalWindowInfo } from "../../lib/ipc/types";
import {
  DEFAULT_WINDOW_DOCK_PREFS,
  readSidebarCollapsed,
  readWindowDockPrefs,
  writeSidebarCollapsed,
  writeWindowDockPrefs,
} from "../../lib/preferences";

vi.mock("../../lib/ipc/client", () => ({
  desktop: true,
  api: {
    listExternalWindows: vi.fn(),
    requestWindowDockPermission: vi.fn(),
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

beforeEach(() => {
  vi.clearAllMocks();
  localStorage.clear();
});

describe("windowDock & sidebar preferences", () => {
  it("持久化并校验停靠方向与会话栏折叠偏好", () => {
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
  });
});

describe("WindowDockPickerDialog", () => {
  it("展示可选窗口列表、支持搜索过滤、防误关蒙层、方向切换与选中回调", async () => {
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
    fireEvent.click(screen.getByRole("radio", { name: "右侧无缝一体" }));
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
