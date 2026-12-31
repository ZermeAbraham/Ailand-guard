//! 5-state game watchdog machine:
//! `Idle -> PreLaunch -> InGame -> (StubResolution) -> CooldownAndRestore -> Idle`.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HANDLE;

use crate::config::GuardConfig;
use crate::glog;
use crate::helpers::is_ignored_child_helper;
use crate::ipc::{publish_event, publish_ram_alert, IpcEvent};
use crate::paths::ResolvedPaths;
use crate::process::{
    close_smooth_gracefully, find_pids_by_name, has_process, is_pid_alive, scan_idle_processes,
    send_wm_close_to_pids, snapshot_processes, spawn_detached, trim_working_set, PidOpenResult,
    SyncHandle, WaitStatus,
};
use crate::rest::ShellRestController;
use crate::restore::{finalize_and_restore, sleep_interruptible, ActiveSession};
use crate::sessions::unix_now_secs;
use crate::telemetry::TelemetryHook;
use crate::throttle::BackgroundThrottler;

const IN_GAME_WAIT_MS: u32 = 3_000;
const STUB_POLL_MS: u64 = 500;

enum State {
    Idle,
    PreLaunch { exe_orig: String, exe_lower: String, pid: u32 },
    InGame(ActiveSession),
    StubResolution(ActiveSession),
    CooldownAndRestore(ActiveSession),
}

