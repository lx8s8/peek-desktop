import type {
  BizErrorRule,
  Filter,
  RequestStatusFilter,
  WindowDockMode,
} from "./ipc/types";

export function readPreference(key: string, fallback: string): string {
  try {
    return localStorage.getItem(`peek.${key}`) ?? fallback;
  } catch {
    return fallback;
  }
}
export function writePreference(key: string, value: string) {
  try {
    localStorage.setItem(`peek.${key}`, value);
  } catch {
    /* Read-only storage keeps defaults. */
  }
}

export function formatBytes(bytes: number | null): string {
  if (bytes === null) return "—";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
}

const DEVICE_ALIASES_KEY = "deviceAliases";

/** 读取桌面端本地保存的设备自定义备注映射（deviceId -> 备注名）。 */
export function readDeviceAliases(): Record<string, string> {
  try {
    const raw = readPreference(DEVICE_ALIASES_KEY, "");
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      return {};
    }
    const result: Record<string, string> = {};
    for (const [key, value] of Object.entries(parsed)) {
      if (typeof value === "string" && value.trim()) {
        result[key] = value.trim();
      }
    }
    return result;
  } catch {
    return {};
  }
}

/** 更新或清空单台设备的桌面端自定义备注并持久化到 localStorage。 */
export function writeDeviceAlias(
  current: Record<string, string>,
  deviceId: string,
  rawAlias: string,
): Record<string, string> {
  const cleaned = rawAlias
    .replace(/[\r\n\t]+/g, " ")
    .trim()
    .slice(0, 60);
  const next = { ...current };
  if (cleaned) {
    next[deviceId] = cleaned;
  } else {
    delete next[deviceId];
  }
  writePreference(DEVICE_ALIASES_KEY, JSON.stringify(next));
  return next;
}

/** 解析设备展示标题与原始上报机型副标：存在自定义备注时优先展示备注并保留机型提示。 */
export function resolveDeviceDisplay(
  deviceId: string | undefined,
  reportedName: string,
  aliases: Record<string, string>,
): { title: string; subtitle: string | null; alias: string } {
  const alias = deviceId ? (aliases[deviceId] ?? "") : "";
  if (alias && alias !== reportedName) {
    return { title: alias, subtitle: reportedName, alias };
  }
  return { title: alias || reportedName, subtitle: null, alias };
}

export type OptionalRequestColumn =
  | "host"
  | "durationMs"
  | "waterfall"
  | "responseBytes"
  | "startedAt"
  | "source";

export interface RequestTableLayoutPrefs {
  widths: Record<string, number>;
  visible: Record<OptionalRequestColumn, boolean>;
}

export const DEFAULT_REQUEST_COLUMN_WIDTHS: Record<string, number> = {
  method: 72,
  status: 52,
  host: 132,
  durationMs: 68,
  waterfall: 76,
  responseBytes: 68,
  startedAt: 72,
  source: 76,
};

export const DEFAULT_OPTIONAL_COLUMNS: Record<OptionalRequestColumn, boolean> =
  {
    host: false,
    durationMs: true,
    waterfall: true,
    responseBytes: true,
    startedAt: true,
    source: false,
  };

const TABLE_LAYOUT_KEY = "requestTableLayout";

/** 读取持久化保存的网络请求列表列宽与可选列显隐配置。 */
export function readRequestTableLayout(): RequestTableLayoutPrefs {
  try {
    const raw = readPreference(TABLE_LAYOUT_KEY, "");
    if (!raw) {
      return {
        widths: { ...DEFAULT_REQUEST_COLUMN_WIDTHS },
        visible: { ...DEFAULT_OPTIONAL_COLUMNS },
      };
    }
    const parsed = JSON.parse(raw) as Partial<RequestTableLayoutPrefs>;
    const widths: Record<string, number> = { ...DEFAULT_REQUEST_COLUMN_WIDTHS };
    if (parsed.widths && typeof parsed.widths === "object") {
      for (const [k, v] of Object.entries(parsed.widths)) {
        if (
          typeof v === "number" &&
          Number.isFinite(v) &&
          v >= 40 &&
          v <= 320
        ) {
          widths[k] = Math.round(v);
        }
      }
    }
    const visible: Record<OptionalRequestColumn, boolean> = {
      ...DEFAULT_OPTIONAL_COLUMNS,
    };
    if (parsed.visible && typeof parsed.visible === "object") {
      for (const key of Object.keys(
        DEFAULT_OPTIONAL_COLUMNS,
      ) as OptionalRequestColumn[]) {
        if (typeof parsed.visible[key] === "boolean") {
          visible[key] = parsed.visible[key];
        }
      }
    }
    return { widths, visible };
  } catch {
    return {
      widths: { ...DEFAULT_REQUEST_COLUMN_WIDTHS },
      visible: { ...DEFAULT_OPTIONAL_COLUMNS },
    };
  }
}

