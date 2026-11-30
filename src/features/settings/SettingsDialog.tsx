import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import {
  FolderOpen,
  RotateCcw,
  Settings,
  Shield,
  SlidersHorizontal,
  Smartphone,
  Terminal,
  X,
} from "lucide-react";
import { useTranslation } from "react-i18next";
import { Button } from "../../components/ui/button";
import { api, desktop } from "../../lib/ipc/client";
import { STREAM_AUTO_COLLAPSE_OPTIONS } from "../../lib/preferences";

export type SettingsSection = "general" | "console" | "android";

export interface SettingsDialogProps {
  initialSection?: SettingsSection;
  theme: "light" | "dark";
  language: string;
  autoCheckUpdates: boolean;
  collapseSidebarOnCompanion: boolean;
  streamAutoCollapseLines: number;
  streamAutoLoadBody: boolean;
  screenshotAutoSave: boolean;
  screenshotDir: string;
  adbPort: number | null;
  onThemeChange: (theme: "light" | "dark") => void;
  onLanguageChange: (lang: "zh-CN" | "en") => void;
  onAutoCheckUpdatesChange: (enabled: boolean) => void;
  onCollapseSidebarOnCompanionChange: (enabled: boolean) => void;
  onStreamAutoCollapseLinesChange: (lines: number) => void;
  onStreamAutoLoadBodyChange: (enabled: boolean) => void;
  onScreenshotAutoSaveChange: (enabled: boolean) => void;
  onScreenshotDirChange: (dir: string) => void;
  onAdbPortChange: (port: number | null) => void;
  onNotice?: (text: string, error?: boolean) => void;
  onClose: () => void;
}

