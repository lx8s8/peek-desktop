/**
 * H.264 Annex-B <-> AVCC 封装转换器与 scrcpy v3.2 控制协议编码器。
 * 供前端 WebCodecs VideoDecoder 硬件解码及 Android 鼠键/中文粘贴交互使用。
 */

export interface AvccConfig {
  codec: string;
  description: Uint8Array;
  spsCount: number;
  ppsCount: number;
}

export interface ParsedWsVideoFrame {
  isConfig: boolean;
  isKeyFrame: boolean;
  ptsUs: number;
  payload: Uint8Array;
}

export interface ParsedWsSessionMeta {
  width: number;
  height: number;
}

/** 解析后端 WebSocket 下发的分辨率同步帧：[0x02, width(u32 BE), height(u32 BE)]。 */
export function parseWsSessionMeta(
  buffer: ArrayBuffer,
): ParsedWsSessionMeta | null {
  if (buffer.byteLength !== 9) return null;
  const view = new DataView(buffer);
  if (view.getUint8(0) !== 0x02) return null;
  const width = view.getUint32(1, false);
  const height = view.getUint32(5, false);
  if (width === 0 || height === 0) return null;
  return { width, height };
}

/** 解析后端 WebSocket 下发的二进制视频帧：[0x01, flags, pts_us(u64 BE), payload...]。 */
export function parseWsVideoFrame(
  buffer: ArrayBuffer,
): ParsedWsVideoFrame | null {
  if (buffer.byteLength <= 10) return null;
  const view = new DataView(buffer);
  if (view.getUint8(0) !== 0x01) return null;
  const flags = view.getUint8(1);
  const ptsHi = view.getUint32(2, false);
  const ptsLo = view.getUint32(6, false);
  const ptsUs = ptsHi * 0x1_0000_0000 + ptsLo;
  return {
    isConfig: (flags & 0x01) !== 0,
    isKeyFrame: (flags & 0x02) !== 0,
    ptsUs,
    payload: new Uint8Array(buffer, 10),
  };
}

/** 按 3 字节 (00 00 01) 与 4 字节 (00 00 00 01) Annex-B 起始码切分所有非空 NAL 单元。 */
export function splitAnnexBNals(data: Uint8Array): Uint8Array[] {
  const nals: Uint8Array[] = [];
  const len = data.length;
  let i = 0;

  const findStartCode = (
    from: number,
  ): { pos: number; size: number } | null => {
    for (let idx = from; idx + 2 < len; idx++) {
      if (data[idx] === 0x00 && data[idx + 1] === 0x00) {
        if (data[idx + 2] === 0x01) {
          return { pos: idx, size: 3 };
        }
        if (idx + 3 < len && data[idx + 2] === 0x00 && data[idx + 3] === 0x01) {
          return { pos: idx, size: 4 };
        }
      }
    }
    return null;
  };

  let cur = findStartCode(i);
  if (!cur) {
    return data.length > 0 ? [data] : [];
  }

  while (cur) {
    const nalStart = cur.pos + cur.size;
    const next = findStartCode(nalStart);
    const nalEnd = next ? next.pos : len;
    if (nalEnd > nalStart) {
      nals.push(data.subarray(nalStart, nalEnd));
    }
    cur = next;
  }
  return nals;
}

