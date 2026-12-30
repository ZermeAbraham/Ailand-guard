//! Extension point for future RAM/VRAM telemetry and non-essential background app
//! spike handling (e.g., wallpaper engines or browsers). Disabled by default in v1 (0% CPU).

use crate::config::{SpikeAction, SuspendRule, TelemetryConfig};

/// Candidate spike emitted when a future rule exceeds its configured RAM threshold.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpikeCandidate {
    pub exe: String,
    pub ram_mb: u64,
    pub action: SpikeAction,
}

pub struct TelemetryHook {
    cfg: TelemetryConfig,
    #[allow(dead_code)]
    rules: Vec<SuspendRule>,
}

impl TelemetryHook {
    pub fn new(cfg: TelemetryConfig, rules: Vec<SuspendRule>) -> Self {
        Self { cfg, rules }
    }

    /// Invoked once per `InGame` wait tick (3000 ms).
    /// Strictly a 0% CPU no-op in v1 while `telemetry.enabled = false`.
    ///
    /// Future hook: sample working-set bytes for `rules.iter().filter(|r| r.enabled)`
    /// (never reading game memory!), emit `SpikeCandidate`, and optionally post a prompt
    /// to `AilandNativeWindow` so the user decides whether to close/reopen or throttle.
    pub fn on_ingame_tick(&mut self, _elapsed_secs: u64) -> Option<SpikeCandidate> {
        if !self.cfg.enabled {
            return None;
        }
        None
    }
}
