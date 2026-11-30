use super::{ExternalWindowInfo, LogicalRect, is_likely_emulator};
use std::{
    collections::HashMap,
    ffi::{CStr, c_char, c_double, c_int, c_void},
    process::Command,
    ptr,
};
use tauri::{AppHandle, Manager};

type CFTypeRef = *const c_void;
type CFArrayRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFStringRef = *const c_void;
type CFNumberRef = *const c_void;
type CFBooleanRef = *const c_void;
type CFAllocatorRef = *const c_void;
type AXUIElementRef = *const c_void;
type AXValueRef = *const c_void;
type AXError = i32;
type CFIndex = isize;
type CGWindowID = u32;
type CGWindowListOption = u32;

const K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: CGWindowListOption = 1 << 0;
const K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ABOVE_WINDOW: CGWindowListOption = 1 << 1;
const K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS: CGWindowListOption = 1 << 4;
const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_CF_NUMBER_SINT32_TYPE: i32 = 3;
const K_CF_NUMBER_SINT64_TYPE: i32 = 4;
const K_CF_NUMBER_FLOAT64_TYPE: i32 = 6;
const K_AX_ERROR_SUCCESS: AXError = 0;
const K_AX_VALUE_CGPOINT_TYPE: u32 = 1;
const K_AX_VALUE_CGSIZE_TYPE: u32 = 2;
const NS_APPLICATION_ACTIVATE_IGNORING_OTHER_APPS: usize = 1 << 1;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct CGPoint {
    x: c_double,
    y: c_double,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct CGSize {
    width: c_double,
    height: c_double,
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFBooleanTrue: CFBooleanRef;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;

    fn CFRelease(cf: CFTypeRef);
    fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    fn CFArrayGetCount(array: CFArrayRef) -> CFIndex;
    fn CFArrayGetValueAtIndex(array: CFArrayRef, idx: CFIndex) -> CFTypeRef;
    fn CFDictionaryGetValue(dict: CFDictionaryRef, key: CFTypeRef) -> CFTypeRef;
    fn CFDictionaryCreate(
        allocator: CFAllocatorRef,
        keys: *const CFTypeRef,
        values: *const CFTypeRef,
        num_values: CFIndex,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFDictionaryRef;
    fn CFStringCreateWithBytes(
        alloc: CFAllocatorRef,
        bytes: *const u8,
        num_bytes: CFIndex,
        encoding: u32,
        is_external_representation: u8,
    ) -> CFStringRef;
    fn CFStringGetLength(string: CFStringRef) -> CFIndex;
    fn CFStringGetMaximumSizeForEncoding(length: CFIndex, encoding: u32) -> CFIndex;
    fn CFStringGetCString(
        string: CFStringRef,
        buffer: *mut c_char,
        buffer_size: CFIndex,
        encoding: u32,
    ) -> u8;
    fn CFNumberGetValue(number: CFNumberRef, the_type: i32, value_ptr: *mut c_void) -> u8;
    fn CFBooleanGetValue(boolean: CFBooleanRef) -> u8;
    fn CFGetTypeID(cf: CFTypeRef) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFNumberGetTypeID() -> usize;
    fn CFBooleanGetTypeID() -> usize;
    fn CFDictionaryGetTypeID() -> usize;
    fn CFArrayGetTypeID() -> usize;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGWindowListCopyWindowInfo(
        option: CGWindowListOption,
        relative_to_window: CGWindowID,
    ) -> CFArrayRef;
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> u8;
    fn AXUIElementCreateApplication(pid: c_int) -> AXUIElementRef;
    fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> AXError;
    fn AXUIElementSetAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: CFTypeRef,
    ) -> AXError;
    fn AXUIElementPerformAction(element: AXUIElementRef, action: CFStringRef) -> AXError;
    fn AXValueCreate(the_type: u32, value_ptr: *const c_void) -> AXValueRef;
    fn AXValueGetValue(value: AXValueRef, the_type: u32, value_ptr: *mut c_void) -> u8;
}

#[link(name = "objc", kind = "dylib")]
unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> *const c_void;
    fn sel_registerName(name: *const c_char) -> *const c_void;
    fn objc_msgSend();
}

