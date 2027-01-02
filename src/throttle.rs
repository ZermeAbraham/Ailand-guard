//! Dynamic EcoQoS + `IDLE_PRIORITY_CLASS` controller for sustained high-CPU background apps
//! and user-configured `background_exes`. Reuses primitives from `crate::power_save`.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{
    OpenProcess, IDLE_PRIORITY_CLASS, PROCESS_QUERY_LIMITED_INFORMATION,
};

use crate::config::ThrottleConfig;
use crate::glog;
use crate::power_save::{
    apply_eco_and_priority, creation_time_matches, is_protected_exe, query_process_times,
    restore_eco_and_priority, ThrottledRecord,
};
use crate::process::ProcEntry;
use crate::rest::foreground_pid;

const FOREGROUND_GRACE_DURATION: Duration = Duration::from_secs(15);
const MIN_CPU_SAMPLE_WALL_100NS: u64 = 10_000_000; // 1.0 second

#[derive(Debug, Clone, Copy)]
struct CpuSample {
    creation_time: u64,
    proc_time_100ns: u64,
    sampled_at: Instant,
    high_streak: u8,
}

/// Computes single-core CPU percentage (`100.0` = 1 full logical core saturated).
pub fn compute_single_core_cpu_pct(delta_proc_100ns: u64, delta_wall_100ns: u64) -> f64 {
    if delta_wall_100ns == 0 {
        return 0.0;
    }
    (delta_proc_100ns as f64 / delta_wall_100ns as f64) * 100.0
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
        self.fg_grace_until.get(exe_lower).is_some_and(|&until| now < until)
    }

    fn try_throttle(&mut self, pid: u32, exe_lower: &str) -> bool {
        if pid == 0 || pid == self.self_pid || self.throttled.contains_key(&pid) {
            return false;
        }
        if let Some(rec) = apply_eco_and_priority(pid, exe_lower, IDLE_PRIORITY_CLASS) {
            self.throttled.insert(pid, rec);
            return true;
        }
        false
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
        let fg_exe = snap.iter().find(|e| e.pid == fg_pid).map(|e| e.exe_lower.as_str()).unwrap_or("");
        let mut touched = 0usize;
        for entry in snap {
            if entry.pid == 0
                || entry.pid == self.self_pid
                || entry.pid == game_pid
                || entry.parent_pid == game_pid
                || entry.pid == fg_pid
                || (!fg_exe.is_empty() && entry.exe_lower == fg_exe)
                || is_protected_exe(&entry.exe_lower, game_exe_lower, &self.cfg.exempt_exes)
            {
                continue;
            }
            let is_steam_helper = throttle_steam_webhelper && entry.exe_lower == "steamwebhelper.exe";
            let is_cfg_bg = self.cfg.enabled && self.cfg.background_exes.iter().any(|b| b == &entry.exe_lower);
            if (is_steam_helper || is_cfg_bg) && self.try_throttle(entry.pid, &entry.exe_lower) {
                touched += 1;
            }
        }
        touched
    }

    /// Periodic tick during `InGame`: restores foreground apps immediately and dynamically
    /// throttles sustained high-CPU background apps.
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
        let fg_exe: String = snap.iter().find(|e| e.pid == fg_pid).map(|e| e.exe_lower.clone()).unwrap_or_default();

        if fg_pid != 0 {
            let to_restore: Vec<(u32, ThrottledRecord)> = self
                .throttled
                .iter()
                .filter(|(&pid, rec)| pid == fg_pid || (!fg_exe.is_empty() && rec.exe_lower == fg_exe))
                .map(|(&pid, rec)| (pid, rec.clone()))
                .collect();
            for (pid, rec) in to_restore {
                self.throttled.remove(&pid);
                if restore_eco_and_priority(pid, &rec) {
                    glog!("Restored foreground app {} (pid={pid}) from EcoQoS", rec.exe_lower);
                }
                self.fg_grace_until.insert(rec.exe_lower, now + FOREGROUND_GRACE_DURATION);
                self.cpu_samples.remove(&pid);
            }
        }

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
                || is_protected_exe(&entry.exe_lower, game_exe_lower, &self.cfg.exempt_exes)
            {
                continue;
            }
            let is_steam_helper = throttle_steam_webhelper && entry.exe_lower == "steamwebhelper.exe";
            let is_cfg_bg = self.cfg.enabled && self.cfg.background_exes.iter().any(|b| b == &entry.exe_lower);
            if is_steam_helper || is_cfg_bg {
                if self.try_throttle(entry.pid, &entry.exe_lower) {
                    glog!("Applied EcoQoS + IDLE to {} (pid={})", entry.exe_lower, entry.pid);
                }
                continue;
            }
            if !self.cfg.enabled {
                continue;
            }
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
                        let pct = compute_single_core_cpu_pct(
                            proc_time_100ns.saturating_sub(prev.proc_time_100ns),
                            wall_100ns,
                        );
                        if pct > threshold_pct {
                            prev.high_streak = prev.high_streak.saturating_add(1);
                            should_throttle = prev.high_streak >= sustained_needed;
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
                        CpuSample { creation_time, proc_time_100ns, sampled_at: now, high_streak: 0 },
                    );
                }
            }
            if should_throttle && self.try_throttle(entry.pid, &entry.exe_lower) {
                self.cpu_samples.remove(&entry.pid);
                glog!(
                    "Dynamic EcoQoS + IDLE applied to {} (pid={}, >{}% core)",
                    entry.exe_lower,
                    entry.pid,
                    self.cfg.cpu_core_pct_threshold
                );
            }
        }
        self.cpu_samples.retain(|pid, _| live_pids.contains(pid));
    }

    pub fn ensure_game_unthrottled(&mut self, pid: u32, exe_lower: &str) {
        let to_restore: Vec<(u32, ThrottledRecord)> = self
            .throttled
            .iter()
            .filter(|(&p, rec)| p == pid || (!exe_lower.is_empty() && rec.exe_lower == exe_lower))
            .map(|(&p, rec)| (p, rec.clone()))
            .collect();
        for (p, rec) in to_restore {
            self.throttled.remove(&p);
            let _ = restore_eco_and_priority(p, &rec);
            self.cpu_samples.remove(&p);
        }
    }

    pub fn restore_all(&mut self) -> usize {
        let entries: Vec<(u32, ThrottledRecord)> = self.throttled.drain().collect();
        self.cpu_samples.clear();
        self.fg_grace_until.clear();
        entries.into_iter().filter(|(pid, rec)| restore_eco_and_priority(*pid, rec)).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_single_core_cpu_pct() {
        assert!((compute_single_core_cpu_pct(15_000_000, 20_000_000) - 75.0).abs() < 0.01);
        assert!((compute_single_core_cpu_pct(6_000_000, 20_000_000) - 30.0).abs() < 0.01);
        assert_eq!(compute_single_core_cpu_pct(100, 0), 0.0);
    }
}
