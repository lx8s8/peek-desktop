import type { OptionalRequestColumn } from "../../lib/preferences";

export const HOST_TONE_COUNT = 6;

/** 地址列在窄容器下保留的最低舒适宽度，确保接口名不被次要列挤没。 */
export const MIN_URL_COMFORT_WIDTH = 220;

/** 小于该容器宽度时，行首短域名胶囊进一步收拢为纯色圆点。 */
export const NARROW_TABLE_THRESHOLD = 460;

/** 右侧列配置按钮预留内边距。 */
const TABLE_RIGHT_GUTTER = 26;

/** 窄屏时按从低到高优先级自动临时折叠的次要列顺序。 */
const RESPONSIVE_COLLAPSE_ORDER: OptionalRequestColumn[] = [
  "waterfall",
  "startedAt",
  "responseBytes",
  "source",
  "host",
  "durationMs",
];

/** 常见二级公共后缀，用于跨根域展示短域名时避免误裁成纯公共后缀。 */
const SECOND_LEVEL_TLDS = new Set([
  "co",
  "com",
  "net",
  "org",
  "gov",
  "edu",
  "ac",
  "mil",
]);

export interface UrlDisplayParts {
  host: string;
  path: string;
  pathname: string;
  dirPrefix: string;
  endpoint: string;
  query: string;
}

export interface HostDisplayInfo {
  host: string;
  shortLabel: string;
  toneIndex: number;
}

export interface ResponsiveColumnsResult {
  visible: Record<OptionalRequestColumn, boolean>;
  autoHidden: OptionalRequestColumn[];
  isNarrow: boolean;
}

/** 将路径拆分为弱化目录前缀与加粗末段接口名，便于长 URL 快速定位接口。 */
function splitPathname(pathname: string): {
  dirPrefix: string;
  endpoint: string;
} {
  if (!pathname || pathname === "/") {
    return { dirPrefix: "", endpoint: "/" };
  }
  const hasTrailingSlash = pathname.length > 1 && pathname.endsWith("/");
  const trimmed = hasTrailingSlash ? pathname.slice(0, -1) : pathname;
  const lastSlash = trimmed.lastIndexOf("/");
  if (lastSlash < 0) {
    return { dirPrefix: "", endpoint: pathname };
  }
  const dirPrefix = pathname.slice(0, lastSlash + 1);
  const endpoint = pathname.slice(lastSlash + 1);
  if (!endpoint) {
    return { dirPrefix: "", endpoint: pathname };
  }
  return { dirPrefix, endpoint };
}

/** 将完整 URL 拆分为 Host、目录前缀、末段接口名与 Query，兼顾扫读效率与筛选操作。 */
export function splitUrlDisplay(raw: string): UrlDisplayParts {
  try {
    const parsed = new URL(raw);
    const pathname = parsed.pathname || "/";
    const query = `${parsed.search}${parsed.hash}`;
    const path = `${pathname}${query}` || "/";
    const { dirPrefix, endpoint } = splitPathname(pathname);
    return {
      host: parsed.host,
      path,
      pathname,
      dirPrefix,
      endpoint,
      query,
    };
  } catch {
    return {
      host: "",
      path: raw,
      pathname: raw,
      dirPrefix: "",
      endpoint: raw,
      query: "",
    };
  }
}

/** 拆分主机名与端口（兼容 IPv6 字面量如 [::1]:8080）。 */
function parseHostPort(host: string): { hostname: string; port: string } {
  if (host.startsWith("[")) {
    const closeIdx = host.indexOf("]");
    if (closeIdx >= 0) {
      const hostname = host.slice(0, closeIdx + 1);
      const rest = host.slice(closeIdx + 1);
      return {
        hostname,
        port: rest.startsWith(":") ? rest.slice(1) : "",
      };
    }
  }
  const colonIdx = host.lastIndexOf(":");
  if (colonIdx > 0 && /^\d+$/.test(host.slice(colonIdx + 1))) {
    return {
      hostname: host.slice(0, colonIdx),
      port: host.slice(colonIdx + 1),
    };
  }
  return { hostname: host, port: "" };
}