/** 持久化保存网络列表列宽与显隐偏好。 */
export function writeRequestTableLayout(prefs: RequestTableLayoutPrefs) {
  writePreference(TABLE_LAYOUT_KEY, JSON.stringify(prefs));
}

export interface ListenerPrefs {
  host: "127.0.0.1" | "0.0.0.0";
  port: string;
  advertise: boolean;
  diagnostics: boolean;
  autoStart: boolean;
}

export const DEFAULT_LISTENER_PREFS: ListenerPrefs = {
  host: "0.0.0.0",
  port: "9741",
  advertise: true,
  diagnostics: true,
  autoStart: false,
};

const LISTENER_PREFS_KEY = "listenerPrefs";

/** 读取桌面端持久化保存的监听地址、端口与自动启动配置。 */
export function readListenerPrefs(): ListenerPrefs {
  try {
    const raw = readPreference(LISTENER_PREFS_KEY, "");
    if (!raw) return { ...DEFAULT_LISTENER_PREFS };
    const parsed = JSON.parse(raw) as Partial<ListenerPrefs>;
    const host = parsed.host === "127.0.0.1" ? "127.0.0.1" : "0.0.0.0";
    const portStr =
      typeof parsed.port === "string" &&
      /^\d+$/.test(parsed.port) &&
      Number(parsed.port) >= 1 &&
      Number(parsed.port) <= 65535
        ? parsed.port
        : DEFAULT_LISTENER_PREFS.port;
    return {
      host,
      port: portStr,
      advertise:
        typeof parsed.advertise === "boolean"
          ? parsed.advertise
          : DEFAULT_LISTENER_PREFS.advertise,
      diagnostics:
        typeof parsed.diagnostics === "boolean"
          ? parsed.diagnostics
          : DEFAULT_LISTENER_PREFS.diagnostics,
      autoStart:
        typeof parsed.autoStart === "boolean"
          ? parsed.autoStart
          : DEFAULT_LISTENER_PREFS.autoStart,
    };
  } catch {
    return { ...DEFAULT_LISTENER_PREFS };
  }
}

/** 持久化保存监听配置。 */
export function writeListenerPrefs(prefs: ListenerPrefs) {
  writePreference(LISTENER_PREFS_KEY, JSON.stringify(prefs));
}

export interface GlobalNoiseConfig {
  enabled: boolean;
  globalExcludes: string[];
  deviceExcludes: Record<string, string[]>;
}

const NOISE_RULES_KEY = "globalNoiseRules";

function cleanPatterns(list: unknown): string[] {
  if (!Array.isArray(list)) return [];
  const seen = new Set<string>();
  const out: string[] = [];
  for (const item of list) {
    if (typeof item !== "string") continue;
    const trimmed = item.trim();
    if (!trimmed || trimmed.length > 200) continue;
    const key = trimmed.toLowerCase();
    if (!seen.has(key)) {
      seen.add(key);
      out.push(trimmed);
    }
  }
  return out.slice(0, 60);
}

/** 读取持久化的全局与按设备降噪屏蔽规则。 */
export function readGlobalNoiseConfig(): GlobalNoiseConfig {
  try {
    const raw = readPreference(NOISE_RULES_KEY, "");
    if (!raw) {
      return { enabled: true, globalExcludes: [], deviceExcludes: {} };
    }
    const parsed = JSON.parse(raw) as Partial<GlobalNoiseConfig>;
    const deviceExcludes: Record<string, string[]> = {};
    if (parsed.deviceExcludes && typeof parsed.deviceExcludes === "object") {
      for (const [deviceId, list] of Object.entries(parsed.deviceExcludes)) {
        const cleaned = cleanPatterns(list);
        if (cleaned.length > 0) {
          deviceExcludes[deviceId] = cleaned;
        }
      }
    }
    return {
      enabled: typeof parsed.enabled === "boolean" ? parsed.enabled : true,
      globalExcludes: cleanPatterns(parsed.globalExcludes),
      deviceExcludes,
    };
  } catch {
    return { enabled: true, globalExcludes: [], deviceExcludes: {} };
  }
}

