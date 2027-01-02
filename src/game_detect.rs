//! Universal foreground game detection across all launchers + fullscreen D3D/DX12/Vulkan.
//! O(1) at idle: inspects only `GetForegroundWindow()` and caches `(hwnd, pid, fullscreen)`.

use std::collections::HashSet;

use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, MODULEENTRY32W, TH32CS_SNAPMODULE,
    TH32CS_SNAPMODULE32,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Shell::{SHQueryUserNotificationState, QUNS_RUNNING_D3D_FULL_SCREEN};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, IsWindowVisible, GWL_EXSTYLE, WS_EX_TOOLWINDOW,
};

use crate::config::GuardConfig;
use crate::process::IdleScanHit;

const KNOWN_EMULATORS: &[&str] = &[
    "pcsx2-qt.exe", "rpcs3.exe", "shadps4.exe", "dolphin.exe", "cemu.exe", "ryujinx.exe",
    "yuzu.exe", "retroarch.exe", "xenia.exe", "xenia_canary.exe", "ppssppwindows64.exe",
    "duckstation-qt-x64-releaseltcg.exe", "vita3k.exe",
];

const EXCLUDED_NON_GAMES: &[&str] = &[
    // Browsers
    "chrome.exe", "msedge.exe", "firefox.exe", "brave.exe", "opera.exe", "opera_gx.exe",
    "vivaldi.exe", "arc.exe", "zen.exe", "librewolf.exe", "waterfox.exe", "thorium.exe",
    "floorp.exe",
    // Media players
    "vlc.exe", "mpv.exe", "spotify.exe", "applemusic.exe", "tidal.exe", "youtube music.exe",
    "ytm-rs.exe", "youtube-music.exe", "youtubemusic.exe", "cider.exe", "pear-desktop.exe",
    "foobar2000.exe", "musicbee.exe", "potplayermini64.exe",
    // IDEs & terminals
    "code.exe", "cursor.exe", "devenv.exe", "rider64.exe", "idea64.exe", "windowsterminal.exe",
    "powershell.exe", "pwsh.exe", "cmd.exe",
    // Comms & creative apps
    "discord.exe", "discordptb.exe", "discordcanary.exe", "obs64.exe", "obs32.exe",
    "slack.exe", "teams.exe", "ms-teams.exe", "telegram.exe", "whatsapp.exe", "blender.exe",
    "unrealeditor.exe", "unity.exe", "photoshop.exe", "krita.exe", "notion.exe", "obsidian.exe",
    // Shells & overlays
    "explorer.exe", "dwm.exe", "smooth.exe", "ailand.exe", "ailand-guard.exe",
    "wallpaper32.exe", "wallpaper64.exe", "rtss.exe", "msiafterburner.exe",
    "gameoverlayui.exe", "gameoverlayui64.exe", "losslessscaling.exe",
    "searchhost.exe", "shellexperiencehost.exe", "startmenuexperiencehost.exe",
    "applicationframehost.exe", "lockapp.exe", "textinputhost.exe",
    // Launchers
    "steam.exe", "steamwebhelper.exe", "epicgameslauncher.exe", "epicwebhelper.exe",
    "eadesktop.exe", "ealauncher.exe", "upc.exe", "ubisoftconnect.exe", "galaxyclient.exe",
    "playnite.desktopapp.exe", "playnite.fullscreenapp.exe", "riotclientux.exe",
    "riotclientuxrender.exe", "riotclientservices.exe", "battle.net.exe",
    "battle.net launcher.exe", "blizzardbrowser.exe", "xboxpcapp.exe",
    // Anti-cheats / installers / crash handlers
    "vgc.exe", "vgtray.exe", "easyanticheat.exe", "easyanticheat_eos.exe", "beservice.exe",
    "battleye.exe", "faceitclient.exe", "faceitservice.exe", "crashpad_handler.exe",
    "crashreporter.exe", "unitycrashhandler64.exe", "unitycrashhandler32.exe", "setup.exe",
    "unins000.exe", "updater.exe", "launcher.exe",
];

const GAME_DIR_MARKERS: &[&str] = &[
    r"\steamapps\common\",
    r"\epic games\",
    r"\gog galaxy\games\",
    r"\gog games\",
    r"\xboxgames\",
    r"\ubisoft\",
    r"\ea games\",
    r"\origin games\",
    r"\riot games\",
    r"\battle.net\",
    r"\blizzard\",
    r"\call of duty\",
    r"\overwatch\",
    r"\world of warcraft\",
];

const GAME_ENGINE_CLASSES: &[&str] = &[
    "unrealwindow", "unitywndclass", "sdl_app", "glfw30", "grcwindow", "rage", "valve001",
    "tankwindowclass", "gxwindowclass", "w2viewportclass", "cryengine", "frostbite",
    "direct3dwindowclass", "launchunrealuwindowsclient", "lwjgl", "respawn001", "snowdrop",
];

const DESKTOP_CLASSES: &[&str] = &["progman", "workerw", "shell_traywnd", "shell_secondarytraywnd"];

