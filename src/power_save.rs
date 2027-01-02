//! Shared EcoQoS / priority primitives and deterministic power-saving controller
//! for secondary background apps during any game session.
//!
//! Strictly protects system, audio/voice, streaming, overlay, Ailand/Smooth, Steam core,
//! anti-cheat processes, the active game, and whatever app currently has foreground focus.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows::Win32::System::Threading::{
    GetPriorityClass, GetProcessTimes, OpenProcess, SetPriorityClass, SetProcessInformation,
    ProcessPowerThrottling, BELOW_NORMAL_PRIORITY_CLASS, IDLE_PRIORITY_CLASS,
    PROCESS_CREATION_FLAGS, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION,
};

use crate::glog;
use crate::process::ProcEntry;
use crate::rest::foreground_pid;

const FOREGROUND_GRACE_DURATION: Duration = Duration::from_secs(15);

/// Inviolable whitelist of system, audio/voice, streaming, overlay, shell, and anti-cheat processes.
const INVIOLABLE_WHITELIST: &[&str] = &[
    "system",
    "idle",
    "system idle process",
    "registry",
    "memcompression",
    "smss.exe",
    "csrss.exe",
    "wininit.exe",
    "winlogon.exe",
    "services.exe",
    "lsass.exe",
    "svchost.exe",
    "dwm.exe",
    "audiodg.exe",
    "explorer.exe",
    "sihost.exe",
    "taskhostw.exe",
    "ctfmon.exe",
    "fontdrvhost.exe",
    "conhost.exe",
    "rundll32.exe",
    "securityhealthservice.exe",
    "msmpeng.exe",
    // Voice & audio apps (never throttle during gameplay)
    "discord.exe",
    "discordptb.exe",
    "discordcanary.exe",
    "voicemeeter.exe",
    "voicemeeterpro.exe",
    "voicemeeter8.exe",
    "nvidia broadcast.exe",
    "spotify.exe",
    "applemusic.exe",
    "tidal.exe",
    "ytm-rs.exe",
    "youtube-music.exe",
    "youtubemusic.exe",
    "cider.exe",
    "foobar2000.exe",
    "musicbee.exe",
    // Streaming / overlays
    "obs64.exe",
    "obs32.exe",
    "streamlabs obs.exe",
    "rtss.exe",
    "msiafterburner.exe",
    "presentmon.exe",
    "gameoverlayui.exe",
    "gameoverlayui64.exe",
    // Ailand / Smooth / Steam core
    "smooth.exe",
    "ailand.exe",
    "ailand-guard.exe",
    "steam.exe",
    "steamservice.exe",
    // Anti-cheats
    "vgc.exe",
    "vgtray.exe",
    "easyanticheat.exe",
    "easyanticheat_eos.exe",
    "beservice.exe",
    "faceitclient.exe",
    "faceitservice.exe",
];

const IDLE_PRIO_HELPERS: &[&str] = &[
    "steamwebhelper.exe",
    "epicwebhelper.exe",
    "eacefsubprocess.exe",
    "eabackgroundservice.exe",
    "blizzardbrowser.exe",
    "riotclientuxrender.exe",
    "galaxyclient helper.exe",
    "onedrive.exe",
    "googledrivesync.exe",
    "dropbox.exe",
    "creative cloud.exe",
    "ccxprocess.exe",
    "adobe desktop service.exe",
    "googleupdate.exe",
    "edgeupdate.exe",
];