/** 持久化保存全局与按设备降噪屏蔽规则。 */
export function writeGlobalNoiseConfig(config: GlobalNoiseConfig) {
  writePreference(NOISE_RULES_KEY, JSON.stringify(config));
}

export interface NetworkFilterPreset {
  id: string;
  name: string;
  filter: Filter;
  methodFilter: string | null;
  statusFilter: RequestStatusFilter | null;
  minDurationMs: number | null;
  search: string;
  searchBody: boolean;
  hostFilter: string | null;
}

const FILTER_PRESETS_KEY = "networkFilterPresets";

/** 读取用户自定义的快捷筛选预设列表。 */
export function readFilterPresets(): NetworkFilterPreset[] {
  try {
    const raw = readPreference(FILTER_PRESETS_KEY, "");
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed
      .filter(
        (item): item is NetworkFilterPreset =>
          !!item &&
          typeof item === "object" &&
          typeof item.id === "string" &&
          typeof item.name === "string" &&
          item.name.trim().length > 0,
      )
      .slice(0, 20);
  } catch {
    return [];
  }
}

/** 持久化保存用户自定义的快捷筛选预设列表。 */
export function writeFilterPresets(presets: NetworkFilterPreset[]) {
  writePreference(FILTER_PRESETS_KEY, JSON.stringify(presets.slice(0, 20)));
}

export const DEFAULT_BIZ_ERROR_RULE: BizErrorRule = {
  enabled: false,
  codeField: "code,errCode,errno",
  okValues: ["0", "200", "OK"],
  successField: "success",
  messageField: "msg,message,error",
};

const BIZ_ERROR_RULE_KEY = "bizErrorRule";

/** 读取 HTTP 200 业务错误码识别规则。 */
export function readBizErrorRule(): BizErrorRule {
  try {
    const raw = readPreference(BIZ_ERROR_RULE_KEY, "");
    if (!raw) return { ...DEFAULT_BIZ_ERROR_RULE };
    const parsed = JSON.parse(raw) as Partial<BizErrorRule>;
    return {
      enabled:
        typeof parsed.enabled === "boolean"
          ? parsed.enabled
          : DEFAULT_BIZ_ERROR_RULE.enabled,
      codeField:
        typeof parsed.codeField === "string" && parsed.codeField.trim()
          ? parsed.codeField.trim()
          : DEFAULT_BIZ_ERROR_RULE.codeField,
      okValues: Array.isArray(parsed.okValues)
        ? parsed.okValues
            .filter((v): v is string => typeof v === "string" && !!v.trim())
            .map((v) => v.trim())
        : [...DEFAULT_BIZ_ERROR_RULE.okValues],
      successField:
        typeof parsed.successField === "string"
          ? parsed.successField.trim() || null
          : DEFAULT_BIZ_ERROR_RULE.successField,
      messageField:
        typeof parsed.messageField === "string"
          ? parsed.messageField.trim() || null
          : DEFAULT_BIZ_ERROR_RULE.messageField,
    };
  } catch {
    return { ...DEFAULT_BIZ_ERROR_RULE };
  }
}

/** 持久化保存 HTTP 200 业务错误码识别规则。 */
export function writeBizErrorRule(rule: BizErrorRule) {
  writePreference(BIZ_ERROR_RULE_KEY, JSON.stringify(rule));
}

export interface UpdatePrefs {
  autoCheck: boolean;
  dismissedVersion: string | null;
}

export const DEFAULT_UPDATE_PREFS: UpdatePrefs = {
  autoCheck: true,
  dismissedVersion: null,
};

const UPDATE_PREFS_KEY = "updatePrefs";

/** 读取自动检测更新偏好与用户已忽略的新版本号。 */
export function readUpdatePrefs(): UpdatePrefs {
  try {
    const raw = readPreference(UPDATE_PREFS_KEY, "");
    if (!raw) return { ...DEFAULT_UPDATE_PREFS };
    const parsed = JSON.parse(raw) as Partial<UpdatePrefs>;
    return {
      autoCheck:
        typeof parsed.autoCheck === "boolean"
          ? parsed.autoCheck
          : DEFAULT_UPDATE_PREFS.autoCheck,
      dismissedVersion:
        typeof parsed.dismissedVersion === "string" &&
        parsed.dismissedVersion.trim()
          ? parsed.dismissedVersion.trim()
          : null,
    };
  } catch {
    return { ...DEFAULT_UPDATE_PREFS };
  }
}