pub fn run_watchdog(
    cfg: GuardConfig,
    paths: ResolvedPaths,
    stop: &AtomicBool,
    stop_ev: HANDLE,
    once: bool,
) {
    let watched: HashSet<String> = cfg.all_watched_lower().into_iter().collect();
    glog!("Watching {} exe(s): {:?}", watched.len(), watched);
    glog!("State JSON: {}", paths.state_json.display());
    glog!("Sessions queue: {}", paths.sessions_queue.display());

    let mut telemetry = TelemetryHook::new(cfg.telemetry.clone(), cfg.suspend_rules.clone());
    let mut shell_rest = ShellRestController::new(
        cfg.efficiency.rest_windows_shell_when_smooth,
        cfg.efficiency.rest_interval_secs,
    );
    let mut throttler = BackgroundThrottler::new(cfg.throttle.clone());
    let mut state = State::Idle;
    let mut last_smooth_running: Option<bool> = None;
    let mut pending_steam_shutdown: Option<Instant> = None;

    trim_working_set();

    while !stop.load(Ordering::Relaxed) {
        state = match state {
            State::Idle => {
                let (smooth_up, hit) = scan_idle_processes(&watched);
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
                if let Some(hit) = hit {
                    if pending_steam_shutdown.take().is_some() {
                        glog!("Cancelled pending Steam shutdown (new game started)");
                    }
                    glog!("Idle -> PreLaunch: {} (pid={})", hit.exe_orig, hit.pid);
                    State::PreLaunch {
                        exe_orig: hit.exe_orig,
                        exe_lower: hit.exe_lower,
                        pid: hit.pid,
                    }
                } else {
                    shell_rest.on_idle_tick(smooth_up);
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
                    if !sleep_interruptible(Duration::from_millis(sleep_ms), stop, stop_ev) {
                        break;
                    }
                    State::Idle
                }
            }

            State::PreLaunch { exe_orig, exe_lower, pid } => {
                shell_rest.reset();
                let t0 = Instant::now();
                let profile = cfg.profile_for(&exe_lower);
                let started_unix = unix_now_secs();

                let closed_smooth = if profile.close_smooth {
                    close_smooth_gracefully(paths.smooth_exe.as_deref(), 1500)
                } else {
                    false
                };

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

                let throttled_count = throttler.on_game_start(
                    &snap,
                    pid,
                    &exe_lower,
                    profile.throttle_steam_webhelper,
                );
                if throttled_count > 0 {
                    glog!("Applied EcoQoS + IDLE to {throttled_count} background process(es)");
                }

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
                telemetry.reset_for_session();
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
                    epic_closed: false,
                    known_pids,
                })
            }

            State::InGame(mut sess) => {
                match SyncHandle::open_checked(sess.pid) {
                    PidOpenResult::Handle(h) => loop {
                        if stop.load(Ordering::Relaxed) {
                            finalize_and_restore(&sess, &paths, &cfg, &mut throttler, stop, stop_ev, &mut last_smooth_running, true);
                            return;
                        }
                        match h.wait_with_stop(stop_ev, IN_GAME_WAIT_MS) {
                            WaitStatus::Stopped => {
                                finalize_and_restore(&sess, &paths, &cfg, &mut throttler, stop, stop_ev, &mut last_smooth_running, true);
                                return;
                            }
                            WaitStatus::Timeout => {
                                let elapsed = sess.started_at.elapsed().as_secs();
                                let snap = snapshot_processes();
                                if !sess.epic_closed
                                    && sess.profile.close_epic_after_launch_secs > 0
                                    && elapsed >= sess.profile.close_epic_after_launch_secs
                                {
                                    let epic_pids =
                                        find_pids_by_name(&snap, "epicgameslauncher.exe");
                                    if !epic_pids.is_empty() {
                                        let _ = send_wm_close_to_pids(&epic_pids);
                                        glog!("Closed EpicGamesLauncher.exe after {elapsed}s");
                                    }
                                    sess.epic_closed = true;
                                }
                                throttler.on_ingame_tick(
                                    &snap,
                                    sess.pid,
                                    &sess.exe_lower,
                                    sess.profile.throttle_steam_webhelper,
                                );
                                if let Some(sug) = telemetry.on_ingame_tick(elapsed, &sess.exe_lower, sess.pid) {
                                    publish_ram_alert(
                                        &paths.state_json,
                                        &sess.exe_orig,
                                        sug.ram_pct,
                                        &sug.exe,
                                        sug.ram_mb,
                                        !sess.closed_smooth,
                                        sess.closed_smooth,
                                    );
                                }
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
                        loop {
                            if !sleep_interruptible(Duration::from_millis(IN_GAME_WAIT_MS as u64), stop, stop_ev) {
                                finalize_and_restore(&sess, &paths, &cfg, &mut throttler, stop, stop_ev, &mut last_smooth_running, true);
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
                            throttler.on_ingame_tick(
                                &snap,
                                sess.pid,
                                &sess.exe_lower,
                                sess.profile.throttle_steam_webhelper,
                            );
                            if let Some(sug) = telemetry.on_ingame_tick(elapsed, &sess.exe_lower, sess.pid) {
                                publish_ram_alert(
                                    &paths.state_json,
                                    &sess.exe_orig,
                                    sug.ram_pct,
                                    &sug.exe,
                                    sug.ram_mb,
                                    !sess.closed_smooth,
                                    sess.closed_smooth,
                                );
                            }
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
                            if !sleep_interruptible(Duration::from_millis(IN_GAME_WAIT_MS as u64), stop, stop_ev) {
                                finalize_and_restore(&sess, &paths, &cfg, &mut throttler, stop, stop_ev, &mut last_smooth_running, true);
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
                    if !sleep_interruptible(Duration::from_millis(STUB_POLL_MS), stop, stop_ev) {
                        finalize_and_restore(&sess, &paths, &cfg, &mut throttler, stop, stop_ev, &mut last_smooth_running, true);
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
                    throttler.ensure_game_unthrottled(sess.pid, &sess.exe_lower);
                    State::InGame(sess)
                } else {
                    glog!("StubResolution -> CooldownAndRestore (timeout)");
                    State::CooldownAndRestore(sess)
                }
            }

            State::CooldownAndRestore(sess) => {
                finalize_and_restore(&sess, &paths, &cfg, &mut throttler, stop, stop_ev, &mut last_smooth_running, false);

                if sess.profile.close_steam_on_exit && paths.steam_exe.is_some() {
                    let delay = cfg.steam_shutdown_delay_secs;
                    pending_steam_shutdown = Some(Instant::now() + Duration::from_secs(delay));
                    glog!("Scheduled cancellable Steam shutdown in {delay}s");
                }
                glog!("CooldownAndRestore -> Idle");
                trim_working_set();
                if once {
                    break;
                }
                State::Idle
            }
        };
    }
    glog!("Watchdog stopped cleanly");
}
