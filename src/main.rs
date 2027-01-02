#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod engine;
mod game_detect;
mod helpers;
mod ipc;
mod log;
mod paths;
mod power_save;
mod process;
mod rest;
mod restore;
mod sessions;
mod smooth_ctl;
mod telemetry;
mod throttle;
mod window_hygiene;

use std::env;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use windows::core::{w, BOOL};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::System::Console::{
    AttachConsole, SetConsoleCtrlHandler, ATTACH_PARENT_PROCESS,
};
use windows::Win32::System::Threading::{CreateEventW, CreateMutexW, SetEvent};

static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);
static STOP_EVENT_RAW: AtomicIsize = AtomicIsize::new(0);

unsafe extern "system" fn ctrl_handler(_ctrl_type: u32) -> BOOL {
    STOP_REQUESTED.store(true, Ordering::SeqCst);
    let raw = STOP_EVENT_RAW.load(Ordering::Acquire);
    if raw != 0 {
        unsafe {
            let _ = SetEvent(HANDLE(raw as *mut _));
        }
    }
    BOOL(1)
}

fn parse_config_arg(args: &[String]) -> Option<PathBuf> {
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if arg == "--config" {
            return it.next().map(PathBuf::from);
        }
        if let Some(v) = arg.strip_prefix("--config=") {
            return Some(PathBuf::from(v));
        }
    }
    None
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let print_paths = args.iter().any(|a| a == "--print-paths");
    let verbose = args.iter().any(|a| a == "--verbose");
    let once = args.iter().any(|a| a == "--once");
    let custom_cfg = parse_config_arg(&args);

    if print_paths || verbose {
        unsafe {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
    log::init(verbose);

    let cfg_path = paths::ensure_profiles_toml(custom_cfg.as_deref());
    let cfg_raw = fs::read_to_string(&cfg_path).unwrap_or_else(|_| paths::DEFAULT_PROFILES_TOML.into());
    let cfg = config::parse_profiles_toml(&cfg_raw);
    let resolved = paths::resolve_paths(&cfg.paths, custom_cfg.as_deref());

    if print_paths {
        println!("profiles_toml  = {}", resolved.profiles_toml.display());
        println!(
            "smooth_exe     = {}",
            resolved
                .smooth_exe
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "<not found>".into())
        );
        println!(
            "ailand_ui_exe  = {}",
            resolved
                .ailand_ui_exe
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "<not found>".into())
        );
        println!(
            "steam_exe      = {}",
            resolved
                .steam_exe
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "<not found>".into())
        );
        println!(
            "discord_exe    = {}",
            resolved
                .discord_exe
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "<not found>".into())
        );
        println!("sessions_queue = {}", resolved.sessions_queue.display());
        println!("state_json     = {}", resolved.state_json.display());
        return;
    }

    let mutex_res = unsafe { CreateMutexW(None, false, w!("Local\\AilandGuardSingleInstance")) };
    let Ok(mutex) = mutex_res else {
        glog!("Failed to create single-instance mutex");
        return;
    };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        glog!("Another ailand-guard instance is already running; exiting");
        unsafe { let _ = CloseHandle(mutex); }
        return;
    }

    let stop_ev = unsafe { CreateEventW(None, true, false, w!("Local\\AilandGuardStopEvent")).ok() };
    if let Some(ev) = stop_ev {
        STOP_EVENT_RAW.store(ev.0 as isize, Ordering::Release);
    }

    unsafe {
        let _ = SetConsoleCtrlHandler(Some(ctrl_handler), true);
    }

    if let Some(ev) = stop_ev {
        engine::run_watchdog(cfg, resolved, &STOP_REQUESTED, ev, once);
        STOP_EVENT_RAW.store(0, Ordering::Release);
        unsafe { let _ = CloseHandle(ev); }
    } else {
        glog!("Failed to create stop event");
    }

    unsafe {
        let _ = CloseHandle(mutex);
    }
}
