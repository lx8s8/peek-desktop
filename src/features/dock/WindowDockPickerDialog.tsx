import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import {
  AppWindow,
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
  ExternalWindowInfo,
  WindowDockListResponse,
  WindowDockMode,
} from "../../lib/ipc/types";

export interface WindowDockPickerDialogProps {
  mode: WindowDockMode;
  attachedWindowId: string | null;
  onModeChange: (mode: WindowDockMode) => void;
  onSelectWindow: (win: ExternalWindowInfo, mode: WindowDockMode) => void;
  onDetach: () => void;
  onClose: () => void;
}

/** 外部窗口选择器弹窗：枚举桌面可见窗口（模拟器自动置顶），支持权限引导与停靠模式切换。 */
export function WindowDockPickerDialog({
  mode,
  attachedWindowId,
  onModeChange,
  onSelectWindow,
  onDetach,
  onClose,
}: WindowDockPickerDialogProps) {
  const { t } = useTranslation();
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [data, setData] = useState<WindowDockListResponse | null>(null);
  // 仅当按下与松开都在弹窗外蒙层时才关闭，避免在列表/滚动条拖动划出边界时误关配置弹窗
  const backdropPressedRef = useRef(false);

  const loadWindows = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const response = await api.listExternalWindows();
      setData(response);
    } catch (err) {
      setError(String(err));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void loadWindows();
  }, [loadWindows]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  const filtered = useMemo(() => {
    const list = data?.windows ?? [];
    const kw = query.trim().toLowerCase();
    if (!kw) return list;
    return list.filter(
      (win) =>
        win.title.toLowerCase().includes(kw) ||
        win.appName.toLowerCase().includes(kw),
    );
  }, [data, query]);

  const needsPermission = data != null && !data.permissionGranted;

  const handleGrantPermission = async () => {
    setError(null);
    try {
      const granted = await api.requestWindowDockPermission();
      if (granted) {
        await loadWindows();
      } else {
        setData((prev) =>
          prev ? { ...prev, permissionGranted: false } : prev,
        );
      }
    } catch (err) {
      setError(String(err));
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
          event.target === event.currentTarget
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
            onClick={onClose}
          >
            <X />
          </Button>
        </header>

        <div className="dock-picker-body">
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
              disabled={loading}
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
            {loading ? (
              <div className="dock-window-empty">{t("loading")}</div>
            ) : filtered.length === 0 ? (
              <div className="dock-window-empty">
                <AppWindow size={22} aria-hidden="true" />
                <strong>{t("windowDockEmpty")}</strong>
                <span>{t("windowDockEmptyHint")}</span>
              </div>
            ) : (
              filtered.map((win) => {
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
        </div>
      </section>
    </div>,
    document.body,
  );
}