/** 持久化保存自动检测更新偏好。 */
export function writeUpdatePrefs(prefs: UpdatePrefs) {
  writePreference(UPDATE_PREFS_KEY, JSON.stringify(prefs));
}

export interface WindowDockPrefs {
  mode: WindowDockMode;
  collapseSidebar: boolean;
}

export const DEFAULT_WINDOW_DOCK_PREFS: WindowDockPrefs = {
  mode: "sideLeft",
  collapseSidebar: true,
};

const WINDOW_DOCK_PREFS_KEY = "windowDockPrefs";
const SIDEBAR_COLLAPSED_KEY = "sidebarCollapsed";

/** 读取全局左侧会话栏是否手动折叠的偏好。 */
export function readSidebarCollapsed(): boolean {
  return readPreference(SIDEBAR_COLLAPSED_KEY, "0") === "1";
}

/** 持久化保存全局左侧会话栏折叠状态。 */
export function writeSidebarCollapsed(collapsed: boolean) {
  writePreference(SIDEBAR_COLLAPSED_KEY, collapsed ? "1" : "0");
}

/** 读取持久化保存的外部窗口贴合方向与会话栏自动折叠偏好。 */
export function readWindowDockPrefs(): WindowDockPrefs {
  try {
    const raw = readPreference(WINDOW_DOCK_PREFS_KEY, "");
    if (!raw) return { ...DEFAULT_WINDOW_DOCK_PREFS };
    const parsed = JSON.parse(raw) as Partial<WindowDockPrefs>;
    const mode: WindowDockMode =
      parsed.mode === "sideRight" ? "sideRight" : "sideLeft";
    return {
      mode,
      collapseSidebar:
        typeof parsed.collapseSidebar === "boolean"
          ? parsed.collapseSidebar
          : DEFAULT_WINDOW_DOCK_PREFS.collapseSidebar,
    };
  } catch {
    return { ...DEFAULT_WINDOW_DOCK_PREFS };
  }
}

/** 持久化保存外部窗口贴合偏好。 */
export function writeWindowDockPrefs(prefs: WindowDockPrefs) {
  writePreference(WINDOW_DOCK_PREFS_KEY, JSON.stringify(prefs));
}

/** 控制台长正文/JSON 自动折叠默认阈值（行数，超过即折叠为紧凑摘要，0 表示关闭）。 */
export const DEFAULT_STREAM_AUTO_COLLAPSE_LINES = 24;
export const STREAM_AUTO_COLLAPSE_OPTIONS = [0, 12, 24, 40, 80] as const;

const STREAM_AUTO_COLLAPSE_KEY = "streamAutoCollapseLines";

/** 读取控制台长 JSON/正文自动折叠行数阈值（0 表示不自动折叠）。 */
export function readStreamAutoCollapseLines(): number {
  const raw = readPreference(STREAM_AUTO_COLLAPSE_KEY, "");
  if (!raw) return DEFAULT_STREAM_AUTO_COLLAPSE_LINES;
  const parsed = Number(raw);
  if (!Number.isFinite(parsed) || parsed < 0 || parsed > 1000) {
    return DEFAULT_STREAM_AUTO_COLLAPSE_LINES;
  }
  return Math.round(parsed);
}

/** 持久化保存控制台长 JSON/正文自动折叠行数阈值。 */
export function writeStreamAutoCollapseLines(lines: number) {
  const safe =
    Number.isFinite(lines) && lines >= 0 && lines <= 1000
      ? Math.round(lines)
      : DEFAULT_STREAM_AUTO_COLLAPSE_LINES;
  writePreference(STREAM_AUTO_COLLAPSE_KEY, String(safe));
}

export const DEFAULT_ANDROID_MIRROR_WIDTH = 340;
export const MIN_ANDROID_MIRROR_WIDTH = 260;
export const MAX_ANDROID_MIRROR_WIDTH = 580;

const ANDROID_MIRROR_WIDTH_KEY = "androidMirrorWidth";

/** 读取持久化保存的 Android 内嵌屏幕面板宽度（像素）。 */
export function readAndroidMirrorWidth(): number {
  const raw = readPreference(ANDROID_MIRROR_WIDTH_KEY, "");
  if (!raw) return DEFAULT_ANDROID_MIRROR_WIDTH;
  const parsed = Number(raw);
  if (!Number.isFinite(parsed)) return DEFAULT_ANDROID_MIRROR_WIDTH;
  return Math.max(
    MIN_ANDROID_MIRROR_WIDTH,
    Math.min(MAX_ANDROID_MIRROR_WIDTH, Math.round(parsed)),
  );
}