/// 托管 CoreFoundation 引用计数，离开作用域自动 CFRelease。
struct CfGuard(CFTypeRef);

impl CfGuard {
    fn new(ptr: CFTypeRef) -> Option<Self> {
        if ptr.is_null() { None } else { Some(Self(ptr)) }
    }

    fn as_ptr(&self) -> CFTypeRef {
        self.0
    }
}

impl Drop for CfGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

fn cf_string(s: &str) -> Option<CfGuard> {
    let ptr = unsafe {
        CFStringCreateWithBytes(
            ptr::null(),
            s.as_ptr(),
            s.len() as CFIndex,
            K_CF_STRING_ENCODING_UTF8,
            0,
        )
    };
    CfGuard::new(ptr)
}

fn read_cf_string(raw: CFTypeRef) -> Option<String> {
    if raw.is_null() {
        return None;
    }
    unsafe {
        if CFGetTypeID(raw) != CFStringGetTypeID() {
            return None;
        }
        let len = CFStringGetLength(raw);
        let max_size = CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) + 1;
        if max_size <= 0 {
            return Some(String::new());
        }
        let mut buf = vec![0u8; max_size as usize];
        let ok = CFStringGetCString(
            raw,
            buf.as_mut_ptr() as *mut c_char,
            max_size,
            K_CF_STRING_ENCODING_UTF8,
        );
        if ok == 0 {
            return None;
        }
        let cstr = CStr::from_ptr(buf.as_ptr() as *const c_char);
        Some(cstr.to_string_lossy().into_owned())
    }
}

fn read_cf_i64(raw: CFTypeRef) -> Option<i64> {
    if raw.is_null() {
        return None;
    }
    unsafe {
        if CFGetTypeID(raw) != CFNumberGetTypeID() {
            return None;
        }
        let mut value: i64 = 0;
        if CFNumberGetValue(
            raw,
            K_CF_NUMBER_SINT64_TYPE,
            (&mut value as *mut i64).cast(),
        ) != 0
        {
            return Some(value);
        }
        let mut v32: i32 = 0;
        if CFNumberGetValue(raw, K_CF_NUMBER_SINT32_TYPE, (&mut v32 as *mut i32).cast()) != 0 {
            return Some(i64::from(v32));
        }
        None
    }
}

fn read_cf_f64(raw: CFTypeRef) -> Option<f64> {
    if raw.is_null() {
        return None;
    }
    unsafe {
        if CFGetTypeID(raw) != CFNumberGetTypeID() {
            return None;
        }
        let mut value: f64 = 0.0;
        if CFNumberGetValue(
            raw,
            K_CF_NUMBER_FLOAT64_TYPE,
            (&mut value as *mut f64).cast(),
        ) != 0
        {
            return Some(value);
        }
        read_cf_i64(raw).map(|v| v as f64)
    }
}

fn read_cf_bool(raw: CFTypeRef) -> Option<bool> {
    if raw.is_null() {
        return None;
    }
    unsafe {
        if CFGetTypeID(raw) == CFBooleanGetTypeID() {
            return Some(CFBooleanGetValue(raw) != 0);
        }
        read_cf_i64(raw).map(|v| v != 0)
    }
}

fn dict_value(dict: CFDictionaryRef, key: &str) -> CFTypeRef {
    let Some(k) = cf_string(key) else {
        return ptr::null();
    };
    unsafe { CFDictionaryGetValue(dict, k.as_ptr()) }
}

fn read_cg_bounds(dict: CFDictionaryRef) -> Option<LogicalRect> {
    let bounds = dict_value(dict, "kCGWindowBounds");
    if bounds.is_null() {
        return None;
    }
    unsafe {
        if CFGetTypeID(bounds) != CFDictionaryGetTypeID() {
            return None;
        }
    }
    let x = read_cf_f64(dict_value(bounds, "X"))?;
    let y = read_cf_f64(dict_value(bounds, "Y"))?;
    let width = read_cf_f64(dict_value(bounds, "Width"))?;
    let height = read_cf_f64(dict_value(bounds, "Height"))?;
    Some(LogicalRect {
        x,
        y,
        width,
        height,
    })
}

