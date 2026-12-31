//! Lazy Windows shell working-set resting while Smooth is active (MIT).
//!
//! Reference technique inspired by `Joansitoh/lumbak` (`crates/platform/src/rest.rs`, MIT):
//! periodically trims ONLY `StartMenuExperienceHost.exe`, `SearchHost.exe`, and their
//! descendant `msedgewebview2.exe` processes after verifying their image paths reside under
//! `\Windows\SystemApps\` (or EdgeWebView runtime for verified shell children).
//! Never trims while Start/Search is in the foreground, and never touches games or user apps.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::ProcessStatus::K32EmptyWorkingSet;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use crate::glog;
use crate::process::{snapshot_processes, ProcEntry};

const WARMUP_DELAY: Duration = Duration::from_secs(15);
const DEFAULT_REST_INTERVAL_SECS: u64 = 180;
const SHELL_ROOT_EXES: &[&str] = &["startmenuexperiencehost.exe", "searchhost.exe"];
const MAX_WEBVIEW_TREE_DEPTH: usize = 3;

/// Returns `true` if `path` resides under `\Windows\SystemApps\` (case-insensitive).
pub fn is_system_apps_path(path: &str) -> bool {
    let norm = path.replace('/', "\\").to_ascii_lowercase();
    norm.contains("\\windows\\systemapps\\")
}

/// Returns `true` if a descendant `msedgewebview2.exe` belongs to a valid SystemApps or
/// Microsoft EdgeWebView runtime directory.
pub fn is_verified_webview_path(path: &str) -> bool {
    if is_system_apps_path(path) {
        return true;
    }
    let norm = path.replace('/', "\\").to_ascii_lowercase();
    norm.contains("\\microsoft\\edgewebview\\application\\")
}

/// Collects `msedgewebview2.exe` descendants rooted at `root_pids` (up to 3 levels deep).
pub fn collect_webview_descendants(snap: &[ProcEntry], root_pids: &HashSet<u32>) -> Vec<u32> {
    if root_pids.is_empty() {
        return Vec::new();
    }
    let mut tree: HashSet<u32> = root_pids.clone();
    let mut out: Vec<u32> = Vec::new();
    let mut seen: HashSet<u32> = HashSet::new();
    for _ in 0..MAX_WEBVIEW_TREE_DEPTH {
        let mut added = false;
        for entry in snap {
            if entry.exe_lower == "msedgewebview2.exe"
                && tree.contains(&entry.parent_pid)
                && seen.insert(entry.pid)
            {
                tree.insert(entry.pid);
                out.push(entry.pid);
                added = true;
            }
        }
        if !added {
            break;
        }
    }
    out
}

fn query_process_image_path(handle: HANDLE) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
    };
    if ok.is_err() || len == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

pub(crate) fn foreground_pid() -> u32 {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return 0;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid
}

/// Sporadically rests inactive Windows shell hosts while Smooth is running.
pub struct ShellRestController {
    enabled: bool,
    interval: Duration,
    smooth_seen_since: Option<Instant>,
    last_rest_at: Option<Instant>,
}

impl ShellRestController {
    pub fn new(enabled: bool, interval_secs: u64) -> Self {
        let secs = if interval_secs == 0 {
            DEFAULT_REST_INTERVAL_SECS
        } else {
            interval_secs.max(30)
        };
        Self {
            enabled,
            interval: Duration::from_secs(secs),
            smooth_seen_since: None,
            last_rest_at: None,
        }
    }

    pub fn reset(&mut self) {
        self.smooth_seen_since = None;
    }

    /// Invoked from `State::Idle`. Performs zero allocations and zero Win32 calls unless
    /// `smooth_up == true`, warm-up elapsed, AND `interval` elapsed since the last trim.
    pub fn on_idle_tick(&mut self, smooth_up: bool) {
        if !self.enabled || !smooth_up {
            self.smooth_seen_since = None;
            return;
        }
        let now = Instant::now();
        let since = *self.smooth_seen_since.get_or_insert(now);
        if now.duration_since(since) < WARMUP_DELAY {
            return;
        }
        if self
            .last_rest_at
            .is_some_and(|t| now.duration_since(t) < self.interval)
        {
            return;
        }
        self.last_rest_at = Some(now);
        let trimmed = rest_inactive_windows_shell();
        if trimmed > 0 {
            glog!("Rested {trimmed} inactive Windows shell process(es) while Smooth is running");
        }
    }
}