/** 统一应用设置弹窗：收拢常规、控制台与 Android / ADB 偏好，减少主工具栏拥挤换行。 */
export function SettingsDialog({
  initialSection = "general",
  theme,
  language,
  autoCheckUpdates,
  collapseSidebarOnCompanion,
  streamAutoCollapseLines,
  streamAutoLoadBody,
  screenshotAutoSave,
  screenshotDir,
  adbPort,
  onThemeChange,
  onLanguageChange,
  onAutoCheckUpdatesChange,
  onCollapseSidebarOnCompanionChange,
  onStreamAutoCollapseLinesChange,
  onStreamAutoLoadBodyChange,
  onScreenshotAutoSaveChange,
  onScreenshotDirChange,
  onAdbPortChange,
  onNotice,
  onClose,
}: SettingsDialogProps) {
  const { t } = useTranslation();
  const [section, setSection] = useState<SettingsSection>(initialSection);
  const [defaultScreenshotDir, setDefaultScreenshotDir] = useState("");
  const [adbPortInput, setAdbPortInput] = useState(
    adbPort != null ? String(adbPort) : "",
  );
  const [adbPortError, setAdbPortError] = useState<string | null>(null);
  const [restartingAdb, setRestartingAdb] = useState(false);
  const [pickingDir, setPickingDir] = useState(false);
  const backdropPressedRef = useRef(false);

  useEffect(() => {
    setAdbPortInput(adbPort != null ? String(adbPort) : "");
  }, [adbPort]);

  useEffect(() => {
    if (!desktop) return;
    let active = true;
    void api
      .defaultAndroidScreenshotDir()
      .then((dir) => {
        if (active) setDefaultScreenshotDir(dir);
      })
      .catch(() => {});
    return () => {
      active = false;
    };
  }, []);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  const effectiveScreenshotDir = screenshotDir || defaultScreenshotDir;

  const handlePickScreenshotDir = async () => {
    if (!desktop || pickingDir) return;
    setPickingDir(true);
    try {
      const picked = await api.pickDirectory(
        t("settingsScreenshotDirPickTitle"),
        effectiveScreenshotDir || undefined,
      );
      if (picked) {
        onScreenshotDirChange(picked);
      }
    } catch (err) {
      onNotice?.(String(err), true);
    } finally {
      setPickingDir(false);
    }
  };

  const handleOpenScreenshotDir = async () => {
    if (!desktop || !effectiveScreenshotDir) return;
    try {
      await api.revealPathInFolder(effectiveScreenshotDir);
    } catch (err) {
      onNotice?.(String(err), true);
    }
  };

  const commitAdbPort = (raw: string) => {
    const trimmed = raw.trim();
    if (!trimmed) {
      setAdbPortError(null);
      setAdbPortInput("");
      onAdbPortChange(null);
      return;
    }
    if (!/^\d{1,5}$/.test(trimmed)) {
      setAdbPortError(t("androidMirrorAdbPortInvalid"));
      return;
    }
    const parsed = Number(trimmed);
    if (!Number.isInteger(parsed) || parsed < 1 || parsed > 65535) {
      setAdbPortError(t("androidMirrorAdbPortInvalid"));
      return;
    }
    setAdbPortError(null);
    setAdbPortInput(String(parsed));
    onAdbPortChange(parsed);
  };

  const showMacLocalNetworkEntry =
    desktop &&
    typeof navigator !== "undefined" &&
    /mac/i.test(navigator.platform || navigator.userAgent || "");

  const handleOpenLocalNetworkSettings = async () => {
    if (!desktop) return;
    try {
      await api.openLocalNetworkSettings();
    } catch (err) {
      onNotice?.(String(err), true);
    }
  };

  const handleRestartAdb = async () => {
    if (!desktop || restartingAdb) return;
    setRestartingAdb(true);
    try {
      await api.restartAndroidAdbServer(adbPort);
      onNotice?.(t("androidWirelessRestartedNotice"), false);
    } catch (err) {
      onNotice?.(String(err), true);
    } finally {
      setRestartingAdb(false);
    }
  };

  const currentLang = language.startsWith("en") ? "en" : "zh-CN";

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
        className="settings-dialog"
        role="dialog"
        aria-modal="true"
        aria-label={t("settingsTitle")}
        onMouseDown={(event) => event.stopPropagation()}
      >
        <header className="settings-header">
          <div className="settings-heading">
            <Settings size={15} aria-hidden="true" />
            <h2>{t("settingsTitle")}</h2>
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

        <div className="settings-layout">
          <nav className="settings-nav" aria-label={t("settingsTitle")}>
            <button
              type="button"
              className={section === "general" ? "active" : ""}
              aria-current={section === "general" ? "page" : undefined}
              onClick={() => setSection("general")}
            >
              <SlidersHorizontal size={13} aria-hidden="true" />
              {t("settingsSectionGeneral")}
            </button>
            <button
              type="button"
              className={section === "console" ? "active" : ""}
              aria-current={section === "console" ? "page" : undefined}
              onClick={() => setSection("console")}
            >
              <Terminal size={13} aria-hidden="true" />
              {t("settingsSectionConsole")}
            </button>
            <button
              type="button"
              className={section === "android" ? "active" : ""}
              aria-current={section === "android" ? "page" : undefined}
              onClick={() => setSection("android")}
            >
              <Smartphone size={13} aria-hidden="true" />
              {t("settingsSectionAndroid")}
            </button>
          </nav>

          <div className="settings-content">
            {section === "general" && (
              <div className="settings-group">
                <h3>{t("settingsSectionGeneral")}</h3>

                <div className="settings-row">
                  <div className="settings-row-info">
                    <strong>{t("language")}</strong>
                    <span>{t("settingsLanguageHint")}</span>
                  </div>
                  <div className="segmented" role="radiogroup">
                    <button
                      type="button"
                      role="radio"
                      aria-checked={currentLang === "zh-CN"}
                      className={currentLang === "zh-CN" ? "active" : ""}
                      onClick={() => onLanguageChange("zh-CN")}
                    >
                      简体中文
                    </button>
                    <button
                      type="button"
                      role="radio"
                      aria-checked={currentLang === "en"}
                      className={currentLang === "en" ? "active" : ""}
                      onClick={() => onLanguageChange("en")}
                    >
                      English
                    </button>
                  </div>
                </div>

                <div className="settings-row">
                  <div className="settings-row-info">
                    <strong>{t("theme")}</strong>
                    <span>{t("settingsThemeHint")}</span>
                  </div>
                  <div className="segmented" role="radiogroup">
                    <button
                      type="button"
                      role="radio"
                      aria-checked={theme === "light"}
                      className={theme === "light" ? "active" : ""}
                      onClick={() => onThemeChange("light")}
                    >
                      {t("settingsThemeLight")}
                    </button>
                    <button
                      type="button"
                      role="radio"
                      aria-checked={theme === "dark"}
                      className={theme === "dark" ? "active" : ""}
                      onClick={() => onThemeChange("dark")}
                    >
                      {t("settingsThemeDark")}
                    </button>
                  </div>
                </div>

                <label className="settings-row is-toggle">
                  <div className="settings-row-info">
                    <strong>{t("autoCheckUpdates")}</strong>
                    <span>{t("settingsAutoUpdateHint")}</span>
                  </div>
                  <input
                    type="checkbox"
                    checked={autoCheckUpdates}
                    onChange={(event) =>
                      onAutoCheckUpdatesChange(event.target.checked)
                    }
                  />
                </label>

                <label className="settings-row is-toggle">
                  <div className="settings-row-info">
                    <strong>{t("settingsCollapseSidebarLabel")}</strong>
                    <span>{t("settingsCollapseSidebarHint")}</span>
                  </div>
                  <input
                    type="checkbox"
                    checked={collapseSidebarOnCompanion}
                    onChange={(event) =>
                      onCollapseSidebarOnCompanionChange(event.target.checked)
                    }
                  />
                </label>
              </div>
            )}

            {section === "console" && (
              <div className="settings-group">
                <h3>{t("settingsSectionConsole")}</h3>

                <div className="settings-row">
                  <div className="settings-row-info">
                    <strong>{t("streamAutoCollapseLabel")}</strong>
                    <span>{t("streamAutoCollapseHint")}</span>
                  </div>
                  <select
                    className="settings-select"
                    aria-label={t("streamAutoCollapseLabel")}
                    value={String(streamAutoCollapseLines)}
                    onChange={(event) =>
                      onStreamAutoCollapseLinesChange(
                        Number(event.target.value),
                      )
                    }
                  >
                    {STREAM_AUTO_COLLAPSE_OPTIONS.map((count) => (
                      <option key={count} value={String(count)}>
                        {count === 0
                          ? t("streamAutoCollapseOff")
                          : t("streamAutoCollapseOption", { count })}
                      </option>
                    ))}
                  </select>
                </div>

                <label className="settings-row is-toggle">
                  <div className="settings-row-info">
                    <strong>{t("streamAutoBody")}</strong>
                    <span>{t("streamAutoBodyHint")}</span>
                  </div>
                  <input
                    type="checkbox"
                    checked={streamAutoLoadBody}
                    onChange={(event) =>
                      onStreamAutoLoadBodyChange(event.target.checked)
                    }
                  />
                </label>
              </div>
            )}

            {section === "android" && (
              <div className="settings-group">
                <h3>{t("settingsSectionAndroid")}</h3>

                <label className="settings-row is-toggle">
                  <div className="settings-row-info">
                    <strong>{t("settingsScreenshotAutoSaveLabel")}</strong>
                    <span>{t("settingsScreenshotAutoSaveHint")}</span>
                  </div>
                  <input
                    type="checkbox"
                    checked={screenshotAutoSave}
                    onChange={(event) =>
                      onScreenshotAutoSaveChange(event.target.checked)
                    }
                  />
                </label>

                <div className="settings-block">
                  <div className="settings-row-info">
                    <strong>{t("settingsScreenshotDirLabel")}</strong>
                    <span>{t("settingsScreenshotDirHint")}</span>
                  </div>
                  <div className="settings-path-row">
                    <input
                      type="text"
                      readOnly
                      className="settings-path-input"
                      aria-label={t("settingsScreenshotDirLabel")}
                      value={
                        effectiveScreenshotDir ||
                        t("settingsScreenshotDirDefaultPlaceholder")
                      }
                      title={effectiveScreenshotDir}
                    />
                    {!screenshotDir && (
                      <span className="settings-default-tag">
                        {t("pluginDefault")}
                      </span>
                    )}
                  </div>
                  <div className="settings-path-actions">
                    <Button
                      size="sm"
                      disabled={!desktop || pickingDir}
                      onClick={() => void handlePickScreenshotDir()}
                    >
                      <FolderOpen size={12} aria-hidden="true" />
                      {t("settingsChooseDir")}
                    </Button>
                    {screenshotDir && (
                      <Button
                        size="sm"
                        variant="ghost"
                        onClick={() => onScreenshotDirChange("")}
                      >
                        <RotateCcw size={12} aria-hidden="true" />
                        {t("settingsResetDefaultDir")}
                      </Button>
                    )}
                    {desktop && effectiveScreenshotDir && (
                      <Button
                        size="sm"
                        variant="ghost"
                        onClick={() => void handleOpenScreenshotDir()}
                      >
                        {t("settingsOpenDir")}
                      </Button>
                    )}
                  </div>
                </div>

                <div className="settings-block">
                  <div className="settings-row-info">
                    <strong>{t("androidMirrorAdbPortLabel")}</strong>
                    <span>{t("androidMirrorAdbPortHint")}</span>
                  </div>
                  <div className="settings-adb-row">
                    <input
                      type="text"
                      inputMode="numeric"
                      className="settings-port-input"
                      aria-label={t("androidMirrorAdbPortLabel")}
                      placeholder={t("settingsAdbPortAutoPlaceholder")}
                      value={adbPortInput}
                      onChange={(event) => {
                        setAdbPortInput(
                          event.target.value.replace(/[^\d]/g, "").slice(0, 5),
                        );
                        setAdbPortError(null);
                      }}
                      onBlur={() => commitAdbPort(adbPortInput)}
                      onKeyDown={(event) => {
                        if (event.key === "Enter") {
                          event.preventDefault();
                          commitAdbPort(adbPortInput);
                        }
                      }}
                    />
                    {adbPortInput && (
                      <Button
                        size="sm"
                        variant="ghost"
                        onClick={() => commitAdbPort("")}
                      >
                        {t("settingsAdbPortResetAuto")}
                      </Button>
                    )}
                    {desktop && (
                      <Button
                        size="sm"
                        variant="ghost"
                        disabled={restartingAdb}
                        title={t("androidWirelessRestartAdbHint")}
                        onClick={() => void handleRestartAdb()}
                      >
                        <RotateCcw size={12} aria-hidden="true" />
                        {restartingAdb
                          ? t("androidWirelessRestartingAdb")
                          : t("androidWirelessRestartAdb")}
                      </Button>
                    )}
                    {showMacLocalNetworkEntry && (
                      <Button
                        size="sm"
                        variant="ghost"
                        title={t("androidWirelessLocalNetworkHint")}
                        onClick={() => void handleOpenLocalNetworkSettings()}
                      >
                        <Shield size={12} aria-hidden="true" />
                        {t("androidWirelessLocalNetworkBtn")}
                      </Button>
                    )}
                  </div>
                  {adbPortError && (
                    <div className="inline-note warning" role="alert">
                      {adbPortError}
                    </div>
                  )}
                </div>
              </div>
            )}
          </div>
        </div>
      </section>
    </div>,
    document.body,
  );
}