fn ax_copy_attr(elem: AXUIElementRef, attr: &str) -> Option<CfGuard> {
    let key = cf_string(attr)?;
    let mut out: CFTypeRef = ptr::null();
    let err = unsafe { AXUIElementCopyAttributeValue(elem, key.as_ptr(), &mut out) };
    if err != K_AX_ERROR_SUCCESS || out.is_null() {
        return None;
    }
    CfGuard::new(out)
}

fn ax_read_point(elem: AXUIElementRef, attr: &str) -> Option<CGPoint> {
    let val = ax_copy_attr(elem, attr)?;
    let mut pt = CGPoint::default();
    let ok = unsafe {
        AXValueGetValue(
            val.as_ptr(),
            K_AX_VALUE_CGPOINT_TYPE,
            (&mut pt as *mut CGPoint).cast(),
        )
    };
    if ok != 0 { Some(pt) } else { None }
}

fn ax_read_size(elem: AXUIElementRef, attr: &str) -> Option<CGSize> {
    let val = ax_copy_attr(elem, attr)?;
    let mut sz = CGSize::default();
    let ok = unsafe {
        AXValueGetValue(
            val.as_ptr(),
            K_AX_VALUE_CGSIZE_TYPE,
            (&mut sz as *mut CGSize).cast(),
        )
    };
    if ok != 0 { Some(sz) } else { None }
}

fn ax_set_point(elem: AXUIElementRef, pt: CGPoint) -> bool {
    let Some(key) = cf_string("AXPosition") else {
        return false;
    };
    let val = unsafe { AXValueCreate(K_AX_VALUE_CGPOINT_TYPE, (&pt as *const CGPoint).cast()) };
    let Some(val_guard) = CfGuard::new(val) else {
        return false;
    };
    unsafe {
        AXUIElementSetAttributeValue(elem, key.as_ptr(), val_guard.as_ptr()) == K_AX_ERROR_SUCCESS
    }
}

fn ax_set_size(elem: AXUIElementRef, sz: CGSize) -> bool {
    let Some(key) = cf_string("AXSize") else {
        return false;
    };
    let val = unsafe { AXValueCreate(K_AX_VALUE_CGSIZE_TYPE, (&sz as *const CGSize).cast()) };
    let Some(val_guard) = CfGuard::new(val) else {
        return false;
    };
    unsafe {
        AXUIElementSetAttributeValue(elem, key.as_ptr(), val_guard.as_ptr()) == K_AX_ERROR_SUCCESS
    }
}

fn ax_raise(elem: AXUIElementRef) {
    if let Some(action) = cf_string("AXRaise") {
        unsafe {
            let _ = AXUIElementPerformAction(elem, action.as_ptr());
        }
    }
}

#[derive(Clone, Debug)]
struct CgWindowRecord {
    window_id: u32,
    pid: u32,
    app_name: String,
    title: String,
    bounds: LogicalRect,
}

fn enumerate_cg_windows() -> Vec<CgWindowRecord> {
    let self_pid = std::process::id();
    let options =
        K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY | K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS;
    let Some(arr) = CfGuard::new(unsafe { CGWindowListCopyWindowInfo(options, 0) }) else {
        return Vec::new();
    };
    let count = unsafe { CFArrayGetCount(arr.as_ptr()) };
    let mut out = Vec::new();
    for idx in 0..count {
        let item = unsafe { CFArrayGetValueAtIndex(arr.as_ptr(), idx) };
        if item.is_null() {
            continue;
        }
        let layer = read_cf_i64(dict_value(item, "kCGWindowLayer")).unwrap_or(-1);
        if layer != 0 {
            continue;
        }
        let pid = match read_cf_i64(dict_value(item, "kCGWindowOwnerPID")) {
            Some(v) if v > 0 => v as u32,
            _ => continue,
        };
        if pid == self_pid {
            continue;
        }
        let window_id = match read_cf_i64(dict_value(item, "kCGWindowNumber")) {
            Some(v) if v > 0 => v as u32,
            _ => continue,
        };
        let app_name = read_cf_string(dict_value(item, "kCGWindowOwnerName")).unwrap_or_default();
        if app_name.is_empty()
            || matches!(
                app_name.as_str(),
                "Window Server" | "Dock" | "Control Center" | "Notification Center"
            )
        {
            continue;
        }
        let Some(bounds) = read_cg_bounds(item) else {
            continue;
        };
        if bounds.width < 120.0 || bounds.height < 120.0 {
            continue;
        }
        let title = read_cf_string(dict_value(item, "kCGWindowName")).unwrap_or_default();
        out.push(CgWindowRecord {
            window_id,
            pid,
            app_name,
            title,
            bounds,
        });
    }
    out
}

