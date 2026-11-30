use serde::{Deserialize, Serialize};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};
use tauri::{AppHandle, LogicalPosition, LogicalSize, Manager, WindowEvent};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod unsupported;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use unsupported as platform;
#[cfg(target_os = "windows")]
use windows as platform;

/// 桌面外部窗口的基础元数据，用于窗口选择器列表与托管状态回显。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExternalWindowInfo {
    pub id: String,
    pub pid: u32,
    pub app_name: String,
    pub title: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub is_emulator: bool,
}

/// 逻辑像素矩形（macOS 为 Points，Windows 为按主窗缩放比折算后的逻辑坐标）。
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LogicalRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// 外部窗口与 Peek Desktop 主窗口的零重叠无缝贴合方向。
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum WindowDockMode {
    /// 左侧无缝一体贴合：外部窗口 0px 紧贴 Peek 左边缘并等高对齐。
    #[default]
    SideLeft,
    /// 右侧无缝一体贴合：外部窗口 0px 紧贴 Peek 右边缘并等高对齐。
    SideRight,
}

/// 枚举当前桌面可选窗口的返回结构。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowDockListResponse {
    pub supported: bool,
    pub platform: String,
    pub permission_granted: bool,
    pub windows: Vec<ExternalWindowInfo>,
}

/// 当前窗口托管状态快照。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowDockStatus {
    pub supported: bool,
    pub attached: bool,
    pub mode: WindowDockMode,
    pub window: Option<ExternalWindowInfo>,
    pub actual_rect: Option<LogicalRect>,
    pub permission_granted: bool,
    pub lost: bool,
    pub message: Option<String>,
}

/// 联合排版计算结果：零重叠的目标窗口矩形 + 若屏幕空间不足时需同步调整的主窗口矩形。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SeamlessLayout {
    pub target_rect: LogicalRect,
    pub adjusted_main_rect: Option<LogicalRect>,
}

#[derive(Clone, Debug)]
struct AttachedTarget {
    info: ExternalWindowInfo,
    original_target_bounds: LogicalRect,
    original_main_bounds: Option<LogicalRect>,
    mode: WindowDockMode,
    target_width: f64,
    actual_rect: Option<LogicalRect>,
}

#[derive(Default)]
struct DockState {
    attached: Option<AttachedTarget>,
    last_event_sync: Option<Instant>,
    /// 主动代码调整主窗口坐标/尺寸时的短暂静默窗口，防止触发递归回环。
    suppress_main_events_until: Option<Instant>,
}

/// 跨平台外部窗口托管管理器，挂载于 Tauri AppState。
#[derive(Default)]
pub struct WindowDockManager {
    state: Mutex<DockState>,
}

/// 常见移动端模拟器与真机投屏窗口关键词（大小写不敏感匹配）。
const EMULATOR_KEYWORDS: &[&str] = &[
    "simulator",
    "android emulator",
    "device hub",
    "qemu-system",
    "scrcpy",
    "vysor",
    "mumu",
    "ldplayer",
    "dnplayer",
    "nox",
    "bluestacks",
    "genymotion",
    "deveco",
    "harmonyos",
    "emulator",
    "iphone",
    "ipad",
    "pixel_",
];

/// 主窗口让位后保底最小宽度，确保网络列表与详情区依然舒适可读。
const MIN_MAIN_WIDTH_AFTER_DOCK: f64 = 720.0;

/// 判断指定外部窗口是否大概率属于移动端模拟器或投屏窗口，便于选择器优先置顶。
pub fn is_likely_emulator(app_name: &str, title: &str) -> bool {
    let app_lower = app_name.to_ascii_lowercase();
    let title_lower = title.to_ascii_lowercase();
    EMULATOR_KEYWORDS
        .iter()
        .any(|kw| app_lower.contains(kw) || title_lower.contains(kw))
}