/// Trims working sets ONLY of verified `\Windows\SystemApps\` shell hosts
/// (`StartMenuExperienceHost.exe`, `SearchHost.exe`) and their descendant `msedgewebview2.exe`
/// processes. Aborts cleanly if any verified process is currently in the foreground.
pub fn rest_inactive_windows_shell() -> usize {
    let snap = snapshot_processes();
    let fg_pid = foreground_pid();

    let mut verified_roots: HashSet<u32> = HashSet::new();
    let mut handles: Vec<(u32, HANDLE)> = Vec::new();
    let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA;

    // Step 1: Verify root shell hosts live under \Windows\SystemApps\.
    for entry in &snap {
        if !SHELL_ROOT_EXES.contains(&entry.exe_lower.as_str()) {
            continue;
        }
        let Ok(h) = (unsafe { OpenProcess(access, false, entry.pid) }) else {
            continue;
        };
        let verified = query_process_image_path(h)
            .is_some_and(|path| is_system_apps_path(&path));
        if verified {
            verified_roots.insert(entry.pid);
            handles.push((entry.pid, h));
        } else {
            unsafe { let _ = CloseHandle(h); }
        }
    }

    if verified_roots.is_empty() {
        return 0;
    }

    // Step 2: Verify descendant msedgewebview2.exe processes spawned by those shell hosts.
    let child_pids = collect_webview_descendants(&snap, &verified_roots);
    for pid in child_pids {
        let Ok(h) = (unsafe { OpenProcess(access, false, pid) }) else {
            continue;
        };
        let verified = query_process_image_path(h)
            .is_some_and(|path| is_verified_webview_path(&path));
        if verified {
            handles.push((pid, h));
        } else {
            unsafe { let _ = CloseHandle(h); }
        }
    }

    // Step 3: Abort without trimming if user is actively interacting with Start/Search.
    if fg_pid != 0 && handles.iter().any(|(pid, _)| *pid == fg_pid) {
        for (_, h) in handles {
            unsafe { let _ = CloseHandle(h); }
        }
        return 0;
    }

    // Step 4: Trim working sets and close handles.
    let mut trimmed = 0usize;
    for (_, h) in handles {
        unsafe {
            if K32EmptyWorkingSet(h).as_bool() {
                trimmed += 1;
            }
            let _ = CloseHandle(h);
        }
    }
    trimmed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc_entry(pid: u32, parent_pid: u32, exe: &str) -> ProcEntry {
        ProcEntry {
            pid,
            parent_pid,
            exe_lower: exe.to_ascii_lowercase(),
            exe_orig: exe.to_string(),
        }
    }

    #[test]
    fn verifies_system_apps_and_webview_paths() {
        assert!(is_system_apps_path(
            r"C:\Windows\SystemApps\Microsoft.Windows.StartMenuExperienceHost_cw5n1h2txyewy\StartMenuExperienceHost.exe"
        ));
        assert!(is_system_apps_path(
            r"c:/windows/systemapps/MicrosoftWindows.Client.CBS_cw5n1h2txyewy/SearchHost.exe"
        ));
        assert!(!is_system_apps_path(r"C:\Games\MyGame\SearchHost.exe"));
        assert!(!is_system_apps_path(r"C:\Program Files\App\msedgewebview2.exe"));

        assert!(is_verified_webview_path(
            r"C:\Program Files (x86)\Microsoft\EdgeWebView\Application\135.0.0.0\msedgewebview2.exe"
        ));
        assert!(is_verified_webview_path(
            r"C:\Windows\SystemApps\Shell\msedgewebview2.exe"
        ));
        assert!(!is_verified_webview_path(r"C:\Games\Launcher\msedgewebview2.exe"));
    }

    #[test]
    fn collects_only_descendant_webviews_of_verified_roots() {
        let snap = vec![
            proc_entry(100, 4, "StartMenuExperienceHost.exe"),
            proc_entry(200, 4, "SearchHost.exe"),
            proc_entry(210, 200, "msedgewebview2.exe"),
            proc_entry(211, 210, "msedgewebview2.exe"),
            proc_entry(212, 211, "msedgewebview2.exe"),
            // Unrelated app webview (must NEVER be collected)
            proc_entry(500, 4, "SomeLauncher.exe"),
            proc_entry(510, 500, "msedgewebview2.exe"),
            proc_entry(511, 510, "msedgewebview2.exe"),
        ];
        let mut roots = HashSet::new();
        roots.insert(100);
        roots.insert(200);
        let mut got = collect_webview_descendants(&snap, &roots);
        got.sort_unstable();
        assert_eq!(got, vec![210, 211, 212]);
    }
}
