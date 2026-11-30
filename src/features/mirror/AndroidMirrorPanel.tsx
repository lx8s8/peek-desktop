import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type ClipboardEvent as ReactClipboardEvent,
  type CompositionEvent as ReactCompositionEvent,
  type KeyboardEvent as ReactKeyboardEvent,
  type PointerEvent as ReactPointerEvent,
  type WheelEvent as ReactWheelEvent,
} from "react";
import {
  ArrowLeft,
  Camera,
  Circle,
  RefreshCw,
  RotateCw,
  Settings,
  Smartphone,
  Square,
  X,
} from "lucide-react";
import { useTranslation } from "react-i18next";
import { Button } from "../../components/ui/button";
import { api, desktop } from "../../lib/ipc/client";
import type { AndroidMirrorSession } from "../../lib/ipc/types";
import {
  MAX_ANDROID_MIRROR_WIDTH,
  MIN_ANDROID_MIRROR_WIDTH,
} from "../../lib/preferences";
import {
  ANDROID_KEY_ACTION_DOWN,
  ANDROID_KEY_ACTION_UP,
  ANDROID_KEYCODE_APP_SWITCH,
  ANDROID_KEYCODE_HOME,
  ANDROID_MOTION_ACTION_DOWN,
  ANDROID_MOTION_ACTION_MOVE,
  ANDROID_MOTION_ACTION_UP,
  annexBToLengthPrefixed,
  buildAvccFromConfig,
  bytesEqual,
  encodeBackOrScreenOn,
  encodeInjectText,
  encodeKeycodeEvent,
  encodeResetVideo,
  encodeRotateDevice,
  encodeScrollEvent,
  encodeSetClipboardPaste,
  encodeTouchEvent,
  mapBrowserKeyToAndroidKeycode,
  parseWsSessionMeta,
  parseWsVideoFrame,
} from "./h264Avcc";

export interface AndroidMirrorPanelProps {
  session: AndroidMirrorSession;
  width: number;
  screenshotAutoSave?: boolean;
  screenshotDir?: string;
  onWidthChange: (width: number) => void;
  onWidthCommit: (width: number) => void;
  onSwitchDevice: () => void;
  onOpenSettings?: () => void;
  onReconnect?: () => Promise<void>;
  onStop: () => void;
  onNotice: (
    text: string,
    error?: boolean,
    action?: { label: string; onClick: () => void },
  ) => void;
}

/** 将二进制 Blob 转为纯 base64 字符串（分块处理，避免大截图触发参数栈溢出）。 */
async function blobToBase64(blob: Blob): Promise<string> {
  const bytes = new Uint8Array(await blob.arrayBuffer());
  const chunkSize = 0x8000;
  let binary = "";
  for (let i = 0; i < bytes.length; i += chunkSize) {
    binary += String.fromCharCode(...bytes.subarray(i, i + chunkSize));
  }
  return btoa(binary);
}

type StreamState = "connecting" | "streaming" | "disconnected" | "unsupported";