fn is_excluded_substring(exe_lower: &str) -> bool {
    exe_lower.contains("crashpad")
        || exe_lower.contains("crashreport")
        || exe_lower.contains("anticheat")
        || exe_lower.contains("vcredist")
        || exe_lower.contains("prereq")
        || exe_lower.contains("webview")
}

/// Pure classifier returning `true` when the foreground window belongs to a real game.
#[allow(clippy::too_many_arguments)]
pub fn classify_game_candidate(
    exe_lower: &str,
    full_path: &str,
    class_name: &str,
    is_fullscreen: bool,
    d3d_or_vk: bool,
    custom_dirs: &[String],
    watched_exes: &HashSet<String>,
    excluded_exes: &[String],
) -> bool {
    if exe_lower.is_empty() {
        return false;
    }
    if watched_exes.contains(exe_lower) {
        return true;
    }
    if EXCLUDED_NON_GAMES.contains(&exe_lower)
        || is_excluded_substring(exe_lower)
        || excluded_exes.iter().any(|e| e == exe_lower)
    {
        return false;
    }
    let cls = class_name.to_ascii_lowercase();
    if DESKTOP_CLASSES.contains(&cls.as_str()) {
        return false;
    }
    if KNOWN_EMULATORS.contains(&exe_lower) {
        return true;
    }
    let norm_path = full_path.replace('/', "\\").to_ascii_lowercase();
    let in_riot_client = norm_path.contains(r"\riot games\riot client\");
    let in_known_dir = !in_riot_client && GAME_DIR_MARKERS.iter().any(|m| norm_path.contains(m));
    let in_custom_dir = custom_dirs.iter().any(|raw| {
        let dir = raw.trim().replace('/', "\\").to_ascii_lowercase();
        !dir.is_empty() && norm_path.starts_with(&dir)
    });
    if in_known_dir || in_custom_dir {
        return true;
    }
    if exe_lower.ends_with("-win64-shipping.exe") || exe_lower.ends_with("-win32-shipping.exe") {
        return true;
    }
    GAME_ENGINE_CLASSES.contains(&cls.as_str()) || (is_fullscreen && d3d_or_vk)
}

fn query_exe_path(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            h,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(h);
        (ok.is_ok() && len > 0).then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }
}

fn query_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len > 0 {
        String::from_utf16_lossy(&buf[..len as usize])
    } else {
        String::new()
    }
}

fn is_window_fullscreen(hwnd: HWND, wr: RECT) -> bool {
    let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(mon, &mut mi) }.as_bool() {
        return false;
    }
    let mr = mi.rcMonitor;
    wr.left <= mr.left + 2
        && wr.top <= mr.top + 2
        && wr.right >= mr.right - 2
        && wr.bottom >= mr.bottom - 2
}

fn has_d3d_or_vulkan(pid: u32) -> bool {
    if unsafe { matches!(SHQueryUserNotificationState(), Ok(QUNS_RUNNING_D3D_FULL_SCREEN)) } {
        return true;
    }
    let Ok(snap) = (unsafe {
        CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid)
    }) else {
        return false;
    };
    let mut entry = MODULEENTRY32W {
        dwSize: std::mem::size_of::<MODULEENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = false;
    if unsafe { Module32FirstW(snap, &mut entry) }.is_ok() {
        loop {
            let len = entry
                .szModule
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szModule.len());
            let name = String::from_utf16_lossy(&entry.szModule[..len]).to_ascii_lowercase();
            if matches!(name.as_str(), "d3d12.dll" | "d3d12core.dll" | "vulkan-1.dll" | "d3d9.dll") {
                found = true;
                break;
            }
            if unsafe { Module32NextW(snap, &mut entry) }.is_err() {
                break;
            }
        }
    }
    unsafe { let _ = CloseHandle(snap); }
    found
}

/// Stateful O(1) foreground detector avoiding redundant handle opens on static non-game windows.
#[derive(Default)]
pub struct GameDetector {
    last_hwnd: isize,
    last_pid: u32,
    last_fullscreen: bool,
    self_pid: u32,
}

impl GameDetector {
    pub fn new() -> Self {
        Self {
            self_pid: std::process::id(),
            ..Default::default()
        }
    }

