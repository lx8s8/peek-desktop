import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import {
  AppWindow,
  CheckCircle2,
  Download,
  MonitorSmartphone,
  PanelLeft,
  PanelRight,
  PictureInPicture2,
  RefreshCw,
  Search,
  ShieldAlert,
  Smartphone,
  Unlink,
  Wifi,
  X,
} from "lucide-react";
import { useTranslation } from "react-i18next";
import { Button } from "../../components/ui/button";
import { api } from "../../lib/ipc/client";
import {
  formatBytes,
  readAndroidAdbPort,
  writeAndroidAdbPort,
} from "../../lib/preferences";
import { AndroidWirelessPanel } from "./AndroidWirelessPanel";
import type {
  AndroidDeviceInfo,
  AndroidMirrorEnvironment,
  AndroidMirrorSetupProgress,
  ExternalWindowInfo,
  WindowDockListResponse,
  WindowDockMode,
} from "../../lib/ipc/types";

export type CompanionPickerTab = "android" | "external";

export interface WindowDockPickerDialogProps {
  mode: WindowDockMode;
  attachedWindowId: string | null;
  activeMirrorSerial?: string | null;
  initialTab?: CompanionPickerTab;
  onModeChange: (mode: WindowDockMode) => void;
  onSelectWindow: (win: ExternalWindowInfo, mode: WindowDockMode) => void;
  onDetach: () => void;
  onStartAndroidMirror?: (device: AndroidDeviceInfo) => Promise<void>;
  onStopAndroidMirror?: () => void;
  onClose: () => void;
}

function parseCustomAdbPortInput(raw: string): {
  valid: boolean;
  port: number | null;
} {
  const trimmed = raw.trim();
  if (!trimmed) return { valid: true, port: null };
  if (!/^\d{1,5}$/.test(trimmed)) return { valid: false, port: null };
  const parsed = Number(trimmed);
  if (!Number.isInteger(parsed) || parsed < 1 || parsed > 65535) {
    return { valid: false, port: null };
  }
  return { valid: true, port: parsed };
}

