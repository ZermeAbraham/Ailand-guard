//! Path auto-detection via Windows Registry (`HKCU\...\Run`, `HKCU\Software\Valve\Steam`),
//! `%LOCALAPPDATA%`, and `current_exe()`. Zero hardcoded usernames or personal paths.

use std::fs;
use std::path::{Path, PathBuf};

use windows::core::{w, PCWSTR};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
};

use crate::config::PathsConfig;

pub const DEFAULT_PROFILES_TOML: &str = include_str!("../profiles.default.toml");

#[derive(Debug, Clone)]
pub struct ResolvedPaths {
    pub smooth_exe: Option<PathBuf>,
    pub ailand_ui_exe: Option<PathBuf>,
    pub steam_exe: Option<PathBuf>,
    pub discord_exe: Option<PathBuf>,
    pub sessions_queue: PathBuf,
    pub state_json: PathBuf,
    pub profiles_toml: PathBuf,
}

fn guard_data_dir() -> PathBuf {
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        PathBuf::from(local).join("AilandGuard")
    } else {
        PathBuf::from(".")
    }
}

fn read_hkcu_string(subkey: PCWSTR, value_name: PCWSTR) -> Option<String> {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey, Some(0), KEY_READ, &mut hkey).is_err() {
            return None;
        }
        let mut byte_len = 0u32;
        if RegQueryValueExW(hkey, value_name, None, None, None, Some(&mut byte_len)).is_err()
            || byte_len < 2
        {
            let _ = RegCloseKey(hkey);
            return None;
        }
        let mut buf = vec![0u16; (byte_len as usize).div_ceil(2)];
        let ok = RegQueryValueExW(
            hkey,
            value_name,
            None,
            None,
            Some(buf.as_mut_ptr().cast::<u8>()),
            Some(&mut byte_len),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if !ok {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..end]).trim().to_string();
        (!s.is_empty()).then_some(s)
    }
}

/// Extracts the executable path from a Windows command line (stripping quotes and CLI args).
pub fn extract_exe_from_cmdline(raw: &str) -> Option<PathBuf> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    let path_str = if let Some(after_q) = t.strip_prefix('"') {
        after_q.split('"').next().unwrap_or("")
    } else if let Some(idx) = t.to_ascii_lowercase().find(".exe") {
        &t[..idx + 4]
    } else {
        t.split_whitespace().next().unwrap_or("")
    };
    let normalized = path_str.replace('/', "\\");
    let p = PathBuf::from(normalized);
    p.is_file().then_some(p)
}

fn existing_override(raw: &str) -> Option<PathBuf> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    let p = PathBuf::from(t.replace('/', "\\"));
    p.is_file().then_some(p)
}

pub fn default_profiles_path() -> PathBuf {
    guard_data_dir().join("profiles.toml")
}

/// Ensures `profiles.toml` exists on disk (writes embedded default on first run) and returns its path.
pub fn ensure_profiles_toml(custom_config: Option<&Path>) -> PathBuf {
    if let Some(p) = custom_config {
        return p.to_path_buf();
    }
    let path = default_profiles_path();
    if !path.exists() {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(&path, DEFAULT_PROFILES_TOML);
    }
    path
}

fn detect_smooth_exe() -> Option<PathBuf> {
    let run_key = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    if let Some(cmd) = read_hkcu_string(run_key, w!("Smooth")) {
        if let Some(p) = extract_exe_from_cmdline(&cmd) {
            return Some(p);
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let p = PathBuf::from(local).join("Programs").join("Smooth").join("smooth.exe");
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let p = dir.join("smooth.exe");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn detect_ailand_exe() -> Option<PathBuf> {
    let run_key = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    if let Some(cmd) = read_hkcu_string(run_key, w!("Ailand")) {
        if let Some(p) = extract_exe_from_cmdline(&cmd) {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let p = dir.join("ailand.exe");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let p = PathBuf::from(local).join("Programs").join("Ailand").join("ailand.exe");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn detect_steam_exe() -> Option<PathBuf> {
    let steam_key = w!("Software\\Valve\\Steam");
    if let Some(raw) = read_hkcu_string(steam_key, w!("SteamExe")) {
        if let Some(p) = extract_exe_from_cmdline(&raw) {
            return Some(p);
        }
    }
    if let Some(dir) = read_hkcu_string(steam_key, w!("SteamPath")) {
        let p = PathBuf::from(dir.replace('/', "\\")).join("steam.exe");
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(pf86) = std::env::var_os("ProgramFiles(x86)") {
        let p = PathBuf::from(pf86).join("Steam").join("steam.exe");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn parse_app_semver(name: &str) -> Vec<u64> {
    name.strip_prefix("app-")
        .unwrap_or(name)
        .split('.')
        .map(|s| s.parse::<u64>().unwrap_or(0))
        .collect()
}

fn detect_discord_exe() -> Option<PathBuf> {
    let local = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
    for (dir, exe) in [
        ("Discord", "Discord.exe"),
        ("DiscordPTB", "DiscordPTB.exe"),
        ("DiscordCanary", "DiscordCanary.exe"),
    ] {
        let base = local.join(dir);
        let Ok(entries) = fs::read_dir(&base) else {
            continue;
        };
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|x| x.path()))
            .filter(|p| {
                p.is_dir()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("app-"))
                    && p.join(exe).is_file()
            })
            .collect();
        dirs.sort_by(|a, b| {
            let na = a.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let nb = b.file_name().and_then(|n| n.to_str()).unwrap_or("");
            parse_app_semver(na).cmp(&parse_app_semver(nb)).then_with(|| na.cmp(nb))
        });
        if let Some(best) = dirs.pop() {
            return Some(best.join(exe));
        }
    }
    None
}

pub fn resolve_paths(cfg: &PathsConfig, custom_config: Option<&Path>) -> ResolvedPaths {
    let data_dir = guard_data_dir();
    let profiles_toml = ensure_profiles_toml(custom_config);
    let smooth_exe = existing_override(&cfg.smooth_exe).or_else(detect_smooth_exe);
    let ailand_ui_exe = existing_override(&cfg.ailand_ui_exe).or_else(detect_ailand_exe);
    let steam_exe = existing_override(&cfg.steam_exe).or_else(detect_steam_exe);
    let discord_exe = existing_override(&cfg.discord_exe).or_else(detect_discord_exe);
    let sessions_queue = if !cfg.sessions_queue.trim().is_empty() {
        PathBuf::from(cfg.sessions_queue.trim().replace('/', "\\"))
    } else {
        data_dir.join("sessions_queue.jsonl")
    };
    let state_json = data_dir.join("state.json");

    ResolvedPaths {
        smooth_exe,
        ailand_ui_exe,
        steam_exe,
        discord_exe,
        sessions_queue,
        state_json,
        profiles_toml,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts_discord_app_dirs_by_semver() {
        assert!(parse_app_semver("app-1.0.10000") > parse_app_semver("app-1.0.9999"));
        assert!(parse_app_semver("app-1.1.0") > parse_app_semver("app-1.0.9999"));
    }
}
