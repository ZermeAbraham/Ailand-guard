//! Dynamic EcoQoS (`ProcessPowerThrottling`) + `IDLE_PRIORITY_CLASS` controller (MIT).
//!
//! Protects an inviolable whitelist (`dwm`, `audiodg`, `discord`, `obs64`, `smooth`, `ailand`,
//! active game, etc.) and tracks `(pid -> creation_time, original_priority)` so PID reuse never
//! corrupts unrelated processes on restore. NEVER trims working sets of games, Steam, or active apps.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows::Win32::System::Threading::{
    GetPriorityClass, GetProcessTimes, OpenProcess, SetPriorityClass, SetProcessInformation,
    ProcessPowerThrottling, IDLE_PRIORITY_CLASS, PROCESS_CREATION_FLAGS,
    PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    PROCESS_POWER_THROTTLING_STATE, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION,
};

use crate::config::ThrottleConfig;
use crate::glog;
use crate::process::ProcEntry;
use crate::rest::foreground_pid;

const FOREGROUND_GRACE_DURATION: Duration = Duration::from_secs(15);
const MIN_CPU_SAMPLE_WALL_100NS: u64 = 10_000_000; // 1.0 second

/// Inviolable whitelist of system, audio, streaming, overlay, shell, and anti-cheat processes.
/// Config cannot override this list. (`steamwebhelper.exe` is intentionally excluded so it can
/// be placed in EcoQoS + IDLE priority when requested by a game profile.)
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
    "discord.exe",
    "discordptb.exe",
    "discordcanary.exe",
    "obs64.exe",
    "obs32.exe",
    "streamlabs obs.exe",
    "voicemeeter.exe",
    "voicemeeterpro.exe",
    "voicemeeter8.exe",
    "nvidia broadcast.exe",
    "rtss.exe",
    "msiafterburner.exe",
    "presentmon.exe",
    "smooth.exe",
    "ailand.exe",
    "ailand-guard.exe",
    "steam.exe",
    "steamservice.exe",
    "gameoverlayui.exe",
    "gameoverlayui64.exe",
    "vgc.exe",
    "vgtray.exe",
    "easyanticheat.exe",
    "easyanticheat_eos.exe",
    "beservice.exe",
    "faceitclient.exe",
    "faceitservice.exe",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThrottledRecord {
    pub creation_time: u64,
    pub original_priority: u32,
    pub exe_lower: String,
}

#[derive(Debug, Clone, Copy)]
struct CpuSample {
    creation_time: u64,
    proc_time_100ns: u64,
    sampled_at: Instant,
    high_streak: u8,
}

fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

