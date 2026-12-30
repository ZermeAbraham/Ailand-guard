//! Non-blocking IPC bridge to `AilandNativeWindow`:
//! atomic write to `%LOCALAPPDATA%\AilandGuard\state.json` + `PostMessageW("AilandGuard_Event")`.

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, PostMessageW, RegisterWindowMessageW,
};

use crate::glog;

static SEQ: AtomicU64 = AtomicU64::new(1);

pub fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn guard_boot_id() -> u64 {
    static BOOT_ID: OnceLock<u64> = OnceLock::new();
    *BOOT_ID.get_or_init(|| {
        let now = unix_now_ms();
        let pid = std::process::id() as u64;
        now.rotate_left(17) ^ pid.wrapping_mul(0x9E37_79B9_7F4A_7C15)
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpcEvent {
    GameLaunch = 1,
    GameExit = 2,
    SmoothState = 3,
}

impl IpcEvent {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GameLaunch => "game_launch",
            Self::GameExit => "game_exit",
            Self::SmoothState => "smooth_state",
        }
    }
}

pub fn json_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub fn format_state_json(
    seq: u64,
    pid: u32,
    boot_id: u64,
    timestamp_ms: u64,
    event: IpcEvent,
    exe: &str,
    smooth_running: bool,
    smooth_closed_by_guard: bool,
    in_game: bool,
    discord_hook: bool,
) -> String {
    format!(
        r#"{{"seq":{},"pid":{},"boot_id":{},"timestamp_ms":{},"event":"{}","exe":"{}","smooth_running":{},"smooth_closed_by_guard":{},"in_game":{},"discord_hook":{}}}"#,
        seq,
        pid,
        boot_id,
        timestamp_ms,
        event.as_str(),
        json_escape(exe),
        smooth_running,
        smooth_closed_by_guard,
        in_game,
        discord_hook
    )
}

fn write_atomic(path: &Path, content: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, content.as_bytes())?;
    let mut last_err = None;
    for attempt in 0..6u64 {
        match fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(err) => {
                last_err = Some(err);
                std::thread::sleep(Duration::from_millis(10 * (attempt + 1)));
            }
        }
    }
    let _ = fs::remove_file(&tmp);
    Err(last_err.unwrap_or_else(|| std::io::Error::other("atomic rename failed")))
}

fn ailand_guard_msg() -> u32 {
    static MSG: OnceLock<u32> = OnceLock::new();
    *MSG.get_or_init(|| unsafe { RegisterWindowMessageW(w!("AilandGuard_Event")) })
}

/// Writes `state.json` atomically and posts a non-blocking wake message to `AilandNativeWindow`.
pub fn publish_event(
    state_json_path: &Path,
    event: IpcEvent,
    exe: &str,
    smooth_running: bool,
    smooth_closed_by_guard: bool,
    in_game: bool,
    discord_hook: bool,
) -> u64 {
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let boot_id = guard_boot_id();
    let timestamp_ms = unix_now_ms();
    let json = format_state_json(
        seq,
        pid,
        boot_id,
        timestamp_ms,
        event,
        exe,
        smooth_running,
        smooth_closed_by_guard,
        in_game,
        discord_hook,
    );
    if let Err(err) = write_atomic(state_json_path, &json) {
        glog!("IPC write state.json failed: {err}");
    }
    unsafe {
        if let Ok(hwnd) = FindWindowW(w!("AilandNativeWindow"), PCWSTR::null()) {
            if !hwnd.0.is_null() {
                let msg = ailand_guard_msg();
                if msg != 0 {
                    let _ = PostMessageW(Some(hwnd), msg, WPARAM(event as usize), LPARAM(seq as isize));
                }
            }
        }
    }
    glog!(
        "IPC seq={seq} boot={boot_id} event={} exe={exe} smooth={smooth_running} guard_closed={smooth_closed_by_guard} in_game={in_game} discord_hook={discord_hook}",
        event.as_str()
    );
    seq
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_state_json_matching_ailand_rust_contract() {
        let s = format_state_json(7, 4242, 999, 1_700_000_000_000, IpcEvent::GameLaunch, "cs2.exe", false, true, true, true);
        assert_eq!(
            s,
            r#"{"seq":7,"pid":4242,"boot_id":999,"timestamp_ms":1700000000000,"event":"game_launch","exe":"cs2.exe","smooth_running":false,"smooth_closed_by_guard":true,"in_game":true,"discord_hook":true}"#
        );
    }
}
