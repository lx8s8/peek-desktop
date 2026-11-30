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
  X,
} from "lucide-react";
import { useTranslation } from "react-i18next";
import { Button } from "../../components/ui/button";
import { api } from "../../lib/ipc/client";
import type {
  AndroidDeviceInfo,
  AndroidMirrorEnvironment,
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
  const [startingSerial, setStartingSerial] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [query, setQuery] = useState("");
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

  const loadAndroid = useCallback(async () => {
    setLoadingAndroid(true);
    setError(null);
    try {
      const response = await api.listAndroidDevices();
      setAndroidEnv(response);
    } catch (err) {
      setError(String(err));
    } finally {
      setLoadingAndroid(false);
    }
  }, []);

  useEffect(() => {
    if (activeTab === "android") {
      void loadAndroid();
    } else {
      void loadWindows();
    }
  }, [activeTab, loadAndroid, loadWindows]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !startingSerial) onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose, startingSerial]);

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

  const handleStartMirror = async (device: AndroidDeviceInfo) => {
    if (!onStartAndroidMirror || startingSerial) return;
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
          !startingSerial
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
            disabled={Boolean(startingSerial)}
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
            disabled={Boolean(startingSerial)}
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
            disabled={Boolean(startingSerial)}
            onClick={() => {
              setQuery("");
              setError(null);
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
                  <p className="dock-mirror-hint">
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
                  </p>
                )}
              </div>

              {androidEnv && !androidEnv.adbAvailable && (
                <div className="dock-permission-banner" role="alert">
                  <ShieldAlert size={16} aria-hidden="true" />
                  <div className="dock-permission-text">
                    <strong>{t("androidMirrorNoAdbTitle")}</strong>
                    <span>{t("androidMirrorNoAdbDesc")}</span>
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
                  disabled={loadingAndroid || Boolean(startingSerial)}
                  onClick={() => void loadAndroid()}
                >
                  <RefreshCw size={12} aria-hidden="true" />
                  {t("androidMirrorRefresh")}
                </Button>
                {activeMirrorSerial && onStopAndroidMirror && (
                  <Button
                    size="sm"
                    variant="ghost"
                    disabled={Boolean(startingSerial)}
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
                  </div>
                ) : (
                  filteredDevices.map((dev) => {
                    const isActive = activeMirrorSerial === dev.serial;
                    const disabled =
                      !dev.ready ||
                      Boolean(startingSerial) ||
                      !onStartAndroidMirror;
                    return (
                      <button
                        key={dev.serial}
                        type="button"
                        className={`dock-window-item${isActive ? " is-attached" : ""}${dev.isEmulator ? " is-emulator" : ""}`}
                        disabled={disabled}
                        onClick={() => void handleStartMirror(dev)}
                      >
                        <span className="dock-window-icon" aria-hidden="true">
                          <Smartphone size={15} />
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
                            {isActive && (
                              <span className="dock-attached-pill">
                                {t("androidMirrorConnectedBadge")}
                              </span>
                            )}
                          </span>
                          <small>
                            {dev.ready
                              ? `${dev.serial}${dev.product ? ` · ${dev.product}` : ""}`
                              : t("androidMirrorNotReady", {
                                  state: dev.state,
                                })}
                          </small>
                        </span>
                        <span className="dock-window-action">
                          {t("androidMirrorStartAction")}
                        </span>
                      </button>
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