/// 统一排序外部窗口列表：模拟器优先，其余按应用名和标题稳定排序。
pub fn sort_external_windows(windows: &mut [ExternalWindowInfo]) {
    windows.sort_by(|a, b| {
        b.is_emulator
            .cmp(&a.is_emulator)
            .then_with(|| {
                a.app_name
                    .to_ascii_lowercase()
                    .cmp(&b.app_name.to_ascii_lowercase())
            })
            .then_with(|| {
                a.title
                    .to_ascii_lowercase()
                    .cmp(&b.title.to_ascii_lowercase())
            })
            .then_with(|| a.id.cmp(&b.id))
    });
}

/// 计算 0px 无缝一体贴合的联合几何布局：
/// - 优先保持主窗口不动，将目标窗口 0px 紧贴于主窗口左/右外缘且等高对齐；
/// - 若主窗口已靠屏边缘或占满屏幕导致外侧空间不足，且允许自动让位（`allow_adjust_main`），
///   则将主窗口向反方向平移/收窄腾出空间，保证两窗 0 像素重叠、0 像素溢出屏幕。
pub fn compute_seamless_layout(
    main_outer: LogicalRect,
    preferred_target_width: f64,
    mode: WindowDockMode,
    work_area: Option<LogicalRect>,
    allow_adjust_main: bool,
) -> SeamlessLayout {
    let area = work_area.unwrap_or(LogicalRect {
        x: main_outer.x.min(0.0),
        y: main_outer.y.min(0.0),
        width: (main_outer.width + preferred_target_width + 400.0).max(1600.0),
        height: main_outer.height.max(900.0),
    });

    let max_target_w = (area.width - MIN_MAIN_WIDTH_AFTER_DOCK).clamp(260.0, 560.0);
    let target_w = preferred_target_width.clamp(260.0, max_target_w).round();
    let target_h = main_outer.height.min(area.height).max(320.0).round();
    let aligned_y = main_outer
        .y
        .clamp(area.y, (area.y + area.height - target_h).max(area.y))
        .round();

    match mode {
        WindowDockMode::SideLeft => {
            let ideal_target_x = main_outer.x - target_w;
            if ideal_target_x >= area.x - 1.0 {
                return SeamlessLayout {
                    target_rect: LogicalRect {
                        x: ideal_target_x.max(area.x).round(),
                        y: aligned_y,
                        width: target_w,
                        height: target_h,
                    },
                    adjusted_main_rect: None,
                };
            }

            if !allow_adjust_main {
                return SeamlessLayout {
                    target_rect: LogicalRect {
                        x: area.x.round(),
                        y: aligned_y,
                        width: target_w,
                        height: target_h,
                    },
                    adjusted_main_rect: None,
                };
            }

            // 左侧空间不够：目标窗口贴屏幕左缘，主窗口紧接在目标窗口右侧（0px 无缝），不超出屏幕右缘
            let target_x = area.x.round();
            let new_main_x = target_x + target_w;
            let area_right = area.x + area.width;
            let desired_right = (main_outer.x + main_outer.width)
                .max(new_main_x + MIN_MAIN_WIDTH_AFTER_DOCK)
                .min(area_right);
            let new_main_w = (desired_right - new_main_x).max(600.0).round();

            SeamlessLayout {
                target_rect: LogicalRect {
                    x: target_x,
                    y: aligned_y,
                    width: target_w,
                    height: target_h,
                },
                adjusted_main_rect: Some(LogicalRect {
                    x: new_main_x,
                    y: aligned_y,
                    width: new_main_w,
                    height: target_h,
                }),
            }
        }
        WindowDockMode::SideRight => {
            let area_right = area.x + area.width;
            let ideal_target_x = main_outer.x + main_outer.width;
            if ideal_target_x + target_w <= area_right + 1.0 {
                return SeamlessLayout {
                    target_rect: LogicalRect {
                        x: ideal_target_x.min(area_right - target_w).round(),
                        y: aligned_y,
                        width: target_w,
                        height: target_h,
                    },
                    adjusted_main_rect: None,
                };
            }

            if !allow_adjust_main {
                return SeamlessLayout {
                    target_rect: LogicalRect {
                        x: (area_right - target_w).max(area.x).round(),
                        y: aligned_y,
                        width: target_w,
                        height: target_h,
                    },
                    adjusted_main_rect: None,
                };
            }

            // 右侧空间不够：目标窗口贴屏幕右缘，主窗口紧接在目标窗口左侧（0px 无缝），不超出屏幕左缘
            let target_x = (area_right - target_w).max(area.x).round();
            let new_main_x = main_outer
                .x
                .min(target_x - MIN_MAIN_WIDTH_AFTER_DOCK)
                .max(area.x)
                .round();
            let new_main_w = (target_x - new_main_x).max(600.0).round();

            SeamlessLayout {
                target_rect: LogicalRect {
                    x: target_x,
                    y: aligned_y,
                    width: target_w,
                    height: target_h,
                },
                adjusted_main_rect: Some(LogicalRect {
                    x: new_main_x,
                    y: aligned_y,
                    width: new_main_w,
                    height: target_h,
                }),
            }
        }
    }
}

