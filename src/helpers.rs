//! Child helper process filter used during `StubResolution` so crash reporters, overlays,
//! redistributables, and anti-cheat setup tools never hijack game session tracking.

const IGNORED_CHILD_HELPERS: &[&str] = &[
    // System / redistributables
    "conhost.exe",
    "cmd.exe",
    "powershell.exe",
    "pwsh.exe",
    "werfault.exe",
    "wermgr.exe",
    "rundll32.exe",
    "msiexec.exe",
    "dxsetup.exe",
    "vcredist_x64.exe",
    "vcredist_x86.exe",
    "vc_redist.x64.exe",
    "vc_redist.x86.exe",
    // Crash / telemetry
    "crashpad_handler.exe",
    "crashreporter.exe",
    "crashreportclient.exe",
    "unitycrashhandler64.exe",
    "unitycrashhandler32.exe",
    "bugsplathd.exe",
    "bugsplathd64.exe",
    "ue4prereqsetup_x64.exe",
    "ueprereqsetup_x64.exe",
    // Overlays / WebView / launcher helpers
    "steamwebhelper.exe",
    "steamerrorreporter.exe",
    "steamerrorreporter64.exe",
    "gameoverlayui.exe",
    "gameoverlayui64.exe",
    "epicwebhelper.exe",
    "eosoverlayrenderer-win64-shipping.exe",
    "eosoverlayrenderer-win32-shipping.exe",
    "msedgewebview2.exe",
    "cefsubprocess.exe",
    "zfgamebrowser.exe",
    // Anti-cheat setup / tray helpers
    "easyanticheat_setup.exe",
    "easyanticheat_eos_setup.exe",
    "beservice.exe",
    "vanguardtray.exe",
    "vgtray.exe",
    "pbsetup.exe",
    "pbsvc.exe",
];

pub fn is_ignored_child_helper(exe_lower: &str) -> bool {
    IGNORED_CHILD_HELPERS.contains(&exe_lower)
        || exe_lower.contains("crashpad")
        || exe_lower.contains("crashreport")
        || exe_lower.contains("vcredist")
        || exe_lower.contains("prereq")
        || exe_lower.contains("webview")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_helpers_but_keeps_real_games() {
        assert!(is_ignored_child_helper("crashpad_handler.exe"));
        assert!(is_ignored_child_helper("mygamecrashreporter.exe"));
        assert!(is_ignored_child_helper("msedgewebview2.exe"));
        assert!(is_ignored_child_helper("vc_redist.x64.exe"));
        assert!(!is_ignored_child_helper("eldenring.exe"));
        assert!(!is_ignored_child_helper("cs2.exe"));
    }
}