/** Android 单窗口内嵌投屏控制面板：通过本地 WebSocket 接收 H.264 帧并由 WebCodecs 硬解渲染至 Canvas。 */
export function AndroidMirrorPanel({
  session,
  width,
  screenshotAutoSave = true,
  screenshotDir = "",
  onWidthChange,
  onWidthCommit,
  onSwitchDevice,
  onOpenSettings,
  onReconnect,
  onStop,
  onNotice,
}: AndroidMirrorPanelProps) {
  const { t } = useTranslation();
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const imeInputRef = useRef<HTMLInputElement | null>(null);
  const wsRef = useRef<WebSocket | null>(null);
  const decoderRef = useRef<VideoDecoder | null>(null);
  const activeDescRef = useRef<Uint8Array | null>(null);
  const configuredRef = useRef(false);
  const waitingKeyRef = useRef(true);
  const pointerDownRef = useRef(false);
  const clipboardSeqRef = useRef(1n);
  const composingRef = useRef(false);
  const widthRef = useRef(width);
  widthRef.current = width;

  const [streamState, setStreamState] = useState<StreamState>("connecting");
  const [disconnectReason, setDisconnectReason] = useState<string>("");
  const [resolution, setResolution] = useState<{ w: number; h: number }>({
    w: session.width,
    h: session.height,
  });
  const resolutionRef = useRef(resolution);
  resolutionRef.current = resolution;
  const [reconnectTick, setReconnectTick] = useState(0);

  const sendControl = useCallback((payload: Uint8Array<ArrayBuffer>) => {
    const ws = wsRef.current;
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(payload);
    }
  }, []);

  const focusImeProxy = useCallback(() => {
    imeInputRef.current?.focus({ preventScroll: true });
  }, []);

  // 建立 WebSocket + WebCodecs VideoDecoder 硬解流水线
  useEffect(() => {
    if (typeof VideoDecoder === "undefined") {
      setStreamState("unsupported");
      return;
    }

    let disposed = false;
    configuredRef.current = false;
    waitingKeyRef.current = true;
    activeDescRef.current = null;
    setStreamState("connecting");
    setDisconnectReason("");
    setResolution({ w: session.width, h: session.height });

    const decoder = new VideoDecoder({
      output: (frame) => {
        try {
          if (disposed) return;
          const canvas = canvasRef.current;
          if (!canvas) return;
          const fw = frame.displayWidth || frame.codedWidth;
          const fh = frame.displayHeight || frame.codedHeight;
          if (fw > 0 && fh > 0) {
            if (canvas.width !== fw || canvas.height !== fh) {
              canvas.width = fw;
              canvas.height = fh;
              setResolution({ w: fw, h: fh });
            }
            const ctx = canvas.getContext("2d", { alpha: false });
            ctx?.drawImage(frame, 0, 0, fw, fh);
            setStreamState((prev) =>
              prev === "streaming" ? prev : "streaming",
            );
          }
        } finally {
          frame.close();
        }
      },
      error: () => {
        if (disposed) return;
        configuredRef.current = false;
        waitingKeyRef.current = true;
        sendControl(encodeResetVideo());
      },
    });
    decoderRef.current = decoder;

    const configureWithAnnexB = (annexB: Uint8Array) => {
      if (disposed || decoder.state === "closed") return;
      const avcc = buildAvccFromConfig(annexB);
      if (!avcc) return;
      if (
        configuredRef.current &&
        bytesEqual(activeDescRef.current, avcc.description)
      ) {
        return;
      }
      try {
        decoder.configure({
          codec: avcc.codec,
          description: avcc.description,
          optimizeForLatency: true,
        });
        activeDescRef.current = avcc.description;
        configuredRef.current = true;
        waitingKeyRef.current = true;
      } catch {
        configuredRef.current = false;
      }
    };

    const ws = new WebSocket(session.wsUrl);
    ws.binaryType = "arraybuffer";
    wsRef.current = ws;

    ws.onmessage = (event) => {
      if (disposed || !(event.data instanceof ArrayBuffer)) return;
      const meta = parseWsSessionMeta(event.data);
      if (meta) {
        setResolution({ w: meta.width, h: meta.height });
        return;
      }
      const parsed = parseWsVideoFrame(event.data);
      if (!parsed) return;

      if (parsed.isConfig) {
        configureWithAnnexB(parsed.payload);
        return;
      }

      if (!configuredRef.current) {
        // 某些设备编码器把 SPS/PPS 内联在首个关键帧前，尝试自动提取
        const inlineAvcc = buildAvccFromConfig(parsed.payload);
        if (inlineAvcc) {
          configureWithAnnexB(parsed.payload);
        }
      }
      if (!configuredRef.current || decoder.state !== "configured") return;

      if (waitingKeyRef.current) {
        if (!parsed.isKeyFrame) return;
        waitingKeyRef.current = false;
      }

      // 解码队列积压过多时丢弃非关键帧以保持实时低延迟
      if (decoder.decodeQueueSize > 4 && !parsed.isKeyFrame) {
        return;
      }

      const avccData = annexBToLengthPrefixed(parsed.payload);
      if (avccData.length === 0) return;

      try {
        const chunk = new EncodedVideoChunk({
          type: parsed.isKeyFrame ? "key" : "delta",
          timestamp: parsed.ptsUs,
          data: avccData,
        });
        decoder.decode(chunk);
      } catch {
        waitingKeyRef.current = true;
        sendControl(encodeResetVideo());
      }
    };

    ws.onerror = () => {
      if (!disposed) setStreamState("disconnected");
    };
    ws.onclose = (event) => {
      if (!disposed) {
        if (event.reason) {
          setDisconnectReason(event.reason);
        }
        setStreamState("disconnected");
      }
    };

    return () => {
      disposed = true;
      wsRef.current = null;
      try {
        ws.close();
      } catch {
        /* 忽略关闭异常 */
      }
      decoderRef.current = null;
      try {
        if (decoder.state !== "closed") decoder.close();
      } catch {
        /* 忽略解码器释放异常 */
      }
    };
  }, [
    session.wsUrl,
    session.width,
    session.height,
    reconnectTick,
    sendControl,
  ]);

  /** 将鼠标/触控事件精确映射为设备真实像素坐标。 */
  const mapPointerToDevice = useCallback((clientX: number, clientY: number) => {
    const canvas = canvasRef.current;
    if (!canvas) return null;
    const rect = canvas.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return null;
    const { w, h } = resolutionRef.current;
    const relX = Math.max(0, Math.min(1, (clientX - rect.left) / rect.width));
    const relY = Math.max(0, Math.min(1, (clientY - rect.top) / rect.height));
    return {
      x: Math.round(relX * w),
      y: Math.round(relY * h),
      w,
      h,
    };
  }, []);

  const handlePointerDown = (event: ReactPointerEvent<HTMLCanvasElement>) => {
    focusImeProxy();
    if (event.button === 2) {
      // 右键快捷触发 Android 返回
      event.preventDefault();
      sendControl(encodeBackOrScreenOn(ANDROID_KEY_ACTION_DOWN));
      sendControl(encodeBackOrScreenOn(ANDROID_KEY_ACTION_UP));
      return;
    }
    if (event.button !== 0) return;
    const mapped = mapPointerToDevice(event.clientX, event.clientY);
    if (!mapped) return;
    event.preventDefault();
    event.currentTarget.setPointerCapture(event.pointerId);
    pointerDownRef.current = true;
    sendControl(
      encodeTouchEvent({
        action: ANDROID_MOTION_ACTION_DOWN,
        x: mapped.x,
        y: mapped.y,
        screenWidth: mapped.w,
        screenHeight: mapped.h,
        pressure: 1,
      }),
    );
  };

  const handlePointerMove = (event: ReactPointerEvent<HTMLCanvasElement>) => {
    if (!pointerDownRef.current) return;
    const mapped = mapPointerToDevice(event.clientX, event.clientY);
    if (!mapped) return;
    sendControl(
      encodeTouchEvent({
        action: ANDROID_MOTION_ACTION_MOVE,
        x: mapped.x,
        y: mapped.y,
        screenWidth: mapped.w,
        screenHeight: mapped.h,
        pressure: 1,
      }),
    );
  };

  const finishPointer = (event: ReactPointerEvent<HTMLCanvasElement>) => {
    if (!pointerDownRef.current) return;
    pointerDownRef.current = false;
    try {
      if (event.currentTarget.hasPointerCapture(event.pointerId)) {
        event.currentTarget.releasePointerCapture(event.pointerId);
      }
    } catch {
      /* 忽略未捕获释放异常 */
    }
    const mapped = mapPointerToDevice(event.clientX, event.clientY);
    if (!mapped) return;
    sendControl(
      encodeTouchEvent({
        action: ANDROID_MOTION_ACTION_UP,
        x: mapped.x,
        y: mapped.y,
        screenWidth: mapped.w,
        screenHeight: mapped.h,
        pressure: 0,
      }),
    );
  };

  const handleWheel = (event: ReactWheelEvent<HTMLCanvasElement>) => {
    const mapped = mapPointerToDevice(event.clientX, event.clientY);
    if (!mapped) return;
    event.preventDefault();
    // 浏览器 deltaY > 0 为向下滚动，scrcpy vScroll < 0 为向下滚动
    const hScroll = Math.max(-1, Math.min(1, -event.deltaX / 120));
    const vScroll = Math.max(-1, Math.min(1, -event.deltaY / 120));
    sendControl(
      encodeScrollEvent({
        x: mapped.x,
        y: mapped.y,
        screenWidth: mapped.w,
        screenHeight: mapped.h,
        hScroll,
        vScroll,
      }),
    );
  };

  const sendClipboardPaste = useCallback(
    (text: string) => {
      if (!text) return;
      const seq = clipboardSeqRef.current++;
      sendControl(encodeSetClipboardPaste(text, seq, true));
    },
    [sendControl],
  );

  const handleImeKeyDown = (event: ReactKeyboardEvent<HTMLInputElement>) => {
    if (composingRef.current || event.nativeEvent.isComposing) return;
    const isAccel = event.metaKey || event.ctrlKey;
    const lowerKey = event.key.toLowerCase();

    // 粘贴交由原生 onPaste 处理，确保能拿到完整剪贴板内容
    if (isAccel && lowerKey === "v") return;
    // 允许 Peek 自身全局快捷键穿透（折叠会话栏、命令面板）
    if (isAccel && (lowerKey === "b" || lowerKey === "p")) return;

    // 单字符 ASCII 可打印输入直接走 scrcpy 文本注入，精确保留大小写与符号
    if (
      !isAccel &&
      !event.altKey &&
      event.key.length === 1 &&
      /^[\x20-\x7e]$/.test(event.key)
    ) {
      event.preventDefault();
      sendControl(encodeInjectText(event.key));
      return;
    }

    const mapped = mapBrowserKeyToAndroidKeycode(event);
    if (mapped) {
      event.preventDefault();
      sendControl(
        encodeKeycodeEvent(
          ANDROID_KEY_ACTION_DOWN,
          mapped.keycode,
          event.repeat ? 1 : 0,
          mapped.metaState,
        ),
      );
    }
  };

  const handleImeKeyUp = (event: ReactKeyboardEvent<HTMLInputElement>) => {
    if (composingRef.current || event.nativeEvent.isComposing) return;
    const isAccel = event.metaKey || event.ctrlKey;
    if (
      !isAccel &&
      !event.altKey &&
      event.key.length === 1 &&
      /^[\x20-\x7e]$/.test(event.key)
    ) {
      return;
    }
    const mapped = mapBrowserKeyToAndroidKeycode(event);
    if (mapped) {
      event.preventDefault();
      sendControl(
        encodeKeycodeEvent(
          ANDROID_KEY_ACTION_UP,
          mapped.keycode,
          0,
          mapped.metaState,
        ),
      );
    }
  };

  const handleCompositionEnd = (
    event: ReactCompositionEvent<HTMLInputElement>,
  ) => {
    composingRef.current = false;
    const text = event.data || event.currentTarget.value;
    event.currentTarget.value = "";
    if (text) {
      sendClipboardPaste(text);
    }
  };

  const handlePaste = (event: ReactClipboardEvent<HTMLInputElement>) => {
    const text = event.clipboardData.getData("text/plain");
    if (!text) return;
    event.preventDefault();
    sendClipboardPaste(text);
  };

  const triggerNavKey = (keycode: number) => {
    sendControl(encodeKeycodeEvent(ANDROID_KEY_ACTION_DOWN, keycode, 0, 0));
    sendControl(encodeKeycodeEvent(ANDROID_KEY_ACTION_UP, keycode, 0, 0));
  };

  const handleScreenshot = async () => {
    const canvas = canvasRef.current;
    if (!canvas || canvas.width === 0 || canvas.height === 0) return;
    try {
      const blob = await new Promise<Blob | null>((resolve) =>
        canvas.toBlob(resolve, "image/png"),
      );
      if (!blob) throw new Error("empty image");

      // 1. 保留复制到剪贴板动作
      let copied = false;
      let copyError: unknown = null;
      try {
        if (
          typeof ClipboardItem === "undefined" ||
          !navigator.clipboard?.write
        ) {
          throw new Error("clipboard image unsupported");
        }
        await navigator.clipboard.write([
          new ClipboardItem({ "image/png": blob }),
        ]);
        copied = true;
      } catch (err) {
        copyError = err;
      }

      // 2. 开启自动保存时，将同一份 PNG 保存到设定目录（默认系统下载目录）
      if (screenshotAutoSave && desktop) {
        const base64 = await blobToBase64(blob);
        const saved = await api.saveAndroidScreenshot(
          base64,
          session.deviceName || session.serial,
          screenshotDir || null,
        );
        const revealAction = {
          label: t("androidMirrorScreenshotOpenLocation"),
          onClick: () => {
            void api.revealPathInFolder(saved.path).catch(() => {});
          },
        };
        if (copied) {
          onNotice(
            t("androidMirrorScreenshotSavedAndCopied", {
              file: saved.fileName,
            }),
            false,
            revealAction,
          );
        } else {
          onNotice(
            t("androidMirrorScreenshotSavedOnly", { file: saved.fileName }),
            false,
            revealAction,
          );
        }
        return;
      }

      if (copied) {
        onNotice(t("androidMirrorScreenshotCopied"), false);
      } else {
        throw copyError ?? new Error("clipboard copy failed");
      }
    } catch (err) {
      onNotice(
        t("androidMirrorScreenshotFailed", { error: String(err) }),
        true,
      );
    }
  };

  const startResize = (event: ReactPointerEvent<HTMLDivElement>) => {
    event.preventDefault();
    const startX = event.clientX;
    const startW = widthRef.current;
    let latestW = startW;
    const onMove = (moveEvent: PointerEvent) => {
      latestW = Math.max(
        MIN_ANDROID_MIRROR_WIDTH,
        Math.min(
          MAX_ANDROID_MIRROR_WIDTH,
          Math.round(startW + (moveEvent.clientX - startX)),
        ),
      );
      onWidthChange(latestW);
    };
    const onUp = () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      onWidthCommit(latestW);
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
  };

  return (
    <aside
      className="mirror-panel"
      style={{ width: `${width}px` }}
      aria-label={session.deviceName}
    >
      <header className="mirror-header">
        <div className="mirror-header-meta">
          <span
            className={`live-dot ${streamState === "streaming" ? "is-online" : ""}`}
            aria-hidden="true"
          />
          <strong title={`${session.deviceName} (${session.serial})`}>
            {session.deviceName}
          </strong>
          <span className="mirror-res-pill">
            {resolution.w}×{resolution.h}
          </span>
        </div>
        <div className="mirror-header-actions">
          {onOpenSettings && (
            <Button
              variant="ghost"
              size="icon"
              title={t("settingsSectionAndroid")}
              aria-label={t("settingsSectionAndroid")}
              onClick={onOpenSettings}
            >
              <Settings size={13} aria-hidden="true" />
            </Button>
          )}
          <Button
            variant="ghost"
            size="icon"
            title={t("androidMirrorSwitch")}
            aria-label={t("androidMirrorSwitch")}
            onClick={onSwitchDevice}
          >
            <Smartphone size={13} aria-hidden="true" />
          </Button>
          <Button
            variant="ghost"
            size="icon"
            title={t("androidMirrorStop")}
            aria-label={t("androidMirrorStop")}
            onClick={onStop}
          >
            <X size={13} aria-hidden="true" />
          </Button>
        </div>
      </header>

      <div
        className="mirror-stage"
        title={t("androidMirrorInputHint")}
        onClick={focusImeProxy}
      >
        <input
          ref={imeInputRef}
          type="text"
          className="mirror-ime-proxy"
          aria-hidden="true"
          tabIndex={0}
          autoComplete="off"
          autoCorrect="off"
          autoCapitalize="off"
          spellCheck={false}
          onKeyDown={handleImeKeyDown}
          onKeyUp={handleImeKeyUp}
          onCompositionStart={() => {
            composingRef.current = true;
          }}
          onCompositionEnd={handleCompositionEnd}
          onPaste={handlePaste}
          onInput={(event) => {
            if (!composingRef.current && event.currentTarget.value) {
              const val = event.currentTarget.value;
              event.currentTarget.value = "";
              sendClipboardPaste(val);
            }
          }}
        />
        <canvas
          ref={canvasRef}
          className="mirror-canvas"
          width={session.width}
          height={session.height}
          onPointerDown={handlePointerDown}
          onPointerMove={handlePointerMove}
          onPointerUp={finishPointer}
          onPointerCancel={finishPointer}
          onWheel={handleWheel}
          onContextMenu={(event) => event.preventDefault()}
        />
        {streamState !== "streaming" && (
          <div className="mirror-overlay" role="status">
            {streamState === "unsupported" ? (
              <>
                <p>{t("androidMirrorUnsupportedDecoder")}</p>
                <Button size="sm" onClick={onSwitchDevice}>
                  {t("windowDockExternalTab")}
                </Button>
              </>
            ) : streamState === "disconnected" ? (
              <>
                <p>{t("androidMirrorDisconnected")}</p>
                {disconnectReason && (
                  <small className="mirror-disconnect-reason">
                    {disconnectReason}
                  </small>
                )}
                <div className="mirror-overlay-actions">
                  <Button
                    size="sm"
                    variant="primary"
                    onClick={() => {
                      if (onReconnect) {
                        setStreamState("connecting");
                        setDisconnectReason("");
                        void onReconnect();
                      } else {
                        setReconnectTick((v) => v + 1);
                      }
                    }}
                  >
                    <RefreshCw size={12} aria-hidden="true" />
                    {t("androidMirrorReconnect")}
                  </Button>
                  <Button size="sm" onClick={onStop}>
                    {t("androidMirrorStop")}
                  </Button>
                </div>
              </>
            ) : (
              <>
                <div className="spinner" />
                <span>{t("androidMirrorConnecting")}</span>
              </>
            )}
          </div>
        )}
      </div>

      <footer className="mirror-nav-bar">
        <Button
          variant="ghost"
          size="icon"
          title={t("androidMirrorBack")}
          aria-label={t("androidMirrorBack")}
          onClick={() => {
            sendControl(encodeBackOrScreenOn(ANDROID_KEY_ACTION_DOWN));
            sendControl(encodeBackOrScreenOn(ANDROID_KEY_ACTION_UP));
          }}
        >
          <ArrowLeft size={14} aria-hidden="true" />
        </Button>
        <Button
          variant="ghost"
          size="icon"
          title={t("androidMirrorHome")}
          aria-label={t("androidMirrorHome")}
          onClick={() => triggerNavKey(ANDROID_KEYCODE_HOME)}
        >
          <Circle size={13} aria-hidden="true" />
        </Button>
        <Button
          variant="ghost"
          size="icon"
          title={t("androidMirrorRecents")}
          aria-label={t("androidMirrorRecents")}
          onClick={() => triggerNavKey(ANDROID_KEYCODE_APP_SWITCH)}
        >
          <Square size={12} aria-hidden="true" />
        </Button>
        <div className="mirror-nav-divider" />
        <Button
          variant="ghost"
          size="icon"
          title={t("androidMirrorRotate")}
          aria-label={t("androidMirrorRotate")}
          onClick={() => sendControl(encodeRotateDevice())}
        >
          <RotateCw size={13} aria-hidden="true" />
        </Button>
        <Button
          variant="ghost"
          size="icon"
          title={t("androidMirrorScreenshot")}
          aria-label={t("androidMirrorScreenshot")}
          disabled={streamState !== "streaming"}
          onClick={() => void handleScreenshot()}
        >
          <Camera size={13} aria-hidden="true" />
        </Button>
      </footer>

      <div
        className="mirror-resize-handle"
        role="separator"
        aria-orientation="vertical"
        title={t("androidMirrorResizeHint", { width })}
        onPointerDown={startResize}
      />
    </aside>
  );
}