fn read_ax_windows_for_pid(pid: u32) -> Vec<(CfGuard, String, LogicalRect)> {
    let Some(app_elem) = CfGuard::new(unsafe { AXUIElementCreateApplication(pid as c_int) }) else {
        return Vec::new();
    };
    let Some(win_arr) = ax_copy_attr(app_elem.as_ptr(), "AXWindows") else {
        return Vec::new();
    };
    unsafe {
        if CFGetTypeID(win_arr.as_ptr()) != CFArrayGetTypeID() {
            return Vec::new();
        }
    }
    let count = unsafe { CFArrayGetCount(win_arr.as_ptr()) };
    let mut out = Vec::new();
    for idx in 0..count {
        let elem = unsafe { CFArrayGetValueAtIndex(win_arr.as_ptr(), idx) };
        if elem.is_null() {
            continue;
        }
        if let Some(min_val) = ax_copy_attr(elem, "AXMinimized")
            && read_cf_bool(min_val.as_ptr()) == Some(true)
        {
            continue;
        }
        let Some(pos) = ax_read_point(elem, "AXPosition") else {
            continue;
        };
        let Some(sz) = ax_read_size(elem, "AXSize") else {
            continue;
        };
        if sz.width < 120.0 || sz.height < 120.0 {
            continue;
        }
        let title = ax_copy_attr(elem, "AXTitle")
            .and_then(|v| read_cf_string(v.as_ptr()))
            .unwrap_or_default();
        let retained = unsafe { CFRetain(elem) };
        if let Some(guard) = CfGuard::new(retained) {
            out.push((
                guard,
                title,
                LogicalRect {
                    x: pos.x,
                    y: pos.y,
                    width: sz.width,
                    height: sz.height,
                },
            ));
        }
    }
    out
}

fn parse_window_id(id: &str) -> Option<(u32, u32)> {
    let rest = id.strip_prefix("mac:")?;
    let (pid_str, win_str) = rest.split_once(':')?;
    Some((pid_str.parse().ok()?, win_str.parse().ok()?))
}

fn find_ax_window(info: &ExternalWindowInfo) -> Option<(CfGuard, u32)> {
    let (pid, cg_id) = parse_window_id(&info.id)?;
    let cg_windows = enumerate_cg_windows();
    let cg_match = cg_windows
        .iter()
        .find(|w| w.window_id == cg_id && w.pid == pid)?;
    let ax_windows = read_ax_windows_for_pid(pid);
    if ax_windows.is_empty() {
        return None;
    }

    let mut best_idx = 0usize;
    let mut best_score = f64::MAX;
    for (idx, (_, ax_title, ax_rect)) in ax_windows.iter().enumerate() {
        let dist = (ax_rect.x - cg_match.bounds.x).abs()
            + (ax_rect.y - cg_match.bounds.y).abs()
            + (ax_rect.width - cg_match.bounds.width).abs()
            + (ax_rect.height - cg_match.bounds.height).abs();
        let title_bonus = if !info.title.is_empty() && ax_title == &info.title {
            -40.0
        } else {
            0.0
        };
        let score = dist + title_bonus;
        if score < best_score {
            best_score = score;
            best_idx = idx;
        }
    }
    let (guard, _, _) = ax_windows.into_iter().nth(best_idx)?;
    Some((guard, cg_id))
}

