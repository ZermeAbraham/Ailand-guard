//! Pure Rust zero-dependency TOML parser for `profiles.toml`.

use std::collections::HashMap;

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
    pub close_ailand_ui: bool,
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
            close_ailand_ui: true,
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
    fn new(exe: String) -> Self {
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
    pub poll_interval_ms: u64,
    pub min_session_secs: u64,
    pub stub_trigger_secs: u64,
    pub stub_window_secs: u64,
    pub cooldown_debounce_ms: u64,
    pub steam_shutdown_delay_secs: u64,
    pub paths: PathsConfig,
    pub defaults: GameProfile,
    pub watched_exes: Vec<String>,
    pub games: HashMap<String, GameProfile>,
    pub telemetry: TelemetryConfig,
    pub efficiency: EfficiencyConfig,
    pub throttle: ThrottleConfig,
    pub suspend_rules: Vec<SuspendRule>,
}

impl Default for GuardConfig {
    fn default() -> Self {
        Self {
            poll_interval_ms: 1500,
            min_session_secs: 10,
            stub_trigger_secs: 20,
            stub_window_secs: 15,
            cooldown_debounce_ms: 500,
            steam_shutdown_delay_secs: 8,
            paths: PathsConfig::default(),
            defaults: GameProfile::default(),
            watched_exes: vec!["cs2.exe".to_string()],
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

fn strip_toml_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double {
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '#' => return &line[..idx],
                _ => {}
            }
        }
    }
    line
}

fn parse_toml_string(raw: &str) -> String {
    let t = raw.trim();
    if let Some(inner) = t.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        return inner.to_string();
    }
    if let Some(inner) = t.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('\\') => out.push('\\'),
                    Some('"') => out.push('"'),
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        return out;
    }
    t.to_string()
}

