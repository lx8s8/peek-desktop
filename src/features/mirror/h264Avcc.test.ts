import { describe, expect, it } from "vitest";
import {
  ANDROID_KEY_ACTION_DOWN,
  ANDROID_META_CTRL_ON,
  ANDROID_META_SHIFT_ON,
  ANDROID_MOTION_ACTION_DOWN,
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
  SCRCPY_MSG_BACK_OR_SCREEN_ON,
  SCRCPY_MSG_INJECT_KEYCODE,
  SCRCPY_MSG_INJECT_SCROLL,
  SCRCPY_MSG_INJECT_TEXT,
  SCRCPY_MSG_INJECT_TOUCH,
  SCRCPY_MSG_RESET_VIDEO,
  SCRCPY_MSG_ROTATE_DEVICE,
  SCRCPY_MSG_SET_CLIPBOARD,
  splitAnnexBNals,
} from "./h264Avcc";

describe("H.264 Annex-B 与 AVCC 转换器", () => {
  it("能够切分混合 3 字节与 4 字节起始码并构造标准 avcC 配置块", () => {
    const sps = new Uint8Array([0x67, 0x42, 0xc0, 0x28, 0xda, 0x01]);
    const pps = new Uint8Array([0x68, 0xce, 0x3c, 0x80]);
    const annexB = new Uint8Array([
      0x00,
      0x00,
      0x00,
      0x01,
      ...sps,
      0x00,
      0x00,
      0x01,
      ...pps,
    ]);

    const nals = splitAnnexBNals(annexB);
    expect(nals).toHaveLength(2);
    expect(bytesEqual(nals[0], sps)).toBe(true);
    expect(bytesEqual(nals[1], pps)).toBe(true);

    const avcc = buildAvccFromConfig(annexB);
    expect(avcc).not.toBeNull();
    expect(avcc!.codec).toBe("avc1.42c028");
    expect(avcc!.spsCount).toBe(1);
    expect(avcc!.ppsCount).toBe(1);
    // 6B header + (2 + 6) SPS + 1B ppsCount + (2 + 4) PPS = 21B
    expect(avcc!.description.length).toBe(21);
    expect(avcc!.description[0]).toBe(1);
    expect(avcc!.description[4]).toBe(0xff);
    expect(avcc!.description[5]).toBe(0xe1);

    const prefixed = annexBToLengthPrefixed(annexB);
    const dv = new DataView(prefixed.buffer);
    expect(dv.getUint32(0, false)).toBe(sps.length);
    expect(dv.getUint32(4 + sps.length, false)).toBe(pps.length);
  });

  it("解析后端 WebSocket 下发的视频帧头与标志位", () => {
    const buf = new ArrayBuffer(14);
    const dv = new DataView(buf);
    dv.setUint8(0, 0x01);
    dv.setUint8(1, 0x03); // config + keyframe
    dv.setUint32(2, 0, false);
    dv.setUint32(6, 987654, false);
    new Uint8Array(buf, 10).set([0xaa, 0xbb, 0xcc, 0xdd]);

    const parsed = parseWsVideoFrame(buf);
    expect(parsed).not.toBeNull();
    expect(parsed!.isConfig).toBe(true);
    expect(parsed!.isKeyFrame).toBe(true);
    expect(parsed!.ptsUs).toBe(987654);
    expect(Array.from(parsed!.payload)).toEqual([0xaa, 0xbb, 0xcc, 0xdd]);

    const metaBuf = new ArrayBuffer(9);
    const mdv = new DataView(metaBuf);
    mdv.setUint8(0, 0x02);
    mdv.setUint32(1, 486, false);
    mdv.setUint32(5, 1080, false);
    expect(parseWsSessionMeta(metaBuf)).toEqual({ width: 486, height: 1080 });
  });
});