fn activate_running_app(app: &AppHandle, pid: u32) {
    let Some(main_win) = app.get_webview_window("main") else {
        return;
    };
    let _ = main_win.run_on_main_thread(move || unsafe {
        let cls = objc_getClass(c"NSRunningApplication".as_ptr());
        if cls.is_null() {
            return;
        }
        let sel_by_pid = sel_registerName(c"runningApplicationWithProcessIdentifier:".as_ptr());
        let get_app: unsafe extern "C" fn(*const c_void, *const c_void, c_int) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const c_void);
        let running = get_app(cls, sel_by_pid, pid as c_int);
        if running.is_null() {
            return;
        }
        let sel_activate = sel_registerName(c"activateWithOptions:".as_ptr());
        let activate: unsafe extern "C" fn(*mut c_void, *const c_void, usize) -> u8 =
            std::mem::transmute(objc_msgSend as *const c_void);
        let _ = activate(
            running,
            sel_activate,
            NS_APPLICATION_ACTIVATE_IGNORING_OTHER_APPS,
        );
    });
}

/// 检查目标窗口是否被与它有实际屏幕区域重叠的其他第三方应用盖住。
fn is_occluded_by_third_party(
    target_cg_id: u32,
    target_pid: u32,
    target_bounds: LogicalRect,
) -> bool {
    let self_pid = std::process::id();
    let options =
        K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ABOVE_WINDOW | K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS;
    let Some(arr) = CfGuard::new(unsafe { CGWindowListCopyWindowInfo(options, target_cg_id) })
    else {
        return false;
    };
    let count = unsafe { CFArrayGetCount(arr.as_ptr()) };
    for idx in 0..count {
        let item = unsafe { CFArrayGetValueAtIndex(arr.as_ptr(), idx) };
        if item.is_null() {
            continue;
        }
        let layer = read_cf_i64(dict_value(item, "kCGWindowLayer")).unwrap_or(-1);
        if layer != 0 {
            continue;
        }
        let pid = match read_cf_i64(dict_value(item, "kCGWindowOwnerPID")) {
            Some(v) if v > 0 => v as u32,
            _ => continue,
        };
        if pid == target_pid || pid == self_pid {
            continue;
        }
        let Some(b) = read_cg_bounds(item) else {
            continue;
        };
        if b.width < 120.0 || b.height < 120.0 {
            continue;
        }
        let overlap_w =
            (target_bounds.x + target_bounds.width).min(b.x + b.width) - target_bounds.x.max(b.x);
        let overlap_h =
            (target_bounds.y + target_bounds.height).min(b.y + b.height) - target_bounds.y.max(b.y);
        if overlap_w > 10.0 && overlap_h > 10.0 {
            return true;
        }
    }
    false
}

pub fn is_supported() -> bool {
    true
}

pub fn is_permission_granted() -> bool {
    unsafe { AXIsProcessTrusted() != 0 }
}