fn query_process_times(handle: HANDLE) -> Option<(u64, u64)> {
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

fn set_eco_qos(handle: HANDLE, enable: bool) {
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: if enable {
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED
        } else {
            0
        },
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

/// Returns `true` when `exe_lower` must NEVER be throttled.
pub fn is_protected_exe(exe_lower: &str, game_exe_lower: &str, user_exempt: &[String]) -> bool {
    if exe_lower.is_empty() || (!game_exe_lower.is_empty() && exe_lower == game_exe_lower) {
        return true;
    }
    if INVIOLABLE_WHITELIST.contains(&exe_lower) {
        return true;
    }
    user_exempt.iter().any(|e| e == exe_lower)
}

/// Computes single-core CPU percentage (`100.0` = 1 full logical core saturated).
pub fn compute_single_core_cpu_pct(delta_proc_100ns: u64, delta_wall_100ns: u64) -> f64 {
    if delta_wall_100ns == 0 {
        return 0.0;
    }
    (delta_proc_100ns as f64 / delta_wall_100ns as f64) * 100.0
}

/// Guard against PID reuse: only restore a process if its creation timestamp matches exactly.
pub fn creation_time_matches(recorded: u64, current: u64) -> bool {
    recorded != 0 && recorded == current
}

/// Dynamic EcoQoS + priority controller active ONLY during `InGame`.
pub struct BackgroundThrottler {
    cfg: ThrottleConfig,
    throttled: HashMap<u32, ThrottledRecord>,
    cpu_samples: HashMap<u32, CpuSample>,
    fg_grace_until: HashMap<String, Instant>,
    self_pid: u32,
}

impl BackgroundThrottler {
    pub fn new(cfg: ThrottleConfig) -> Self {
        Self {
            cfg,
            throttled: HashMap::new(),
            cpu_samples: HashMap::new(),
            fg_grace_until: HashMap::new(),
            self_pid: std::process::id(),
        }
    }

    fn is_in_grace(&self, exe_lower: &str, now: Instant) -> bool {
        self.fg_grace_until
            .get(exe_lower)
            .is_some_and(|&until| now < until)
    }

    fn try_throttle_pid(&mut self, pid: u32, exe_lower: &str) -> bool {
        if pid == 0 || pid == self.self_pid || self.throttled.contains_key(&pid) {
            return false;
        }
        unsafe {
            let Ok(h) = OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_INFORMATION,
                false,
                pid,
            ) else {
                return false;
            };
            let times = query_process_times(h);
            let orig_prio = GetPriorityClass(h);
            let Some((creation_time, _)) = times else {
                let _ = CloseHandle(h);
                return false;
            };
            if orig_prio == 0 || creation_time == 0 {
                let _ = CloseHandle(h);
                return false;
            }
            set_eco_qos(h, true);
            let _ = SetPriorityClass(h, IDLE_PRIORITY_CLASS);
            let _ = CloseHandle(h);
            self.throttled.insert(
                pid,
                ThrottledRecord {
                    creation_time,
                    original_priority: orig_prio,
                    exe_lower: exe_lower.to_string(),
                },
            );
            true
        }
    }

    fn try_restore_pid(&mut self, pid: u32, rec: &ThrottledRecord) -> bool {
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

    /// Initial throttle pass when entering `PreLaunch -> InGame`.
    pub fn on_game_start(
        &mut self,
        snap: &[ProcEntry],
        game_pid: u32,
        game_exe_lower: &str,
        throttle_steam_webhelper: bool,
    ) -> usize {
        self.cpu_samples.clear();
        self.fg_grace_until.clear();

        let fg_pid = foreground_pid();
        let fg_exe = snap
            .iter()
            .find(|e| e.pid == fg_pid)
            .map(|e| e.exe_lower.as_str())
            .unwrap_or("");

        let mut touched = 0usize;
        for entry in snap {
            if entry.pid == 0
                || entry.pid == self.self_pid
                || entry.pid == game_pid
                || entry.parent_pid == game_pid
                || entry.pid == fg_pid
                || (!fg_exe.is_empty() && entry.exe_lower == fg_exe)
            {
                continue;
            }
            if is_protected_exe(&entry.exe_lower, game_exe_lower, &self.cfg.exempt_exes) {
                continue;
            }
            let is_steam_helper =
                throttle_steam_webhelper && entry.exe_lower == "steamwebhelper.exe";
            let is_configured_bg = self.cfg.enabled
                && self
                    .cfg
                    .background_exes
                    .iter()
                    .any(|b| b == &entry.exe_lower);
            if (is_steam_helper || is_configured_bg)
                && self.try_throttle_pid(entry.pid, &entry.exe_lower)
            {
                touched += 1;
            }
        }
        touched
    }

    /// Periodic tick during `InGame`: restores foreground apps immediately, catches newly
    /// spawned configured helpers, and dynamically throttles sustained heavy CPU background apps.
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
        let fg_exe: String = snap
            .iter()
            .find(|e| e.pid == fg_pid)
            .map(|e| e.exe_lower.clone())
            .unwrap_or_default();

        // 1. Immediately restore throttled apps when the user Alt-Tabs them to the foreground.
        if fg_pid != 0 {
            let to_restore: Vec<(u32, ThrottledRecord)> = self
                .throttled
                .iter()
                .filter(|(&pid, rec)| {
                    pid == fg_pid || (!fg_exe.is_empty() && rec.exe_lower == fg_exe)
                })
                .map(|(&pid, rec)| (pid, rec.clone()))
                .collect();
            for (pid, rec) in to_restore {
                self.throttled.remove(&pid);
                if self.try_restore_pid(pid, &rec) {
                    glog!("Restored foreground app {} (pid={pid}) from EcoQoS", rec.exe_lower);
                }
                self.fg_grace_until
                    .insert(rec.exe_lower, now + FOREGROUND_GRACE_DURATION);
                self.cpu_samples.remove(&pid);
            }
        }

        // 2. Throttle newly-spawned steamwebhelper / configured background exes and sample CPU.
        let mut live_pids: HashSet<u32> = HashSet::with_capacity(snap.len());
        let threshold_pct = self.cfg.cpu_core_pct_threshold as f64;
        let sustained_needed = self.cfg.sustained_ticks.max(1);

        for entry in snap {
            live_pids.insert(entry.pid);
            if entry.pid == 0
                || entry.pid == self.self_pid
                || entry.pid == game_pid
                || entry.parent_pid == game_pid
                || entry.pid == fg_pid
                || (!fg_exe.is_empty() && entry.exe_lower == fg_exe)
                || self.throttled.contains_key(&entry.pid)
                || self.is_in_grace(&entry.exe_lower, now)
            {
                continue;
            }
            if is_protected_exe(&entry.exe_lower, game_exe_lower, &self.cfg.exempt_exes) {
                continue;
            }

            let is_steam_helper =
                throttle_steam_webhelper && entry.exe_lower == "steamwebhelper.exe";
            let is_configured_bg = self.cfg.enabled
                && self
                    .cfg
                    .background_exes
                    .iter()
                    .any(|b| b == &entry.exe_lower);
            if is_steam_helper || is_configured_bg {
                if self.try_throttle_pid(entry.pid, &entry.exe_lower) {
                    glog!("Applied EcoQoS + IDLE to {} (pid={})", entry.exe_lower, entry.pid);
                }
                continue;
            }

            if !self.cfg.enabled {
                continue;
            }

            // Dynamic sustained single-core CPU check (> threshold_pct for sustained_needed ticks).
            let Some((creation_time, proc_time_100ns)) = (unsafe {
                let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, entry.pid) else {
                    continue;
                };
                let t = query_process_times(h);
                let _ = CloseHandle(h);
                t
            }) else {
                continue;
            };

            let mut should_throttle = false;
            match self.cpu_samples.get_mut(&entry.pid) {
                Some(prev) if creation_time_matches(prev.creation_time, creation_time) => {
                    let wall_100ns = (now.duration_since(prev.sampled_at).as_nanos() / 100) as u64;
                    if wall_100ns >= MIN_CPU_SAMPLE_WALL_100NS {
                        let delta_proc = proc_time_100ns.saturating_sub(prev.proc_time_100ns);
                        let pct = compute_single_core_cpu_pct(delta_proc, wall_100ns);
                        if pct > threshold_pct {
                            prev.high_streak = prev.high_streak.saturating_add(1);
                            if prev.high_streak >= sustained_needed {
                                should_throttle = true;
                            }
                        } else {
                            prev.high_streak = 0;
                        }
                        prev.proc_time_100ns = proc_time_100ns;
                        prev.sampled_at = now;
                    }
                }
                _ => {
                    self.cpu_samples.insert(
                        entry.pid,
                        CpuSample {
                            creation_time,
                            proc_time_100ns,
                            sampled_at: now,
                            high_streak: 0,
                        },
                    );
                }
            }

            if should_throttle && self.try_throttle_pid(entry.pid, &entry.exe_lower) {
                self.cpu_samples.remove(&entry.pid);
                glog!(
                    "Dynamic EcoQoS + IDLE applied to sustained CPU app {} (pid={}, >{}% core)",
                    entry.exe_lower,
                    entry.pid,
                    self.cfg.cpu_core_pct_threshold
                );
            }
        }

        // 3. Prune exited PIDs so recycled PIDs never inherit stale CPU streaks.
        self.cpu_samples.retain(|pid, _| live_pids.contains(pid));
    }

    /// Immediately unthrottles a newly promoted game PID during `StubResolution`.
    pub fn ensure_game_unthrottled(&mut self, pid: u32, exe_lower: &str) {
        let to_restore: Vec<(u32, ThrottledRecord)> = self
            .throttled
            .iter()
            .filter(|(&p, rec)| p == pid || (!exe_lower.is_empty() && rec.exe_lower == exe_lower))
            .map(|(&p, rec)| (p, rec.clone()))
            .collect();
        for (p, rec) in to_restore {
            self.throttled.remove(&p);
            let _ = self.try_restore_pid(p, &rec);
            self.cpu_samples.remove(&p);
        }
    }

    /// Restores every tracked throttled process with exact `creation_time` & priority verification.
    pub fn restore_all(&mut self) -> usize {
        let entries: Vec<(u32, ThrottledRecord)> = self.throttled.drain().collect();
        self.cpu_samples.clear();
        self.fg_grace_until.clear();
        let mut restored = 0usize;
        for (pid, rec) in entries {
            if self.try_restore_pid(pid, &rec) {
                restored += 1;
            }
        }
        restored
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protects_inviolable_whitelist_game_and_user_exemptions() {
        let exempt = vec!["myrendertool.exe".to_string()];
        for protected in [
            "dwm.exe",
            "audiodg.exe",
            "discord.exe",
            "obs64.exe",
            "smooth.exe",
            "ailand.exe",
            "ailand-guard.exe",
            "steam.exe",
            "cs2.exe",
            "myrendertool.exe",
        ] {
            assert!(
                is_protected_exe(protected, "cs2.exe", &exempt),
                "{protected} must be protected"
            );
        }
        assert!(!is_protected_exe("steamwebhelper.exe", "cs2.exe", &exempt));
        assert!(!is_protected_exe("chrome.exe", "cs2.exe", &exempt));
    }

    #[test]
    fn computes_single_core_cpu_pct_and_guards_pid_reuse() {
        // 1.5s CPU time over 2.0s wall = 75% of one logical core
        let pct = compute_single_core_cpu_pct(15_000_000, 20_000_000);
        assert!((pct - 75.0).abs() < 0.01);
        assert!(pct > 50.0);

        // 0.6s CPU time over 2.0s wall = 30% of one logical core
        let low = compute_single_core_cpu_pct(6_000_000, 20_000_000);
        assert!((low - 30.0).abs() < 0.01);
        assert!(low < 50.0);

        assert_eq!(compute_single_core_cpu_pct(100, 0), 0.0);

        assert!(creation_time_matches(133_000_000, 133_000_000));
        assert!(!creation_time_matches(133_000_000, 133_000_001));
        assert!(!creation_time_matches(0, 0));
    }
}
