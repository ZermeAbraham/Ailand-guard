//! Minimal zero-overhead logger (active in debug builds or when `--verbose` is passed).

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static VERBOSE: AtomicBool = AtomicBool::new(cfg!(debug_assertions));

pub fn init(verbose: bool) {
    VERBOSE.store(verbose || cfg!(debug_assertions), Ordering::Relaxed);
}

pub fn enabled() -> bool {
    VERBOSE.load(Ordering::Relaxed)
}

pub fn log_line(msg: &str) {
    if !enabled() {
        return;
    }
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let h = (secs / 3600) % 24;
    let m = (secs / 60) % 60;
    let s = secs % 60;
    println!("[{h:02}:{m:02}:{s:02} UTC] [ailand-guard] {msg}");
}

#[macro_export]
macro_rules! glog {
    ($($arg:tt)*) => {
        if $crate::log::enabled() {
            $crate::log::log_line(&format!($($arg)*));
        }
    };
}
