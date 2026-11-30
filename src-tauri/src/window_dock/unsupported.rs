use super::{ExternalWindowInfo, LogicalRect};
use tauri::AppHandle;

pub fn is_supported() -> bool {
    false
}

pub fn is_permission_granted() -> bool {
    false
}

pub fn request_permission() -> Result<bool, String> {
    Ok(false)
}

pub fn read_main_visible_outer_rect(_app: &AppHandle, _scale: f64) -> Option<LogicalRect> {
    None
}

pub fn set_main_visible_outer_rect(_app: &AppHandle, _rect: LogicalRect, _scale: f64) -> bool {
    false
}

pub fn list_external_windows() -> Vec<ExternalWindowInfo> {
    Vec::new()
}

pub fn is_window_alive(_info: &ExternalWindowInfo) -> bool {
    false
}

pub fn position_window(
    _app: &AppHandle,
    _info: &ExternalWindowInfo,
    desired: LogicalRect,
    _scale: f64,
    _raise_target: bool,
) -> Result<LogicalRect, String> {
    Ok(desired)
}

pub fn bring_companion_if_occluded(
    _app: &AppHandle,
    _info: &ExternalWindowInfo,
) -> Result<(), String> {
    Ok(())
}

pub fn restore_window(_info: &ExternalWindowInfo, _original: LogicalRect) -> Result<(), String> {
    Ok(())
}
