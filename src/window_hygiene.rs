//! Non-destructive window hygiene on game launch: closes visible main windows of Steam
//! (via `WM_CLOSE`, NEVER killing `steam.exe`), Playnite, and other launchers.

use std::collections::HashMap;

use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
    IsWindowVisible, PostMessageW, WM_CLOSE,
};

use crate::config::GameProfile;
use crate::process::ProcEntry;

const STEAM_WINDOW_CLASSES: &[&str] = &["sdl_app", "vguipopupwindow", "chrome_widgetwin_1"];
const PLAYNITE_EXES: &[&str] = &["playnite.desktopapp.exe", "playnite.fullscreenapp.exe"];
const OTHER_LAUNCHER_EXES: &[&str] = &[
    "epicgameslauncher.exe",
    "eadesktop.exe",
    "ealauncher.exe",
    "upc.exe",
    "ubisoftconnect.exe",
    "galaxyclient.exe",
    "battle.net.exe",
    "riotclientux.exe",
    "xboxpcapp.exe",
];

/// Pure predicate deciding whether a top-level window should receive `WM_CLOSE`.
pub fn should_close_window_meta(
    exe_lower: &str,
    class_name: &str,
    title: &str,
    is_visible: bool,
    width: i32,
    height: i32,
    profile: &GameProfile,
) -> bool {
    if !is_visible || width <= 0 || height <= 0 {
        return false;
    }
    if matches!(exe_lower, "discord.exe" | "smooth.exe" | "ailand.exe" | "ailand-guard.exe" | "gameoverlayui.exe" | "gameoverlayui64.exe") {
        return false;
    }
    let cls = class_name.to_ascii_lowercase();
    if matches!(exe_lower, "steam.exe" | "steamwebhelper.exe") {
        return profile.close_steam_window
            && width >= 360
            && height >= 240
            && !title.trim().is_empty()
            && STEAM_WINDOW_CLASSES.contains(&cls.as_str());
    }
    if PLAYNITE_EXES.contains(&exe_lower) {
        return profile.close_playnite && width >= 320 && height >= 220;
    }
    if OTHER_LAUNCHER_EXES.contains(&exe_lower) {
        return profile.close_launcher_windows && width >= 320 && height >= 220;
    }
    false
}

struct HygieneCtx<'a> {
    pid_to_exe: &'a HashMap<u32, String>,
    game_pid: u32,
    profile: &'a GameProfile,
    closed: usize,
}

unsafe extern "system" fn enum_hygiene_proc(hwnd: HWND, lp: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lp.0 as *mut HygieneCtx<'_>) };
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)); }
    if pid == 0 || pid == ctx.game_pid {
        return BOOL(1);
    }
    let Some(exe_lower) = ctx.pid_to_exe.get(&pid) else {
        return BOOL(1);
    };
    let visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
    if !visible {
        return BOOL(1);
    }
    let mut wr = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut wr) }.is_err() {
        return BOOL(1);
    }
    let mut cls_buf = [0u16; 128];
    let cls_len = unsafe { GetClassNameW(hwnd, &mut cls_buf) };
    let class_name = if cls_len > 0 { String::from_utf16_lossy(&cls_buf[..cls_len as usize]) } else { String::new() };
    let mut title_buf = [0u16; 128];
    let title_len = unsafe { GetWindowTextW(hwnd, &mut title_buf) };
    let title = if title_len > 0 { String::from_utf16_lossy(&title_buf[..title_len as usize]) } else { String::new() };

    if should_close_window_meta(
        exe_lower,
        &class_name,
        &title,
        visible,
        wr.right - wr.left,
        wr.bottom - wr.top,
        ctx.profile,
    ) {
        unsafe { let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)); }
        ctx.closed += 1;
    }
    BOOL(1)
}

/// Sends `WM_CLOSE` to visible main windows of Steam (without killing `steam.exe`),
/// Playnite, and other launchers when a game starts.
pub fn close_unnecessary_windows(snap: &[ProcEntry], game_pid: u32, profile: &GameProfile) -> usize {
    if !profile.close_steam_window && !profile.close_playnite && !profile.close_launcher_windows {
        return 0;
    }
    let mut pid_to_exe: HashMap<u32, String> = HashMap::new();
    for entry in snap {
        let relevant = matches!(entry.exe_lower.as_str(), "steam.exe" | "steamwebhelper.exe")
            || PLAYNITE_EXES.contains(&entry.exe_lower.as_str())
            || OTHER_LAUNCHER_EXES.contains(&entry.exe_lower.as_str());
        if relevant && entry.pid != game_pid {
            pid_to_exe.insert(entry.pid, entry.exe_lower.clone());
        }
    }
    if pid_to_exe.is_empty() {
        return 0;
    }
    let mut ctx = HygieneCtx {
        pid_to_exe: &pid_to_exe,
        game_pid,
        profile,
        closed: 0,
    };
    unsafe {
        let _ = EnumWindows(Some(enum_hygiene_proc), LPARAM((&mut ctx as *mut _) as isize));
    }
    ctx.closed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closes_steam_main_window_without_touching_hidden_popups_or_overlays() {
        let p = GameProfile::default();
        assert!(should_close_window_meta("steam.exe", "SDL_app", "Steam", true, 1280, 720, &p));
        assert!(should_close_window_meta("steamwebhelper.exe", "Chrome_WidgetWin_1", "Steam", true, 1024, 700, &p));
        assert!(!should_close_window_meta("steam.exe", "SDL_app", "Steam", false, 1280, 720, &p));
        assert!(!should_close_window_meta("steam.exe", "SDL_app", "Friends", true, 280, 400, &p));
        assert!(!should_close_window_meta("steam.exe", "SDL_app", "", true, 1280, 720, &p));
        assert!(!should_close_window_meta("gameoverlayui64.exe", "SDL_app", "Overlay", true, 1920, 1080, &p));
        assert!(!should_close_window_meta("discord.exe", "Chrome_WidgetWin_1", "Discord", true, 1280, 720, &p));
    }

    #[test]
    fn closes_playnite_and_other_launchers_only_when_enabled() {
        let mut p = GameProfile::default();
        assert!(should_close_window_meta("playnite.desktopapp.exe", "HwndWrapper", "Playnite", true, 1200, 800, &p));
        assert!(should_close_window_meta("epicgameslauncher.exe", "UnrealWindow", "Epic Games", true, 1200, 800, &p));
        assert!(should_close_window_meta("eadesktop.exe", "Qt", "EA", true, 900, 700, &p));
        assert!(should_close_window_meta("ubisoftconnect.exe", "Scimitar", "Ubisoft", true, 900, 700, &p));
        assert!(should_close_window_meta("battle.net.exe", "Qt", "Battle.net", true, 900, 700, &p));
        assert!(should_close_window_meta("riotclientux.exe", "Chrome_WidgetWin_1", "Riot", true, 900, 700, &p));
        p.close_launcher_windows = false;
        assert!(!should_close_window_meta("epicgameslauncher.exe", "UnrealWindow", "Epic Games", true, 1200, 800, &p));
    }
}