/** 从 Annex-B 配置帧中提取 SPS/PPS，构造 ISO/IEC 14496-15 avcC 描述块与 avc1 codec 串。 */
export function buildAvccFromConfig(data: Uint8Array): AvccConfig | null {
  const nals = splitAnnexBNals(data);
  const spsList: Uint8Array[] = [];
  const ppsList: Uint8Array[] = [];
  for (const nal of nals) {
    const nalType = nal[0] & 0x1f;
    if (nalType === 7 && nal.length >= 4) {
      spsList.push(nal);
    } else if (nalType === 8 && nal.length >= 1) {
      ppsList.push(nal);
    }
  }
  if (spsList.length === 0 || ppsList.length === 0) return null;

  const sps0 = spsList[0];
  const profileIdc = sps0[1];
  const profileCompat = sps0[2];
  const levelIdc = sps0[3];
  const hex2 = (n: number) => n.toString(16).padStart(2, "0");
  const codec = `avc1.${hex2(profileIdc)}${hex2(profileCompat)}${hex2(levelIdc)}`;

  const spsCount = Math.min(spsList.length, 31);
  const ppsCount = Math.min(ppsList.length, 255);
  let totalSize = 6 + 1;
  for (let i = 0; i < spsCount; i++) totalSize += 2 + spsList[i].length;
  for (let i = 0; i < ppsCount; i++) totalSize += 2 + ppsList[i].length;

  const out = new Uint8Array(totalSize);
  const view = new DataView(out.buffer);
  let offset = 0;
  out[offset++] = 1; // configurationVersion
  out[offset++] = profileIdc;
  out[offset++] = profileCompat;
  out[offset++] = levelIdc;
  out[offset++] = 0xff; // 6 bits reserved (111111) + 2 bits lengthSizeMinusOne (=3 => 4 bytes)
  out[offset++] = 0xe0 | spsCount; // 3 bits reserved (111) + 5 bits numOfSequenceParameterSets
  for (let i = 0; i < spsCount; i++) {
    const sps = spsList[i];
    view.setUint16(offset, sps.length, false);
    offset += 2;
    out.set(sps, offset);
    offset += sps.length;
  }
  out[offset++] = ppsCount;
  for (let i = 0; i < ppsCount; i++) {
    const pps = ppsList[i];
    view.setUint16(offset, pps.length, false);
    offset += 2;
    out.set(pps, offset);
    offset += pps.length;
  }
  return { codec, description: out, spsCount, ppsCount };
}

/** 将 Annex-B H.264 视频帧转换为 4 字节大端长度前缀格式（供 AVCC 模式 VideoDecoder 解码）。 */
export function annexBToLengthPrefixed(data: Uint8Array): Uint8Array {
  const nals = splitAnnexBNals(data);
  if (nals.length === 0) return new Uint8Array(0);
  let totalSize = 0;
  for (const nal of nals) {
    totalSize += 4 + nal.length;
  }
  const out = new Uint8Array(totalSize);
  const view = new DataView(out.buffer);
  let offset = 0;
  for (const nal of nals) {
    view.setUint32(offset, nal.length, false);
    offset += 4;
    out.set(nal, offset);
    offset += nal.length;
  }
  return out;
}

/** 比较两份二进制字节序列是否完全相同（用于检测设备旋转后 SPS/PPS 配置变更）。 */
export function bytesEqual(
  a: Uint8Array | null,
  b: Uint8Array | null,
): boolean {
  if (a === b) return true;
  if (!a || !b || a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

// === scrcpy v3.2 二进制控制协议编码器 ===

export const SCRCPY_MSG_INJECT_KEYCODE = 0;
export const SCRCPY_MSG_INJECT_TEXT = 1;
export const SCRCPY_MSG_INJECT_TOUCH = 2;
export const SCRCPY_MSG_INJECT_SCROLL = 3;
export const SCRCPY_MSG_BACK_OR_SCREEN_ON = 4;
export const SCRCPY_MSG_SET_CLIPBOARD = 9;
export const SCRCPY_MSG_ROTATE_DEVICE = 11;
export const SCRCPY_MSG_RESET_VIDEO = 17;

export const ANDROID_MOTION_ACTION_DOWN = 0;
export const ANDROID_MOTION_ACTION_UP = 1;
export const ANDROID_MOTION_ACTION_MOVE = 2;

export const ANDROID_KEY_ACTION_DOWN = 0;
export const ANDROID_KEY_ACTION_UP = 1;

export const ANDROID_KEYCODE_HOME = 3;
export const ANDROID_KEYCODE_BACK = 4;
export const ANDROID_KEYCODE_APP_SWITCH = 187;

export const ANDROID_META_ALT_ON = 0x02;
export const ANDROID_META_SHIFT_ON = 0x01;
export const ANDROID_META_CTRL_ON = 0x1000;
export const ANDROID_META_META_ON = 0x10000;

/** 使用 scrcpy 通用手指指针 ID (-1)，在所有 Android 版本上模拟单指点击和滑动最稳定。 */
const POINTER_ID_GENERIC_FINGER = 0xffff_ffff_ffff_ffffn;

function clampInt(val: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, Math.round(val)));
}

