//! In-game RAM assistant (`ailand-guard` v2).
//! Strictly inactive in `Idle` (0% CPU). Samples process working sets ONLY during active
//! gameplay AND ONLY when system memory load exceeds `ram_threshold_pct` (default 85%).
//! Never closes or suspends anything automatically — only emits suggestions for user approval.

use std::collections::HashMap;
use std::mem::size_of;

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::ProcessStatus::{
    K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

use crate::config::{SpikeAction, SuspendRule, TelemetryConfig};
use crate::process::snapshot_processes;

const ALERT_COOLDOWN_SECS: u64 = 90;
const DEFAULT_HEAVY_THRESHOLD_MB: u64 = 500;

const KNOWN_HEAVY_BG_APPS: &[&str] = &[
    "chrome.exe",
    "msedge.exe",
    "firefox.exe",
    "brave.exe",
    "opera.exe",
    "code.exe",
    "wallpaper64.exe",
    "wallpaper32.exe",
    "obs64.exe",
    "spotify.exe",
    "discord.exe",
];

const NEVER_SUGGEST_EXES: &[&str] = &[
    "system",
    "idle",
    "system idle process",
    "dwm.exe",
    "explorer.exe",
    "csrss.exe",
    "svchost.exe",
    "lsass.exe",
    "audiodg.exe",
    "wininit.exe",
    "services.exe",
    "smss.exe",
    "registry",
    "memcompression",
    "ailand.exe",
    "ailand-guard.exe",
];

/// Suggestion emitted when total RAM load >= threshold during gameplay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RamSuggestion {
    pub ram_pct: u32,
    pub exe: String,
    pub ram_mb: u64,
    pub action: SpikeAction,
}

pub struct TelemetryHook {
    cfg: TelemetryConfig,
    rules: Vec<SuspendRule>,
    last_sample_elapsed: Option<u64>,
    cooldowns: HashMap<String, u64>,
}

/// Returns `(memory_load_pct, total_mb, avail_mb)` via `GlobalMemoryStatusEx`.
pub fn system_memory_load_pct() -> Option<(u32, u64, u64)> {
    let mut mem = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    unsafe { GlobalMemoryStatusEx(&mut mem).ok()? };
    let total_mb = mem.ullTotalPhys / (1024 * 1024);
    let avail_mb = mem.ullAvailPhys / (1024 * 1024);
    Some((mem.dwMemoryLoad, total_mb, avail_mb))
}

fn sample_process_ram_mb(pid: u32) -> u64 {
    if pid == 0 {
        return 0;
    }
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return 0;
        };
        let mut pmc = PROCESS_MEMORY_COUNTERS_EX {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        let ok = K32GetProcessMemoryInfo(
            h,
            (&mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX).cast(),
            pmc.cb,
        );
        let _ = CloseHandle(h);
        if ok.as_bool() {
            (pmc.WorkingSetSize as u64) / (1024 * 1024)
        } else {
            0
        }
    }
}

/// Pure selector picking the heaviest eligible background app exceeding its threshold.
pub fn select_ram_suggestion(
    ram_pct: u32,
    ram_threshold_pct: u32,
    elapsed_secs: u64,
    game_exe_lower: &str,
    grouped_ram_mb: &HashMap<String, (String, u64)>,
    rules: &[SuspendRule],
    cooldowns: &HashMap<String, u64>,
) -> Option<RamSuggestion> {
    if ram_pct < ram_threshold_pct {
        return None;
    }
    let mut best: Option<RamSuggestion> = None;

    for (low, (orig, mb)) in grouped_ram_mb {
        if low == game_exe_lower || NEVER_SUGGEST_EXES.contains(&low.as_str()) {
            continue;
        }
        if cooldowns
            .get(low)
            .is_some_and(|&last| elapsed_secs.saturating_sub(last) < ALERT_COOLDOWN_SECS)
        {
            continue;
        }
        let threshold_and_action = rules
            .iter()
            .find(|r| r.enabled && r.exe.eq_ignore_ascii_case(low))
            .map(|r| (r.ram_spike_mb, r.action))
            .or_else(|| {
                KNOWN_HEAVY_BG_APPS
                    .contains(&low.as_str())
                    .then_some((DEFAULT_HEAVY_THRESHOLD_MB, SpikeAction::PromptAiland))
            });
        let Some((min_mb, action)) = threshold_and_action else {
            continue;
        };
        if *mb < min_mb {
            continue;
        }
        if best.as_ref().is_none_or(|cur| *mb > cur.ram_mb) {
            best = Some(RamSuggestion {
                ram_pct,
                exe: orig.clone(),
                ram_mb: *mb,
                action,
            });
        }
    }
    best
}

