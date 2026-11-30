import { describe, expect, it } from "vitest";
import {
  DEFAULT_OPTIONAL_COLUMNS,
  DEFAULT_REQUEST_COLUMN_WIDTHS,
} from "../../lib/preferences";
import {
  buildHostDisplayMap,
  computeResponsiveColumns,
  resolveHostDisplay,
  splitUrlDisplay,
} from "./urlDisplay";

describe("splitUrlDisplay", () => {
  it("将长接口路径拆分为目录前缀、末段接口名与查询参数", () => {
    const parts = splitUrlDisplay(
      "https://api.epaydev.xyz/capi/transfer/v2/withdraw/getSupportChannel?channelCurrency=USD&category=3",
    );
    expect(parts).toEqual({
      host: "api.epaydev.xyz",
      path: "/capi/transfer/v2/withdraw/getSupportChannel?channelCurrency=USD&category=3",
      pathname: "/capi/transfer/v2/withdraw/getSupportChannel",
      dirPrefix: "/capi/transfer/v2/withdraw/",
      endpoint: "getSupportChannel",
      query: "?channelCurrency=USD&category=3",
    });
  });

  it("妥善处理根路径、尾斜杠与非法 URL", () => {
    expect(splitUrlDisplay("https://api.epaydev.xyz/")).toMatchObject({
      dirPrefix: "",
      endpoint: "/",
      query: "",
    });
    expect(splitUrlDisplay("https://api.epaydev.xyz/v1/users/")).toMatchObject({
      dirPrefix: "/v1/",
      endpoint: "users/",
    });
    expect(splitUrlDisplay("not-a-url")).toEqual({
      host: "",
      path: "not-a-url",
      pathname: "not-a-url",
      dirPrefix: "",
      endpoint: "not-a-url",
      query: "",
    });
  });
});

describe("buildHostDisplayMap", () => {
  it("多域名共享根域后缀时裁剪为差异前缀并分配稳定色标", () => {
    const map = buildHostDisplayMap([
      "api.epaydev.xyz",
      "web.epaydev.xyz",
      "auth.epaydev.xyz",
    ]);
    expect(resolveHostDisplay("api.epaydev.xyz", map)).toEqual({
      host: "api.epaydev.xyz",
      shortLabel: "api",
      toneIndex: 0,
    });
    expect(resolveHostDisplay("web.epaydev.xyz", map)).toEqual({
      host: "web.epaydev.xyz",
      shortLabel: "web",
      toneIndex: 1,
    });
    expect(resolveHostDisplay("auth.epaydev.xyz", map)).toEqual({
      host: "auth.epaydev.xyz",
      shortLabel: "auth",
      toneIndex: 2,
    });
  });

  it("主域与子域并存时保留裸域首段且不发生碰撞", () => {
    const map = buildHostDisplayMap(["epaydev.xyz", "api.epaydev.xyz"]);
    expect(resolveHostDisplay("epaydev.xyz", map).shortLabel).toBe("epaydev");
    expect(resolveHostDisplay("api.epaydev.xyz", map).shortLabel).toBe("api");
  });

  it("跨不同根域时去掉 TLD 并在端口不同或碰撞时保留区分信息", () => {
    const cross = buildHostDisplayMap(["api.epaydev.xyz", "cdn.sentry.io"]);
    expect(resolveHostDisplay("api.epaydev.xyz", cross).shortLabel).toBe(
      "api.epaydev",
    );
    expect(resolveHostDisplay("cdn.sentry.io", cross).shortLabel).toBe(
      "cdn.sentry",
    );

    const collide = buildHostDisplayMap(["api.demo.com", "api.demo.cn"]);
    expect(resolveHostDisplay("api.demo.com", collide).shortLabel).toBe(
      "api.demo.com",
    );
    expect(resolveHostDisplay("api.demo.cn", collide).shortLabel).toBe(
      "api.demo.cn",
    );

    const ports = buildHostDisplayMap(["localhost:3000", "localhost:8080"]);
    expect(resolveHostDisplay("localhost:3000", ports).shortLabel).toBe(
      "localhost:3000",
    );
    expect(resolveHostDisplay("localhost:8080", ports).shortLabel).toBe(
      "localhost:8080",
    );
  });
});

describe("computeResponsiveColumns", () => {
  it("未测量宽度或宽屏时保留用户配置的全部可见列", () => {
    expect(
      computeResponsiveColumns(
        DEFAULT_OPTIONAL_COLUMNS,
        DEFAULT_REQUEST_COLUMN_WIDTHS,
        DEFAULT_REQUEST_COLUMN_WIDTHS,
        0,
      ),
    ).toEqual({
      visible: DEFAULT_OPTIONAL_COLUMNS,
      autoHidden: [],
      isNarrow: false,
    });

    expect(
      computeResponsiveColumns(
        DEFAULT_OPTIONAL_COLUMNS,
        DEFAULT_REQUEST_COLUMN_WIDTHS,
        DEFAULT_REQUEST_COLUMN_WIDTHS,
        900,
      ),
    ).toEqual({
      visible: DEFAULT_OPTIONAL_COLUMNS,
      autoHidden: [],
      isNarrow: false,
    });
  });

  it("窄容器下按优先级自动折叠次要列以保证地址列可读宽度", () => {
    const res = computeResponsiveColumns(
      DEFAULT_OPTIONAL_COLUMNS,
      DEFAULT_REQUEST_COLUMN_WIDTHS,
      DEFAULT_REQUEST_COLUMN_WIDTHS,
      440,
    );
    expect(res.isNarrow).toBe(true);
    expect(res.visible.waterfall).toBe(false);
    expect(res.visible.startedAt).toBe(false);
    expect(res.visible.responseBytes).toBe(false);
    expect(res.visible.durationMs).toBe(true);
    expect(res.autoHidden).toEqual(["waterfall", "startedAt", "responseBytes"]);

    const ultraNarrow = computeResponsiveColumns(
      DEFAULT_OPTIONAL_COLUMNS,
      DEFAULT_REQUEST_COLUMN_WIDTHS,
      DEFAULT_REQUEST_COLUMN_WIDTHS,
      390,
    );
    expect(ultraNarrow.visible.durationMs).toBe(false);
    expect(ultraNarrow.autoHidden).toEqual([
      "waterfall",
      "startedAt",
      "responseBytes",
      "durationMs",
    ]);
  });
});
