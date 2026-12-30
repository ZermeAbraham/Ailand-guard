//! EcoQoS (`ProcessPowerThrottling`) and `IDLE_PRIORITY_CLASS` controller for
//! `steamwebhelper.exe` (NEVER trims working set or terminates Steam!).

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{
    OpenProcess, SetPriorityClass, SetProcessInformation, ProcessPowerThrottling,
    IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
    PROCESS_SET_INFORMATION,
};

use crate::process::{find_pids_by_name, ProcEntry};

fn set_eco_qos(handle: windows::Win32::Foundation::HANDLE, enable: bool) {
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: if enable {
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED
        } else {
            0
        },
    };
    unsafe {
        let _ = SetProcessInformation(
            handle,
            ProcessPowerThrottling,
            (&state as *const PROCESS_POWER_THROTTLING_STATE).cast(),
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
    }
}

/// Throttles all `steamwebhelper.exe` instances (EcoQoS + IDLE priority; avoids `EmptyWorkingSet` stutter).
pub fn throttle_steam_webhelpers(snap: &[ProcEntry]) -> usize {
    let pids = find_pids_by_name(snap, "steamwebhelper.exe");
    let mut touched = 0usize;
    for pid in pids {
        unsafe {
            let Ok(h) = OpenProcess(PROCESS_SET_INFORMATION, false, pid) else {
                continue;
            };
            set_eco_qos(h, true);
            let _ = SetPriorityClass(h, IDLE_PRIORITY_CLASS);
            let _ = CloseHandle(h);
            touched += 1;
        }
    }
    touched
}

/// Restores all `steamwebhelper.exe` instances to `NORMAL_PRIORITY_CLASS` with EcoQoS disabled.
pub fn restore_steam_webhelpers(snap: &[ProcEntry]) -> usize {
    let pids = find_pids_by_name(snap, "steamwebhelper.exe");
    let mut touched = 0usize;
    for pid in pids {
        unsafe {
            let Ok(h) = OpenProcess(PROCESS_SET_INFORMATION, false, pid) else {
                continue;
            };
            set_eco_qos(h, false);
            let _ = SetPriorityClass(h, NORMAL_PRIORITY_CLASS);
            let _ = CloseHandle(h);
            touched += 1;
        }
    }
    touched
}
