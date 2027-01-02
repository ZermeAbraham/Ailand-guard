//! Anti-cheat-safe Win32 process helpers (`ToolHelp32`, `PROCESS_SYNCHRONIZE` only,
//! `WM_CLOSE`, detached `CREATE_NO_WINDOW` spawns).

use std::collections::HashSet;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;

use windows::core::BOOL;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, HANDLE, LPARAM, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, SetProcessWorkingSetSize, WaitForMultipleObjects,
    WaitForSingleObject, PROCESS_SYNCHRONIZE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, PostMessageW, WM_CLOSE,
};

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone)]
pub struct ProcEntry {
    pub pid: u32,
    pub parent_pid: u32,
    pub exe_lower: String,
    pub exe_orig: String,
}

pub struct IdleScanHit {
    pub pid: u32,
    pub exe_orig: String,
    pub exe_lower: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitStatus {
    Exited,
    Stopped,
    Timeout,
    Error,
}

pub enum PidOpenResult {
    Handle(SyncHandle),
    AccessDenied,
    Exited,
}

/// RAII wrapper around a `PROCESS_SYNCHRONIZE`-only handle (zero memory/debug rights).
pub struct SyncHandle(HANDLE);

impl SyncHandle {
    pub fn open(pid: u32) -> Option<Self> {
        let h = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid).ok()? };
        Some(Self(h))
    }

    /// Distinguishes anti-cheat/elevated `ERROR_ACCESS_DENIED` from a truly exited PID.
    pub fn open_checked(pid: u32) -> PidOpenResult {
        match unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
            Ok(h) => PidOpenResult::Handle(Self(h)),
            Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => PidOpenResult::AccessDenied,
            Err(_) => PidOpenResult::Exited,
        }
    }

    pub fn wait_ms(&self, ms: u32) -> WaitStatus {
        let res = unsafe { WaitForSingleObject(self.0, ms) };
        if res == WAIT_OBJECT_0 {
            WaitStatus::Exited
        } else if res == WAIT_TIMEOUT {
            WaitStatus::Timeout
        } else {
            WaitStatus::Error
        }
    }

    pub fn wait_with_stop(&self, stop_ev: HANDLE, ms: u32) -> WaitStatus {
        let handles = [self.0, stop_ev];
        let res = unsafe { WaitForMultipleObjects(&handles, false, ms) };
        if res == WAIT_OBJECT_0 {
            WaitStatus::Exited
        } else if res.0 == WAIT_OBJECT_0.0 + 1 {
            WaitStatus::Stopped
        } else if res == WAIT_TIMEOUT {
            WaitStatus::Timeout
        } else {
            WaitStatus::Error
        }
    }
}

impl Drop for SyncHandle {
    fn drop(&mut self) {
        unsafe { let _ = CloseHandle(self.0); }
    }
}

/// Trims unused pages from our working set (safe no-op if OS declines).
pub fn trim_working_set() {
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

/// Zero-allocation idle process scan: compares UTF-16 exe names on the stack and only
/// allocates `String` when a watched game actually matches.
pub fn scan_idle_processes(watched_lower: &HashSet<String>) -> (bool, Option<IdleScanHit>) {
    let mut smooth_up = false;
    let mut hit: Option<IdleScanHit> = None;
    let mut lower_buf = [0u8; 260];
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return (false, None);
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                let slice = &entry.szExeFile[..len];
                if len <= lower_buf.len() && slice.iter().all(|&c| c < 0x80) {
                    for (dst, &src) in lower_buf[..len].iter_mut().zip(slice.iter()) {
                        *dst = (src as u8).to_ascii_lowercase();
                    }
                    if let Ok(lower) = std::str::from_utf8(&lower_buf[..len]) {
                        if !smooth_up && lower == "smooth.exe" {
                            smooth_up = true;
                        }
                        if hit.is_none() && watched_lower.contains(lower) {
                            hit = Some(IdleScanHit {
                                pid: entry.th32ProcessID,
                                exe_orig: String::from_utf16_lossy(slice),
                                exe_lower: lower.to_string(),
                            });
                        }
                    }
                } else {
                    let exe_orig = String::from_utf16_lossy(slice);
                    let exe_lower = exe_orig.to_ascii_lowercase();
                    if !smooth_up && exe_lower == "smooth.exe" {
                        smooth_up = true;
                    }
                    if hit.is_none() && watched_lower.contains(&exe_lower) {
                        hit = Some(IdleScanHit { pid: entry.th32ProcessID, exe_orig, exe_lower });
                    }
                }
                if smooth_up && hit.is_some() {
                    break;
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    (smooth_up, hit)
}

pub fn snapshot_processes() -> Vec<ProcEntry> {
    let mut out = Vec::with_capacity(160);
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return out;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                let exe_orig = String::from_utf16_lossy(&entry.szExeFile[..len]);
                let exe_lower = exe_orig.to_ascii_lowercase();
                out.push(ProcEntry {
                    pid: entry.th32ProcessID,
                    parent_pid: entry.th32ParentProcessID,
                    exe_lower,
                    exe_orig,
                });
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    out
}

pub fn find_pids_by_name(snap: &[ProcEntry], exe_lower: &str) -> Vec<u32> {
    snap.iter().filter(|e| e.exe_lower == exe_lower).map(|e| e.pid).collect()
}

pub fn has_process(snap: &[ProcEntry], exe_lower: &str) -> bool {
    snap.iter().any(|e| e.exe_lower == exe_lower)
}

pub fn is_pid_alive(pid: u32) -> bool {
    match SyncHandle::open_checked(pid) {
        PidOpenResult::Handle(h) => h.wait_ms(0) == WaitStatus::Timeout,
        PidOpenResult::AccessDenied => snapshot_processes().iter().any(|e| e.pid == pid),
        PidOpenResult::Exited => false,
    }
}

struct CloseCtx<'a> {
    pids: &'a [u32],
    posted: usize,
}

unsafe extern "system" fn enum_close_proc(hwnd: windows::Win32::Foundation::HWND, lp: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lp.0 as *mut CloseCtx<'_>) };
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)); }
    if pid != 0 && ctx.pids.contains(&pid) {
        unsafe { let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)); }
        ctx.posted += 1;
    }
    BOOL(1)
}

/// Posts `WM_CLOSE` to every top-level window belonging to the given PIDs (non-blocking).
pub fn send_wm_close_to_pids(pids: &[u32]) -> usize {
    if pids.is_empty() {
        return 0;
    }
    let mut ctx = CloseCtx { pids, posted: 0 };
    unsafe {
        let _ = EnumWindows(Some(enum_close_proc), LPARAM((&mut ctx as *mut _) as isize));
    }
    ctx.posted
}

/// Spawns an executable detached with `CREATE_NO_WINDOW` (never flashes a console window).
pub fn spawn_detached(exe: &Path, args: &[&str]) -> bool {
    let mut cmd = Command::new(exe);
    cmd.args(args).creation_flags(CREATE_NO_WINDOW);
    if let Some(parent) = exe.parent() {
        if !parent.as_os_str().is_empty() {
            cmd.current_dir(parent);
        }
    }
    cmd.spawn().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_pid_alive_detects_self_and_missing_pid() {
        assert!(is_pid_alive(std::process::id()));
        assert!(!is_pid_alive(u32::MAX - 1));
    }
}
