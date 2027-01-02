//! Reliable `Smooth` lifecycle controller: captures the live executable path via
//! `QueryFullProcessImageNameW`, waits up to 4000 ms after `smooth.exe --quit`, falls back
//! to `WM_CLOSE`, and guarantees relaunch with `current_dir` + retry + explicit error logs.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use windows::core::PWSTR;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};

use crate::glog;
use crate::process::{
    find_pids_by_name, send_wm_close_to_pids, snapshot_processes, ProcEntry, SyncHandle,
    WaitStatus, CREATE_NO_WINDOW,
};

pub const SMOOTH_QUIT_TIMEOUT_MS: u32 = 4_000;
const SMOOTH_WM_CLOSE_WAIT_MS: u64 = 800;

#[derive(Debug, Clone, Default)]
pub struct SmoothSessionState {
    pub was_running_before_game: bool,
    pub closed_by_guard: bool,
    pub captured_exe_path: Option<PathBuf>,
}

fn default_localappdata_smooth_exe() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|l| PathBuf::from(l).join("Programs").join("Smooth").join("smooth.exe"))
}

/// Pure resolver selecting the best existing Smooth executable candidate in priority order:
/// captured live image path -> configured/registry path -> `%LOCALAPPDATA%\Programs\Smooth\smooth.exe`.
pub fn resolve_smooth_exe_candidate(
    captured: Option<&Path>,
    configured: Option<&Path>,
    local_fallback: Option<&Path>,
) -> Option<PathBuf> {
    captured
        .or(configured)
        .or(local_fallback)
        .map(Path::to_path_buf)
}

fn query_exe_path_for_pid(pid: u32) -> Option<PathBuf> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            h,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(h);
        if ok.is_ok() && len > 0 {
            Some(PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
        } else {
            None
        }
    }
}

fn spawn_with_cwd(exe: &Path, args: &[&str]) -> std::io::Result<()> {
    let mut cmd = Command::new(exe);
    cmd.args(args).creation_flags(CREATE_NO_WINDOW);
    if let Some(parent) = exe.parent() {
        if !parent.as_os_str().is_empty() {
            cmd.current_dir(parent);
        }
    }
    cmd.spawn().map(|_| ())
}

fn wait_pids_exit(handles: &[SyncHandle], timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let all_gone = if handles.is_empty() {
            find_pids_by_name(&snapshot_processes(), "smooth.exe").is_empty()
        } else {
            handles.iter().all(|h| h.wait_ms(0) == WaitStatus::Exited)
        };
        if all_gone {
            return true;
        }
        std::thread::sleep(Duration::from_millis(60));
    }
    find_pids_by_name(&snapshot_processes(), "smooth.exe").is_empty()
}