/** 判断主机名是否为 IPv4、IPv6 或 localhost，避免按普通域名段错误裁剪。 */
function isIpOrLocalhost(hostname: string): boolean {
  const lower = hostname.toLowerCase();
  if (lower === "localhost" || lower.startsWith("[")) return true;
  return /^\d{1,3}(\.\d{1,3}){3}$/.test(lower);
}

/** 对非共享后缀的普通域名移除顶级后缀，保留具辨识度的核心段。 */
function stripTld(hostname: string): string {
  if (isIpOrLocalhost(hostname)) return hostname;
  const parts = hostname.split(".").filter(Boolean);
  if (parts.length <= 2) return hostname;
  const last = parts[parts.length - 1].toLowerCase();
  const prev = parts[parts.length - 2].toLowerCase();
  if (parts.length >= 4 && last.length === 2 && SECOND_LEVEL_TLDS.has(prev)) {
    return parts.slice(0, -2).join(".");
  }
  return parts.slice(0, -1).join(".");
}

/** 对未收录在会话域名列表中的 host 计算确定性色标索引。 */
function hashToneIndex(host: string): number {
  let hash = 0;
  const normalized = host.toLowerCase();
  for (let i = 0; i < normalized.length; i++) {
    hash = (hash * 31 + normalized.charCodeAt(i)) >>> 0;
  }
  return hash % HOST_TONE_COUNT;
}

/**
 * 为多域名会话构建统一的色标与短标签映射：
 * - 顶部域名筛选芯片与列表行共享同一色标顺序；
 * - 若所有域名共享公共后缀（如 api.epaydev.xyz 与 web.epaydev.xyz），自动裁剪为差异前缀（api / web）；
 * - 若跨不同根域，自动去除 TLD 并在发生碰撞时保留原主机名。
 */
export function buildHostDisplayMap(
  hosts: string[],
): Map<string, HostDisplayInfo> {
  const uniqueHosts: string[] = [];
  const seen = new Set<string>();
  for (const raw of hosts) {
    const trimmed = raw.trim();
    if (!trimmed) continue;
    const key = trimmed.toLowerCase();
    if (!seen.has(key)) {
      seen.add(key);
      uniqueHosts.push(trimmed);
    }
  }

  const parsed = uniqueHosts.map((host) => {
    const { hostname, port } = parseHostPort(host);
    return {
      host,
      key: host.toLowerCase(),
      hostname,
      port,
      isSpecial: isIpOrLocalhost(hostname),
      labels: hostname.split(".").filter(Boolean),
    };
  });

  const shortByKey = new Map<string, string>();
  const allSamePort =
    parsed.length > 0 && parsed.every((item) => item.port === parsed[0].port);

  // 优先尝试公共后缀裁剪（仅在多域名且全部为标准多段域名时生效）
  let usedCommonSuffix = false;
  if (
    parsed.length > 1 &&
    parsed.every((item) => !item.isSpecial && item.labels.length >= 2)
  ) {
    const minLen = Math.min(...parsed.map((item) => item.labels.length));
    let commonSuffixLen = 0;
    for (let offset = 1; offset <= minLen; offset++) {
      const ref =
        parsed[0].labels[parsed[0].labels.length - offset].toLowerCase();
      const matched = parsed.every(
        (item) =>
          item.labels[item.labels.length - offset].toLowerCase() === ref,
      );
      if (!matched) break;
      commonSuffixLen = offset;
    }

    // 至少共享两段（如 epaydev.xyz），才裁剪公共后缀并确保差异可读且无碰撞
    if (commonSuffixLen >= 2) {
      const candidates = new Map<string, string>();
      const usedLabels = new Set<string>();
      let hasCollision = false;
      let anyShortened = false;

      for (const item of parsed) {
        const prefixParts = item.labels.slice(
          0,
          item.labels.length - commonSuffixLen,
        );
        // 裸根域（如 epaydev.xyz 与 api.epaydev.xyz 并存）取主域首段（epaydev）避免为空
        const base =
          prefixParts.length > 0 ? prefixParts.join(".") : item.labels[0];
        const label = !allSamePort && item.port ? `${base}:${item.port}` : base;
        if (label.length < item.host.length) anyShortened = true;
        const lowerLabel = label.toLowerCase();
        if (usedLabels.has(lowerLabel)) {
          hasCollision = true;
          break;
        }
        usedLabels.add(lowerLabel);
        candidates.set(item.key, label);
      }

      if (!hasCollision && anyShortened) {
        usedCommonSuffix = true;
        for (const [key, label] of candidates) {
          shortByKey.set(key, label);
        }
      }
    }
  }

  // 跨不同根域或含 IP 场景：对普通域名去除 TLD，碰撞时回退完整域名
  if (!usedCommonSuffix) {
    const rawCandidates = parsed.map((item) => {
      const base = stripTld(item.hostname);
      const label = !allSamePort && item.port ? `${base}:${item.port}` : base;
      return { item, label };
    });
    const counts = new Map<string, number>();
    for (const entry of rawCandidates) {
      const k = entry.label.toLowerCase();
      counts.set(k, (counts.get(k) ?? 0) + 1);
    }
    for (const { item, label } of rawCandidates) {
      const dup = (counts.get(label.toLowerCase()) ?? 0) > 1;
      shortByKey.set(item.key, dup ? item.host : label);
    }
  }

  const result = new Map<string, HostDisplayInfo>();
  parsed.forEach((item, index) => {
    result.set(item.key, {
      host: item.host,
      shortLabel: shortByKey.get(item.key) ?? item.host,
      toneIndex: index % HOST_TONE_COUNT,
    });
  });
  return result;
}

