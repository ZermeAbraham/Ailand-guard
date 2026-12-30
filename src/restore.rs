//! Active session state and teardown/restore helpers for `ailand-guard`.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::WaitForSingleObject;

use crate::config::{GameProfile, GuardConfig};
use crate::glog;
use crate::ipc::{publish_event, IpcEvent};
use crate::paths::ResolvedPaths;
use crate::process::{has_process, snapshot_processes, spawn_detached};
use crate::sessions::{append_session_ndjson, unix_now_secs, SessionRecord};
use crate::throttle::restore_steam_webhelpers;

pub(crate) struct ActiveSession {
    pub exe_orig: String,
    pub exe_lower: String,
    pub pid: u32,
    pub profile: GameProfile,
    pub started_at: Instant,
    pub exited_at: Option<Instant>,
    pub started_unix: u64,
    pub closed_smooth: bool,
    pub closed_ailand: bool,
    pub throttled_steam: bool,
    pub epic_closed: bool,
    pub known_pids: HashSet<u32>,
}

pub(crate) fn sleep_interruptible(total: Duration, stop: &AtomicBool, stop_ev: HANDLE) -> bool {
    if stop.load(Ordering::Relaxed) {
        return false;
    }
    let ms = total.as_millis().min(u32::MAX as u128) as u32;
    let res = unsafe { WaitForSingleObject(stop_ev, ms) };
    res != WAIT_OBJECT_0 && !stop.load(Ordering::Relaxed)
}

pub(crate) fn finalize_and_restore(
    sess: &ActiveSession,
    paths: &ResolvedPaths,
    cfg: &GuardConfig,
    stop: &AtomicBool,
    stop_ev: HANDLE,
    last_smooth_running: &mut Option<bool>,
    is_shutdown: bool,
) {
    let ended_unix = unix_now_secs();
    let end_inst = sess.exited_at.unwrap_or_else(Instant::now);
    let duration_secs = end_inst.saturating_duration_since(sess.started_at).as_secs();
    if duration_secs >= cfg.min_session_secs {
        let rec = SessionRecord {
            exe: sess.exe_orig.clone(),
            started_unix: sess.started_unix,
            ended_unix,
            duration_secs,
        };
        if let Err(err) = append_session_ndjson(&paths.sessions_queue, &rec) {
            glog!("Failed to append session NDJSON: {err}");
        } else {
            glog!("Queued session: {} ({duration_secs}s)", sess.exe_orig);
        }
    } else {
        glog!(
            "Skipped short session: {} ({duration_secs}s < {}s)",
            sess.exe_orig,
            cfg.min_session_secs
        );
    }

    if !is_shutdown && cfg.cooldown_debounce_ms > 0 {
        let _ = sleep_interruptible(Duration::from_millis(cfg.cooldown_debounce_ms), stop, stop_ev);
    }

    let snap_after = snapshot_processes();
    let mut smooth_up_after = has_process(&snap_after, "smooth.exe");
    if sess.closed_smooth && !smooth_up_after {
        if let Some(ref exe) = paths.smooth_exe {
            if spawn_detached(exe, &[]) {
                smooth_up_after = true;
                glog!("Relaunched smooth.exe");
            }
        }
    }
    if sess.closed_ailand {
        if let Some(ref exe) = paths.ailand_ui_exe {
            if spawn_detached(exe, &[]) {
                glog!("Relaunched ailand.exe");
                if !is_shutdown {
                    let _ = sleep_interruptible(Duration::from_millis(450), stop, stop_ev);
                }
            }
        }
    }

    *last_smooth_running = Some(smooth_up_after);
    publish_event(
        &paths.state_json,
        IpcEvent::GameExit,
        &sess.exe_orig,
        smooth_up_after,
        false,
        false,
        sess.profile.discord_hook,
    );

    if sess.throttled_steam {
        let n = restore_steam_webhelpers(&snap_after);
        glog!("Restored {n} steamwebhelper.exe process(es)");
    }
}
