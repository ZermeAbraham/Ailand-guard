//! 5-state game watchdog machine:
//! `Idle -> PreLaunch -> InGame -> (StubResolution) -> CooldownAndRestore -> Idle`.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::config::{GameProfile, GuardConfig};
use crate::glog;
use crate::helpers::is_ignored_child_helper;
use crate::ipc::{publish_event, IpcEvent};
use crate::paths::ResolvedPaths;
use crate::process::{
    close_smooth_gracefully, find_pids_by_name, has_process, is_pid_alive, send_wm_close_to_pids,
    snapshot_processes, spawn_detached, PidOpenResult, SyncHandle, WaitStatus,
};
use crate::sessions::{append_session_ndjson, unix_now_secs, SessionRecord};
use crate::telemetry::TelemetryHook;
use crate::throttle::{restore_steam_webhelpers, throttle_steam_webhelpers};

const IN_GAME_WAIT_MS: u32 = 3_000;
const STUB_POLL_MS: u64 = 500;

struct ActiveSession {
    exe_orig: String,
    exe_lower: String,
    pid: u32,
    profile: GameProfile,
    started_at: Instant,
    exited_at: Option<Instant>,
    started_unix: u64,
    closed_smooth: bool,
    closed_ailand: bool,
    throttled_steam: bool,
    epic_closed: bool,
    known_pids: HashSet<u32>,
}