/** 编码触控事件（32 字节）：点击、拖动、抬起。 */
export function encodeTouchEvent(params: {
  action: number;
  x: number;
  y: number;
  screenWidth: number;
  screenHeight: number;
  pressure?: number;
  actionButton?: number;
  buttons?: number;
  pointerId?: bigint;
}): Uint8Array<ArrayBuffer> {
  const buf = new ArrayBuffer(32);
  const view = new DataView(buf);
  const w = clampInt(params.screenWidth, 1, 0xffff);
  const h = clampInt(params.screenHeight, 1, 0xffff);
  const x = clampInt(params.x, 0, w);
  const y = clampInt(params.y, 0, h);
  const pressureFloat =
    params.pressure ?? (params.action === ANDROID_MOTION_ACTION_UP ? 0 : 1);
  const pressureU16 = clampInt(
    Math.max(0, Math.min(1, pressureFloat)) * 0xffff,
    0,
    0xffff,
  );
  const pointerId = params.pointerId ?? POINTER_ID_GENERIC_FINGER;
  // 按 scrcpy v5 Controller.injectTouch 规范，手指触控事件不携带鼠标按键位
  const actionButton = params.actionButton ?? 0;
  const buttons = params.buttons ?? 0;

  view.setUint8(0, SCRCPY_MSG_INJECT_TOUCH);
  view.setUint8(1, params.action & 0xff);
  view.setBigUint64(2, pointerId, false);
  view.setInt32(10, x, false);
  view.setInt32(14, y, false);
  view.setUint16(18, w, false);
  view.setUint16(20, h, false);
  view.setUint16(22, pressureU16, false);
  view.setInt32(24, actionButton, false);
  view.setInt32(28, buttons, false);
  return new Uint8Array(buf);
}

/** 编码滚轮事件（21 字节）：hScroll / vScroll 范围 [-1.0, 1.0]，编码为有符号 16 位定点数。 */
export function encodeScrollEvent(params: {
  x: number;
  y: number;
  screenWidth: number;
  screenHeight: number;
  hScroll: number;
  vScroll: number;
  buttons?: number;
}): Uint8Array<ArrayBuffer> {
  const buf = new ArrayBuffer(21);
  const view = new DataView(buf);
  const w = clampInt(params.screenWidth, 1, 0xffff);
  const h = clampInt(params.screenHeight, 1, 0xffff);
  const toI16Fp = (v: number) => {
    const clamped = Math.max(-1, Math.min(1, v));
    return clamped < 0
      ? Math.max(-32768, Math.round(clamped * 32768))
      : Math.min(32767, Math.round(clamped * 32767));
  };

  view.setUint8(0, SCRCPY_MSG_INJECT_SCROLL);
  view.setInt32(1, clampInt(params.x, 0, w), false);
  view.setInt32(5, clampInt(params.y, 0, h), false);
  view.setUint16(9, w, false);
  view.setUint16(11, h, false);
  view.setInt16(13, toI16Fp(params.hScroll), false);
  view.setInt16(15, toI16Fp(params.vScroll), false);
  view.setInt32(17, params.buttons ?? 0, false);
  return new Uint8Array(buf);
}

/** 编码 Android 物理/功能按键事件（14 字节）。 */
export function encodeKeycodeEvent(
  action: number,
  keycode: number,
  repeat = 0,
  metaState = 0,
): Uint8Array<ArrayBuffer> {
  const buf = new ArrayBuffer(14);
  const view = new DataView(buf);
  view.setUint8(0, SCRCPY_MSG_INJECT_KEYCODE);
  view.setUint8(1, action & 0xff);
  view.setInt32(2, keycode, false);
  view.setInt32(6, repeat, false);
  view.setInt32(10, metaState, false);
  return new Uint8Array(buf);
}