/// Captures running Smooth path and closes it cleanly (`--quit` + 4000 ms timeout + `WM_CLOSE`).
pub fn close_smooth_for_game(
    snap: &[ProcEntry],
    configured_exe: Option<&Path>,
) -> SmoothSessionState {
    let pids = find_pids_by_name(snap, "smooth.exe");
    if pids.is_empty() {
        return SmoothSessionState::default();
    }
    let captured_exe_path = pids.iter().find_map(|&pid| query_exe_path_for_pid(pid));
    let fallback = default_localappdata_smooth_exe();
    let target_exe = resolve_smooth_exe_candidate(
        captured_exe_path.as_deref(),
        configured_exe,
        fallback.as_deref().filter(|p| p.is_file()),
    );
    let handles: Vec<SyncHandle> = pids.iter().filter_map(|&pid| SyncHandle::open(pid)).collect();

    if let Some(ref exe) = target_exe {
        match spawn_with_cwd(exe, &["--quit"]) {
            Ok(()) => glog!("Sent `{} --quit` (timeout {SMOOTH_QUIT_TIMEOUT_MS} ms)", exe.display()),
            Err(err) => glog!("Failed to invoke `{} --quit`: {err}", exe.display()),
        }
    } else {
        let _ = send_wm_close_to_pids(&pids);
        glog!("Smooth executable path unknown; sent WM_CLOSE fallback");
    }

    if wait_pids_exit(&handles, Duration::from_millis(SMOOTH_QUIT_TIMEOUT_MS as u64)) {
        glog!("Smooth exited cleanly");
        return SmoothSessionState {
            was_running_before_game: true,
            closed_by_guard: true,
            captured_exe_path: target_exe,
        };
    }

    let rem_pids = find_pids_by_name(&snapshot_processes(), "smooth.exe");
    if !rem_pids.is_empty() {
        let posted = send_wm_close_to_pids(&rem_pids);
        glog!("Smooth still running after {SMOOTH_QUIT_TIMEOUT_MS} ms; sent WM_CLOSE to {posted} window(s)");
        let gone = wait_pids_exit(&[], Duration::from_millis(SMOOTH_WM_CLOSE_WAIT_MS));
        if gone {
            glog!("Smooth exited after WM_CLOSE fallback");
        } else {
            glog!("ERROR: Smooth failed to exit after --quit + WM_CLOSE");
        }
        return SmoothSessionState {
            was_running_before_game: true,
            closed_by_guard: gone,
            captured_exe_path: target_exe,
        };
    }

    SmoothSessionState {
        was_running_before_game: true,
        closed_by_guard: true,
        captured_exe_path: target_exe,
    }
}

/// Guarantees Smooth relaunch after a game exits if it was running before launch.
/// Returns whether Smooth is believed to be running afterwards.
pub fn relaunch_smooth_after_game(
    state: &SmoothSessionState,
    configured_exe: Option<&Path>,
) -> bool {
    let already_up = !find_pids_by_name(&snapshot_processes(), "smooth.exe").is_empty();
    if !state.was_running_before_game || already_up {
        return already_up;
    }
    let fallback = default_localappdata_smooth_exe();
    let Some(exe) = resolve_smooth_exe_candidate(
        state.captured_exe_path.as_deref().filter(|p| p.is_file()),
        configured_exe.filter(|p| p.is_file()),
        fallback.as_deref().filter(|p| p.is_file()),
    ) else {
        glog!("ERROR: Cannot relaunch Smooth — executable not found (captured={:?}, configured={:?})",
            state.captured_exe_path, configured_exe);
        return false;
    };

    for attempt in 1..=2u8 {
        match spawn_with_cwd(&exe, &[]) {
            Ok(()) => glog!("Spawned Smooth relaunch attempt {attempt}: {}", exe.display()),
            Err(err) => {
                glog!("ERROR: Smooth relaunch attempt {attempt} failed ({}): {err}", exe.display());
                if attempt == 1 {
                    std::thread::sleep(Duration::from_millis(400));
                }
                continue;
            }
        }
        std::thread::sleep(Duration::from_millis(350));
        if !find_pids_by_name(&snapshot_processes(), "smooth.exe").is_empty() {
            glog!("Smooth relaunched and confirmed running (attempt {attempt})");
            return true;
        }
        if attempt == 1 {
            glog!("Smooth not visible yet after attempt 1; retrying in 400 ms");
            std::thread::sleep(Duration::from_millis(400));
        }
    }
    glog!("ERROR: Smooth failed to stay running after relaunch attempts: {}", exe.display());
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_smooth_exe_priority_captured_then_configured_then_fallback() {
        let cap = Path::new(r"C:\Live\smooth.exe");
        let cfg = Path::new(r"C:\Cfg\smooth.exe");
        let fb = Path::new(r"C:\Fallback\smooth.exe");
        assert_eq!(resolve_smooth_exe_candidate(Some(cap), Some(cfg), Some(fb)).as_deref(), Some(cap));
        assert_eq!(resolve_smooth_exe_candidate(None, Some(cfg), Some(fb)).as_deref(), Some(cfg));
        assert_eq!(resolve_smooth_exe_candidate(None, None, Some(fb)).as_deref(), Some(fb));
        assert_eq!(resolve_smooth_exe_candidate(None, None, None), None);
    }
}