fn finalize_and_restore(
    sess: &ActiveSession,
    paths: &ResolvedPaths,
    cfg: &GuardConfig,
    stop: &AtomicBool,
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
        let _ = sleep_interruptible(Duration::from_millis(cfg.cooldown_debounce_ms), stop);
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
                    let _ = sleep_interruptible(Duration::from_millis(450), stop);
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

enum State {
    Idle,
    PreLaunch { exe_orig: String, exe_lower: String, pid: u32 },
    InGame(ActiveSession),
    StubResolution(ActiveSession),
    CooldownAndRestore(ActiveSession),
}

fn sleep_interruptible(total: Duration, stop: &AtomicBool) -> bool {
    let end = Instant::now() + total;
    while Instant::now() < end {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        let rem = end.saturating_duration_since(Instant::now());
        std::thread::sleep(rem.min(Duration::from_millis(150)));
    }
    !stop.load(Ordering::Relaxed)
}

pub fn run_watchdog(
    cfg: GuardConfig,
    paths: ResolvedPaths,
    stop: Arc<AtomicBool>,
    once: bool,
) {
    let watched = cfg.all_watched_lower();
    glog!("Watching {} exe(s): {:?}", watched.len(), watched);
    glog!("State JSON: {}", paths.state_json.display());
    glog!("Sessions queue: {}", paths.sessions_queue.display());

    let mut telemetry = TelemetryHook::new(cfg.telemetry.clone(), cfg.suspend_rules.clone());
    let mut state = State::Idle;
    let mut last_smooth_running: Option<bool> = None;
    let mut pending_steam_shutdown: Option<Instant> = None;

    while !stop.load(Ordering::Relaxed) {
        state = match state {
            State::Idle => {
                let snap = snapshot_processes();
                let smooth_up = has_process(&snap, "smooth.exe");
                if last_smooth_running != Some(smooth_up) {
                    last_smooth_running = Some(smooth_up);
                    publish_event(
                        &paths.state_json,
                        IpcEvent::SmoothState,
                        "",
                        smooth_up,
                        false,
                        false,
                        false,
                    );
                }
                if let Some(hit) = snap.iter().find(|e| watched.contains(&e.exe_lower)) {
                    if pending_steam_shutdown.take().is_some() {
                        glog!("Cancelled pending Steam shutdown (new game started)");
                    }
                    glog!("Idle -> PreLaunch: {} (pid={})", hit.exe_orig, hit.pid);
                    State::PreLaunch {
                        exe_orig: hit.exe_orig.clone(),
                        exe_lower: hit.exe_lower.clone(),
                        pid: hit.pid,
                    }
                } else {
                    if pending_steam_shutdown.is_some_and(|dl| Instant::now() >= dl) {
                        pending_steam_shutdown = None;
                        if let Some(ref steam_exe) = paths.steam_exe {
                            if !stop.load(Ordering::Relaxed) {
                                let _ = spawn_detached(steam_exe, &["-shutdown"]);
                                glog!("Executed delayed Steam shutdown");
                            }
                        }
                    }
                    let sleep_ms = match pending_steam_shutdown {
                        Some(dl) => dl
                            .saturating_duration_since(Instant::now())
                            .as_millis()
                            .clamp(100, cfg.poll_interval_ms as u128) as u64,
                        None => cfg.poll_interval_ms,
                    };
                    if !sleep_interruptible(Duration::from_millis(sleep_ms), &stop) {
                        break;
                    }
                    State::Idle
                }
            }

            State::PreLaunch { exe_orig, exe_lower, pid } => {
                let t0 = Instant::now();
                let profile = cfg.profile_for(&exe_lower);
                let started_unix = unix_now_secs();

                // Step 1 (only brief blocking call, max 1.5 s): clean Smooth shutdown via `--quit`.
                let closed_smooth = if profile.close_smooth {
                    close_smooth_gracefully(paths.smooth_exe.as_deref(), 1500)
                } else {
                    false
                };

                // Step 2 (non-blocking): Playnite, optional Ailand UI, Steam WebHelper EcoQoS, IPC.
                let snap = snapshot_processes();
                if profile.close_playnite {
                    let mut p_pids = find_pids_by_name(&snap, "playnite.desktopapp.exe");
                    p_pids.extend(find_pids_by_name(&snap, "playnite.fullscreenapp.exe"));
                    let n = send_wm_close_to_pids(&p_pids);
                    if n > 0 {
                        glog!("Sent WM_CLOSE to {n} Playnite window(s)");
                    }
                }

                let mut closed_ailand = false;
                if profile.close_ailand_ui {
                    let a_pids = find_pids_by_name(&snap, "ailand.exe");
                    if !a_pids.is_empty() {
                        let _ = send_wm_close_to_pids(&a_pids);
                        closed_ailand = true;
                        glog!("Sent WM_CLOSE to ailand.exe");
                    }
                }

                let throttled_steam = if profile.throttle_steam_webhelper {
                    let count = throttle_steam_webhelpers(&snap);
                    glog!("Throttled {count} steamwebhelper.exe process(es)");
                    count > 0
                } else {
                    false
                };

                if profile.prelaunch_discord && !has_process(&snap, "discord.exe") {
                    if let Some(ref exe) = paths.discord_exe {
                        if spawn_detached(exe, &["--start-minimized"]) {
                            glog!("Prelaunched Discord minimized");
                        }
                    }
                }

                let smooth_running_now = if closed_smooth {
                    false
                } else {
                    has_process(&snap, "smooth.exe")
                };
                last_smooth_running = Some(smooth_running_now);

                // Always publish GameLaunch so state.json stays accurate even if Ailand UI restarts.
                publish_event(
                    &paths.state_json,
                    IpcEvent::GameLaunch,
                    &exe_orig,
                    smooth_running_now,
                    closed_smooth,
                    true,
                    profile.discord_hook,
                );

                let known_pids: HashSet<u32> = snap.iter().map(|e| e.pid).collect();
                glog!(
                    "PreLaunch -> InGame: {exe_orig} (pid={pid}) in {} ms",
                    t0.elapsed().as_millis()
                );

                State::InGame(ActiveSession {
                    exe_orig,
                    exe_lower,
                    pid,
                    profile,
                    started_at: t0,
                    exited_at: None,
                    started_unix,
                    closed_smooth,
                    closed_ailand,
                    throttled_steam,
                    epic_closed: false,
                    known_pids,
                })
            }

            State::InGame(mut sess) => {
                match SyncHandle::open_checked(sess.pid) {
                    PidOpenResult::Handle(h) => loop {
                        if stop.load(Ordering::Relaxed) {
                            finalize_and_restore(&sess, &paths, &cfg, &stop, &mut last_smooth_running, true);
                            return;
                        }
                        match h.wait_ms(IN_GAME_WAIT_MS) {
                            WaitStatus::Timeout => {
                                let elapsed = sess.started_at.elapsed().as_secs();
                                if !sess.epic_closed
                                    && sess.profile.close_epic_after_launch_secs > 0
                                    && elapsed >= sess.profile.close_epic_after_launch_secs
                                {
                                    let snap = snapshot_processes();
                                    let epic_pids =
                                        find_pids_by_name(&snap, "epicgameslauncher.exe");
                                    if !epic_pids.is_empty() {
                                        let _ = send_wm_close_to_pids(&epic_pids);
                                        glog!("Closed EpicGamesLauncher.exe after {elapsed}s");
                                    }
                                    sess.epic_closed = true;
                                }
                                let _ = telemetry.on_ingame_tick(elapsed);
                            }
                            WaitStatus::Exited | WaitStatus::Error => {
                                sess.exited_at = Some(Instant::now());
                                let elapsed = sess.started_at.elapsed().as_secs();
                                if elapsed < cfg.stub_trigger_secs {
                                    glog!(
                                        "InGame -> StubResolution: {} exited after {elapsed}s",
                                        sess.exe_orig
                                    );
                                    break State::StubResolution(sess);
                                } else {
                                    glog!(
                                        "InGame -> CooldownAndRestore: {} exited after {elapsed}s",
                                        sess.exe_orig
                                    );
                                    break State::CooldownAndRestore(sess);
                                }
                            }
                        }
                    },
                    PidOpenResult::AccessDenied => {
                        // Protected by kernel anti-cheat or elevated: track safely via ToolHelp32 snapshot.
                        loop {
                            if !sleep_interruptible(Duration::from_millis(IN_GAME_WAIT_MS as u64), &stop) {
                                finalize_and_restore(&sess, &paths, &cfg, &stop, &mut last_smooth_running, true);
                                return;
                            }
                            let snap = snapshot_processes();
                            if !snap.iter().any(|e| e.pid == sess.pid) {
                                sess.exited_at = Some(Instant::now());
                                let elapsed = sess.started_at.elapsed().as_secs();
                                if elapsed < cfg.stub_trigger_secs {
                                    glog!(
                                        "InGame -> StubResolution (protected PID exited after {elapsed}s)"
                                    );
                                    break State::StubResolution(sess);
                                } else {
                                    glog!(
                                        "InGame -> CooldownAndRestore (protected PID exited after {elapsed}s)"
                                    );
                                    break State::CooldownAndRestore(sess);
                                }
                            }
                            let elapsed = sess.started_at.elapsed().as_secs();
                            if !sess.epic_closed
                                && sess.profile.close_epic_after_launch_secs > 0
                                && elapsed >= sess.profile.close_epic_after_launch_secs
                            {
                                let epic_pids = find_pids_by_name(&snap, "epicgameslauncher.exe");
                                if !epic_pids.is_empty() {
                                    let _ = send_wm_close_to_pids(&epic_pids);
                                    glog!("Closed EpicGamesLauncher.exe after {elapsed}s");
                                }
                                sess.epic_closed = true;
                            }
                            let _ = telemetry.on_ingame_tick(elapsed);
                        }
                    }
                    PidOpenResult::Exited => {
                        if !is_pid_alive(sess.pid) {
                            sess.exited_at = Some(Instant::now());
                            let elapsed = sess.started_at.elapsed().as_secs();
                            if elapsed < cfg.stub_trigger_secs {
                                glog!("InGame -> StubResolution (no handle, elapsed={elapsed}s)");
                                State::StubResolution(sess)
                            } else {
                                glog!("InGame -> CooldownAndRestore (no handle, elapsed={elapsed}s)");
                                State::CooldownAndRestore(sess)
                            }
                        } else {
                            if !sleep_interruptible(Duration::from_millis(IN_GAME_WAIT_MS as u64), &stop) {
                                finalize_and_restore(&sess, &paths, &cfg, &stop, &mut last_smooth_running, true);
                                break;
                            }
                            State::InGame(sess)
                        }
                    }
                }
            }

            State::StubResolution(mut sess) => {
                let deadline = Instant::now() + Duration::from_secs(cfg.stub_window_secs);
                let mut replacement = None;
                while Instant::now() < deadline && !stop.load(Ordering::Relaxed) {
                    if !sleep_interruptible(Duration::from_millis(STUB_POLL_MS), &stop) {
                        finalize_and_restore(&sess, &paths, &cfg, &stop, &mut last_smooth_running, true);
                        return;
                    }
                    let snap = snapshot_processes();
                    if let Some(child) = snap.iter().find(|e| {
                        e.parent_pid == sess.pid
                            && !sess.known_pids.contains(&e.pid)
                            && !is_ignored_child_helper(&e.exe_lower)
                    }) {
                        replacement = Some((child.pid, child.exe_orig.clone(), child.exe_lower.clone()));
                        break;
                    }
                    if let Some(relaunch) = snap.iter().find(|e| {
                        !sess.known_pids.contains(&e.pid) && watched.contains(&e.exe_lower)
                    }) {
                        replacement =
                            Some((relaunch.pid, relaunch.exe_orig.clone(), relaunch.exe_lower.clone()));
                        break;
                    }
                }
                if let Some((new_pid, new_orig, new_lower)) = replacement {
                    glog!(
                        "StubResolution -> InGame: {} (pid={new_pid}) preserving started_at",
                        new_orig
                    );
                    sess.pid = new_pid;
                    sess.exe_orig = new_orig;
                    sess.exe_lower = new_lower;
                    sess.exited_at = None;
                    sess.known_pids.insert(new_pid);
                    State::InGame(sess)
                } else {
                    glog!("StubResolution -> CooldownAndRestore (timeout)");
                    State::CooldownAndRestore(sess)
                }
            }

            State::CooldownAndRestore(sess) => {
                finalize_and_restore(&sess, &paths, &cfg, &stop, &mut last_smooth_running, false);

                if sess.profile.close_steam_on_exit && paths.steam_exe.is_some() {
                    let delay = cfg.steam_shutdown_delay_secs;
                    pending_steam_shutdown = Some(Instant::now() + Duration::from_secs(delay));
                    glog!("Scheduled cancellable Steam shutdown in {delay}s");
                }
                glog!("CooldownAndRestore -> Idle");
                if once {
                    break;
                }
                State::Idle
            }
        };
    }
    glog!("Watchdog stopped cleanly");
}