/** 解析单个域名的色标与短标签；未出现在会话列表时提供稳定兜底。 */
export function resolveHostDisplay(
  host: string,
  map: Map<string, HostDisplayInfo>,
): HostDisplayInfo {
  const key = host.toLowerCase();
  const found = map.get(key);
  if (found) return found;
  const { hostname, port } = parseHostPort(host);
  const base = stripTld(hostname);
  return {
    host,
    shortLabel: port ? `${base}:${port}` : base,
    toneIndex: hashToneIndex(host),
  };
}

/**
 * 按容器实测宽度计算有效可见列：
 * - 当容器未测量（width <= 0，如测试环境或首次挂载前）时原样返回用户配置；
 * - 当容器较窄导致地址列宽度低于舒适阈值时，按优先级临时折叠次要列，拉宽后自动恢复。
 */
export function computeResponsiveColumns(
  userVisible: Record<OptionalRequestColumn, boolean>,
  widths: Record<string, number>,
  defaultWidths: Record<string, number>,
  containerWidth: number,
): ResponsiveColumnsResult {
  const visible: Record<OptionalRequestColumn, boolean> = { ...userVisible };
  const autoHidden: OptionalRequestColumn[] = [];

  if (containerWidth <= 0) {
    return { visible, autoHidden, isNarrow: false };
  }

  const colWidth = (id: string) => widths[id] ?? defaultWidths[id] ?? 70;
  let fixedWidth = colWidth("method") + colWidth("status") + TABLE_RIGHT_GUTTER;
  for (const col of RESPONSIVE_COLLAPSE_ORDER) {
    if (visible[col]) fixedWidth += colWidth(col);
  }

  for (const col of RESPONSIVE_COLLAPSE_ORDER) {
    if (containerWidth - fixedWidth >= MIN_URL_COMFORT_WIDTH) break;
    if (!visible[col]) continue;
    visible[col] = false;
    autoHidden.push(col);
    fixedWidth -= colWidth(col);
  }

  return {
    visible,
    autoHidden,
    isNarrow: containerWidth < NARROW_TABLE_THRESHOLD,
  };
}