/// 读取主窗口可见外框逻辑坐标、所在屏幕可用工作区与缩放比。
fn read_main_window_geometry(
    app: &AppHandle,
) -> Result<(LogicalRect, Option<LogicalRect>, f64), String> {
    let main_win = app
        .get_webview_window("main")
        .ok_or_else(|| "主窗口不可用".to_string())?;
    let scale = main_win.scale_factor().unwrap_or(1.0).max(0.5);
    let main_outer = if let Some(visible) = platform::read_main_visible_outer_rect(app, scale) {
        visible
    } else {
        let pos = main_win
            .outer_position()
            .map_err(|e| format!("读取主窗口坐标失败: {e}"))?;
        let size = main_win
            .outer_size()
            .map_err(|e| format!("读取主窗口尺寸失败: {e}"))?;
        LogicalRect {
            x: pos.x as f64 / scale,
            y: pos.y as f64 / scale,
            width: size.width as f64 / scale,
            height: size.height as f64 / scale,
        }
    };
    let work_area = main_win.current_monitor().ok().flatten().map(|monitor| {
        let area = monitor.work_area();
        let m_scale = monitor.scale_factor().max(0.5);
        LogicalRect {
            x: area.position.x as f64 / m_scale,
            y: area.position.y as f64 / m_scale,
            width: area.size.width as f64 / m_scale,
            height: area.size.height as f64 / m_scale,
        }
    });
    Ok((main_outer, work_area, scale))
}

/// 安全调整 Peek 主窗口坐标与尺寸（仅在自动让位或解绑还原时调用）。
fn apply_main_window_rect(app: &AppHandle, rect: LogicalRect, scale: f64) {
    if platform::set_main_visible_outer_rect(app, rect, scale) {
        return;
    }
    let Some(main_win) = app.get_webview_window("main") else {
        return;
    };
    let _ = main_win.set_size(LogicalSize::new(rect.width, rect.height));
    let _ = main_win.set_position(LogicalPosition::new(rect.x, rect.y));
}

impl WindowDockManager {
    /// 列出当前桌面可选择停靠的外部窗口。
    pub fn list_windows(&self) -> WindowDockListResponse {
        let permission_granted = platform::is_permission_granted();
        let mut windows = platform::list_external_windows();
        sort_external_windows(&mut windows);
        WindowDockListResponse {
            supported: platform::is_supported(),
            platform: std::env::consts::OS.to_string(),
            permission_granted,
            windows,
        }
    }

    /// 申请或打开系统窗口操控权限（macOS 辅助功能；Windows 直接返回已授权）。
    pub fn request_permission(&self) -> Result<bool, String> {
        platform::request_permission()
    }