impl TelemetryHook {
    pub fn new(cfg: TelemetryConfig, rules: Vec<SuspendRule>) -> Self {
        Self {
            cfg,
            rules,
            last_sample_elapsed: None,
            cooldowns: HashMap::new(),
        }
    }

    pub fn reset_for_session(&mut self) {
        self.last_sample_elapsed = None;
        self.cooldowns.clear();
    }

    /// Invoked once per `InGame` wait tick (3000 ms).
    /// Returns immediately unless `enabled == true`, `tick_secs` elapsed, AND RAM >= threshold.
    pub fn on_ingame_tick(
        &mut self,
        elapsed_secs: u64,
        game_exe_lower: &str,
        game_pid: u32,
    ) -> Option<RamSuggestion> {
        if !self.cfg.enabled {
            return None;
        }
        let min_step = self.cfg.tick_secs.max(2);
        if self
            .last_sample_elapsed
            .is_some_and(|prev| elapsed_secs.saturating_sub(prev) < min_step)
        {
            return None;
        }
        self.last_sample_elapsed = Some(elapsed_secs);

        let (ram_pct, _total_mb, _avail_mb) = system_memory_load_pct()?;
        if ram_pct < self.cfg.ram_threshold_pct {
            return None;
        }

        let snap = snapshot_processes();
        let mut grouped: HashMap<String, (String, u64)> = HashMap::new();
        for p in snap {
            if p.pid == game_pid || p.exe_lower == game_exe_lower {
                continue;
            }
            if NEVER_SUGGEST_EXES.contains(&p.exe_lower.as_str()) {
                continue;
            }
            let mb = sample_process_ram_mb(p.pid);
            if mb == 0 {
                continue;
            }
            let entry = grouped
                .entry(p.exe_lower)
                .or_insert_with(|| (p.exe_orig, 0));
            entry.1 = entry.1.saturating_add(mb);
        }

        let picked = select_ram_suggestion(
            ram_pct,
            self.cfg.ram_threshold_pct,
            elapsed_secs,
            game_exe_lower,
            &grouped,
            &self.rules,
            &self.cooldowns,
        )?;
        self.cooldowns
            .insert(picked.exe.to_ascii_lowercase(), elapsed_secs);
        Some(picked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn respects_threshold_exclusions_and_cooldown() {
        let mut grouped = HashMap::new();
        grouped.insert("cs2.exe".into(), ("cs2.exe".into(), 6000));
        grouped.insert("explorer.exe".into(), ("explorer.exe".into(), 2000));
        grouped.insert("chrome.exe".into(), ("chrome.exe".into(), 1400));
        grouped.insert("spotify.exe".into(), ("spotify.exe".into(), 700));
        let mut cooldowns = HashMap::new();

        assert_eq!(
            select_ram_suggestion(80, 85, 10, "cs2.exe", &grouped, &[], &cooldowns),
            None
        );
        let s = select_ram_suggestion(88, 85, 10, "cs2.exe", &grouped, &[], &cooldowns)
            .expect("should suggest chrome");
        assert_eq!(s.exe, "chrome.exe");
        assert_eq!(s.ram_mb, 1400);

        cooldowns.insert("chrome.exe".into(), 10);
        let s2 = select_ram_suggestion(89, 85, 30, "cs2.exe", &grouped, &[], &cooldowns)
            .expect("should fallback to spotify during chrome cooldown");
        assert_eq!(s2.exe, "spotify.exe");

        let s3 = select_ram_suggestion(90, 85, 110, "cs2.exe", &grouped, &[], &cooldowns)
            .expect("chrome eligible again after 90s cooldown");
        assert_eq!(s3.exe, "chrome.exe");
    }
}
