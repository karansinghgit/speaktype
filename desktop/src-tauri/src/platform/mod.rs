//! Operating-system specific code. Each OS has its own folder and exposes the
//! same items, so the rest of the app never needs `cfg` checks:
//!
//! - `DEFAULT_HOTKEY`: the shortcut used until the user picks one.
//! - `MODIFIER_HOTKEYS`, `start_modifier_hotkey`, `stop_modifier_hotkey`:
//!   hotkeys made of one modifier key, where the OS allows listening for them.
//! - `send_paste_shortcut`: presses the paste keys for the focused app.
//! - `setup_notes`: OS-specific hints shown in Settings.
//! - `permissions`, `request_permission`, `permission_settings_url`: the OS
//!   permissions dictation needs, for onboarding and Settings.
//! - `style_main_window`, `sync_dock_icon`: native window chrome and Dock behavior.
//! - `NEURAL_ENGINE`, `extract_zip`, `ORT_ACCELERATOR`: speech model acceleration.

use enigo::{Direction, Enigo, Key, Keyboard};
use serde::{Deserialize, Serialize};
use tauri::AppHandle;

/// Shows the macOS Dock icon whenever the main window is visible, or when the
/// tray icon is hidden so the user always has a way back into SpeakType.
pub fn should_show_dock_icon(main_visible: bool, tray_visible: bool) -> bool {
    main_visible || !tray_visible
}

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::*;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
pub use windows::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PermissionKind {
    Microphone,
    Accessibility,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Permission {
    pub kind: PermissionKind,
    pub granted: bool,
}

/// A change in a single-modifier hotkey.
// Only the macOS listener sends these so far.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyEvent {
    Down,
    Up,
    /// Another key was pressed while the hotkey was held.
    Interrupted,
}

pub fn sync_dock_icon_for_app(app: &AppHandle, main_visible: bool, tray_visible: bool) {
    sync_dock_icon(app, should_show_dock_icon(main_visible, tray_visible));
}

/// Receives single-modifier hotkey changes. Called on the listener's own
/// thread, so it should return quickly.
pub type HotkeyHandler = Box<dyn Fn(HotkeyEvent) + Send + Sync>;

/// Holds the modifiers, taps `key`, then releases the modifiers even if the tap failed.
fn press_combo(enigo: &mut Enigo, modifiers: &[Key], key: Key) -> Result<(), String> {
    let mut result = Ok(());
    let mut held = Vec::new();
    for modifier in modifiers {
        match enigo.key(*modifier, Direction::Press) {
            Ok(()) => held.push(*modifier),
            Err(e) => {
                result = Err(e);
                break;
            }
        }
    }
    if result.is_ok() {
        result = enigo.key(key, Direction::Click);
    }
    for modifier in held.iter().rev() {
        let _ = enigo.key(*modifier, Direction::Release);
    }
    result.map_err(|e| format!("Couldn't simulate paste: {e}"))
}

#[cfg(test)]
mod tests {
    use super::should_show_dock_icon;

    #[test]
    fn dock_icon_hides_only_when_window_closed_and_tray_present() {
        assert!(should_show_dock_icon(true, true));
        assert!(should_show_dock_icon(true, false));
        assert!(should_show_dock_icon(false, false));
        assert!(!should_show_dock_icon(false, true));
    }
}