    /// 绑定指定外部窗口并执行 0px 无缝一体贴合（必要时自动让位主窗口以实现 0 重叠）。
    pub fn attach(
        &self,
        app: &AppHandle,
        window_id: String,
        mode: WindowDockMode,
    ) -> Result<WindowDockStatus, String> {
        if !platform::is_supported() {
            return Err("当前操作系统暂不支持外部窗口停靠".into());
        }
        if !platform::is_permission_granted() {
            return Err("需要授予系统辅助功能权限后才能托管外部窗口".into());
        }
        let windows = platform::list_external_windows();
        let target = windows
            .into_iter()
            .find(|w| w.id == window_id)
            .ok_or_else(|| "所选外部窗口已关闭或不存在，请刷新列表重试".to_string())?;

        // 如果此前已托管了另一个窗口，先恢复旧窗口原位置，并沿用已保存的主窗口原始尺寸
        let previous = {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| "窗口托管状态锁定失败".to_string())?;
            guard.attached.take()
        };
        let preserved_main_bounds = if let Some(prev) = previous {
            if prev.info.id != target.id {
                let _ = platform::restore_window(&prev.info, prev.original_target_bounds);
            }
            prev.original_main_bounds
        } else {
            None
        };

        let (current_main_outer, _, _) = read_main_window_geometry(app)?;
        let original_target_bounds = LogicalRect {
            x: target.x,
            y: target.y,
            width: target.width,
            height: target.height,
        };
        let attached = AttachedTarget {
            target_width: target.width,
            info: target,
            original_target_bounds,
            original_main_bounds: preserved_main_bounds.or(Some(current_main_outer)),
            mode,
            actual_rect: None,
        };
        {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| "窗口托管状态锁定失败".to_string())?;
            guard.attached = Some(attached);
        }

        self.apply_sync(app, true, true)
    }

    /// 切换贴合方向或手动重新对齐（零重叠无缝贴合）。
    pub fn sync(
        &self,
        app: &AppHandle,
        mode: WindowDockMode,
        raise_target: bool,
    ) -> Result<WindowDockStatus, String> {
        let mode_changed = {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| "窗口托管状态锁定失败".to_string())?;
            let Some(attached) = guard.attached.as_mut() else {
                return Ok(self.empty_status(false, None));
            };
            let changed = attached.mode != mode;
            attached.mode = mode;
            changed
        };
        self.apply_sync(app, raise_target, mode_changed || raise_target)
    }

    /// 解除当前窗口托管，并恢复目标窗口与主窗口各自的原始位置与尺寸。
    pub fn detach(
        &self,
        app: &AppHandle,
        restore_bounds: bool,
    ) -> Result<WindowDockStatus, String> {
        let removed = {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| "窗口托管状态锁定失败".to_string())?;
            guard.suppress_main_events_until = Some(Instant::now() + Duration::from_millis(240));
            guard.attached.take()
        };
        if let Some(target) = removed
            && restore_bounds
        {
            let _ = platform::restore_window(&target.info, target.original_target_bounds);
            if let Some(orig_main) = target.original_main_bounds
                && let Ok((_, _, scale)) = read_main_window_geometry(app)
            {
                apply_main_window_rect(app, orig_main, scale);
            }
        }
        Ok(self.empty_status(false, None))
    }

    /// 读取当前托管状态并校验目标窗口是否仍存活。
    pub fn status(&self, app: &AppHandle) -> WindowDockStatus {
        let snapshot = match self.state.lock() {
            Ok(guard) => guard.attached.clone(),
            Err(_) => return self.empty_status(false, Some("内部状态异常".into())),
        };
        let Some(target) = snapshot else {
            return self.empty_status(false, None);
        };
        if !platform::is_window_alive(&target.info) {
            let _ = self.detach(app, false);
            return self.empty_status(true, Some("所停靠的外部窗口已关闭，已自动解除绑定".into()));
        }
        WindowDockStatus {
            supported: platform::is_supported(),
            attached: true,
            mode: target.mode,
            window: Some(target.info),
            actual_rect: target.actual_rect,
            permission_granted: platform::is_permission_granted(),
            lost: false,
            message: None,
        }
    }

    /// 响应主窗口移动、缩放、激活与销毁事件：拖动 Peek 时模拟器无缝跟随，从其他应用切回时一并带出。
    pub fn on_main_window_event(&self, app: &AppHandle, event: &WindowEvent) {
        match event {
            WindowEvent::Moved(_) | WindowEvent::Resized(_) => {
                let should_sync = {
                    let Ok(mut guard) = self.state.lock() else {
                        return;
                    };
                    if guard.attached.is_none() {
                        return;
                    }
                    let now = Instant::now();
                    if guard
                        .suppress_main_events_until
                        .is_some_and(|until| now < until)
                    {
                        return;
                    }
                    let ready = guard
                        .last_event_sync
                        .is_none_or(|prev| now.duration_since(prev) >= Duration::from_millis(24));
                    if ready {
                        guard.last_event_sync = Some(now);
                    }
                    ready
                };
                if should_sync {
                    let _ = self.apply_sync(app, false, false);
                }
            }
            WindowEvent::Focused(true) => {
                let snapshot = self.state.lock().ok().and_then(|g| g.attached.clone());
                if let Some(target) = snapshot {
                    // 仅在目标窗口被其他第三方应用压住时顺带唤出，零重叠所以不会造成任何闪烁
                    let _ = platform::bring_companion_if_occluded(app, &target.info);
                }
            }
            WindowEvent::Destroyed => {
                let _ = self.detach(app, true);
            }
            _ => {}
        }
    }

    /// 在应用退出前恢复已托管窗口与主窗口状态。
    pub fn cleanup_on_exit(&self, app: &AppHandle) {
        let _ = self.detach(app, true);
    }

    fn apply_sync(
        &self,
        app: &AppHandle,
        raise_target: bool,
        allow_adjust_main: bool,
    ) -> Result<WindowDockStatus, String> {
        let target = {
            let guard = self
                .state
                .lock()
                .map_err(|_| "窗口托管状态锁定失败".to_string())?;
            match guard.attached.clone() {
                Some(t) => t,
                None => return Ok(self.empty_status(false, None)),
            }
        };

        if !platform::is_permission_granted() {
            return Err("辅助功能权限未开启，无法移动外部窗口".into());
        }

        if !platform::is_window_alive(&target.info) {
            let _ = self.detach(app, false);
            return Ok(
                self.empty_status(true, Some("所停靠的外部窗口已关闭，已自动解除绑定".into()))
            );
        }

        let (main_outer, work_area, scale) = read_main_window_geometry(app)?;
        let mut layout = compute_seamless_layout(
            main_outer,
            target.target_width,
            target.mode,
            work_area,
            allow_adjust_main,
        );

        // 先按目标高度定位目标窗口，读取其受宽高比/最小尺寸约束后的真实宽度
        let first_actual =
            platform::position_window(app, &target.info, layout.target_rect, scale, raise_target)?;

        // 若目标窗口真实宽度与预期不同（如 iOS Simulator 锁定宽高比），按真实宽度二次精准贴合消除缝隙或重叠
        let mut final_actual = first_actual;
        if (first_actual.width - layout.target_rect.width).abs() > 2.0 {
            layout = compute_seamless_layout(
                main_outer,
                first_actual.width,
                target.mode,
                work_area,
                allow_adjust_main,
            );
            final_actual =
                platform::position_window(app, &target.info, layout.target_rect, scale, false)?;
        }

        if let Some(new_main) = layout.adjusted_main_rect {
            if let Ok(mut guard) = self.state.lock() {
                guard.suppress_main_events_until =
                    Some(Instant::now() + Duration::from_millis(240));
            }
            apply_main_window_rect(app, new_main, scale);
        }

        if let Ok(mut guard) = self.state.lock()
            && let Some(attached) = guard.attached.as_mut()
            && attached.info.id == target.info.id
        {
            attached.target_width = final_actual.width;
            attached.actual_rect = Some(final_actual);
        }

        Ok(WindowDockStatus {
            supported: platform::is_supported(),
            attached: true,
            mode: target.mode,
            window: Some(target.info),
            actual_rect: Some(final_actual),
            permission_granted: true,
            lost: false,
            message: None,
        })
    }

    fn empty_status(&self, lost: bool, message: Option<String>) -> WindowDockStatus {
        WindowDockStatus {
            supported: platform::is_supported(),
            attached: false,
            mode: WindowDockMode::SideLeft,
            window: None,
            actual_rect: None,
            permission_granted: platform::is_permission_granted(),
            lost,
            message,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_common_mobile_emulators() {
        assert!(is_likely_emulator("Simulator", "iPhone 16 Pro — iOS 18.2"));
        assert!(is_likely_emulator("Device Hub", "Pixel 9"));
        assert!(is_likely_emulator(
            "qemu-system-aarch64",
            "Android Emulator - Pixel_8:5554"
        ));
        assert!(is_likely_emulator("MuMuPlayer", "Android 12"));
        assert!(!is_likely_emulator(
            "Google Chrome",
            "GitHub - peek-desktop"
        ));
    }

    #[test]
    fn sorts_emulators_before_regular_windows() {
        let mut list = vec![
            ExternalWindowInfo {
                id: "2".into(),
                pid: 20,
                app_name: "Chrome".into(),
                title: "Docs".into(),
                x: 0.0,
                y: 0.0,
                width: 1200.0,
                height: 800.0,
                is_emulator: false,
            },
            ExternalWindowInfo {
                id: "1".into(),
                pid: 10,
                app_name: "Simulator".into(),
                title: "iPhone 16".into(),
                x: 0.0,
                y: 0.0,
                width: 390.0,
                height: 844.0,
                is_emulator: true,
            },
        ];
        sort_external_windows(&mut list);
        assert_eq!(list[0].app_name, "Simulator");
        assert_eq!(list[1].app_name, "Chrome");
    }

    #[test]
    fn computes_zero_overlap_seamless_layouts() {
        let work = LogicalRect {
            x: 0.0,
            y: 25.0,
            width: 1512.0,
            height: 920.0,
        };

        // 场景 1：主窗口占满整个屏幕时左贴合 -> 自动右移并收窄主窗口，0px 无缝贴合、0 重叠
        let full_main = LogicalRect {
            x: 0.0,
            y: 25.0,
            width: 1512.0,
            height: 920.0,
        };
        let left_full =
            compute_seamless_layout(full_main, 400.0, WindowDockMode::SideLeft, Some(work), true);
        assert_eq!(left_full.target_rect.x, 0.0);
        assert_eq!(left_full.target_rect.width, 400.0);
        let adj = left_full.adjusted_main_rect.expect("主窗应自动让位");
        assert_eq!(adj.x, 400.0);
        assert_eq!(adj.width, 1112.0);
        assert_eq!(adj.y, left_full.target_rect.y);
        assert_eq!(adj.height, left_full.target_rect.height);

        // 场景 2：主窗口左侧已有充裕空间时 -> 主窗口不动，目标窗口 0px 紧贴主窗左缘
        let centered_main = LogicalRect {
            x: 500.0,
            y: 60.0,
            width: 960.0,
            height: 820.0,
        };
        let left_free = compute_seamless_layout(
            centered_main,
            390.0,
            WindowDockMode::SideLeft,
            Some(work),
            true,
        );
        assert_eq!(left_free.adjusted_main_rect, None);
        assert_eq!(left_free.target_rect.x, 110.0);
        assert_eq!(left_free.target_rect.x + left_free.target_rect.width, 500.0);

        // 场景 3：右贴合空间不足时 -> 目标贴屏幕右缘，主窗口向左紧贴无缝衔接
        let right_full = compute_seamless_layout(
            full_main,
            400.0,
            WindowDockMode::SideRight,
            Some(work),
            true,
        );
        assert_eq!(right_full.target_rect.x, 1112.0);
        let adj_r = right_full.adjusted_main_rect.expect("主窗应向左让位");
        assert_eq!(adj_r.x, 0.0);
        assert_eq!(adj_r.width, 1112.0);
        assert_eq!(adj_r.x + adj_r.width, right_full.target_rect.x);
    }
}
