use super::{ExternalWindowInfo, LogicalRect, is_likely_emulator};
use std::{ffi::c_void, mem::size_of, path::Path};
use tauri::{AppHandle, Manager};

type Hwnd = *mut c_void;
type Handle = *mut c_void;
type Bool = i32;
type Dword = u32;
type Lparam = isize;
type Uint = u32;

const GWL_EXSTYLE: i32 = -20;
const WS_EX_TOOLWINDOW: isize = 0x0000_0080;
const DWMWA_EXTENDED_FRAME_BOUNDS: Dword = 9;
const DWMWA_CLOAKED: Dword = 14;
const PROCESS_QUERY_LIMITED_INFORMATION: Dword = 0x1000;
const SW_RESTORE: i32 = 9;
const SWP_NOSIZE: Uint = 0x0001;
const SWP_NOMOVE: Uint = 0x0002;
const SWP_NOZORDER: Uint = 0x0004;
const SWP_NOACTIVATE: Uint = 0x0010;
const HWND_TOP: Hwnd = std::ptr::null_mut();

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn EnumWindows(
        lp_enum_func: unsafe extern "system" fn(Hwnd, Lparam) -> Bool,
        l_param: Lparam,
    ) -> Bool;
    fn IsWindow(hwnd: Hwnd) -> Bool;
    fn IsWindowVisible(hwnd: Hwnd) -> Bool;
    fn IsIconic(hwnd: Hwnd) -> Bool;
    fn IsZoomed(hwnd: Hwnd) -> Bool;
    fn ShowWindow(hwnd: Hwnd, cmd_show: i32) -> Bool;
    fn GetWindowTextLengthW(hwnd: Hwnd) -> i32;
    fn GetWindowTextW(hwnd: Hwnd, lp_string: *mut u16, n_max_count: i32) -> i32;
    fn GetWindowRect(hwnd: Hwnd, lp_rect: *mut Rect) -> Bool;
    fn GetWindowLongPtrW(hwnd: Hwnd, n_index: i32) -> isize;
    fn GetWindowThreadProcessId(hwnd: Hwnd, lpdw_process_id: *mut Dword) -> Dword;
    fn SetWindowPos(
        hwnd: Hwnd,
        hwnd_insert_after: Hwnd,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        u_flags: Uint,
    ) -> Bool;
    fn GetDpiForWindow(hwnd: Hwnd) -> Uint;
}

#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmGetWindowAttribute(
        hwnd: Hwnd,
        dw_attribute: Dword,
        pv_attribute: *mut c_void,
        cb_attribute: Dword,
    ) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn OpenProcess(desired_access: Dword, inherit_handle: Bool, process_id: Dword) -> Handle;
    fn QueryFullProcessImageNameW(
        h_process: Handle,
        dw_flags: Dword,
        lp_exe_name: *mut u16,
        lpdw_size: *mut Dword,
    ) -> Bool;
    fn CloseHandle(h_object: Handle) -> Bool;
}

fn parse_hwnd(id: &str) -> Option<Hwnd> {
    let raw = id.strip_prefix("win:")?.parse::<usize>().ok()?;
    if raw == 0 {
        return None;
    }
    Some(raw as Hwnd)
}

fn read_window_title(hwnd: Hwnd) -> String {
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len + 1) as usize];
    let copied = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if copied <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..copied as usize])
}

fn read_process_name(pid: u32) -> String {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return String::new();
    }
    let mut buf = vec![0u16; 512];
    let mut size = buf.len() as Dword;
    let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size) };
    unsafe {
        let _ = CloseHandle(handle);
    }
    if ok == 0 || size == 0 {
        return String::new();
    }
    let full = String::from_utf16_lossy(&buf[..size as usize]);
    Path::new(&full)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(&full)
        .to_string()
}

fn is_window_cloaked(hwnd: Hwnd) -> bool {
    let mut cloaked: Dword = 0;
    let hr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut Dword).cast(),
            size_of::<Dword>() as Dword,
        )
    };
    hr == 0 && cloaked != 0
}

/// 读取窗口原始矩形与 DWM 可见矩形（精准补偿 Win10/11 不可见透明阴影边框，实现 0px 贴合）。
fn read_visible_and_outer_rect(hwnd: Hwnd) -> Option<(Rect, Rect)> {
    let mut outer = Rect::default();
    if unsafe { GetWindowRect(hwnd, &mut outer) } == 0 {
        return None;
    }
    let mut visible = outer;
    let hr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut visible as *mut Rect).cast(),
            size_of::<Rect>() as Dword,
        )
    };
    if hr != 0 {
        visible = outer;
    }
    Some((visible, outer))
}

fn window_scale(hwnd: Hwnd) -> f64 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 { 1.0 } else { f64::from(dpi) / 96.0 }
}

fn main_window_hwnd(app: &AppHandle) -> Option<Hwnd> {
    let main_win = app.get_webview_window("main")?;
    main_win.hwnd().ok().map(|h| h.0)
}

fn apply_visible_rect(hwnd: Hwnd, desired: LogicalRect, scale: f64, raise: bool) -> bool {
    if unsafe { IsIconic(hwnd) != 0 || IsZoomed(hwnd) != 0 } {
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
    }
    let (inset_left, inset_top, inset_right, inset_bottom) =
        if let Some((visible, outer)) = read_visible_and_outer_rect(hwnd) {
            (
                visible.left - outer.left,
                visible.top - outer.top,
                outer.right - visible.right,
                outer.bottom - visible.bottom,
            )
        } else {
            (0, 0, 0, 0)
        };

    let phys_x = (desired.x * scale).round() as i32 - inset_left;
    let phys_y = (desired.y * scale).round() as i32 - inset_top;
    let phys_w = (desired.width * scale).round() as i32 + inset_left + inset_right;
    let phys_h = (desired.height * scale).round() as i32 + inset_top + inset_bottom;
    let flags = if raise {
        SWP_NOACTIVATE
    } else {
        SWP_NOACTIVATE | SWP_NOZORDER
    };
    unsafe { SetWindowPos(hwnd, HWND_TOP, phys_x, phys_y, phys_w, phys_h, flags) != 0 }
}

