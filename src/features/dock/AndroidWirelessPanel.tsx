import { useCallback, useEffect, useRef, useState } from "react";
import {
  CheckCircle2,
  KeyRound,
  Link2,
  QrCode,
  Radio,
  RefreshCw,
  RotateCcw,
  Shield,
  Wifi,
  X,
} from "lucide-react";
import { QRCodeSVG } from "qrcode.react";
import { useTranslation } from "react-i18next";
import { Button } from "../../components/ui/button";
import { api, desktop } from "../../lib/ipc/client";
import {
  readLastWirelessHost,
  writeLastWirelessHost,
} from "../../lib/preferences";
import type {
  AndroidDeviceInfo,
  AndroidMirrorEnvironment,
  WirelessMdnsDevice,
  WirelessQrProgress,
  WirelessQrSession,
} from "../../lib/ipc/types";

export type WirelessMode = "qr" | "code" | "connect";

export interface AndroidWirelessPanelProps {
  customPort: number | null;
  devices: AndroidDeviceInfo[];
  disabled?: boolean;
  onEnvUpdated: (env: AndroidMirrorEnvironment) => void;
  onRefreshDevices: () => Promise<void>;
  onStartMirror?: (device: AndroidDeviceInfo) => void;
  onClose: () => void;
}

function isMacPlatform(): boolean {
  if (typeof navigator === "undefined") return false;
  return /mac/i.test(navigator.platform || navigator.userAgent || "");
}

function isLocalNetworkErrorText(text: string | null | undefined): boolean {
  if (!text) return false;
  return /本地网络|local network|no route to host|host is down|operation not permitted/i.test(
    text,
  );
}