fn parse_toml_bool(raw: &str) -> Option<bool> {
    match raw.trim() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn parse_toml_u64(raw: &str) -> Option<u64> {
    raw.trim().replace('_', "").parse::<u64>().ok()
}

fn parse_toml_string_array(raw: &str) -> Vec<String> {
    let t = raw.trim();
    let Some(inner) = t.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in inner.split(',') {
        let val = parse_toml_string(item);
        let low = val.trim().to_ascii_lowercase();
        if !low.is_empty() {
            out.push(low);
        }
    }
    out
}

fn parse_section_key(header: &str, prefix: &str) -> Option<String> {
    let rest = header.strip_prefix(prefix)?;
    let key = parse_toml_string(rest);
    let low = key.trim().to_ascii_lowercase();
    (!low.is_empty()).then_some(low)
}

fn apply_profile_kv(p: &mut GameProfile, key: &str, val: &str) {
    match key {
        "close_smooth" => {
            if let Some(b) = parse_toml_bool(val) { p.close_smooth = b; }
        }
        "close_playnite" => {
            if let Some(b) = parse_toml_bool(val) { p.close_playnite = b; }
        }
        "close_ailand_ui" => {
            if let Some(b) = parse_toml_bool(val) { p.close_ailand_ui = b; }
        }
        "throttle_steam_webhelper" => {
            if let Some(b) = parse_toml_bool(val) { p.throttle_steam_webhelper = b; }
        }
        "discord_hook" => {
            if let Some(b) = parse_toml_bool(val) { p.discord_hook = b; }
        }
        "prelaunch_discord" => {
            if let Some(b) = parse_toml_bool(val) { p.prelaunch_discord = b; }
        }
        "close_epic_after_launch_secs" => {
            if let Some(n) = parse_toml_u64(val) { p.close_epic_after_launch_secs = n; }
        }
        "close_steam_on_exit" => {
            if let Some(b) = parse_toml_bool(val) { p.close_steam_on_exit = b; }
        }
        _ => {}
    }
}

/// Parses `profiles.toml` into a `GuardConfig`, supporting multi-line `watched_exes = [...]`.
pub fn parse_profiles_toml(raw: &str) -> GuardConfig {
    let mut cfg = GuardConfig::default();
    let mut explicit_watched: Option<Vec<String>> = None;
    let mut section = String::new();
    let mut pending_game_overrides: Vec<(String, Vec<(String, String)>)> = Vec::new();
    let mut cur_game_idx: Option<usize> = None;
    let mut cur_rule_idx: Option<usize> = None;
    let mut array_target: Option<&'static str> = None;
    let mut array_buf = String::new();
    let mut debounce_ms_explicit = false;

    for line in raw.lines() {
        let cleaned = strip_toml_comment(line).trim();
        if cleaned.is_empty() {
            continue;
        }
        if let Some(target) = array_target {
            array_buf.push(' ');
            array_buf.push_str(cleaned);
            if cleaned.contains(']') {
                let parsed = parse_toml_string_array(&array_buf);
                array_buf.clear();
                array_target = None;
                match target {
                    "watched_exes" => explicit_watched = Some(parsed),
                    "background_exes" => cfg.throttle.background_exes = parsed,
                    "exempt_exes" => cfg.throttle.exempt_exes = parsed,
                    _ => {}
                }
            }
            continue;
        }
        if let Some(hdr) = cleaned.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = hdr.trim().to_string();
            cur_game_idx = parse_section_key(&section, "games.").map(|exe| {
                let idx = pending_game_overrides.len();
                pending_game_overrides.push((exe, Vec::new()));
                idx
            });
            cur_rule_idx = parse_section_key(&section, "suspend_rules.").map(|exe| {
                if let Some(pos) = cfg.suspend_rules.iter().position(|r| r.exe == exe) {
                    pos
                } else {
                    let idx = cfg.suspend_rules.len();
                    cfg.suspend_rules.push(SuspendRule::new(exe));
                    idx
                }
            });
            continue;
        }
        let Some((k, v)) = cleaned.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();

        if let Some(idx) = cur_game_idx {
            pending_game_overrides[idx]
                .1
                .push((key.to_string(), val.to_string()));
            continue;
        }
        if let Some(idx) = cur_rule_idx {
            let rule = &mut cfg.suspend_rules[idx];
            match key {
                "enabled" => if let Some(b) = parse_toml_bool(val) { rule.enabled = b; },
                "action" => rule.action = SpikeAction::parse(&parse_toml_string(val)),
                "ram_spike_mb" => if let Some(n) = parse_toml_u64(val) { rule.ram_spike_mb = n; },
                "reopen_on_exit" => if let Some(b) = parse_toml_bool(val) { rule.reopen_on_exit = b; },
                "relaunch_args" => rule.relaunch_args = parse_toml_string(val),
                _ => {}
            }
            continue;
        }

        match section.as_str() {
            "general" | "" => match key {
                "poll_interval_ms" => if let Some(n) = parse_toml_u64(val) { cfg.poll_interval_ms = n.max(250); },
                "min_session_secs" => if let Some(n) = parse_toml_u64(val) { cfg.min_session_secs = n; },
                "stub_trigger_secs" => if let Some(n) = parse_toml_u64(val) { cfg.stub_trigger_secs = n; },
                "stub_window_secs" => if let Some(n) = parse_toml_u64(val) { cfg.stub_window_secs = n; },
                "cooldown_debounce_ms" => if let Some(n) = parse_toml_u64(val) {
                    cfg.cooldown_debounce_ms = n;
                    debounce_ms_explicit = true;
                },
                "cooldown_debounce_secs" => if !debounce_ms_explicit {
                    if let Some(n) = parse_toml_u64(val) {
                        cfg.cooldown_debounce_ms = n.saturating_mul(1000);
                    }
                },
                "steam_shutdown_delay_secs" => if let Some(n) = parse_toml_u64(val) { cfg.steam_shutdown_delay_secs = n; },
                "watched_exes" => {
                    if val.starts_with('[') && !val.contains(']') {
                        array_target = Some("watched_exes");
                        array_buf = val.to_string();
                    } else {
                        explicit_watched = Some(parse_toml_string_array(val));
                    }
                }
                _ => {}
            },
            "paths" => {
                let s = parse_toml_string(val);
                match key {
                    "smooth_exe" => cfg.paths.smooth_exe = s,
                    "ailand_ui_exe" => cfg.paths.ailand_ui_exe = s,
                    "steam_exe" => cfg.paths.steam_exe = s,
                    "discord_exe" => cfg.paths.discord_exe = s,
                    "sessions_queue" => cfg.paths.sessions_queue = s,
                    _ => {}
                }
            }
            "defaults" => apply_profile_kv(&mut cfg.defaults, key, val),
            "telemetry" => match key {
                "enabled" => if let Some(b) = parse_toml_bool(val) { cfg.telemetry.enabled = b; },
                "tick_secs" => if let Some(n) = parse_toml_u64(val) { cfg.telemetry.tick_secs = n.max(2); },
                "ram_threshold_pct" => if let Some(n) = parse_toml_u64(val) {
                    cfg.telemetry.ram_threshold_pct = (n.clamp(50, 99)) as u32;
                },
                _ => {}
            },
            "efficiency" => match key {
                "rest_windows_shell_when_smooth" => {
                    if let Some(b) = parse_toml_bool(val) {
                        cfg.efficiency.rest_windows_shell_when_smooth = b;
                    }
                }
                "rest_interval_secs" => {
                    if let Some(n) = parse_toml_u64(val) {
                        cfg.efficiency.rest_interval_secs = n.max(30);
                    }
                }
                _ => {}
            },
            "throttle" => match key {
                "enabled" => if let Some(b) = parse_toml_bool(val) { cfg.throttle.enabled = b; },
                "cpu_core_pct_threshold" => if let Some(n) = parse_toml_u64(val) {
                    cfg.throttle.cpu_core_pct_threshold = n.clamp(10, 100) as u32;
                },
                "sustained_ticks" => if let Some(n) = parse_toml_u64(val) {
                    cfg.throttle.sustained_ticks = n.clamp(1, 10) as u8;
                },
                "background_exes" => {
                    if val.starts_with('[') && !val.contains(']') {
                        array_target = Some("background_exes");
                        array_buf = val.to_string();
                    } else {
                        cfg.throttle.background_exes = parse_toml_string_array(val);
                    }
                }
                "exempt_exes" => {
                    if val.starts_with('[') && !val.contains(']') {
                        array_target = Some("exempt_exes");
                        array_buf = val.to_string();
                    } else {
                        cfg.throttle.exempt_exes = parse_toml_string_array(val);
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    if let Some(w) = explicit_watched {
        cfg.watched_exes = w;
    }
    // Apply [defaults] first, then each game's specific overrides regardless of section order.
    for (exe, kvs) in pending_game_overrides {
        let mut prof = cfg.defaults.clone();
        for (k, v) in kvs {
            apply_profile_kv(&mut prof, &k, &v);
        }
        cfg.games.insert(exe, prof);
    }
    cfg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_profiles_defaults_inheritance_multiline_array_and_suspend_rules() {
        let raw = r#"
[general]
poll_interval_ms = 1200
min_session_secs = 5
cooldown_debounce_ms = 450
watched_exes = [
    "cs2.exe",
    "hades2.exe", # inline comment
]

[paths]
smooth_exe = 'C:\Custom\smooth.exe'
discord_exe = 'C:\Custom\Discord.exe'

[defaults]
close_smooth = true
close_ailand_ui = true
close_steam_on_exit = true

[games."cs2.exe"]
close_ailand_ui = false
discord_hook = true
prelaunch_discord = true

[telemetry]
enabled = false
tick_secs = 8

[efficiency]
rest_windows_shell_when_smooth = false
rest_interval_secs = 240

[throttle]
enabled = true
cpu_core_pct_threshold = 65
sustained_ticks = 3
background_exes = [
    "epicwebhelper.exe",
    "onedrive.exe",
]
exempt_exes = ["customtool.exe"]

[suspend_rules."wallpaper64.exe"]
enabled = false
action = "throttle"
ram_spike_mb = 600
reopen_on_exit = true
relaunch_args = "-silent"
"#;
        let cfg = parse_profiles_toml(raw);
        assert_eq!(cfg.poll_interval_ms, 1200);
        assert_eq!(cfg.min_session_secs, 5);
        assert_eq!(cfg.cooldown_debounce_ms, 450);
        assert_eq!(cfg.paths.smooth_exe, r"C:\Custom\smooth.exe");
        assert_eq!(cfg.paths.discord_exe, r"C:\Custom\Discord.exe");
        assert_eq!(cfg.watched_exes, vec!["cs2.exe", "hades2.exe"]);

        let cs2 = cfg.profile_for("CS2.EXE");
        assert!(cs2.close_smooth); // inherited
        assert!(!cs2.close_ailand_ui); // overridden
        assert!(cs2.discord_hook);
        assert!(cs2.prelaunch_discord);
        assert!(cs2.close_steam_on_exit); // inherited

        let hades = cfg.profile_for("hades2.exe");
        assert!(hades.close_ailand_ui);
        assert!(!hades.prelaunch_discord);

        let legacy = parse_profiles_toml("[general]\ncooldown_debounce_secs = 2\n");
        assert_eq!(legacy.cooldown_debounce_ms, 2000);

        assert_eq!(cfg.telemetry.tick_secs, 8);
        assert!(!cfg.efficiency.rest_windows_shell_when_smooth);
        assert_eq!(cfg.efficiency.rest_interval_secs, 240);
        assert!(cfg.throttle.enabled);
        assert_eq!(cfg.throttle.cpu_core_pct_threshold, 65);
        assert_eq!(cfg.throttle.sustained_ticks, 3);
        assert_eq!(cfg.throttle.background_exes, vec!["epicwebhelper.exe", "onedrive.exe"]);
        assert_eq!(cfg.throttle.exempt_exes, vec!["customtool.exe"]);
        assert_eq!(cfg.suspend_rules.len(), 1);
        assert_eq!(cfg.suspend_rules[0].action, SpikeAction::Throttle);
        assert_eq!(cfg.suspend_rules[0].ram_spike_mb, 600);
        assert!(cfg.suspend_rules[0].reopen_on_exit);
    }
}