    pub fn detect_foreground_game(
        &mut self,
        cfg: &GuardConfig,
        watched: &HashSet<String>,
    ) -> Option<IdleScanHit> {
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.0.is_null() || !unsafe { IsWindowVisible(hwnd) }.as_bool() {
            self.last_hwnd = 0;
            return None;
        }
        let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
            return None;
        }
        let mut wr = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut wr) }.is_err()
            || (wr.right - wr.left) < 240
            || (wr.bottom - wr.top) < 140
        {
            return None;
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)); }
        if pid == 0 || pid == self.self_pid {
            return None;
        }
        let fullscreen = is_window_fullscreen(hwnd, wr);
        let hwnd_raw = hwnd.0 as isize;
        if hwnd_raw == self.last_hwnd && pid == self.last_pid && fullscreen == self.last_fullscreen {
            return None;
        }
        self.last_hwnd = hwnd_raw;
        self.last_pid = pid;
        self.last_fullscreen = fullscreen;

        let full_path = query_exe_path(pid)?;
        let exe_orig = full_path.rsplit(['\\', '/']).next().unwrap_or(&full_path).to_string();
        let exe_lower = exe_orig.to_ascii_lowercase();
        let class_name = query_class_name(hwnd);
        let d3d_or_vk = if fullscreen { has_d3d_or_vulkan(pid) } else { false };
        if classify_game_candidate(
            &exe_lower,
            &full_path,
            &class_name,
            fullscreen,
            d3d_or_vk,
            &cfg.custom_game_dirs,
            watched,
            &cfg.excluded_exes,
        ) {
            self.last_hwnd = 0;
            return Some(IdleScanHit { pid, exe_orig, exe_lower });
        }
        None
    }

    pub fn clear_cache(&mut self) {
        self.last_hwnd = 0;
        self.last_pid = 0;
        self.last_fullscreen = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_all_launchers_custom_dirs_emulators_and_dx12_fullscreen() {
        let watched = HashSet::new();
        let custom = vec![r"D:\MyGames".to_string()];
        let excl: Vec<String> = Vec::new();
        for path in [
            r"C:\Program Files (x86)\Steam\steamapps\common\Hades II\Hades2.exe",
            r"D:\Epic Games\AlanWake2\AW2-Win64-Shipping.exe",
            r"C:\GOG Galaxy\Games\Cyberpunk 2077\Cyberpunk2077.exe",
            r"C:\XboxGames\Starfield\Content\Starfield.exe",
            r"C:\Ubisoft\Ubisoft Game Launcher\games\AC\AC.exe",
            r"C:\EA Games\Jedi\Jedi.exe",
            r"C:\Riot Games\VALORANT\live\VALORANT-Win64-Shipping.exe",
            r"C:\Battle.net\Diablo IV\Diablo IV.exe",
            r"D:\MyGames\Indie\indie.exe",
        ] {
            let exe = path.rsplit('\\').next().unwrap().to_ascii_lowercase();
            assert!(
                classify_game_candidate(&exe, path, "AppWin", false, false, &custom, &watched, &excl),
                "expected game: {path}"
            );
        }
        assert!(classify_game_candidate("pcsx2-qt.exe", r"C:\Emu\pcsx2-qt.exe", "Qt6", false, false, &[], &watched, &excl));
        assert!(classify_game_candidate("custom.exe", r"C:\Portable\custom.exe", "App", true, true, &[], &watched, &excl));
        assert!(!classify_game_candidate("custom.exe", r"C:\Portable\custom.exe", "App", false, true, &[], &watched, &excl));
    }

    #[test]
    fn excludes_browsers_ides_launchers_overlays_and_anticheats_while_allowing_watched_override() {
        let mut watched = HashSet::new();
        watched.insert("mybench.exe".to_string());
        let excl = vec!["ignoredgame.exe".to_string()];
        for (exe, path) in [
            ("chrome.exe", r"C:\Program Files\Google\Chrome\chrome.exe"),
            ("vlc.exe", r"C:\Program Files\VideoLAN\VLC\vlc.exe"),
            ("ytm-rs.exe", r"C:\Users\u\AppData\Local\Programs\ytm-rs\ytm-rs.exe"),
            ("youtube-music.exe", r"C:\Apps\youtube-music.exe"),
            ("youtubemusic.exe", r"C:\Apps\youtubemusic.exe"),
            ("cider.exe", r"C:\Apps\Cider\cider.exe"),
            ("pear-desktop.exe", r"C:\Apps\pear-desktop.exe"),
            ("code.exe", r"C:\VSCode\code.exe"),
            ("discord.exe", r"C:\Discord\discord.exe"),
            ("steam.exe", r"C:\Steam\steam.exe"),
            ("steamwebhelper.exe", r"C:\Steam\steamwebhelper.exe"),
            ("epicgameslauncher.exe", r"C:\Epic Games\Launcher\epicgameslauncher.exe"),
            ("riotclientux.exe", r"C:\Riot Games\Riot Client\riotclientux.exe"),
            ("gameoverlayui64.exe", r"C:\Steam\gameoverlayui64.exe"),
            ("easyanticheat_eos.exe", r"C:\Steam\steamapps\common\G\easyanticheat_eos.exe"),
            ("crashpad_handler.exe", r"C:\Steam\steamapps\common\G\crashpad_handler.exe"),
            ("ignoredgame.exe", r"C:\Steam\steamapps\common\G\ignoredgame.exe"),
        ] {
            assert!(
                !classify_game_candidate(exe, path, "Chrome_WidgetWin_1", true, true, &[], &watched, &excl),
                "must exclude: {exe}"
            );
        }
        assert!(classify_game_candidate("mybench.exe", r"C:\Bench\mybench.exe", "App", false, false, &[], &watched, &excl));
    }
}