/** Android 无线 ADB 配对与直连面板：支持 Android 11+ 扫码自动配对、6 位配对码与 IP:端口 / mDNS 一键直连。 */
export function AndroidWirelessPanel({
  customPort,
  devices,
  disabled = false,
  onEnvUpdated,
  onRefreshDevices,
  onStartMirror,
  onClose,
}: AndroidWirelessPanelProps) {
  const { t } = useTranslation();
  const showMacLocalNetworkEntry = desktop && isMacPlatform();
  const [mode, setMode] = useState<WirelessMode>("qr");

  // 扫码配对状态
  const [qrLoading, setQrLoading] = useState(false);
  const [qrSession, setQrSession] = useState<WirelessQrSession | null>(null);
  const [qrProgress, setQrProgress] = useState<WirelessQrProgress | null>(null);
  const [qrError, setQrError] = useState<string | null>(null);
  const [remainingSecs, setRemainingSecs] = useState<number>(0);
  const activeSessionIdRef = useRef<string | null>(null);
  // 保持回调最新引用，避免父组件重渲染（如编辑端口草稿或搜索词）误触发二维码重建
  const onRefreshDevicesRef = useRef(onRefreshDevices);
  onRefreshDevicesRef.current = onRefreshDevices;

  // 配对码模式状态
  const [pairEndpoint, setPairEndpoint] = useState(() => {
    const last = readLastWirelessHost();
    return last ? `${last}:` : "";
  });
  const [pairCode, setPairCode] = useState("");
  const [pairConnectEndpoint, setPairConnectEndpoint] = useState("");
  const [pairingBusy, setPairingBusy] = useState(false);

  // 直连 IP:端口 与局域网 mDNS 发现状态
  const [connectEndpoint, setConnectEndpoint] = useState(() => {
    const last = readLastWirelessHost();
    return last ? `${last}:` : "";
  });
  const [connectingBusy, setConnectingBusy] = useState(false);
  const [scanningLan, setScanningLan] = useState(false);
  const [lanDevices, setLanDevices] = useState<WirelessMdnsDevice[]>([]);

  // 统一表单提示与错误反馈
  const [restartingAdb, setRestartingAdb] = useState(false);
  const [actionNotice, setActionNotice] = useState<{
    text: string;
    error: boolean;
  } | null>(null);

  const stopQrSafely = useCallback(() => {
    activeSessionIdRef.current = null;
    void api.stopAndroidWirelessQr().catch(() => {});
  }, []);

  const startQrSession = useCallback(async () => {
    setQrLoading(true);
    setQrError(null);
    setQrProgress(null);
    try {
      const session = await api.startAndroidWirelessQr((evt) => {
        if (
          activeSessionIdRef.current &&
          evt.sessionId !== activeSessionIdRef.current
        ) {
          return;
        }
        setQrProgress(evt);
        if (evt.stage === "connected") {
          void onRefreshDevicesRef.current();
        }
      }, customPort);
      activeSessionIdRef.current = session.sessionId;
      setQrSession(session);
      setRemainingSecs(session.expiresInSecs || 180);
    } catch (err) {
      setQrError(String(err));
    } finally {
      setQrLoading(false);
    }
  }, [customPort]);

  // 二维码有效倒计时（进入配对成功/终态后自动停止）
  const qrTerminal =
    qrProgress?.stage === "connected" ||
    qrProgress?.stage === "paired_manual_connect" ||
    qrProgress?.stage === "expired" ||
    qrProgress?.stage === "error" ||
    qrProgress?.stage === "cancelled";

  useEffect(() => {
    if (mode !== "qr" || !qrSession || qrTerminal || remainingSecs <= 0) {
      return undefined;
    }
    const timer = window.setInterval(() => {
      setRemainingSecs((prev) => (prev > 0 ? prev - 1 : 0));
    }, 1000);
    return () => window.clearInterval(timer);
  }, [mode, qrSession, qrTerminal, remainingSecs]);

  const scanLanServices = useCallback(async () => {
    setScanningLan(true);
    try {
      const found = await api.discoverAndroidWirelessServices(customPort);
      setLanDevices(found);
    } catch {
      setLanDevices([]);
    } finally {
      setScanningLan(false);
    }
  }, [customPort]);

  useEffect(() => {
    if (mode === "qr") {
      void startQrSession();
      return () => {
        stopQrSafely();
      };
    }
    stopQrSafely();
    if (mode === "connect") {
      void scanLanServices();
    }
    return undefined;
  }, [mode, startQrSession, stopQrSafely, scanLanServices]);

  useEffect(() => {
    return () => {
      stopQrSafely();
    };
  }, [stopQrSafely]);

  const jumpToConnectWithHost = (hostOrEndpoint: string) => {
    const trimmed = hostOrEndpoint.trim();
    if (trimmed) {
      writeLastWirelessHost(trimmed);
      setConnectEndpoint(trimmed.includes(":") ? trimmed : `${trimmed}:`);
    }
    setActionNotice(null);
    setMode("connect");
  };

  const handlePairWithCode = async () => {
    if (pairingBusy || disabled) return;
    setPairingBusy(true);
    setActionNotice(null);
    try {
      const res = await api.pairAndroidWireless(pairEndpoint, pairCode, {
        connectEndpoint: pairConnectEndpoint.trim() || null,
        customPort,
      });
      writeLastWirelessHost(pairEndpoint);
      onEnvUpdated(res.env);
      setPairCode("");
      setActionNotice({ text: res.message, error: false });
      if (!res.connected) {
        const host = readLastWirelessHost();
        if (host) setConnectEndpoint(`${host}:`);
      }
    } catch (err) {
      setActionNotice({ text: String(err), error: true });
    } finally {
      setPairingBusy(false);
    }
  };

  const handleConnectEndpoint = async (targetEndpoint?: string) => {
    const raw = (targetEndpoint ?? connectEndpoint).trim();
    if (!raw || connectingBusy || disabled) return;
    setConnectingBusy(true);
    setActionNotice(null);
    try {
      const res = await api.connectAndroidWireless(raw, customPort);
      writeLastWirelessHost(res.endpoint);
      setConnectEndpoint(res.endpoint);
      onEnvUpdated(res.env);
      setActionNotice({ text: res.message, error: false });
    } catch (err) {
      setActionNotice({ text: String(err), error: true });
    } finally {
      setConnectingBusy(false);
    }
  };

  const handleOpenLocalNetworkSettings = async () => {
    try {
      await api.openLocalNetworkSettings();
    } catch (err) {
      setActionNotice({ text: String(err), error: true });
    }
  };

  const handleRestartAdb = async () => {
    if (restartingAdb || disabled) return;
    setRestartingAdb(true);
    setActionNotice(null);
    setQrError(null);
    try {
      const updated = await api.restartAndroidAdbServer(customPort);
      onEnvUpdated(updated);
      setActionNotice({
        text: t("androidWirelessRestartedNotice"),
        error: false,
      });
      if (mode === "qr") {
        await startQrSession();
      } else if (mode === "connect") {
        await scanLanServices();
      }
    } catch (err) {
      setActionNotice({ text: String(err), error: true });
    } finally {
      setRestartingAdb(false);
    }
  };

  const connectedSerials = devices.filter((d) => d.ready).map((d) => d.serial);

  const availableLanDevices = lanDevices.filter(
    (d) => !connectedSerials.includes(d.endpoint),
  );

  // 扫码连接成功后匹配刚上线的无线设备，便于一键立即内嵌投屏
  const qrConnectedDevice =
    qrProgress?.stage === "connected"
      ? (devices.find(
          (d) =>
            d.ready &&
            ((qrProgress.deviceSerial &&
              d.serial === qrProgress.deviceSerial) ||
              (qrProgress.endpoint && d.serial === qrProgress.endpoint)),
        ) ?? devices.find((d) => d.ready && d.isWireless))
      : undefined;

  return (
    <section
      className="dock-wireless-panel"
      aria-label={t("androidWirelessTitle")}
    >
      <div className="dock-wireless-head">
        <div className="dock-wireless-title">
          <Wifi size={13} aria-hidden="true" />
          <strong>{t("androidWirelessTitle")}</strong>
          <div className="segmented dock-wireless-modes" role="tablist">
            <button
              type="button"
              role="tab"
              aria-selected={mode === "qr"}
              className={mode === "qr" ? "active" : ""}
              disabled={disabled}
              onClick={() => {
                setActionNotice(null);
                setMode("qr");
              }}
            >
              <QrCode size={11} aria-hidden="true" />
              {t("androidWirelessTabQr")}
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={mode === "code"}
              className={mode === "code" ? "active" : ""}
              disabled={disabled}
              onClick={() => {
                setActionNotice(null);
                setMode("code");
              }}
            >
              <KeyRound size={11} aria-hidden="true" />
              {t("androidWirelessTabCode")}
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={mode === "connect"}
              className={mode === "connect" ? "active" : ""}
              disabled={disabled}
              onClick={() => {
                setActionNotice(null);
                setMode("connect");
              }}
            >
              <Link2 size={11} aria-hidden="true" />
              {t("androidWirelessTabConnect")}
            </button>
          </div>
        </div>
        <div className="dock-wireless-head-actions">
          {showMacLocalNetworkEntry && (
            <Button
              size="sm"
              variant="ghost"
              disabled={disabled}
              title={t("androidWirelessLocalNetworkHint")}
              onClick={() => void handleOpenLocalNetworkSettings()}
            >
              <Shield size={11} aria-hidden="true" />
              {t("androidWirelessLocalNetworkBtn")}
            </Button>
          )}
          <Button
            size="sm"
            variant="ghost"
            disabled={restartingAdb || disabled}
            title={t("androidWirelessRestartAdbHint")}
            onClick={() => void handleRestartAdb()}
          >
            <RotateCcw size={11} aria-hidden="true" />
            {restartingAdb
              ? t("androidWirelessRestartingAdb")
              : t("androidWirelessRestartAdb")}
          </Button>
          <Button
            size="icon"
            variant="ghost"
            aria-label={t("dismiss")}
            onClick={() => {
              stopQrSafely();
              onClose();
            }}
          >
            <X size={13} />
          </Button>
        </div>
      </div>

      {mode === "qr" && (
        <div className="dock-wireless-qr-grid">
          <div className="dock-wireless-qr-box">
            {qrLoading ? (
              <div className="dock-wireless-qr-placeholder">
                <div className="spinner" />
              </div>
            ) : qrSession ? (
              <QRCodeSVG
                role="img"
                aria-label={t("androidWirelessQrAlt")}
                value={qrSession.qrPayload}
                size={144}
                marginSize={3}
                bgColor="#ffffff"
                fgColor="#000000"
              />
            ) : (
              <div className="dock-wireless-qr-placeholder">
                <QrCode size={28} aria-hidden="true" />
              </div>
            )}
            <div className="dock-wireless-qr-actions">
              <Button
                size="sm"
                variant="ghost"
                disabled={qrLoading || disabled}
                onClick={() => void startQrSession()}
              >
                <RefreshCw size={11} aria-hidden="true" />
                {t("androidWirelessRefreshQr")}
              </Button>
              {qrSession && !qrTerminal && remainingSecs > 0 && (
                <span className="dock-wireless-countdown">
                  {t("androidWirelessQrCountdown", { seconds: remainingSecs })}
                </span>
              )}
            </div>
          </div>
          <div className="dock-wireless-qr-guide">
            <ol className="dock-wireless-steps">
              <li>{t("androidWirelessStep1")}</li>
              <li>{t("androidWirelessStep2")}</li>
              <li>{t("androidWirelessStep3")}</li>
            </ol>
            <p className="dock-wireless-footnote">
              {t("androidWirelessAndroid11Note")}
            </p>
            {qrError ? (
              <div
                className="inline-note warning dock-wireless-inline-alert"
                role="alert"
              >
                <span>{qrError}</span>
                {showMacLocalNetworkEntry &&
                  isLocalNetworkErrorText(qrError) && (
                    <Button
                      size="sm"
                      onClick={() => void handleOpenLocalNetworkSettings()}
                    >
                      <Shield size={11} aria-hidden="true" />
                      {t("androidWirelessLocalNetworkOpenBtn")}
                    </Button>
                  )}
              </div>
            ) : (
              <div
                className={`dock-wireless-status is-${qrProgress?.stage ?? "waiting"}`}
                role="status"
              >
                {qrProgress?.stage === "connected" ? (
                  <CheckCircle2 size={13} aria-hidden="true" />
                ) : qrProgress?.stage === "pairing" ||
                  qrProgress?.stage === "connecting" ? (
                  <div className="spinner" />
                ) : (
                  <span className="dock-wireless-pulse" aria-hidden="true" />
                )}
                <span>
                  {qrProgress?.detail || t("androidWirelessWaitingScan")}
                </span>
                {qrConnectedDevice && onStartMirror && (
                  <Button
                    size="sm"
                    variant="primary"
                    disabled={disabled}
                    onClick={() => onStartMirror(qrConnectedDevice)}
                  >
                    {t("androidWirelessStartMirrorNow")}
                  </Button>
                )}
                {qrProgress?.stage === "error" &&
                  showMacLocalNetworkEntry &&
                  isLocalNetworkErrorText(qrProgress.detail) && (
                    <Button
                      size="sm"
                      onClick={() => void handleOpenLocalNetworkSettings()}
                    >
                      <Shield size={11} aria-hidden="true" />
                      {t("androidWirelessLocalNetworkOpenBtn")}
                    </Button>
                  )}
                {qrProgress?.stage === "paired_manual_connect" && (
                  <Button
                    size="sm"
                    onClick={() =>
                      jumpToConnectWithHost(qrProgress.endpoint ?? "")
                    }
                  >
                    {t("androidWirelessGoConnect")}
                  </Button>
                )}
              </div>
            )}
          </div>
        </div>
      )}

      {mode === "code" && (
        <div className="dock-wireless-form">
          <p className="dock-wireless-footnote">
            {t("androidWirelessCodeHint")}
          </p>
          <div className="dock-wireless-form-row">
            <label className="dock-wireless-field">
              <span>{t("androidWirelessPairEndpointLabel")}</span>
              <input
                type="text"
                placeholder="192.168.1.25:37841"
                value={pairEndpoint}
                disabled={pairingBusy || disabled}
                onChange={(e) => setPairEndpoint(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    void handlePairWithCode();
                  }
                }}
              />
            </label>
            <label className="dock-wireless-field is-short">
              <span>{t("androidWirelessPairCodeLabel")}</span>
              <input
                type="text"
                inputMode="numeric"
                placeholder="482916"
                value={pairCode}
                disabled={pairingBusy || disabled}
                onChange={(e) => setPairCode(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    void handlePairWithCode();
                  }
                }}
              />
            </label>
          </div>
          <div className="dock-wireless-form-row">
            <label className="dock-wireless-field">
              <span>{t("androidWirelessOptionalConnectLabel")}</span>
              <input
                type="text"
                placeholder={t("androidWirelessOptionalConnectPlaceholder")}
                value={pairConnectEndpoint}
                disabled={pairingBusy || disabled}
                onChange={(e) => setPairConnectEndpoint(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    void handlePairWithCode();
                  }
                }}
              />
            </label>
            <div className="dock-wireless-submit">
              <Button
                size="sm"
                variant="primary"
                disabled={
                  pairingBusy ||
                  disabled ||
                  !pairEndpoint.trim() ||
                  !pairCode.trim()
                }
                onClick={() => void handlePairWithCode()}
              >
                {pairingBusy
                  ? t("androidWirelessPairing")
                  : t("androidWirelessPairAction")}
              </Button>
            </div>
          </div>
        </div>
      )}

      {mode === "connect" && (
        <div className="dock-wireless-form">
          <p className="dock-wireless-footnote">
            {t("androidWirelessConnectHint")}
          </p>
          <div className="dock-wireless-form-row">
            <label className="dock-wireless-field">
              <span>{t("androidWirelessConnectEndpointLabel")}</span>
              <input
                type="text"
                placeholder="192.168.1.25:41235"
                value={connectEndpoint}
                disabled={connectingBusy || disabled}
                onChange={(e) => setConnectEndpoint(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    void handleConnectEndpoint();
                  }
                }}
              />
            </label>
            <div className="dock-wireless-submit">
              <Button
                size="sm"
                variant="primary"
                disabled={connectingBusy || disabled || !connectEndpoint.trim()}
                onClick={() => void handleConnectEndpoint()}
              >
                <Link2 size={12} aria-hidden="true" />
                {connectingBusy
                  ? t("androidWirelessConnecting")
                  : t("androidWirelessConnectAction")}
              </Button>
            </div>
          </div>
          <div className="dock-wireless-lan-section">
            <div className="dock-wireless-lan-head">
              <span>
                <Radio size={11} aria-hidden="true" />
                {t("androidWirelessLanTitle")}
              </span>
              <Button
                size="sm"
                variant="ghost"
                disabled={scanningLan || disabled}
                onClick={() => void scanLanServices()}
              >
                <RefreshCw size={11} aria-hidden="true" />
                {scanningLan
                  ? t("androidWirelessLanScanning")
                  : t("androidWirelessLanScan")}
              </Button>
            </div>
            {availableLanDevices.length > 0 ? (
              <div className="dock-wireless-lan-list">
                {availableLanDevices.map((dev) => (
                  <div key={dev.endpoint} className="dock-wireless-lan-item">
                    <span className="dock-wireless-lan-info">
                      <strong>{dev.endpoint}</strong>
                      <small>{dev.serviceName}</small>
                    </span>
                    <Button
                      size="sm"
                      disabled={connectingBusy || disabled}
                      onClick={() => void handleConnectEndpoint(dev.endpoint)}
                    >
                      {t("androidWirelessConnectAction")}
                    </Button>
                  </div>
                ))}
              </div>
            ) : (
              <small className="dock-wireless-lan-empty">
                {scanningLan
                  ? t("androidWirelessLanScanning")
                  : t("androidWirelessLanEmpty")}
              </small>
            )}
          </div>
        </div>
      )}

      {actionNotice && (
        <div
          className={`inline-note${actionNotice.error ? " warning dock-wireless-inline-alert" : ""}`}
          role={actionNotice.error ? "alert" : "status"}
        >
          <span>{actionNotice.text}</span>
          {actionNotice.error &&
            showMacLocalNetworkEntry &&
            isLocalNetworkErrorText(actionNotice.text) && (
              <Button
                size="sm"
                onClick={() => void handleOpenLocalNetworkSettings()}
              >
                <Shield size={11} aria-hidden="true" />
                {t("androidWirelessLocalNetworkOpenBtn")}
              </Button>
            )}
        </div>
      )}

      <p className="dock-wireless-brand-tip">
        {t("androidWirelessBrandTouchHint")}
      </p>
    </section>
  );
}