pub fn request_permission() -> Result<bool, String> {
    let trusted = unsafe {
        if let Some(key) = cf_string("AXTrustedCheckOptionPrompt") {
            let keys = [key.as_ptr()];
            let values = [kCFBooleanTrue as CFTypeRef];
            let dict = CFDictionaryCreate(
                ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                1,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            );
            if let Some(guard) = CfGuard::new(dict) {
                AXIsProcessTrustedWithOptions(guard.as_ptr()) != 0
            } else {
                AXIsProcessTrusted() != 0
            }
        } else {
            AXIsProcessTrusted() != 0
        }
    };
    if !trusted {
        let _ = Command::new("open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
            .spawn();
    }
    Ok(trusted)
}

pub fn read_main_visible_outer_rect(_app: &AppHandle, _scale: f64) -> Option<LogicalRect> {
    None
}

pub fn set_main_visible_outer_rect(_app: &AppHandle, _rect: LogicalRect, _scale: f64) -> bool {
    false
}

pub fn list_external_windows() -> Vec<ExternalWindowInfo> {
    let cg_windows = enumerate_cg_windows();
    let trusted = is_permission_granted();

    let mut ax_titles_by_pid: HashMap<u32, Vec<(String, LogicalRect)>> = HashMap::new();
    if trusted {
        for rec in &cg_windows {
            ax_titles_by_pid.entry(rec.pid).or_insert_with(|| {
                read_ax_windows_for_pid(rec.pid)
                    .into_iter()
                    .map(|(_, title, rect)| (title, rect))
                    .collect()
            });
        }
    }

    cg_windows
        .into_iter()
        .map(|rec| {
            let mut title = rec.title;
            if title.is_empty()
                && let Some(ax_list) = ax_titles_by_pid.get(&rec.pid)
                && let Some((ax_title, _)) = ax_list.iter().min_by(|(_, a), (_, b)| {
                    let da = (a.x - rec.bounds.x).abs()
                        + (a.y - rec.bounds.y).abs()
                        + (a.width - rec.bounds.width).abs()
                        + (a.height - rec.bounds.height).abs();
                    let db = (b.x - rec.bounds.x).abs()
                        + (b.y - rec.bounds.y).abs()
                        + (b.width - rec.bounds.width).abs()
                        + (b.height - rec.bounds.height).abs();
                    da.total_cmp(&db)
                })
                && !ax_title.is_empty()
            {
                title = ax_title.clone();
            }
            if title.is_empty() {
                title = rec.app_name.clone();
            }
            let is_emulator = is_likely_emulator(&rec.app_name, &title);
            ExternalWindowInfo {
                id: format!("mac:{}:{}", rec.pid, rec.window_id),
                pid: rec.pid,
                app_name: rec.app_name,
                title,
                x: rec.bounds.x,
                y: rec.bounds.y,
                width: rec.bounds.width,
                height: rec.bounds.height,
                is_emulator,
            }
        })
        .collect()
}

pub fn is_window_alive(info: &ExternalWindowInfo) -> bool {
    let Some((pid, cg_id)) = parse_window_id(&info.id) else {
        return false;
    };
    enumerate_cg_windows()
        .iter()
        .any(|w| w.pid == pid && w.window_id == cg_id)
}

pub fn position_window(
    app: &AppHandle,
    info: &ExternalWindowInfo,
    desired: LogicalRect,
    _scale: f64,
    raise_target: bool,
) -> Result<LogicalRect, String> {
    let (ax_win, _) = find_ax_window(info)
        .ok_or_else(|| "未能定位该外部窗口，请确认窗口未被最小化或关闭".to_string())?;

    let _ = ax_set_point(
        ax_win.as_ptr(),
        CGPoint {
            x: desired.x,
            y: desired.y,
        },
    );
    let _ = ax_set_size(
        ax_win.as_ptr(),
        CGSize {
            width: desired.width,
            height: desired.height,
        },
    );
    let _ = ax_set_point(
        ax_win.as_ptr(),
        CGPoint {
            x: desired.x,
            y: desired.y,
        },
    );

    if raise_target {
        ax_raise(ax_win.as_ptr());
        let _ = bring_companion_if_occluded(app, info);
    }

    let final_pos = ax_read_point(ax_win.as_ptr(), "AXPosition").unwrap_or(CGPoint {
        x: desired.x,
        y: desired.y,
    });
    let final_size = ax_read_size(ax_win.as_ptr(), "AXSize").unwrap_or(CGSize {
        width: desired.width,
        height: desired.height,
    });
    Ok(LogicalRect {
        x: final_pos.x,
        y: final_pos.y,
        width: final_size.width,
        height: final_size.height,
    })
}

/// 当从外部其他软件切回 Peek 且发现模拟器被第三方窗口挡住时，顺手把模拟器一并带到前台。
pub fn bring_companion_if_occluded(
    app: &AppHandle,
    info: &ExternalWindowInfo,
) -> Result<(), String> {
    let Some((pid, cg_id)) = parse_window_id(&info.id) else {
        return Ok(());
    };
    let bounds = enumerate_cg_windows()
        .into_iter()
        .find(|w| w.pid == pid && w.window_id == cg_id)
        .map(|w| w.bounds);
    let Some(bounds) = bounds else {
        return Ok(());
    };
    if is_occluded_by_third_party(cg_id, pid, bounds) {
        activate_running_app(app, pid);
        let app_clone = app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(45));
            activate_running_app(&app_clone, std::process::id());
        });
    }
    Ok(())
}

pub fn restore_window(info: &ExternalWindowInfo, original: LogicalRect) -> Result<(), String> {
    if let Some((ax_win, _)) = find_ax_window(info) {
        let _ = ax_set_point(
            ax_win.as_ptr(),
            CGPoint {
                x: original.x,
                y: original.y,
            },
        );
        let _ = ax_set_size(
            ax_win.as_ptr(),
            CGSize {
                width: original.width,
                height: original.height,
            },
        );
    }
    Ok(())
}
