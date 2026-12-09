import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { QRCodeSVG } from "qrcode.react";
import {
  Check,
  Copy,
  Download,
  FolderOpen,
  KeyRound,
  Play,
  Radar,
  RefreshCw,
  Shield,
  Smartphone,
  Square,
  Terminal,
  Usb,
  Wifi,
  X,
} from "lucide-react";
import { useTranslation } from "react-i18next";
import { Button } from "../../components/ui/button";
import { commands } from "../../lib/commands/dispatcher";
import { useCommand, useModalCommands } from "../../lib/commands/react";
import { api, desktop } from "../../lib/ipc/client";
import type {
  AndroidCaptureDeviceStatus,
  AndroidDeviceInfo,
  CaptureMode,
  CaptureSnapshot,
  IosCaptureEnvironment,
  MobileCaptureGuides,
} from "../../lib/ipc/types";

type CaptureTab = "android" | "ios" | "certs";

const EMPTY_SNAPSHOT: CaptureSnapshot = {
  running: false,
  host: "0.0.0.0",
  port: 8889,
  lanAddresses: [],
  sessionId: null,
  rules: {
    mode: "passthrough",
    includeHosts: [],
    excludeHosts: [
      "*.apple.com",
      "*.icloud.com",
      "*.googleapis.com",
      "*.gstatic.com",
      "dns.google",
      "cloudflare-dns.com",
      "doh.pub",
      "dns.alidns.com",
    ],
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
  ca: null,
};

function parseHostLines(text: string): string[] {
  return text
    .split(/[\r\n,]+/)
    .map((line) => line.trim())
    .filter(Boolean);
}

export function CapturePanel({
  adbPort,
  onSessionReady,
  onChange,
  onNotice,
  onError,
}: {
  adbPort?: number | null;
  onSessionReady?: (sessionId: string) => void;
  onChange: () => Promise<void>;
  onNotice: (text: string) => void;
  onError: (error: string) => void;
}) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const [tab, setTab] = useState<CaptureTab>("android");
  const [snapshot, setSnapshot] = useState<CaptureSnapshot>(EMPTY_SNAPSHOT);
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState<{
    text: string;
    detail?: string | null;
    error?: boolean;
  } | null>(null);

  // 启动与规则表单状态
  const [bindHost, setBindHost] = useState<"0.0.0.0" | "127.0.0.1">("0.0.0.0");
  const [portInput, setPortInput] = useState("8889");
  const [selectedLanHost, setSelectedLanHost] = useState("");
  const [mode, setMode] = useState<CaptureMode>("passthrough");
  const [includeHostsText, setIncludeHostsText] = useState("");
  const [excludeHostsText, setExcludeHostsText] = useState(
    "*.apple.com\n*.icloud.com\n*.googleapis.com\n*.gstatic.com\ndns.google\ncloudflare-dns.com\ndoh.pub\ndns.alidns.com",
  );
  const [recordPassthrough, setRecordPassthrough] = useState(true);
  const [insecureUpstream, setInsecureUpstream] = useState(false);

  // Android / iOS 设备与指南数据
  const [androidDevices, setAndroidDevices] = useState<AndroidDeviceInfo[]>([]);
  const [selectedSerial, setSelectedSerial] = useState("");
  const [androidStatus, setAndroidStatus] =
    useState<AndroidCaptureDeviceStatus | null>(null);
  const [androidLoading, setAndroidLoading] = useState(false);
  const [iosEnv, setIosEnv] = useState<IosCaptureEnvironment | null>(null);
  const [guides, setGuides] = useState<MobileCaptureGuides | null>(null);
  const [copiedKey, setCopiedKey] = useState("");
  const [previewScript, setPreviewScript] = useState<{
    title: string;
    content: string;
  } | null>(null);

  const triggerRef = useRef<HTMLButtonElement>(null);

  const effectiveLanHost = useMemo(() => {
    if (selectedLanHost && snapshot.lanAddresses.includes(selectedLanHost)) {
      return selectedLanHost;
    }
    return snapshot.lanAddresses[0] ?? "127.0.0.1";
  }, [selectedLanHost, snapshot.lanAddresses]);

  const syncFromSnapshot = useCallback(
    (next: CaptureSnapshot, syncForms: boolean) => {
      setSnapshot(next);
      if (syncForms) {
        setBindHost(next.host === "127.0.0.1" ? "127.0.0.1" : "0.0.0.0");
        setPortInput(String(next.port || 8889));
        setMode(next.rules.mode);
        setIncludeHostsText(next.rules.includeHosts.join("\n"));
        setExcludeHostsText(next.rules.excludeHosts.join("\n"));
        setRecordPassthrough(next.rules.recordPassthrough);
        setInsecureUpstream(next.rules.insecureUpstream);
      }
    },
    [],
  );

  const refreshSnapshot = useCallback(
    async (syncForms = false) => {
      if (!desktop) return;
      try {
        const next = await api.captureSnapshot();
        syncFromSnapshot(next, syncForms);
      } catch (err) {
        onError(String(err));
      }
    },
    [onError, syncFromSnapshot],
  );

  const refreshGuides = useCallback(
    async (hostOverride?: string) => {
      if (!desktop) return;
      try {
        const nextGuides = await api.captureMobileGuides(
          hostOverride ?? effectiveLanHost,
        );
        setGuides(nextGuides);
      } catch {
        // CA 未就绪时忽略
      }
    },
    [effectiveLanHost],
  );

  const inspectSelectedAndroid = useCallback(
    async (serial: string) => {
      if (!desktop || !serial) {
        setAndroidStatus(null);
        return;
      }
      try {
        const status = await api.inspectAndroidCapture(serial, adbPort);
        setAndroidStatus(status);
      } catch {
        setAndroidStatus(null);
      }
    },
    [adbPort],
  );

  const refreshAndroidDevices = useCallback(async () => {
    if (!desktop) return;
    setAndroidLoading(true);
    try {
      const env = await api.listAndroidDevices(adbPort);
      const online = env.devices.filter((d) => d.ready);
      setAndroidDevices(online);
      const targetSerial =
        online.find((d) => d.serial === selectedSerial)?.serial ??
        online[0]?.serial ??
        "";
      setSelectedSerial(targetSerial);
      if (targetSerial) {
        await inspectSelectedAndroid(targetSerial);
      } else {
        setAndroidStatus(null);
      }
    } catch {
      setAndroidDevices([]);
      setAndroidStatus(null);
    } finally {
      setAndroidLoading(false);
    }
  }, [adbPort, inspectSelectedAndroid, selectedSerial]);

  const refreshIosEnv = useCallback(async () => {
    if (!desktop) return;
    try {
      const env = await api.inspectIosCapture();
      setIosEnv(env);
    } catch {
      setIosEnv(null);
    }
  }, []);

  // 初始加载一次状态（让顶栏按钮反映运行状态）
  useEffect(() => {
    if (!desktop) return;
    void refreshSnapshot(true);
  }, [refreshSnapshot]);

  // 弹窗打开时刷新快照、设备、指南，并定时刷新实时抓包统计
  useEffect(() => {
    if (!open || !desktop) return;
    setFeedback(null);
    void refreshSnapshot(true);
    void refreshAndroidDevices();
    void refreshIosEnv();
    const timer = window.setInterval(() => {
      void refreshSnapshot(false);
    }, 2000);
    return () => clearInterval(timer);
  }, [open, refreshSnapshot, refreshAndroidDevices, refreshIosEnv]);

  useEffect(() => {
    if (!open || !desktop) return;
    void refreshGuides(effectiveLanHost);
  }, [
    open,
    effectiveLanHost,
    snapshot.port,
    snapshot.ca?.sha256Fingerprint,
    refreshGuides,
  ]);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        setOpen(false);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("keydown", onKeyDown);
      triggerRef.current?.focus();
    };
  }, [open]);

  useCommand("capture.open", () => setOpen(true), desktop);
  useModalCommands(open);

  const validPort =
    /^\d+$/.test(portInput) &&
    Number(portInput) >= 1 &&
    Number(portInput) <= 65535;

  async function runAction(fn: () => Promise<void>) {
    if (busy) return;
    setBusy(true);
    setFeedback(null);
    try {
      await fn();
    } catch (err) {
      const msg = String(err);
      setFeedback({ text: msg, error: true });
      onError(msg);
    } finally {
      setBusy(false);
    }
  }

  async function handleStart() {
    if (!validPort) return;
    await runAction(async () => {
      const next = await api.startCaptureProxy({
        host: bindHost,
        port: Number(portInput),
        mode,
        includeHosts: parseHostLines(includeHostsText),
        excludeHosts: parseHostLines(excludeHostsText),
        recordPassthrough,
        insecureUpstream,
      });
      syncFromSnapshot(next, true);
      await onChange();
      if (next.sessionId && onSessionReady) {
        onSessionReady(next.sessionId);
      }
      await refreshGuides();
      if (selectedSerial) {
        await inspectSelectedAndroid(selectedSerial);
      }
    });
  }

  async function handleStop() {
    await runAction(async () => {
      const next = await api.stopCaptureProxy();
      syncFromSnapshot(next, false);
      await onChange();
    });
  }

  async function handleModeSwitch(nextMode: CaptureMode) {
    setMode(nextMode);
    if (!desktop) return;
    try {
      const next = await api.updateCaptureRules({
        mode: nextMode,
        includeHosts: parseHostLines(includeHostsText),
        excludeHosts: parseHostLines(excludeHostsText),
        recordPassthrough,
        insecureUpstream,
      });
      syncFromSnapshot(next, false);
    } catch (err) {
      onError(String(err));
    }
  }

  async function handleSaveRules() {
    await runAction(async () => {
      const next = await api.updateCaptureRules({
        mode,
        includeHosts: parseHostLines(includeHostsText),
        excludeHosts: parseHostLines(excludeHostsText),
        recordPassthrough,
        insecureUpstream,
      });
      syncFromSnapshot(next, true);
      setFeedback({ text: t("captureRulesSaved") });
      onNotice(t("captureRulesSaved"));
    });
  }

  async function copyText(key: string, value: string) {
    try {
      await api.writeClipboard(value);
      setCopiedKey(key);
      onNotice(t("captureCopiedNotice"));
      window.setTimeout(() => {
        setCopiedKey((prev) => (prev === key ? "" : prev));
      }, 1800);
    } catch (err) {
      onError(String(err));
    }
  }

  async function handleExportCa(
    format: "cer" | "pem" | "mobileconfig" | "android",
  ) {
    await runAction(async () => {
      const saved = await api.exportCaptureCa(format);
      if (saved) {
        const msg = t("captureExportedTo", { path: saved });
        setFeedback({ text: msg });
        onNotice(msg);
      }
    });
  }

  async function handleRegenerateCa() {
    await runAction(async () => {
      const next = await api.regenerateCaptureCa();
      syncFromSnapshot(next, false);
      await refreshGuides();
      setFeedback({ text: t("captureCaRegenerated") });
      onNotice(t("captureCaRegenerated"));
    });
  }

  return (
    <>
      <Button
        ref={triggerRef}
        disabled={!desktop}
        aria-label={t("captureBtn")}
        className={`connection-trigger capture-trigger ${snapshot.running ? "is-listening" : ""}`}
        onClick={() => commands.dispatch("capture.open")}
      >
        <span
          className={`live-dot ${snapshot.running ? "is-online" : ""}`}
          aria-hidden="true"
        />
        <Radar size={14} aria-hidden="true" />
        <span>{t("captureBtn")}</span>
        {snapshot.running ? (
          <span className="connection-port-pill">
            :{snapshot.port} · {snapshot.rules.mode === "mitm" ? "MITM" : "SNI"}
          </span>
        ) : null}
      </Button>

      {open &&
        createPortal(
          <div
            className="dialog-backdrop"
            onMouseDown={(event) => {
              if (event.target === event.currentTarget) setOpen(false);
            }}
          >
            <section
              className="connection-dialog capture-dialog"
              role="dialog"
              aria-modal="true"
              aria-label={t("captureTitle")}
            >
              <header className="capture-header">
                <div>
                  <h2>{t("captureTitle")}</h2>
                  <p className="muted capture-subtitle">
                    {t("captureSubtitle")}
                  </p>
                </div>
                <Button
                  variant="ghost"
                  size="icon"
                  aria-label={t("close")}
                  onClick={() => setOpen(false)}
                >
                  <X size={16} />
                </Button>
              </header>

              {/* 顶部抓包服务控制条 */}
              <div className="capture-control-bar">
                <div className="capture-control-row">
                  <label className="capture-field">
                    <span>{t("captureBindAddress")}</span>
                    <select
                      disabled={snapshot.running || busy}
                      value={bindHost}
                      onChange={(e) =>
                        setBindHost(
                          e.target.value === "127.0.0.1"
                            ? "127.0.0.1"
                            : "0.0.0.0",
                        )
                      }
                    >
                      <option value="0.0.0.0">{t("lan")} (0.0.0.0)</option>
                      <option value="127.0.0.1">
                        {t("loopback")} (127.0.0.1)
                      </option>
                    </select>
                  </label>

                  <label className="capture-field capture-port-field">
                    <span>{t("capturePort")}</span>
                    <input
                      type="text"
                      inputMode="numeric"
                      disabled={snapshot.running || busy}
                      value={portInput}
                      onChange={(e) => setPortInput(e.target.value)}
                    />
                  </label>

                  <label className="capture-field">
                    <span>{t("captureLanHost")}</span>
                    <select
                      value={effectiveLanHost}
                      onChange={(e) => setSelectedLanHost(e.target.value)}
                    >
                      {snapshot.lanAddresses.length ? (
                        snapshot.lanAddresses.map((ip) => (
                          <option key={ip} value={ip}>
                            {ip}:{snapshot.port}
                          </option>
                        ))
                      ) : (
                        <option value="127.0.0.1">
                          127.0.0.1:{snapshot.port}
                        </option>
                      )}
                    </select>
                  </label>

                  <div className="capture-start-wrap">
                    {snapshot.running ? (
                      <Button
                        variant="default"
                        disabled={busy}
                        onClick={() => void handleStop()}
                      >
                        <Square size={13} />
                        {t("captureStop")}
                      </Button>
                    ) : (
                      <Button
                        variant="primary"
                        disabled={busy || !validPort}
                        onClick={() => void handleStart()}
                      >
                        <Play size={13} />
                        {t("captureStart")}
                      </Button>
                    )}
                  </div>
                </div>

                {/* HTTPS 模式热切换（免证书透传 vs MITM 解密） */}
                <div className="capture-mode-bar">
                  <div className="capture-mode-segment" role="radiogroup">
                    <button
                      type="button"
                      className={`capture-mode-pill ${mode === "passthrough" ? "is-active" : ""}`}
                      onClick={() => void handleModeSwitch("passthrough")}
                    >
                      <Shield size={13} />
                      <span>{t("captureModePassthrough")}</span>
                    </button>
                    <button
                      type="button"
                      className={`capture-mode-pill ${mode === "mitm" ? "is-active" : ""}`}
                      onClick={() => void handleModeSwitch("mitm")}
                    >
                      <KeyRound size={13} />
                      <span>{t("captureModeMitm")}</span>
                    </button>
                  </div>
                  <p className="muted capture-mode-hint">
                    {mode === "passthrough"
                      ? t("captureModePassthroughDesc")
                      : t("captureModeMitmDesc")}
                  </p>
                </div>

                {/* 实时统计条 */}
                <div className="capture-stats-strip">
                  <div className="capture-stat">
                    <span>{t("captureStatRequests")}</span>
                    <strong>{snapshot.stats.totalRequests}</strong>
                  </div>
                  <div className="capture-stat">
                    <span>{t("captureStatMitm")}</span>
                    <strong>{snapshot.stats.mitmSessions}</strong>
                  </div>
                  <div className="capture-stat">
                    <span>{t("captureStatTunnels")}</span>
                    <strong>{snapshot.stats.passthroughTunnels}</strong>
                  </div>
                  <div className="capture-stat">
                    <span>{t("captureStatIngest")}</span>
                    <strong>{snapshot.stats.ingestedRequests}</strong>
                  </div>
                  <div className="capture-stat">
                    <span>{t("captureStatActive")}</span>
                    <strong>{snapshot.stats.activeConnections}</strong>
                  </div>
                </div>
              </div>

              {!snapshot.running && (
                <div className="capture-banner is-info">
                  {t("captureStartFirstHint")}
                </div>
              )}

              {feedback && (
                <div
                  className={`capture-banner ${feedback.error ? "is-error" : "is-success"}`}
                  role="alert"
                >
                  <div>
                    <strong>{feedback.text}</strong>
                    {feedback.detail ? (
                      <p className="capture-banner-detail">{feedback.detail}</p>
                    ) : null}
                  </div>
                  <button
                    type="button"
                    className="capture-banner-close"
                    onClick={() => setFeedback(null)}
                  >
                    <X size={13} />
                  </button>
                </div>
              )}

              {/* 页签切换：Android 多方案 / iOS 多方案 / 证书与规则 */}
              <div className="capture-tabs" role="tablist">
                <button
                  type="button"
                  role="tab"
                  aria-selected={tab === "android"}
                  className={`capture-tab ${tab === "android" ? "is-active" : ""}`}
                  onClick={() => setTab("android")}
                >
                  <Smartphone size={14} />
                  <span>{t("captureTabAndroid")}</span>
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={tab === "ios"}
                  className={`capture-tab ${tab === "ios" ? "is-active" : ""}`}
                  onClick={() => setTab("ios")}
                >
                  <Wifi size={14} />
                  <span>{t("captureTabIos")}</span>
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={tab === "certs"}
                  className={`capture-tab ${tab === "certs" ? "is-active" : ""}`}
                  onClick={() => setTab("certs")}
                >
                  <KeyRound size={14} />
                  <span>{t("captureTabCertRules")}</span>
                </button>
              </div>

              {/* ===================== Android 多方案 ===================== */}
              {tab === "android" && (
                <div className="capture-tab-body">
                  <div className="capture-device-bar">
                    <label className="capture-device-select">
                      <span>{t("captureAndroidDevice")}</span>
                      <select
                        value={selectedSerial}
                        onChange={(e) => {
                          const nextSerial = e.target.value;
                          setSelectedSerial(nextSerial);
                          void inspectSelectedAndroid(nextSerial);
                        }}
                      >
                        {androidDevices.length === 0 ? (
                          <option value="">
                            {t("captureAndroidNoDevice")}
                          </option>
                        ) : (
                          androidDevices.map((dev) => (
                            <option key={dev.serial} value={dev.serial}>
                              {dev.displayName} ({dev.serial})
                              {dev.isWireless ? " · Wi-Fi" : " · USB"}
                            </option>
                          ))
                        )}
                      </select>
                    </label>
                    <Button
                      variant="default"
                      size="sm"
                      disabled={androidLoading}
                      onClick={() => void refreshAndroidDevices()}
                    >
                      <RefreshCw size={13} />
                      {t("captureAndroidRefresh")}
                    </Button>
                  </div>

                  {androidStatus && (
                    <div className="capture-status-pills">
                      {androidStatus.androidRelease && (
                        <span className="capture-pill">
                          Android {androidStatus.androidRelease} (API{" "}
                          {androidStatus.apiLevel ?? "?"})
                        </span>
                      )}
                      <span
                        className={`capture-pill ${androidStatus.rooted ? "is-ok" : ""}`}
                      >
                        {androidStatus.rooted
                          ? t("captureAndroidRooted", {
                              method: androidStatus.rootMethod ?? "root",
                            })
                          : t("captureAndroidNotRooted")}
                      </span>
                      <span
                        className={`capture-pill ${androidStatus.systemCaInstalled ? "is-ok" : ""}`}
                      >
                        {androidStatus.systemCaInstalled
                          ? t("captureAndroidCaInstalled")
                          : t("captureAndroidCaMissing")}
                      </span>
                      {androidStatus.reverseActive && (
                        <span className="capture-pill is-ok">
                          {t("captureAndroidReverseOn")}
                        </span>
                      )}
                      {androidStatus.globalHttpProxy && (
                        <span className="capture-pill is-ok">
                          {t("captureAndroidProxyOn", {
                            proxy: androidStatus.globalHttpProxy,
                          })}
                        </span>
                      )}
                    </div>
                  )}

                  <div className="capture-schemes-grid">
                    {/* 方案 A1：USB 一键系统代理 */}
                    <div className="capture-scheme-card">
                      <div className="capture-scheme-head">
                        <h4>{t("captureSchemeA1Title")}</h4>
                        <span className="capture-badge">
                          {t("captureSchemeA1Badge")}
                        </span>
                      </div>
                      <p className="muted">{t("captureSchemeA1Desc")}</p>
                      <div className="capture-actions">
                        <Button
                          size="sm"
                          disabled={
                            busy || !selectedSerial || !snapshot.running
                          }
                          onClick={() =>
                            void runAction(async () => {
                              const res = await api.enableAndroidUsbProxy(
                                selectedSerial,
                                adbPort,
                              );
                              setFeedback({
                                text: res.message,
                                detail: res.detail,
                              });
                              await inspectSelectedAndroid(selectedSerial);
                            })
                          }
                        >
                          <Usb size={13} />
                          {t("captureEnableUsbProxy")}
                        </Button>
                        <Button
                          variant="default"
                          size="sm"
                          disabled={busy || !selectedSerial}
                          onClick={() =>
                            void runAction(async () => {
                              const res = await api.disableAndroidUsbProxy(
                                selectedSerial,
                                adbPort,
                              );
                              setFeedback({
                                text: res.message,
                                detail: res.detail,
                              });
                              await inspectSelectedAndroid(selectedSerial);
                            })
                          }
                        >
                          {t("captureDisableUsbProxy")}
                        </Button>
                      </div>
                    </div>

                    {/* 方案 A2：Android VPN 全流量转发（支持 Flutter） */}
                    <div className="capture-scheme-card">
                      <div className="capture-scheme-head">
                        <h4>{t("captureSchemeA2Title")}</h4>
                        <span className="capture-badge is-accent">
                          {t("captureSchemeA2Badge")}
                        </span>
                      </div>
                      <p className="muted">{t("captureSchemeA2Desc")}</p>
                      <div className="capture-qr-split">
                        <div className="capture-qr-actions">
                          <div className="capture-actions">
                            <Button
                              size="sm"
                              disabled={
                                busy || !selectedSerial || !snapshot.running
                              }
                              onClick={() =>
                                void runAction(async () => {
                                  const res = await api.toggleAndroidVpnTunnel(
                                    selectedSerial,
                                    true,
                                    adbPort,
                                  );
                                  setFeedback({
                                    text: res.message,
                                    detail: res.detail,
                                  });
                                  await inspectSelectedAndroid(selectedSerial);
                                })
                              }
                            >
                              <Usb size={13} />
                              {t("captureEnableVpnTunnel")}
                            </Button>
                            <Button
                              variant="default"
                              size="sm"
                              disabled={busy || !selectedSerial}
                              onClick={() =>
                                void runAction(async () => {
                                  const res = await api.toggleAndroidVpnTunnel(
                                    selectedSerial,
                                    false,
                                    adbPort,
                                  );
                                  setFeedback({ text: res.message });
                                  await inspectSelectedAndroid(selectedSerial);
                                })
                              }
                            >
                              {t("captureDisableVpnTunnel")}
                            </Button>
                          </div>
                          {guides && (
                            <div className="capture-actions">
                              <Button
                                variant="default"
                                size="sm"
                                onClick={() =>
                                  void copyText("socks5", guides.socks5Uri)
                                }
                              >
                                {copiedKey === "socks5" ? (
                                  <Check size={13} />
                                ) : (
                                  <Copy size={13} />
                                )}
                                {t("captureCopySocksUri")}
                              </Button>
                              <Button
                                variant="default"
                                size="sm"
                                onClick={() =>
                                  void copyText(
                                    "android-vpn",
                                    guides.androidVpnConfig,
                                  )
                                }
                              >
                                {copiedKey === "android-vpn" ? (
                                  <Check size={13} />
                                ) : (
                                  <Copy size={13} />
                                )}
                                {t("captureCopyVpnConfig")}
                              </Button>
                            </div>
                          )}
                          <code className="capture-endpoint-code">
                            SOCKS5 / HTTP: {effectiveLanHost}:{snapshot.port}
                          </code>
                        </div>
                        {guides && (
                          <div className="capture-mini-qr">
                            <QRCodeSVG
                              value={guides.socks5Uri}
                              size={92}
                              marginSize={2}
                              bgColor="#ffffff"
                              fgColor="#000000"
                            />
                            <small>{t("captureVpnQrLabel")}</small>
                          </div>
                        )}
                      </div>
                    </div>

                    {/* 方案 A3：Root 系统证书无损注入 */}
                    <div className="capture-scheme-card">
                      <div className="capture-scheme-head">
                        <h4>{t("captureSchemeA3Title")}</h4>
                        <span className="capture-badge">
                          {t("captureSchemeA3Badge")}
                        </span>
                      </div>
                      <p className="muted">{t("captureSchemeA3Desc")}</p>
                      <div className="capture-actions">
                        <Button
                          size="sm"
                          disabled={
                            busy || !selectedSerial || !androidStatus?.rooted
                          }
                          onClick={() =>
                            void runAction(async () => {
                              const res = await api.installAndroidRootCa(
                                selectedSerial,
                                adbPort,
                              );
                              setFeedback({
                                text: res.message,
                                detail: res.detail,
                              });
                              await inspectSelectedAndroid(selectedSerial);
                            })
                          }
                        >
                          <KeyRound size={13} />
                          {t("captureInstallRootCa")}
                        </Button>
                        <Button
                          variant="default"
                          size="sm"
                          disabled={
                            busy || !selectedSerial || !androidStatus?.rooted
                          }
                          onClick={() =>
                            void runAction(async () => {
                              const res = await api.uninstallAndroidRootCa(
                                selectedSerial,
                                adbPort,
                              );
                              setFeedback({ text: res.message });
                              await inspectSelectedAndroid(selectedSerial);
                            })
                          }
                        >
                          {t("captureUninstallRootCa")}
                        </Button>
                        <Button
                          variant="ghost"
                          size="sm"
                          onClick={() => void handleExportCa("android")}
                        >
                          <Download size={13} />
                          {snapshot.ca?.androidSystemFilename ?? "<hash>.0"}
                        </Button>
                      </div>
                    </div>

                    {/* 方案 A4：免证书 Frida / eBPF 明文回传 */}
                    <div className="capture-scheme-card">
                      <div className="capture-scheme-head">
                        <h4>{t("captureSchemeA4Title")}</h4>
                        <span className="capture-badge is-green">
                          {t("captureSchemeA4Badge")}
                        </span>
                      </div>
                      <p className="muted">{t("captureSchemeA4Desc")}</p>
                      {guides && (
                        <div className="capture-actions">
                          <Button
                            size="sm"
                            variant="default"
                            onClick={() => {
                              void copyText(
                                "android-frida",
                                guides.androidFridaScript,
                              );
                              setPreviewScript({
                                title: t("captureCopyFridaScript"),
                                content: guides.androidFridaScript,
                              });
                            }}
                          >
                            <Terminal size={13} />
                            {t("captureCopyFridaScript")}
                          </Button>
                          <Button
                            size="sm"
                            variant="default"
                            onClick={() => {
                              void copyText(
                                "android-ebpf",
                                guides.androidEbpfCommand,
                              );
                              setPreviewScript({
                                title: t("captureCopyEbpfCmd"),
                                content: guides.androidEbpfCommand,
                              });
                            }}
                          >
                            <Terminal size={13} />
                            {t("captureCopyEbpfCmd")}
                          </Button>
                        </div>
                      )}
                    </div>
                  </div>
                </div>
              )}

              {/* ===================== iOS 多方案 ===================== */}
              {tab === "ios" && (
                <div className="capture-tab-body">
                  <div className="capture-schemes-grid">
                    {/* 方案 I1：Xcode iOS 模拟器一键注入根 CA */}
                    <div className="capture-scheme-card">
                      <div className="capture-scheme-head">
                        <h4>{t("captureIosSimTitle")}</h4>
                        <span className="capture-badge is-accent">
                          {t("captureIosSimBadge")}
                        </span>
                      </div>
                      <p className="muted">{t("captureIosSimDesc")}</p>
                      {iosEnv && !iosEnv.isMacos ? (
                        <p className="muted">{t("captureIosSimNotMac")}</p>
                      ) : iosEnv && iosEnv.bootedSimulators.length > 0 ? (
                        <div className="capture-sim-list">
                          {iosEnv.bootedSimulators.map((sim) => (
                            <div key={sim.udid} className="capture-sim-row">
                              <div>
                                <strong>{sim.name}</strong>
                                <span className="muted"> · {sim.runtime}</span>
                              </div>
                              <Button
                                size="sm"
                                disabled={busy}
                                onClick={() =>
                                  void runAction(async () => {
                                    const res = await api.installIosSimulatorCa(
                                      sim.udid,
                                    );
                                    setFeedback({
                                      text: res.message,
                                      detail: res.detail,
                                    });
                                  })
                                }
                              >
                                <KeyRound size={13} />
                                {t("captureIosSimInject")}
                              </Button>
                            </div>
                          ))}
                        </div>
                      ) : (
                        <div className="capture-actions">
                          <span className="muted">
                            {t("captureIosSimNone")}
                          </span>
                          <Button
                            variant="default"
                            size="sm"
                            onClick={() => void refreshIosEnv()}
                          >
                            <RefreshCw size={13} />
                            {t("captureAndroidRefresh")}
                          </Button>
                        </div>
                      )}
                    </div>

                    {/* 方案 I2：Wi-Fi 代理 / PAC + 扫码装 .mobileconfig */}
                    <div className="capture-scheme-card">
                      <div className="capture-scheme-head">
                        <h4>{t("captureIosWifiTitle")}</h4>
                        <span className="capture-badge">
                          {t("captureIosWifiBadge")}
                        </span>
                      </div>
                      <p className="muted">{t("captureIosWifiDesc")}</p>
                      {guides && (
                        <div className="capture-qr-split">
                          <div className="capture-qr-actions">
                            <code className="capture-endpoint-code">
                              PAC: {guides.pacUrl}
                            </code>
                            <code className="capture-endpoint-code">
                              CA: {guides.iosMobileconfigUrl}
                            </code>
                            <div className="capture-actions">
                              <Button
                                size="sm"
                                variant="default"
                                onClick={() =>
                                  void copyText("ios-pac", guides.pacUrl)
                                }
                              >
                                <Copy size={13} />
                                {t("captureCopyPacUrl")}
                              </Button>
                              <Button
                                size="sm"
                                variant="default"
                                onClick={() =>
                                  void copyText("ios-portal", guides.portalUrl)
                                }
                              >
                                <Copy size={13} />
                                {t("captureCopyPortalUrl")}
                              </Button>
                              <Button
                                size="sm"
                                variant="ghost"
                                onClick={() =>
                                  void handleExportCa("mobileconfig")
                                }
                              >
                                <Download size={13} />
                                .mobileconfig
                              </Button>
                            </div>
                          </div>
                          <div className="capture-mini-qr">
                            <QRCodeSVG
                              value={guides.iosMobileconfigUrl}
                              size={92}
                              marginSize={2}
                              bgColor="#ffffff"
                              fgColor="#000000"
                            />
                            <small>{t("captureIosProfileQrLabel")}</small>
                          </div>
                        </div>
                      )}
                    </div>

                    {/* 方案 I3：iOS VPN 客户端（Shadowrocket / Surge / Stash / Clash） */}
                    <div className="capture-scheme-card">
                      <div className="capture-scheme-head">
                        <h4>{t("captureIosVpnTitle")}</h4>
                        <span className="capture-badge is-accent">
                          {t("captureIosVpnBadge")}
                        </span>
                      </div>
                      <p className="muted">{t("captureIosVpnDesc")}</p>
                      {guides && (
                        <div className="capture-qr-split">
                          <div className="capture-qr-actions">
                            <div className="capture-actions">
                              <Button
                                size="sm"
                                variant="default"
                                onClick={() =>
                                  void copyText(
                                    "ios-sr",
                                    guides.iosVpnConfigs.shadowrocketUri,
                                  )
                                }
                              >
                                <Copy size={13} />
                                {t("captureCopyShadowrocket")}
                              </Button>
                              <Button
                                size="sm"
                                variant="default"
                                onClick={() =>
                                  void copyText(
                                    "ios-surge",
                                    guides.iosVpnConfigs.surgeStashLine,
                                  )
                                }
                              >
                                <Copy size={13} />
                                {t("captureCopySurge")}
                              </Button>
                              <Button
                                size="sm"
                                variant="default"
                                onClick={() => {
                                  void copyText(
                                    "ios-clash",
                                    guides.iosVpnConfigs.clashYaml,
                                  );
                                  setPreviewScript({
                                    title: t("captureCopyClash"),
                                    content: guides.iosVpnConfigs.clashYaml,
                                  });
                                }}
                              >
                                <Copy size={13} />
                                {t("captureCopyClash")}
                              </Button>
                              <Button
                                size="sm"
                                variant="default"
                                onClick={() =>
                                  void copyText(
                                    "ios-qx",
                                    guides.iosVpnConfigs.quantumultXLine,
                                  )
                                }
                              >
                                <Copy size={13} />
                                {t("captureCopyQx")}
                              </Button>
                            </div>
                          </div>
                          <div className="capture-mini-qr">
                            <QRCodeSVG
                              value={guides.iosVpnConfigs.shadowrocketUri}
                              size={92}
                              marginSize={2}
                              bgColor="#ffffff"
                              fgColor="#000000"
                            />
                            <small>{t("captureIosShadowrocketQr")}</small>
                          </div>
                        </div>
                      )}
                    </div>

                    {/* 方案 I4：iOS 免证书方案（透传 / rvictl / Frida NSURLSession） */}
                    <div className="capture-scheme-card">
                      <div className="capture-scheme-head">
                        <h4>{t("captureIosNoCertTitle")}</h4>
                        <span className="capture-badge is-green">
                          {t("captureIosNoCertBadge")}
                        </span>
                      </div>
                      <p className="muted">{t("captureIosNoCertDesc")}</p>
                      {guides && (
                        <div className="capture-actions">
                          <Button
                            size="sm"
                            variant="default"
                            onClick={() => {
                              void copyText("ios-frida", guides.iosFridaScript);
                              setPreviewScript({
                                title: t("captureCopyIosFrida"),
                                content: guides.iosFridaScript,
                              });
                            }}
                          >
                            <Terminal size={13} />
                            {t("captureCopyIosFrida")}
                          </Button>
                          <Button
                            size="sm"
                            variant="default"
                            onClick={() => {
                              void copyText("ios-rvi", guides.iosRvictlCommand);
                              setPreviewScript({
                                title: t("captureCopyRvictl"),
                                content: guides.iosRvictlCommand,
                              });
                            }}
                          >
                            <Terminal size={13} />
                            {t("captureCopyRvictl")}
                          </Button>
                        </div>
                      )}
                    </div>
                  </div>
                </div>
              )}

              {/* ===================== 证书与解密规则 ===================== */}
              {tab === "certs" && (
                <div className="capture-tab-body">
                  {snapshot.ca && (
                    <div className="capture-scheme-card">
                      <div className="capture-scheme-head">
                        <h4>{t("captureCertCardTitle")}</h4>
                      </div>
                      <div className="capture-qr-split">
                        <div className="capture-ca-meta">
                          <div>
                            <span className="muted">CN: </span>
                            <strong>{snapshot.ca.commonName}</strong>
                          </div>
                          <div>
                            <span className="muted">
                              {t("captureCertAndroidHash")}:{" "}
                            </span>
                            <code>{snapshot.ca.androidSystemFilename}</code>
                          </div>
                          <div>
                            <span className="muted">
                              {t("captureCertValidity")}:{" "}
                            </span>
                            <span>
                              {snapshot.ca.notBefore.slice(0, 10)} ~{" "}
                              {snapshot.ca.notAfter.slice(0, 10)}
                            </span>
                          </div>
                          <div className="capture-fingerprint">
                            <span className="muted">
                              {t("captureCertFingerprint")}:{" "}
                            </span>
                            <code>{snapshot.ca.sha256Fingerprint}</code>
                          </div>
                        </div>
                        {guides && (
                          <div className="capture-mini-qr">
                            <QRCodeSVG
                              value={guides.portalUrl}
                              size={92}
                              marginSize={2}
                              bgColor="#ffffff"
                              fgColor="#000000"
                            />
                            <small>{guides.portalUrl}</small>
                          </div>
                        )}
                      </div>
                      <div className="capture-actions">
                        <Button
                          size="sm"
                          variant="default"
                          onClick={() => void handleExportCa("cer")}
                        >
                          <Download size={13} />
                          {t("captureExportCer")}
                        </Button>
                        <Button
                          size="sm"
                          variant="default"
                          onClick={() => void handleExportCa("mobileconfig")}
                        >
                          <Download size={13} />
                          {t("captureExportMobileconfig")}
                        </Button>
                        <Button
                          size="sm"
                          variant="default"
                          onClick={() => void handleExportCa("android")}
                        >
                          <Download size={13} />
                          {t("captureExportAndroidHash")}
                        </Button>
                        <Button
                          size="sm"
                          variant="default"
                          onClick={() => void handleExportCa("pem")}
                        >
                          <Download size={13} />
                          {t("captureExportPem")}
                        </Button>
                        <Button
                          size="sm"
                          variant="ghost"
                          onClick={() =>
                            void api.revealPathInFolder(snapshot.ca!.storageDir)
                          }
                        >
                          <FolderOpen size={13} />
                          {t("captureOpenCertDir")}
                        </Button>
                        <Button
                          size="sm"
                          variant="ghost"
                          disabled={busy}
                          onClick={() => void handleRegenerateCa()}
                        >
                          <RefreshCw size={13} />
                          {t("captureRegenerateCa")}
                        </Button>
                      </div>
                    </div>
                  )}

                  <div className="capture-scheme-card">
                    <div className="capture-scheme-head">
                      <h4>{t("captureRulesTitle")}</h4>
                    </div>
                    <div className="capture-rules-grid">
                      <label className="capture-field">
                        <span>{t("captureIncludeHosts")}</span>
                        <textarea
                          rows={4}
                          placeholder="api.example.com&#10;*.staging.example.com"
                          value={includeHostsText}
                          onChange={(e) => setIncludeHostsText(e.target.value)}
                        />
                      </label>
                      <label className="capture-field">
                        <span>{t("captureExcludeHosts")}</span>
                        <textarea
                          rows={4}
                          value={excludeHostsText}
                          onChange={(e) => setExcludeHostsText(e.target.value)}
                        />
                      </label>
                    </div>
                    <label className="checkbox-label">
                      <input
                        type="checkbox"
                        checked={recordPassthrough}
                        onChange={(e) => setRecordPassthrough(e.target.checked)}
                      />
                      <span>{t("captureRecordPassthrough")}</span>
                    </label>
                    <label className="checkbox-label">
                      <input
                        type="checkbox"
                        checked={insecureUpstream}
                        onChange={(e) => setInsecureUpstream(e.target.checked)}
                      />
                      <span>{t("captureInsecureUpstream")}</span>
                    </label>
                    <div className="capture-actions">
                      <Button
                        size="sm"
                        disabled={busy}
                        onClick={() => void handleSaveRules()}
                      >
                        <Check size={13} />
                        {t("captureSaveRules")}
                      </Button>
                    </div>
                  </div>
                </div>
              )}

              {/* 脚本/配置折叠预览区 */}
              {previewScript && (
                <div className="capture-script-preview">
                  <div className="capture-script-preview-head">
                    <strong>{previewScript.title}</strong>
                    <div className="capture-actions">
                      <Button
                        size="sm"
                        variant="ghost"
                        onClick={() =>
                          void copyText("preview", previewScript.content)
                        }
                      >
                        <Copy size={12} />
                        {t("copy")}
                      </Button>
                      <Button
                        size="sm"
                        variant="ghost"
                        onClick={() => setPreviewScript(null)}
                      >
                        <X size={12} />
                      </Button>
                    </div>
                  </div>
                  <pre>{previewScript.content}</pre>
                </div>
              )}
            </section>
          </div>,
          document.body,
        )}
    </>
  );
}