struct EnumContext {
    self_pid: u32,
    windows: Vec<ExternalWindowInfo>,
}

unsafe extern "system" fn enum_window_proc(hwnd: Hwnd, lparam: Lparam) -> Bool {
    let ctx = unsafe { &mut *(lparam as *mut EnumContext) };
    if unsafe { IsWindowVisible(hwnd) } == 0 || unsafe { IsIconic(hwnd) } != 0 {
        return 1;
    }
    let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    if (ex_style & WS_EX_TOOLWINDOW) != 0 {
        return 1;
    }
    if is_window_cloaked(hwnd) {
        return 1;
    }

    let mut pid: Dword = 0;
    unsafe {
        let _ = GetWindowThreadProcessId(hwnd, &mut pid);
    }
    if pid == 0 || pid == ctx.self_pid {
        return 1;
    }

    let title = read_window_title(hwnd);
    if title.trim().is_empty() {
        return 1;
    }
    let Some((visible, _)) = read_visible_and_outer_rect(hwnd) else {
        return 1;
    };
    let scale = window_scale(hwnd).max(0.5);
    let width = f64::from(visible.right - visible.left) / scale;
    let height = f64::from(visible.bottom - visible.top) / scale;
    if width < 120.0 || height < 120.0 {
        return 1;
    }
    let app_name = {
        let proc_name = read_process_name(pid);
        if proc_name.is_empty() {
            title.clone()
        } else {
            proc_name
        }
    };
    let is_emulator = is_likely_emulator(&app_name, &title);
    ctx.windows.push(ExternalWindowInfo {
        id: format!("win:{}", hwnd as usize),
        pid,
        app_name,
        title,
        x: f64::from(visible.left) / scale,
        y: f64::from(visible.top) / scale,
        width,
        height,
        is_emulator,
    });
    1
}

pub fn is_supported() -> bool {
    true
}

pub fn is_permission_granted() -> bool {
    true
}

pub fn request_permission() -> Result<bool, String> {
    Ok(true)
}

pub fn read_main_visible_outer_rect(app: &AppHandle, scale: f64) -> Option<LogicalRect> {
    let hwnd = main_window_hwnd(app)?;
    let (visible, _) = read_visible_and_outer_rect(hwnd)?;
    Some(LogicalRect {
        x: f64::from(visible.left) / scale,
        y: f64::from(visible.top) / scale,
        width: f64::from(visible.right - visible.left) / scale,
        height: f64::from(visible.bottom - visible.top) / scale,
    })
}

pub fn set_main_visible_outer_rect(app: &AppHandle, rect: LogicalRect, scale: f64) -> bool {
    let Some(hwnd) = main_window_hwnd(app) else {
        return false;
    };
    apply_visible_rect(hwnd, rect, scale, false)
}

pub fn list_external_windows() -> Vec<ExternalWindowInfo> {
    let mut ctx = EnumContext {
        self_pid: std::process::id(),
        windows: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(enum_window_proc, (&mut ctx as *mut EnumContext) as Lparam);
    }
    ctx.windows
}

pub fn is_window_alive(info: &ExternalWindowInfo) -> bool {
    let Some(hwnd) = parse_hwnd(&info.id) else {
        return false;
    };
    unsafe { IsWindow(hwnd) != 0 && IsWindowVisible(hwnd) != 0 }
}

pub fn position_window(
    _app: &AppHandle,
    info: &ExternalWindowInfo,
    desired: LogicalRect,
    scale: f64,
    raise_target: bool,
) -> Result<LogicalRect, String> {
    let hwnd = parse_hwnd(&info.id).ok_or_else(|| "无效的 Windows 窗口句柄".to_string())?;
    if unsafe { IsWindow(hwnd) } == 0 {
        return Err("外部窗口已关闭".into());
    }
    if !apply_visible_rect(hwnd, desired, scale, raise_target) {
        return Err("调整目标窗口位置失败（若目标以管理员身份运行，请以相同权限启动 Peek）".into());
    }
    if let Some((visible, _)) = read_visible_and_outer_rect(hwnd) {
        return Ok(LogicalRect {
            x: f64::from(visible.left) / scale,
            y: f64::from(visible.top) / scale,
            width: f64::from(visible.right - visible.left) / scale,
            height: f64::from(visible.bottom - visible.top) / scale,
        });
    }
    Ok(desired)
}

pub fn bring_companion_if_occluded(
    _app: &AppHandle,
    info: &ExternalWindowInfo,
) -> Result<(), String> {
    let Some(hwnd) = parse_hwnd(&info.id) else {
        return Ok(());
    };
    if unsafe { IsWindow(hwnd) != 0 && IsIconic(hwnd) == 0 } {
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                HWND_TOP,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
    Ok(())
}

pub fn restore_window(info: &ExternalWindowInfo, original: LogicalRect) -> Result<(), String> {
    let Some(hwnd) = parse_hwnd(&info.id) else {
        return Ok(());
    };
    if unsafe { IsWindow(hwnd) } == 0 {
        return Ok(());
    }
    let scale = window_scale(hwnd).max(0.5);
    let _ = apply_visible_rect(hwnd, original, scale, false);
    Ok(())
}