describe("scrcpy v3.2 控制协议编码器", () => {
  it("精确编码触控、滚轮、按键、文本、返回、中文剪贴板粘贴与旋转报文", () => {
    const touchDown = encodeTouchEvent({
      action: ANDROID_MOTION_ACTION_DOWN,
      x: 540,
      y: 1200,
      screenWidth: 1080,
      screenHeight: 2400,
    });
    expect(touchDown.byteLength).toBe(32);
    const td = new DataView(touchDown.buffer);
    expect(td.getUint8(0)).toBe(SCRCPY_MSG_INJECT_TOUCH);
    expect(td.getUint8(1)).toBe(ANDROID_MOTION_ACTION_DOWN);
    expect(td.getInt32(10, false)).toBe(540);
    expect(td.getInt32(14, false)).toBe(1200);
    expect(td.getUint16(18, false)).toBe(1080);
    expect(td.getUint16(20, false)).toBe(2400);
    expect(td.getUint16(22, false)).toBe(0xffff);

    const touchUp = encodeTouchEvent({
      action: ANDROID_MOTION_ACTION_UP,
      x: 540,
      y: 1200,
      screenWidth: 1080,
      screenHeight: 2400,
    });
    expect(new DataView(touchUp.buffer).getUint16(22, false)).toBe(0);
    expect(new DataView(touchUp.buffer).getInt32(28, false)).toBe(0);

    const scroll = encodeScrollEvent({
      x: 300,
      y: 400,
      screenWidth: 1080,
      screenHeight: 2400,
      hScroll: 0,
      vScroll: -0.5,
    });
    expect(scroll.byteLength).toBe(21);
    const sd = new DataView(scroll.buffer);
    expect(sd.getUint8(0)).toBe(SCRCPY_MSG_INJECT_SCROLL);
    expect(sd.getInt16(15, false)).toBe(-16384);

    const key = encodeKeycodeEvent(
      ANDROID_KEY_ACTION_DOWN,
      66,
      0,
      ANDROID_META_CTRL_ON,
    );
    expect(key.byteLength).toBe(14);
    const kd = new DataView(key.buffer);
    expect(kd.getUint8(0)).toBe(SCRCPY_MSG_INJECT_KEYCODE);
    expect(kd.getInt32(2, false)).toBe(66);
    expect(kd.getInt32(10, false)).toBe(ANDROID_META_CTRL_ON);

    const textMsg = encodeInjectText("Hi!");
    expect(textMsg.byteLength).toBe(8);
    expect(textMsg[0]).toBe(SCRCPY_MSG_INJECT_TEXT);
    expect(new DataView(textMsg.buffer).getUint32(1, false)).toBe(3);

    const clip = encodeSetClipboardPaste("你好Peek", 42n, true);
    const utf8Len = new TextEncoder().encode("你好Peek").length;
    expect(clip.byteLength).toBe(14 + utf8Len);
    const cd = new DataView(clip.buffer);
    expect(cd.getUint8(0)).toBe(SCRCPY_MSG_SET_CLIPBOARD);
    expect(cd.getBigUint64(1, false)).toBe(42n);
    expect(cd.getUint8(9)).toBe(1);
    expect(cd.getUint32(10, false)).toBe(utf8Len);

    expect(Array.from(encodeBackOrScreenOn(0))).toEqual([
      SCRCPY_MSG_BACK_OR_SCREEN_ON,
      0,
    ]);
    expect(Array.from(encodeRotateDevice())).toEqual([
      SCRCPY_MSG_ROTATE_DEVICE,
    ]);
    expect(Array.from(encodeResetVideo())).toEqual([SCRCPY_MSG_RESET_VIDEO]);
  });

  it("正确映射常用浏览器按键与组合修饰键至 Android KeyEvent", () => {
    expect(
      mapBrowserKeyToAndroidKeycode({
        code: "Enter",
        key: "Enter",
        shiftKey: false,
        ctrlKey: false,
        altKey: false,
        metaKey: false,
      }),
    ).toEqual({ keycode: 66, metaState: 0 });

    expect(
      mapBrowserKeyToAndroidKeycode({
        code: "KeyA",
        key: "a",
        shiftKey: true,
        ctrlKey: true,
        altKey: false,
        metaKey: false,
      }),
    ).toEqual({
      keycode: 29,
      metaState: ANDROID_META_SHIFT_ON | ANDROID_META_CTRL_ON,
    });
  });
});