/** 编码 ASCII 文本直接注入报文（5 + UTF-8 字节长度）。 */
export function encodeInjectText(text: string): Uint8Array<ArrayBuffer> {
  const encoded = new TextEncoder().encode(text);
  const out = new Uint8Array(new ArrayBuffer(5 + encoded.length));
  const view = new DataView(out.buffer);
  out[0] = SCRCPY_MSG_INJECT_TEXT;
  view.setUint32(1, encoded.length, false);
  out.set(encoded, 5);
  return out;
}

/** 编码返回或点亮屏幕事件（2 字节）。 */
export function encodeBackOrScreenOn(action: number): Uint8Array<ArrayBuffer> {
  return new Uint8Array([SCRCPY_MSG_BACK_OR_SCREEN_ON, action & 0xff]);
}

/** 编码剪贴板同步并立即粘贴报文（14 + UTF-8 字节长度），支持中文、表情及长文本输入。 */
export function encodeSetClipboardPaste(
  text: string,
  sequence: bigint,
  paste = true,
): Uint8Array<ArrayBuffer> {
  const encoded = new TextEncoder().encode(text);
  const out = new Uint8Array(new ArrayBuffer(14 + encoded.length));
  const view = new DataView(out.buffer);
  out[0] = SCRCPY_MSG_SET_CLIPBOARD;
  view.setBigUint64(1, sequence, false);
  out[9] = paste ? 1 : 0;
  view.setUint32(10, encoded.length, false);
  out.set(encoded, 14);
  return out;
}

/** 编码请求旋转设备方向报文（1 字节）。 */
export function encodeRotateDevice(): Uint8Array<ArrayBuffer> {
  return new Uint8Array([SCRCPY_MSG_ROTATE_DEVICE]);
}

/** 编码请求重置视频流补发关键帧报文（1 字节）。 */
export function encodeResetVideo(): Uint8Array<ArrayBuffer> {
  return new Uint8Array([SCRCPY_MSG_RESET_VIDEO]);
}

const KEY_CODE_MAP: Record<string, number> = {
  Enter: 66,
  NumpadEnter: 160,
  Backspace: 67,
  Delete: 112,
  Tab: 61,
  Escape: 111,
  Space: 62,
  ArrowUp: 19,
  ArrowDown: 20,
  ArrowLeft: 21,
  ArrowRight: 22,
  Home: 122,
  End: 123,
  PageUp: 92,
  PageDown: 93,
};

/** 将浏览器 KeyboardEvent 映射为 Android KeyEvent 键码与修饰位。 */
export function mapBrowserKeyToAndroidKeycode(event: {
  code: string;
  key: string;
  shiftKey: boolean;
  ctrlKey: boolean;
  altKey: boolean;
  metaKey: boolean;
}): { keycode: number; metaState: number } | null {
  let metaState = 0;
  if (event.shiftKey) metaState |= ANDROID_META_SHIFT_ON;
  if (event.altKey) metaState |= ANDROID_META_ALT_ON;
  if (event.ctrlKey || event.metaKey) metaState |= ANDROID_META_CTRL_ON;

  const direct = KEY_CODE_MAP[event.code] ?? KEY_CODE_MAP[event.key];
  if (direct != null) {
    return { keycode: direct, metaState };
  }

  // 字母键 A-Z（支持 Ctrl/Cmd+A/C/X/Z 等快捷键）
  if (/^Key[A-Z]$/.test(event.code)) {
    const ch = event.code.charCodeAt(3);
    return { keycode: 29 + (ch - 65), metaState };
  }
  // 数字键 0-9
  if (/^Digit[0-9]$/.test(event.code)) {
    const ch = event.code.charCodeAt(5);
    return { keycode: 7 + (ch - 48), metaState };
  }
  return null;
}