const BELOW_NORMAL_BG_APPS: &[&str] = &[
    "chrome.exe",
    "msedge.exe",
    "brave.exe",
    "firefox.exe",
    "opera.exe",
    "opera_gx.exe",
    "vivaldi.exe",
    "code.exe",
    "cursor.exe",
    "notion.exe",
    "obsidian.exe",
    "slack.exe",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThrottledRecord {
    pub creation_time: u64,
    pub original_priority: u32,
    pub exe_lower: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerSaveTier {
    Idle,
    BelowNormal,
}

fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

pub fn query_process_times(handle: HANDLE) -> Option<(u64, u64)> {
    let mut create = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    unsafe {
        GetProcessTimes(handle, &mut create, &mut exit, &mut kernel, &mut user).ok()?;
    }
    let c = filetime_to_u64(create);
    let total = filetime_to_u64(kernel).saturating_add(filetime_to_u64(user));
    Some((c, total))
}

pub fn set_eco_qos(handle: HANDLE, enable: bool) {
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: if enable { PROCESS_POWER_THROTTLING_EXECUTION_SPEED } else { 0 },
    };
    unsafe {
        let _ = SetProcessInformation(
            handle,
            ProcessPowerThrottling,
            (&state as *const PROCESS_POWER_THROTTLING_STATE).cast(),
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
    }
}

/// Returns `true` when `exe_lower` must NEVER be throttled or power-saved.
pub fn is_protected_exe(exe_lower: &str, game_exe_lower: &str, user_exempt: &[String]) -> bool {
    if exe_lower.is_empty() || (!game_exe_lower.is_empty() && exe_lower == game_exe_lower) {
        return true;
    }
    if INVIOLABLE_WHITELIST.contains(&exe_lower) {
        return true;
    }
    user_exempt.iter().any(|e| e == exe_lower)
}

/// Guard against PID reuse: only restore a process if its creation timestamp matches exactly.
pub fn creation_time_matches(recorded: u64, current: u64) -> bool {
    recorded != 0 && recorded == current
}

/// Pure classifier selecting which secondary background apps enter EcoQoS during gameplay.
pub fn classify_power_save_target(
    exe_lower: &str,
    game_exe_lower: &str,
    user_exempt: &[String],
    throttle_steam_webhelper: bool,
) -> Option<PowerSaveTier> {
    if is_protected_exe(exe_lower, game_exe_lower, user_exempt) {
        return None;
    }
    if exe_lower == "steamwebhelper.exe" && !throttle_steam_webhelper {
        return None;
    }
    if IDLE_PRIO_HELPERS.contains(&exe_lower) {
        return Some(PowerSaveTier::Idle);
    }
    if BELOW_NORMAL_BG_APPS.contains(&exe_lower) {
        return Some(PowerSaveTier::BelowNormal);
    }
    None
}

pub fn apply_eco_and_priority(pid: u32, exe_lower: &str, prio: PROCESS_CREATION_FLAGS) -> Option<ThrottledRecord> {
    unsafe {
        let h = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_INFORMATION,
            false,
            pid,
        )
        .ok()?;
        let times = query_process_times(h);
        let orig_prio = GetPriorityClass(h);
        let Some((creation_time, _)) = times else {
            let _ = CloseHandle(h);
            return None;
        };
        if orig_prio == 0 || creation_time == 0 {
            let _ = CloseHandle(h);
            return None;
        }
        set_eco_qos(h, true);
        let _ = SetPriorityClass(h, prio);
        let _ = CloseHandle(h);
        Some(ThrottledRecord {
            creation_time,
            original_priority: orig_prio,
            exe_lower: exe_lower.to_string(),
        })
    }
}

pub fn restore_eco_and_priority(pid: u32, rec: &ThrottledRecord) -> bool {
    unsafe {
        let Ok(h) = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_INFORMATION,
            false,
            pid,
        ) else {
            return false;
        };
        let cur_creation = query_process_times(h).map(|(c, _)| c).unwrap_or(0);
        if !creation_time_matches(rec.creation_time, cur_creation) {
            let _ = CloseHandle(h);
            return false;
        }
        set_eco_qos(h, false);
        let _ = SetPriorityClass(h, PROCESS_CREATION_FLAGS(rec.original_priority));
        let _ = CloseHandle(h);
        true
    }
}

/// Deterministic EcoQoS + lowered priority controller for secondary background apps in any game.
pub struct PowerSaveController {
    exempt_exes: Vec<String>,
    saved: HashMap<u32, ThrottledRecord>,
    fg_grace_until: HashMap<String, Instant>,
    self_pid: u32,
}

impl PowerSaveController {
    pub fn new(exempt_exes: Vec<String>) -> Self {
        Self {
            exempt_exes,
            saved: HashMap::new(),
            fg_grace_until: HashMap::new(),
            self_pid: std::process::id(),
        }
    }

    pub fn on_game_start(
        &mut self,
        snap: &[ProcEntry],
        game_pid: u32,
        game_exe_lower: &str,
        throttle_steam_webhelper: bool,
    ) -> usize {
        self.fg_grace_until.clear();
        self.apply_pass(snap, game_pid, game_exe_lower, throttle_steam_webhelper, Instant::now())
    }

