//! Configuration types and defaults for `ailand-guard` (`profiles.toml`).

mod parse;

use std::collections::HashMap;

pub use parse::parse_profiles_toml;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PathsConfig {
    pub smooth_exe: String,
    pub ailand_ui_exe: String,
    pub steam_exe: String,
    pub discord_exe: String,
    pub sessions_queue: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameProfile {
    pub close_smooth: bool,
    pub close_playnite: bool,
    pub close_steam_window: bool,
    pub close_launcher_windows: bool,
    pub close_ailand_ui: bool,
    pub power_save_background: bool,
    pub throttle_steam_webhelper: bool,
    pub discord_hook: bool,
    pub prelaunch_discord: bool,
    pub close_epic_after_launch_secs: u64,
    pub close_steam_on_exit: bool,
}

impl Default for GameProfile {
    fn default() -> Self {
        Self {
            close_smooth: true,
            close_playnite: true,
            close_steam_window: true,
            close_launcher_windows: true,
            close_ailand_ui: false,
            power_save_background: true,
            throttle_steam_webhelper: true,
            discord_hook: false,
            prelaunch_discord: false,
            close_epic_after_launch_secs: 0,
            close_steam_on_exit: false,
        }
    }
}

/// Planned action when a non-essential background app spikes during gameplay (future phase).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpikeAction {
    #[default]
    PromptAiland,
    WmClose,
    Throttle,
}

impl SpikeAction {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "wm_close" | "close" => Self::WmClose,
            "throttle" | "ecoqos" => Self::Throttle,
            _ => Self::PromptAiland,
        }
    }
}

/// Prepared rule for future non-essential process suspension / prompt-to-close on RAM spikes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuspendRule {
    pub exe: String,
    pub action: SpikeAction,
    pub ram_spike_mb: u64,
    pub reopen_on_exit: bool,
    pub relaunch_args: String,
    pub enabled: bool,
}

impl SuspendRule {
    pub(super) fn new(exe: String) -> Self {
        Self {
            exe,
            action: SpikeAction::PromptAiland,
            ram_spike_mb: 500,
            reopen_on_exit: false,
            relaunch_args: String::new(),
            enabled: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelemetryConfig {
    pub enabled: bool,
    pub tick_secs: u64,
    pub ram_threshold_pct: u32,
}

impl Default for TelemetryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            tick_secs: 6,
            ram_threshold_pct: 85,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EfficiencyConfig {
    pub rest_windows_shell_when_smooth: bool,
    pub rest_interval_secs: u64,
}

impl Default for EfficiencyConfig {
    fn default() -> Self {
        Self {
            rest_windows_shell_when_smooth: true,
            rest_interval_secs: 180,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThrottleConfig {
    pub enabled: bool,
    pub cpu_core_pct_threshold: u32,
    pub sustained_ticks: u8,
    pub background_exes: Vec<String>,
    pub exempt_exes: Vec<String>,
}

impl Default for ThrottleConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            cpu_core_pct_threshold: 50,
            sustained_ticks: 2,
            background_exes: Vec::new(),
            exempt_exes: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardConfig {
    pub apply_to_all_games: bool,
    pub poll_interval_ms: u64,
    pub min_session_secs: u64,
    pub stub_trigger_secs: u64,
    pub stub_window_secs: u64,
    pub cooldown_debounce_ms: u64,
    pub steam_shutdown_delay_secs: u64,
    pub paths: PathsConfig,
    pub defaults: GameProfile,
    pub watched_exes: Vec<String>,
    pub custom_game_dirs: Vec<String>,
    pub excluded_exes: Vec<String>,
    pub games: HashMap<String, GameProfile>,
    pub telemetry: TelemetryConfig,
    pub efficiency: EfficiencyConfig,
    pub throttle: ThrottleConfig,
    pub suspend_rules: Vec<SuspendRule>,
}

impl Default for GuardConfig {
    fn default() -> Self {
        Self {
            apply_to_all_games: true,
            poll_interval_ms: 1500,
            min_session_secs: 10,
            stub_trigger_secs: 20,
            stub_window_secs: 15,
            cooldown_debounce_ms: 500,
            steam_shutdown_delay_secs: 8,
            paths: PathsConfig::default(),
            defaults: GameProfile::default(),
            watched_exes: vec!["cs2.exe".to_string()],
            custom_game_dirs: Vec::new(),
            excluded_exes: Vec::new(),
            games: HashMap::new(),
            telemetry: TelemetryConfig::default(),
            efficiency: EfficiencyConfig::default(),
            throttle: ThrottleConfig::default(),
            suspend_rules: Vec::new(),
        }
    }
}

impl GuardConfig {
    /// Returns the merged profile for `exe_lower` (`[defaults]` overridden by `[games."..."]`).
    pub fn profile_for(&self, exe_lower: &str) -> GameProfile {
        self.games
            .get(&exe_lower.to_ascii_lowercase())
            .cloned()
            .unwrap_or_else(|| self.defaults.clone())
    }

    /// Returns deduplicated lowercase executable names combining `watched_exes` and `[games.*]`.
    pub fn all_watched_lower(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for name in &self.watched_exes {
            let low = name.trim().to_ascii_lowercase();
            if !low.is_empty() && !out.contains(&low) {
                out.push(low);
            }
        }
        for key in self.games.keys() {
            let low = key.trim().to_ascii_lowercase();
            if !low.is_empty() && !out.contains(&low) {
                out.push(low);
            }
        }
        out
    }
}