/** 模拟器协同与窗口停靠选择器：支持 Android 单窗口内嵌投屏（默认）与任意外部窗口 0px 贴合双模式。 */
export function WindowDockPickerDialog({
  mode,
  attachedWindowId,
  activeMirrorSerial = null,
  initialTab,
  onModeChange,
  onSelectWindow,
  onDetach,
  onStartAndroidMirror,
  onStopAndroidMirror,
  onClose,
}: WindowDockPickerDialogProps) {
  const { t } = useTranslation();
  const [activeTab, setActiveTab] = useState<CompanionPickerTab>(
    initialTab ??
      (attachedWindowId && !activeMirrorSerial ? "external" : "android"),
  );
  const [loadingWindows, setLoadingWindows] = useState(false);
  const [loadingAndroid, setLoadingAndroid] = useState(false);
  const [installingEnv, setInstallingEnv] = useState(false);
  const [installProgress, setInstallProgress] =
    useState<AndroidMirrorSetupProgress | null>(null);
  const [startingSerial, setStartingSerial] = useState<string | null>(null);
  const [switchingSerial, setSwitchingSerial] = useState<string | null>(null);
  const busyAndroid =
    installingEnv || Boolean(startingSerial) || Boolean(switchingSerial);
  const [error, setError] = useState<string | null>(null);
  const [wirelessNotice, setWirelessNotice] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [committedCustomPort, setCommittedCustomPort] = useState<number | null>(
    () => readAndroidAdbPort(),
  );
  const [customPortInput, setCustomPortInput] = useState<string>(() => {
    const saved = readAndroidAdbPort();
    return saved != null ? String(saved) : "";
  });
  const [wirelessOpen, setWirelessOpen] = useState(false);
  const [disconnectingSerial, setDisconnectingSerial] = useState<string | null>(
    null,
  );
  const [windowData, setWindowData] = useState<WindowDockListResponse | null>(
    null,
  );
  const [androidEnv, setAndroidEnv] = useState<AndroidMirrorEnvironment | null>(
    null,
  );
  // 仅当按下与松开都在弹窗外蒙层时才关闭，避免在列表/滚动条拖动划出边界时误关配置弹窗
  const backdropPressedRef = useRef(false);

  const loadWindows = useCallback(async () => {
    setLoadingWindows(true);
    setError(null);
    try {
      const response = await api.listExternalWindows();
      setWindowData(response);
    } catch (err) {
      setError(String(err));
    } finally {
      setLoadingWindows(false);
    }
  }, []);

  const loadAndroid = useCallback(async (overridePort?: number | null) => {
    const targetPort =
      overridePort !== undefined ? overridePort : readAndroidAdbPort();
    setLoadingAndroid(true);
    setError(null);
    try {
      const response = await api.listAndroidDevices(targetPort);
      setAndroidEnv(response);
    } catch (err) {
      setError(String(err));
    } finally {
      setLoadingAndroid(false);
    }
  }, []);

  const commitPortAndRefresh = useCallback(
    (rawInput: string) => {
      const parsed = parseCustomAdbPortInput(rawInput);
      if (!parsed.valid) {
        setError(t("androidMirrorAdbPortInvalid"));
        return;
      }
      writeAndroidAdbPort(parsed.port);
      setCommittedCustomPort(parsed.port);
      setCustomPortInput(parsed.port != null ? String(parsed.port) : "");
      void loadAndroid(parsed.port);
    },
    [loadAndroid, t],
  );

  const refreshAndroidCommitted = useCallback(
    () => loadAndroid(committedCustomPort),
    [loadAndroid, committedCustomPort],
  );

  useEffect(() => {
    if (activeTab === "android") {
      void loadAndroid();
    } else {
      void loadWindows();
    }
  }, [activeTab, loadAndroid, loadWindows]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !busyAndroid) onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose, busyAndroid]);

  const filteredWindows = useMemo(() => {
    const list = windowData?.windows ?? [];
    const kw = query.trim().toLowerCase();
    if (!kw) return list;
    return list.filter(
      (win) =>
        win.title.toLowerCase().includes(kw) ||
        win.appName.toLowerCase().includes(kw),
    );
  }, [windowData, query]);

  const filteredDevices = useMemo(() => {
    const list = androidEnv?.devices ?? [];
    const kw = query.trim().toLowerCase();
    if (!kw) return list;
    return list.filter(
      (dev) =>
        dev.displayName.toLowerCase().includes(kw) ||
        dev.serial.toLowerCase().includes(kw) ||
        dev.model.toLowerCase().includes(kw),
    );
  }, [androidEnv, query]);

  const needsPermission = windowData != null && !windowData.permissionGranted;

  const handleGrantPermission = async () => {
    setError(null);
    try {
      const granted = await api.requestWindowDockPermission();
      if (granted) {
        await loadWindows();
      } else {
        setWindowData((prev) =>
          prev ? { ...prev, permissionGranted: false } : prev,
        );
      }
    } catch (err) {
      setError(String(err));
    }
  };

  const handlePrepareAndroidEnv = async (): Promise<boolean> => {
    if (busyAndroid) return false;
    const parsedPort = parseCustomAdbPortInput(customPortInput);
    if (!parsedPort.valid) {
      setError(t("androidMirrorAdbPortInvalid"));
      return false;
    }
    writeAndroidAdbPort(parsedPort.port);
    setCommittedCustomPort(parsedPort.port);
    setInstallingEnv(true);
    setInstallProgress(null);
    setError(null);
    try {
      const updated = await api.prepareAndroidMirrorEnv((progress) => {
        setInstallProgress(progress);
      }, parsedPort.port);
      setAndroidEnv(updated);
      return updated.adbAvailable;
    } catch (err) {
      setError(String(err));
      return false;
    } finally {
      setInstallingEnv(false);
      setInstallProgress(null);
    }
  };

  const handleOpenWireless = async () => {
    if (busyAndroid) return;
    setError(null);
    setWirelessNotice(null);
    if (wirelessOpen) {
      setWirelessOpen(false);
      return;
    }
    // 本机缺失 ADB 时先走带实时进度条的精简组件安装，装完自动展开无线连接面板
    if (androidEnv && !androidEnv.adbAvailable) {
      const ready = await handlePrepareAndroidEnv();
      if (!ready) return;
    }
    setWirelessOpen(true);
  };

  const handleStartMirror = async (device: AndroidDeviceInfo) => {
    if (!onStartAndroidMirror || busyAndroid) return;
    setStartingSerial(device.serial);
    setError(null);
    try {
      await onStartAndroidMirror(device);
      onClose();
    } catch (err) {
      setError(String(err));
    } finally {
      setStartingSerial(null);
    }
  };

  const handleDisconnectWireless = async (device: AndroidDeviceInfo) => {
    if (busyAndroid || disconnectingSerial) return;
    setDisconnectingSerial(device.serial);
    setError(null);
    setWirelessNotice(null);
    try {
      const updated = await api.disconnectAndroidWireless(device.serial, {
        devicePort: device.adbPort ?? null,
        customPort: committedCustomPort,
      });
      setAndroidEnv(updated);
    } catch (err) {
      setError(String(err));
    } finally {
      setDisconnectingSerial(null);
    }
  };

  const handleSwitchUsbToWireless = async (device: AndroidDeviceInfo) => {
    if (busyAndroid || disconnectingSerial) return;
    setSwitchingSerial(device.serial);
    setError(null);
    setWirelessNotice(null);
    try {
      const res = await api.switchAndroidUsbToWireless(device.serial, {
        adbPort: device.adbPort ?? null,
        customPort: committedCustomPort,
      });
      setAndroidEnv(res.env);
      setWirelessNotice(res.message);
    } catch (err) {
      setError(String(err));
    } finally {
      setSwitchingSerial(null);
    }
  };

  return createPortal(
    <div
      className="dialog-backdrop"
      onMouseDown={(event) => {
        backdropPressedRef.current = event.target === event.currentTarget;
      }}
      onMouseUp={(event) => {
        if (
          backdropPressedRef.current &&
          event.target === event.currentTarget &&
          !busyAndroid
        ) {
          onClose();
        }
        backdropPressedRef.current = false;
      }}
    >
      <section
        className="dock-picker-dialog"
        role="dialog"
        aria-modal="true"
        aria-label={t("windowDockTitle")}
        onMouseDown={(event) => event.stopPropagation()}
      >
        <header className="dock-picker-header">
          <div className="dock-picker-heading">
            <PictureInPicture2 size={16} aria-hidden="true" />
            <div>
              <h2>{t("windowDockTitle")}</h2>
              <p className="muted">{t("windowDockSubtitle")}</p>
            </div>
          </div>
          <Button
            variant="ghost"
            size="icon"
            aria-label={t("dismiss")}
            disabled={busyAndroid}
            onClick={onClose}
          >
            <X />
          </Button>
        </header>

        <div className="dock-picker-tabs" role="tablist">
          <button
            type="button"
            role="tab"
            aria-selected={activeTab === "android"}
            className={activeTab === "android" ? "active" : ""}
            disabled={busyAndroid}
            onClick={() => {
              setQuery("");
              setError(null);
              setActiveTab("android");
            }}
          >
            <MonitorSmartphone size={13} aria-hidden="true" />
            {t("androidMirrorTab")}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={activeTab === "external"}
            className={activeTab === "external" ? "active" : ""}
            disabled={busyAndroid}
            onClick={() => {
              setQuery("");
              setError(null);
              setWirelessOpen(false);
              setActiveTab("external");
            }}
          >
            <AppWindow size={13} aria-hidden="true" />
            {t("windowDockExternalTab")}
          </button>
        </div>

        <div className="dock-picker-body">
          {activeTab === "android" ? (
            <>
              <div className="dock-mode-bar">
                <p className="dock-mode-desc">{t("androidMirrorDesc")}</p>
                {androidEnv?.adbAvailable && (
                  <div className="dock-mirror-status-row">
                    <div className="dock-mirror-badges">
                      <span className="dock-mirror-hint">
                        <CheckCircle2 size={12} aria-hidden="true" />
                        <span>
                          {t(
                            androidEnv.adbManaged
                              ? "androidMirrorAdbSourceManaged"
                              : "androidMirrorAdbSourceSystem",
                          )}
                          {androidEnv.adbPort && androidEnv.adbPort !== 5037
                            ? ` (:${androidEnv.adbPort})`
                            : ""}
                        </span>
                      </span>
                      <span className="dock-mirror-hint">
                        {androidEnv.serverReady ? (
                          <>
                            <CheckCircle2 size={12} aria-hidden="true" />
                            <span>{t("androidMirrorServerCachedHint")}</span>
                          </>
                        ) : (
                          <>
                            <Download size={12} aria-hidden="true" />
                            <span>{t("androidMirrorFirstDownloadHint")}</span>
                          </>
                        )}
                      </span>
                    </div>
                    {!androidEnv.serverReady && (
                      <Button
                        size="sm"
                        disabled={busyAndroid}
                        onClick={() => void handlePrepareAndroidEnv()}
                      >
                        <Download size={12} aria-hidden="true" />
                        {t("androidMirrorPreinstallServerBtn")}
                      </Button>
                    )}
                  </div>
                )}
              </div>

              {androidEnv && !androidEnv.adbAvailable && (
                <div className="dock-permission-banner" role="alert">
                  <ShieldAlert size={16} aria-hidden="true" />
                  <div className="dock-permission-text">
                    <strong>{t("androidMirrorNoAdbTitle")}</strong>
                    <span>{t("androidMirrorNoAdbDesc")}</span>
                  </div>
                  <div className="dock-permission-actions">
                    <Button
                      size="sm"
                      variant="primary"
                      disabled={busyAndroid}
                      onClick={() => void handlePrepareAndroidEnv()}
                    >
                      <Download size={12} aria-hidden="true" />
                      {t("androidMirrorAutoInstallBtn")}
                    </Button>
                  </div>
                </div>
              )}

              {installingEnv && (
                <div className="dock-mirror-setup-progress" role="status">
                  <div className="dock-mirror-setup-head">
                    <span>
                      <div className="spinner" />
                      {installProgress?.detail || t("androidMirrorInstalling")}
                    </span>
                    {installProgress?.totalBytes ? (
                      <strong>
                        {Math.min(
                          100,
                          Math.round(
                            (installProgress.downloadedBytes /
                              Math.max(1, installProgress.totalBytes)) *
                              100,
                          ),
                        )}
                        % · {formatBytes(installProgress.downloadedBytes)} /{" "}
                        {formatBytes(installProgress.totalBytes)}
                      </strong>
                    ) : installProgress?.downloadedBytes ? (
                      <strong>
                        {formatBytes(installProgress.downloadedBytes)}
                      </strong>
                    ) : null}
                  </div>
                  <div className="dock-mirror-progress-track">
                    <div
                      className="dock-mirror-progress-fill"
                      style={{
                        width: installProgress?.totalBytes
                          ? `${Math.min(100, Math.round((installProgress.downloadedBytes / Math.max(1, installProgress.totalBytes)) * 100))}%`
                          : "35%",
                      }}
                    />
                  </div>
                </div>
              )}

              <div className="dock-picker-toolbar">
                <label className="search-field dock-picker-search">
                  <Search size={13} aria-hidden="true" />
                  <input
                    type="text"
                    autoFocus
                    placeholder={t("windowDockSearchPlaceholder")}
                    value={query}
                    onChange={(event) => setQuery(event.target.value)}
                  />
                  {query && (
                    <button
                      type="button"
                      aria-label={t("dismiss")}
                      onClick={() => setQuery("")}
                    >
                      <X size={12} />
                    </button>
                  )}
                </label>
                <Button
                  size="sm"
                  variant={wirelessOpen ? "primary" : "default"}
                  disabled={busyAndroid}
                  title={t("androidWirelessBtnHint")}
                  onClick={() => void handleOpenWireless()}
                >
                  <Wifi size={12} aria-hidden="true" />
                  {t("androidWirelessBtn")}
                </Button>
                <label
                  className="dock-adb-port-field"
                  title={t("androidMirrorAdbPortHint")}
                >
                  <span>{t("androidMirrorAdbPortLabel")}</span>
                  <input
                    type="text"
                    inputMode="numeric"
                    aria-label={t("androidMirrorAdbPortLabel")}
                    placeholder={t("androidMirrorAdbPortPlaceholder", {
                      port: androidEnv?.adbPort ?? 5037,
                    })}
                    value={customPortInput}
                    disabled={loadingAndroid || busyAndroid}
                    onChange={(event) => {
                      const next = event.target.value.replace(/[^\d]/g, "");
                      setCustomPortInput(next.slice(0, 5));
                    }}
                    onKeyDown={(event) => {
                      if (event.key === "Enter") {
                        event.preventDefault();
                        commitPortAndRefresh(customPortInput);
                      }
                    }}
                  />
                  {customPortInput && (
                    <button
                      type="button"
                      aria-label={t("dismiss")}
                      disabled={loadingAndroid || busyAndroid}
                      onClick={() => commitPortAndRefresh("")}
                    >
                      <X size={11} />
                    </button>
                  )}
                </label>
                <Button
                  size="sm"
                  disabled={loadingAndroid || busyAndroid}
                  onClick={() => commitPortAndRefresh(customPortInput)}
                >
                  <RefreshCw size={12} aria-hidden="true" />
                  {t("androidMirrorRefresh")}
                </Button>
                {activeMirrorSerial && onStopAndroidMirror && (
                  <Button
                    size="sm"
                    variant="ghost"
                    disabled={busyAndroid}
                    onClick={() => {
                      onStopAndroidMirror();
                      onClose();
                    }}
                  >
                    <Unlink size={12} aria-hidden="true" />
                    {t("androidMirrorStop")}
                  </Button>
                )}
              </div>

              {wirelessOpen && (
                <AndroidWirelessPanel
                  customPort={committedCustomPort}
                  devices={androidEnv?.devices ?? []}
                  disabled={busyAndroid}
                  onEnvUpdated={(updated) => setAndroidEnv(updated)}
                  onRefreshDevices={refreshAndroidCommitted}
                  onStartMirror={
                    onStartAndroidMirror
                      ? (dev) => void handleStartMirror(dev)
                      : undefined
                  }
                  onClose={() => setWirelessOpen(false)}
                />
              )}

              {wirelessNotice && (
                <div className="dock-inline-success" role="status">
                  <CheckCircle2 size={13} aria-hidden="true" />
                  <span>{wirelessNotice}</span>
                </div>
              )}

              {error && (
                <div className="inline-note warning" role="alert">
                  {error}
                </div>
              )}

              {startingSerial && (
                <div className="dock-mirror-starting" role="status">
                  <div className="spinner" />
                  <span>{t("androidMirrorStarting")}</span>
                </div>
              )}

              <div className="dock-window-list">
                {loadingAndroid ? (
                  <div className="dock-window-empty">{t("loading")}</div>
                ) : filteredDevices.length === 0 ? (
                  <div className="dock-window-empty">
                    <Smartphone size={22} aria-hidden="true" />
                    <strong>{t("androidMirrorEmpty")}</strong>
                    <span>{t("androidMirrorEmptyHint")}</span>
                    {!wirelessOpen && (
                      <Button
                        size="sm"
                        disabled={busyAndroid}
                        onClick={() => void handleOpenWireless()}
                      >
                        <Wifi size={12} aria-hidden="true" />
                        {t("androidWirelessEmptyCta")}
                      </Button>
                    )}
                  </div>
                ) : (
                  filteredDevices.map((dev) => {
                    const isActive = activeMirrorSerial === dev.serial;
                    const isWireless =
                      dev.isWireless ??
                      (!dev.isEmulator &&
                        (dev.serial.includes("._adb-tls-connect._tcp") ||
                          dev.serial.includes(":")));
                    const canSwitchToWireless =
                      dev.ready && !dev.isEmulator && !isWireless;
                    const disabled =
                      !dev.ready || busyAndroid || !onStartAndroidMirror;
                    return (
                      <div key={dev.serial} className="dock-window-row">
                        <button
                          type="button"
                          className={`dock-window-item${isActive ? " is-attached" : ""}${dev.isEmulator ? " is-emulator" : ""}`}
                          disabled={disabled}
                          onClick={() => void handleStartMirror(dev)}
                        >
                          <span className="dock-window-icon" aria-hidden="true">
                            {isWireless ? (
                              <Wifi size={15} />
                            ) : (
                              <Smartphone size={15} />
                            )}
                          </span>
                          <span className="dock-window-meta">
                            <span className="dock-window-title-row">
                              <strong title={dev.displayName}>
                                {dev.displayName}
                              </strong>
                              <span className="dock-emulator-pill">
                                {t(
                                  dev.isEmulator
                                    ? "windowDockEmulatorBadge"
                                    : "androidMirrorPhysicalBadge",
                                )}
                              </span>
                              {isWireless && (
                                <span className="dock-wireless-pill">
                                  {t("androidMirrorWirelessBadge")}
                                </span>
                              )}
                              {isActive && (
                                <span className="dock-attached-pill">
                                  {t("androidMirrorConnectedBadge")}
                                </span>
                              )}
                            </span>
                            <small>
                              {dev.ready
                                ? `${dev.serial}${dev.product ? ` · ${dev.product}` : ""}${
                                    dev.adbPort && dev.adbPort !== 5037
                                      ? ` · ADB :${dev.adbPort}`
                                      : ""
                                  }`
                                : t("androidMirrorNotReady", {
                                    state: dev.state,
                                  })}
                            </small>
                          </span>
                          <span className="dock-window-action">
                            {t("androidMirrorStartAction")}
                          </span>
                        </button>
                        {canSwitchToWireless && (
                          <Button
                            size="sm"
                            variant="ghost"
                            className="dock-usb-wireless-btn"
                            disabled={
                              busyAndroid || Boolean(disconnectingSerial)
                            }
                            title={t("androidMirrorSwitchToWirelessHint")}
                            onClick={() => void handleSwitchUsbToWireless(dev)}
                          >
                            <Wifi size={12} aria-hidden="true" />
                            {switchingSerial === dev.serial
                              ? t("androidMirrorSwitchingWireless")
                              : t("androidMirrorSwitchToWireless")}
                          </Button>
                        )}
                        {isWireless && (
                          <Button
                            size="icon"
                            variant="ghost"
                            className="dock-wireless-disconnect-btn"
                            disabled={
                              busyAndroid || disconnectingSerial === dev.serial
                            }
                            aria-label={t("androidMirrorDisconnectWireless")}
                            title={t("androidMirrorDisconnectWireless")}
                            onClick={() => void handleDisconnectWireless(dev)}
                          >
                            <Unlink size={13} />
                          </Button>
                        )}
                      </div>
                    );
                  })
                )}
              </div>
            </>
          ) : (
            <>
              <div className="dock-mode-bar">
                <div className="segmented" role="radiogroup">
                  <button
                    type="button"
                    role="radio"
                    aria-checked={mode === "sideLeft"}
                    className={mode === "sideLeft" ? "active" : ""}
                    onClick={() => onModeChange("sideLeft")}
                  >
                    <PanelLeft size={12} aria-hidden="true" />
                    {t("windowDockModeSideLeft")}
                  </button>
                  <button
                    type="button"
                    role="radio"
                    aria-checked={mode === "sideRight"}
                    className={mode === "sideRight" ? "active" : ""}
                    onClick={() => onModeChange("sideRight")}
                  >
                    <PanelRight size={12} aria-hidden="true" />
                    {t("windowDockModeSideRight")}
                  </button>
                </div>
                <p className="dock-mode-desc">{t("windowDockModeSideDesc")}</p>
              </div>

              {needsPermission && (
                <div className="dock-permission-banner" role="alert">
                  <ShieldAlert size={16} aria-hidden="true" />
                  <div className="dock-permission-text">
                    <strong>{t("windowDockPermissionTitle")}</strong>
                    <span>{t("windowDockPermissionDesc")}</span>
                  </div>
                  <div className="dock-permission-actions">
                    <Button
                      size="sm"
                      variant="primary"
                      onClick={() => void handleGrantPermission()}
                    >
                      {t("windowDockPermissionGrant")}
                    </Button>
                    <Button size="sm" onClick={() => void loadWindows()}>
                      {t("windowDockPermissionRecheck")}
                    </Button>
                  </div>
                </div>
              )}

              <div className="dock-picker-toolbar">
                <label className="search-field dock-picker-search">
                  <Search size={13} aria-hidden="true" />
                  <input
                    type="text"
                    autoFocus
                    placeholder={t("windowDockSearchPlaceholder")}
                    value={query}
                    onChange={(event) => setQuery(event.target.value)}
                  />
                  {query && (
                    <button
                      type="button"
                      aria-label={t("dismiss")}
                      onClick={() => setQuery("")}
                    >
                      <X size={12} />
                    </button>
                  )}
                </label>
                <Button
                  size="sm"
                  disabled={loadingWindows}
                  onClick={() => void loadWindows()}
                >
                  <RefreshCw size={12} aria-hidden="true" />
                  {t("windowDockRefresh")}
                </Button>
                {attachedWindowId && (
                  <Button
                    size="sm"
                    variant="ghost"
                    onClick={() => {
                      onDetach();
                      onClose();
                    }}
                  >
                    <Unlink size={12} aria-hidden="true" />
                    {t("windowDockDetach")}
                  </Button>
                )}
              </div>

              {error && (
                <div className="inline-note warning" role="alert">
                  {error}
                </div>
              )}

              <div className="dock-window-list">
                {loadingWindows ? (
                  <div className="dock-window-empty">{t("loading")}</div>
                ) : filteredWindows.length === 0 ? (
                  <div className="dock-window-empty">
                    <AppWindow size={22} aria-hidden="true" />
                    <strong>{t("windowDockEmpty")}</strong>
                    <span>{t("windowDockEmptyHint")}</span>
                  </div>
                ) : (
                  filteredWindows.map((win) => {
                    const isAttached = attachedWindowId === win.id;
                    const displayTitle =
                      win.title && win.title !== win.appName
                        ? win.title
                        : win.appName;
                    return (
                      <button
                        key={win.id}
                        type="button"
                        className={`dock-window-item${isAttached ? " is-attached" : ""}${win.isEmulator ? " is-emulator" : ""}`}
                        disabled={needsPermission}
                        onClick={() => {
                          onSelectWindow(win, mode);
                          onClose();
                        }}
                      >
                        <span className="dock-window-icon" aria-hidden="true">
                          {win.isEmulator ? (
                            <Smartphone size={15} />
                          ) : (
                            <AppWindow size={15} />
                          )}
                        </span>
                        <span className="dock-window-meta">
                          <span className="dock-window-title-row">
                            <strong title={displayTitle}>{displayTitle}</strong>
                            {win.isEmulator && (
                              <span className="dock-emulator-pill">
                                {t("windowDockEmulatorBadge")}
                              </span>
                            )}
                            {isAttached && (
                              <span className="dock-attached-pill">
                                {t("windowDockAttachedBadge")}
                              </span>
                            )}
                          </span>
                          <small>
                            {win.appName} · {Math.round(win.width)} ×{" "}
                            {Math.round(win.height)}
                          </small>
                        </span>
                        <span className="dock-window-action">
                          {t("windowDockAttachAction")}
                        </span>
                      </button>
                    );
                  })
                )}
              </div>
            </>
          )}
        </div>
      </section>
    </div>,
    document.body,
  );
}
