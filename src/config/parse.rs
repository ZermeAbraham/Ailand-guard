//! Pure Rust zero-dependency TOML parser for `profiles.toml`.

use super::{GameProfile, GuardConfig, SpikeAction, SuspendRule};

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
        "close_smooth" => if let Some(b) = parse_toml_bool(val) { p.close_smooth = b; },
        "close_playnite" => if let Some(b) = parse_toml_bool(val) { p.close_playnite = b; },
        "close_steam_window" => if let Some(b) = parse_toml_bool(val) { p.close_steam_window = b; },
        "close_launcher_windows" => if let Some(b) = parse_toml_bool(val) { p.close_launcher_windows = b; },
        "close_ailand_ui" => if let Some(b) = parse_toml_bool(val) { p.close_ailand_ui = b; },
        "power_save_background" => if let Some(b) = parse_toml_bool(val) { p.power_save_background = b; },
        "throttle_steam_webhelper" => if let Some(b) = parse_toml_bool(val) { p.throttle_steam_webhelper = b; },
        "discord_hook" => if let Some(b) = parse_toml_bool(val) { p.discord_hook = b; },
        "prelaunch_discord" => if let Some(b) = parse_toml_bool(val) { p.prelaunch_discord = b; },
        "close_epic_after_launch_secs" => if let Some(n) = parse_toml_u64(val) { p.close_epic_after_launch_secs = n; },
        "close_steam_on_exit" => if let Some(b) = parse_toml_bool(val) { p.close_steam_on_exit = b; },
        _ => {}
    }
}

fn assign_array(
    target: &str,
    parsed: Vec<String>,
    cfg: &mut GuardConfig,
    explicit_watched: &mut Option<Vec<String>>,
) {
    match target {
        "watched_exes" => *explicit_watched = Some(parsed),
        "custom_game_dirs" => cfg.custom_game_dirs = parsed,
        "excluded_exes" => cfg.excluded_exes = parsed,
        "background_exes" => cfg.throttle.background_exes = parsed,
        "exempt_exes" => cfg.throttle.exempt_exes = parsed,
        _ => {}
    }
}

/// Parses `profiles.toml` into a `GuardConfig`, supporting multi-line arrays.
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
                assign_array(target, parsed, &mut cfg, &mut explicit_watched);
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
        let Some((k, v)) = cleaned.split_once('=') else { continue };
        let (key, val) = (k.trim(), v.trim());

        if let Some(idx) = cur_game_idx {
            pending_game_overrides[idx].1.push((key.to_string(), val.to_string()));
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
                "apply_to_all_games" => if let Some(b) = parse_toml_bool(val) { cfg.apply_to_all_games = b; },
                "poll_interval_ms" => if let Some(n) = parse_toml_u64(val) { cfg.poll_interval_ms = n.max(250); },
                "min_session_secs" => if let Some(n) = parse_toml_u64(val) { cfg.min_session_secs = n; },
                "stub_trigger_secs" => if let Some(n) = parse_toml_u64(val) { cfg.stub_trigger_secs = n; },
                "stub_window_secs" => if let Some(n) = parse_toml_u64(val) { cfg.stub_window_secs = n; },
                "cooldown_debounce_ms" => if let Some(n) = parse_toml_u64(val) {
                    cfg.cooldown_debounce_ms = n;
                    debounce_ms_explicit = true;
                },
                "cooldown_debounce_secs" => if !debounce_ms_explicit {
                    if let Some(n) = parse_toml_u64(val) { cfg.cooldown_debounce_ms = n.saturating_mul(1000); }
                },
                "steam_shutdown_delay_secs" => if let Some(n) = parse_toml_u64(val) { cfg.steam_shutdown_delay_secs = n; },
                "watched_exes" | "custom_game_dirs" | "excluded_exes" => {
                    let target = match key {
                        "watched_exes" => "watched_exes",
                        "custom_game_dirs" => "custom_game_dirs",
                        _ => "excluded_exes",
                    };
                    if val.starts_with('[') && !val.contains(']') {
                        array_target = Some(target);
                        array_buf = val.to_string();
                    } else {
                        assign_array(target, parse_toml_string_array(val), &mut cfg, &mut explicit_watched);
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
                    cfg.telemetry.ram_threshold_pct = n.clamp(50, 99) as u32;
                },
                _ => {}
            },
            "efficiency" => match key {
                "rest_windows_shell_when_smooth" => if let Some(b) = parse_toml_bool(val) {
                    cfg.efficiency.rest_windows_shell_when_smooth = b;
                },
                "rest_interval_secs" => if let Some(n) = parse_toml_u64(val) {
                    cfg.efficiency.rest_interval_secs = n.max(30);
                },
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
                "background_exes" | "exempt_exes" => {
                    let target = if key == "background_exes" { "background_exes" } else { "exempt_exes" };
                    if val.starts_with('[') && !val.contains(']') {
                        array_target = Some(target);
                        array_buf = val.to_string();
                    } else {
                        assign_array(target, parse_toml_string_array(val), &mut cfg, &mut explicit_watched);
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
    fn parses_universal_defaults_inheritance_and_arrays() {
        let raw = r#"
[general]
apply_to_all_games = true
poll_interval_ms = 1200
cooldown_debounce_ms = 450
watched_exes = ["cs2.exe"]
custom_game_dirs = [
    'D:\MyGames',
    "E:/Indie",
]
excluded_exes = ["benchmark.exe"]

[defaults]
close_smooth = true
close_steam_window = true
close_launcher_windows = true
close_ailand_ui = false
power_save_background = true

[games."cs2.exe"]
discord_hook = true
prelaunch_discord = true
close_steam_window = false
"#;
        let cfg = parse_profiles_toml(raw);
        assert!(cfg.apply_to_all_games);
        assert_eq!(cfg.custom_game_dirs, vec![r"d:\mygames", "e:/indie"]);
        assert_eq!(cfg.excluded_exes, vec!["benchmark.exe"]);
        assert!(cfg.defaults.close_steam_window);
        assert!(cfg.defaults.close_launcher_windows);
        assert!(cfg.defaults.power_save_background);
        assert!(!cfg.defaults.close_ailand_ui);

        let cs2 = cfg.profile_for("CS2.EXE");
        assert!(cs2.close_smooth);
        assert!(!cs2.close_steam_window);
        assert!(cs2.close_launcher_windows);
        assert!(cs2.discord_hook);

        let other = cfg.profile_for("hades2.exe");
        assert!(other.close_steam_window);
        assert!(other.power_save_background);
        assert!(!other.discord_hook);
    }

    #[test]
    fn supports_legacy_debounce_and_suspend_rules() {
        let legacy = parse_profiles_toml("[general]\ncooldown_debounce_secs = 2\n");
        assert_eq!(legacy.cooldown_debounce_ms, 2000);
        assert!(legacy.apply_to_all_games);

        let rules = parse_profiles_toml(
            "[suspend_rules.\"wallpaper64.exe\"]\nenabled = false\naction = \"throttle\"\nram_spike_mb = 600\nreopen_on_exit = true\nrelaunch_args = \"-silent\"\n",
        );
        assert_eq!(rules.suspend_rules.len(), 1);
        assert_eq!(rules.suspend_rules[0].action, SpikeAction::Throttle);
        assert!(rules.suspend_rules[0].reopen_on_exit);
    }
}