    pub fn on_ingame_tick(
        &mut self,
        snap: &[ProcEntry],
        game_pid: u32,
        game_exe_lower: &str,
        throttle_steam_webhelper: bool,
    ) {
        let now = Instant::now();
        self.fg_grace_until.retain(|_, &mut until| now < until);
        let fg_pid = foreground_pid();
        let fg_exe = snap
            .iter()
            .find(|e| e.pid == fg_pid)
            .map(|e| e.exe_lower.as_str())
            .unwrap_or("");
        if fg_pid != 0 {
            let to_restore: Vec<(u32, ThrottledRecord)> = self
                .saved
                .iter()
                .filter(|(&pid, rec)| pid == fg_pid || (!fg_exe.is_empty() && rec.exe_lower == fg_exe))
                .map(|(&pid, rec)| (pid, rec.clone()))
                .collect();
            for (pid, rec) in to_restore {
                self.saved.remove(&pid);
                if restore_eco_and_priority(pid, &rec) {
                    glog!("PowerSave restored foreground app {} (pid={pid})", rec.exe_lower);
                }
                self.fg_grace_until.insert(rec.exe_lower, now + FOREGROUND_GRACE_DURATION);
            }
        }
        let _ = self.apply_pass(snap, game_pid, game_exe_lower, throttle_steam_webhelper, now);
    }

    fn apply_pass(
        &mut self,
        snap: &[ProcEntry],
        game_pid: u32,
        game_exe_lower: &str,
        throttle_steam_webhelper: bool,
        now: Instant,
    ) -> usize {
        let fg_pid = foreground_pid();
        let fg_exe = snap
            .iter()
            .find(|e| e.pid == fg_pid)
            .map(|e| e.exe_lower.as_str())
            .unwrap_or("");
        let mut count = 0usize;
        for entry in snap {
            if entry.pid == 0
                || entry.pid == self.self_pid
                || entry.pid == game_pid
                || entry.parent_pid == game_pid
                || entry.pid == fg_pid
                || (!fg_exe.is_empty() && entry.exe_lower == fg_exe)
                || self.saved.contains_key(&entry.pid)
                || self.fg_grace_until.get(&entry.exe_lower).is_some_and(|&u| now < u)
            {
                continue;
            }
            let Some(tier) = classify_power_save_target(
                &entry.exe_lower,
                game_exe_lower,
                &self.exempt_exes,
                throttle_steam_webhelper,
            ) else {
                continue;
            };
            let prio = match tier {
                PowerSaveTier::Idle => IDLE_PRIORITY_CLASS,
                PowerSaveTier::BelowNormal => BELOW_NORMAL_PRIORITY_CLASS,
            };
            if let Some(rec) = apply_eco_and_priority(entry.pid, &entry.exe_lower, prio) {
                self.saved.insert(entry.pid, rec);
                count += 1;
            }
        }
        count
    }

    pub fn ensure_game_unthrottled(&mut self, pid: u32, exe_lower: &str) {
        let to_restore: Vec<(u32, ThrottledRecord)> = self
            .saved
            .iter()
            .filter(|(&p, rec)| p == pid || (!exe_lower.is_empty() && rec.exe_lower == exe_lower))
            .map(|(&p, rec)| (p, rec.clone()))
            .collect();
        for (p, rec) in to_restore {
            self.saved.remove(&p);
            let _ = restore_eco_and_priority(p, &rec);
        }
    }

    pub fn restore_all(&mut self) -> usize {
        let entries: Vec<(u32, ThrottledRecord)> = self.saved.drain().collect();
        self.fg_grace_until.clear();
        entries.into_iter().filter(|(pid, rec)| restore_eco_and_priority(*pid, rec)).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protects_audio_voice_system_game_and_exempt_exes() {
        let exempt = vec!["myrendertool.exe".to_string()];
        for protected in [
            "dwm.exe", "audiodg.exe", "discord.exe", "spotify.exe", "obs64.exe",
            "smooth.exe", "ailand.exe", "ailand-guard.exe", "steam.exe", "cs2.exe",
            "vgc.exe", "easyanticheat_eos.exe", "myrendertool.exe",
        ] {
            assert!(is_protected_exe(protected, "cs2.exe", &exempt), "{protected}");
            assert_eq!(classify_power_save_target(protected, "cs2.exe", &exempt, true), None);
        }
    }

    #[test]
    fn classifies_secondary_helpers_and_bg_apps_and_guards_pid_reuse() {
        assert_eq!(
            classify_power_save_target("steamwebhelper.exe", "cs2.exe", &[], true),
            Some(PowerSaveTier::Idle)
        );
        assert_eq!(classify_power_save_target("steamwebhelper.exe", "cs2.exe", &[], false), None);
        assert_eq!(
            classify_power_save_target("onedrive.exe", "cs2.exe", &[], true),
            Some(PowerSaveTier::Idle)
        );
        assert_eq!(
            classify_power_save_target("chrome.exe", "cs2.exe", &[], true),
            Some(PowerSaveTier::BelowNormal)
        );
        assert!(creation_time_matches(42, 42));
        assert!(!creation_time_matches(42, 43));
        assert!(!creation_time_matches(0, 0));
    }
}