/** 持久化保存 Android 内嵌屏幕面板宽度（像素）。 */
export function writeAndroidMirrorWidth(width: number) {
  const clamped = Math.max(
    MIN_ANDROID_MIRROR_WIDTH,
    Math.min(MAX_ANDROID_MIRROR_WIDTH, Math.round(width)),
  );
  writePreference(ANDROID_MIRROR_WIDTH_KEY, String(clamped));
}

const ANDROID_ADB_PORT_KEY = "androidAdbPort";

/** 读取可选的自定义 ADB Server 端口（null 表示自动探测环境变量 / Shell 配置 / 运行中的 ADB 进程）。 */
export function readAndroidAdbPort(): number | null {
  const raw = readPreference(ANDROID_ADB_PORT_KEY, "").trim();
  if (!raw) return null;
  const parsed = Number(raw);
  if (!Number.isInteger(parsed) || parsed < 1 || parsed > 65535) return null;
  return parsed;
}

/** 持久化保存自定义 ADB Server 端口（传 null 恢复自动探测）。 */
export function writeAndroidAdbPort(port: number | null) {
  if (port == null || !Number.isInteger(port) || port < 1 || port > 65535) {
    writePreference(ANDROID_ADB_PORT_KEY, "");
    return;
  }
  writePreference(ANDROID_ADB_PORT_KEY, String(port));
}

const LAST_WIRELESS_HOST_KEY = "androidWirelessLastHost";

/** 读取最近一次手动无线调试输入的局域网 IP / 主机名，便于下次快速补填端口。 */
export function readLastWirelessHost(): string {
  return readPreference(LAST_WIRELESS_HOST_KEY, "").trim();
}

/** 持久化保存最近一次无线调试设备 IP / 主机名（自动剥离端口号）。 */
export function writeLastWirelessHost(endpointOrHost: string) {
  const trimmed = endpointOrHost.trim();
  if (!trimmed) return;
  let host = trimmed;
  if (trimmed.startsWith("[")) {
    const end = trimmed.indexOf("]");
    if (end > 1) host = trimmed.slice(0, end + 1);
  } else {
    const idx = trimmed.lastIndexOf(":");
    if (idx > 0) host = trimmed.slice(0, idx);
  }
  if (host.length <= 128) {
    writePreference(LAST_WIRELESS_HOST_KEY, host);
  }
}

const STREAM_AUTO_LOAD_BODY_KEY = "streamAutoLoadBody";

/** 读取控制台实时会话是否默认自动拉取 ≤128 KB 远端小正文（默认开启）。 */
export function readStreamAutoLoadBody(): boolean {
  return readPreference(STREAM_AUTO_LOAD_BODY_KEY, "1") !== "0";
}

/** 持久化保存控制台实时会话自动拉取小正文开关。 */
export function writeStreamAutoLoadBody(enabled: boolean) {
  writePreference(STREAM_AUTO_LOAD_BODY_KEY, enabled ? "1" : "0");
}

const ANDROID_SCREENSHOT_AUTO_SAVE_KEY = "androidScreenshotAutoSave";
const ANDROID_SCREENSHOT_DIR_KEY = "androidScreenshotDir";

/** 读取 Android 投屏截图时是否自动保存 PNG 到本地目录（默认开启，并保留剪贴板复制）。 */
export function readAndroidScreenshotAutoSave(): boolean {
  return readPreference(ANDROID_SCREENSHOT_AUTO_SAVE_KEY, "1") !== "0";
}

/** 持久化保存 Android 投屏截图自动保存开关。 */
export function writeAndroidScreenshotAutoSave(enabled: boolean) {
  writePreference(ANDROID_SCREENSHOT_AUTO_SAVE_KEY, enabled ? "1" : "0");
}

/** 读取 Android 投屏截图自定义保存目录（空字符串表示使用系统默认下载目录）。 */
export function readAndroidScreenshotDir(): string {
  return readPreference(ANDROID_SCREENSHOT_DIR_KEY, "").trim();
}

/** 持久化保存 Android 投屏截图保存目录（空字符串恢复默认下载目录）。 */
export function writeAndroidScreenshotDir(dir: string) {
  writePreference(ANDROID_SCREENSHOT_DIR_KEY, dir.trim());
}
