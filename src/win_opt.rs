//! Windows-specific process and power optimisation helpers.
//!
//! All functions in this module are safe wrappers around the corresponding
//! Win32 APIs. Failures are intentionally non-fatal: optimisation is a
//! best-effort feature and must never bring the application down.

use std::collections::{HashMap, HashSet, VecDeque};
use std::mem::size_of;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Power::{
    SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
};
use windows::Win32::System::ProcessStatus::{
    K32EmptyWorkingSet, K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetPriorityClass, OpenProcess, SetPriorityClass,
    ABOVE_NORMAL_PRIORITY_CLASS, HIGH_PRIORITY_CLASS, IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS,
    PROCESS_CREATION_FLAGS, PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SET_INFORMATION, PROCESS_SET_QUOTA, PROCESS_VM_READ,
};

use crate::config::ProcessPriority;
use crate::ipc::MemorySnapshot;

const BYTES_PER_MB: f64 = 1024.0 * 1024.0;

/// RAII wrapper that closes a Win32 handle on drop.
///
/// Handles returned by `OpenProcess` and `CreateToolhelp32Snapshot` must be
/// released on every path, including early returns.
struct HandleGuard(HANDLE);

impl HandleGuard {
    fn new(handle: HANDLE) -> Self {
        Self(handle)
    }

    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // Closing an already closed handle is not possible because the
            // guard owns it exclusively; ignore errors like the SDK docs do.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// Applies a process priority class to the current process.
pub fn apply_process_priority(priority: ProcessPriority) {
    let class = match priority {
        ProcessPriority::Normal => NORMAL_PRIORITY_CLASS,
        ProcessPriority::AboveNormal => ABOVE_NORMAL_PRIORITY_CLASS,
        ProcessPriority::High => HIGH_PRIORITY_CLASS,
    };

    unsafe {
        let _ = SetPriorityClass(GetCurrentProcess(), class);
    }
}

/// Returns the priority class applied to WebView2 helper processes.
fn stream_child_priority_class(streaming: bool) -> PROCESS_CREATION_FLAGS {
    if streaming {
        ABOVE_NORMAL_PRIORITY_CLASS
    } else {
        NORMAL_PRIORITY_CLASS
    }
}

/// Raises WebView2 helper processes to AboveNormal while streaming, or returns
/// them to Normal afterwards. The root process keeps its configured priority;
/// idle (already lowered) helper processes are left untouched.
pub fn set_webview_child_priority(streaming: bool) {
    let root_pid = unsafe { GetCurrentProcessId() };
    let target = stream_child_priority_class(streaming);

    for (pid, is_root) in collect_process_tree_pids() {
        if is_root || pid == root_pid {
            continue;
        }

        let handle = match unsafe {
            OpenProcess(
                PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION,
                false,
                pid,
            )
        } {
            Ok(handle) => HandleGuard::new(handle),
            Err(_) => continue,
        };

        let current = unsafe { GetPriorityClass(handle.raw()) };
        if current == 0 || current == IDLE_PRIORITY_CLASS.0 {
            continue;
        }

        if current == target.0 {
            continue;
        }

        unsafe {
            let _ = SetPriorityClass(handle.raw(), target);
        }
    }
}

/// Prevents the system and display from sleeping while streaming.
///
/// Passing `false` clears the continuous execution request.
pub fn set_prevent_sleep(enable: bool) {
    let flags = if enable {
        ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED
    } else {
        ES_CONTINUOUS
    };

    unsafe {
        SetThreadExecutionState(flags);
    }
}

/// Collects the current process and all of its descendants.
///
/// Returns `(pid, is_root)` pairs with the current process first. The process
/// tree is rebuilt with a breadth-first traversal over the snapshot's
/// `th32ParentProcessID` links so WebView2's helper processes are included.
fn collect_process_tree_pids() -> Vec<(u32, bool)> {
    let current_pid = unsafe { GetCurrentProcessId() };
    let mut pids = vec![(current_pid, true)];

    let snapshot = match unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) } {
        Ok(handle) => HandleGuard::new(handle),
        Err(_) => return pids,
    };

    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };

    unsafe {
        if Process32FirstW(snapshot.raw(), &mut entry).is_err() {
            return pids;
        }

        loop {
            children
                .entry(entry.th32ParentProcessID)
                .or_default()
                .push(entry.th32ProcessID);

            if Process32NextW(snapshot.raw(), &mut entry).is_err() {
                break;
            }
        }
    }

    let mut visited = HashSet::from([current_pid]);
    let mut queue = VecDeque::from([current_pid]);

    while let Some(parent) = queue.pop_front() {
        if let Some(child_pids) = children.get(&parent) {
            for &child_pid in child_pids {
                // Guard against corrupted snapshots reporting cycles.
                if visited.insert(child_pid) {
                    pids.push((child_pid, false));
                    queue.push_back(child_pid);
                }
            }
        }
    }

    pids
}

/// Opens a process handle with permissions suitable for `EmptyWorkingSet`.
fn open_for_trim(pid: u32) -> Option<HandleGuard> {
    unsafe {
        OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_SET_QUOTA, false, pid)
            .or_else(|_| {
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA,
                    false,
                    pid,
                )
            })
            .ok()
            .map(HandleGuard::new)
    }
}

/// Opens a process handle with permissions suitable for memory measurement.
fn open_for_measure(pid: u32) -> Option<HandleGuard> {
    unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ,
            false,
            pid,
        )
        .or_else(|_| OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid))
        .ok()
        .map(HandleGuard::new)
    }
}

/// Trims the working set of every process in the application's process tree.
///
/// Returns `true` when the root process working set was trimmed successfully.
pub fn trim_working_set() -> bool {
    let mut root_trimmed = false;

    for (pid, is_root) in collect_process_tree_pids() {
        let Some(handle) = open_for_trim(pid) else {
            continue;
        };

        let trimmed = unsafe { K32EmptyWorkingSet(handle.raw()).as_bool() };

        if trimmed && is_root {
            root_trimmed = true;
        }
    }

    root_trimmed
}

/// Measures the working set of the application and its WebView2 process tree.
///
/// The root process contributes to `app_mb`; descendants (WebView2 helpers)
/// contribute to `webview_mb`.
pub fn measure_memory_tree() -> MemorySnapshot {
    let mut snapshot = MemorySnapshot::default();

    for (pid, is_root) in collect_process_tree_pids() {
        let Some(handle) = open_for_measure(pid) else {
            continue;
        };

        let mut counters = PROCESS_MEMORY_COUNTERS {
            cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ..Default::default()
        };

        let measured =
            unsafe { K32GetProcessMemoryInfo(handle.raw(), &mut counters, counters.cb).as_bool() };

        if !measured {
            continue;
        }

        let working_set_mb = counters.WorkingSetSize as f64 / BYTES_PER_MB;

        if is_root {
            snapshot.app_mb += working_set_mb;
        } else {
            snapshot.webview_mb += working_set_mb;
        }

        snapshot.process_count += 1;
    }

    snapshot.total_mb = snapshot.app_mb + snapshot.webview_mb;
    snapshot
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_tree_always_contains_root() {
        let tree = collect_process_tree_pids();
        let root = unsafe { GetCurrentProcessId() };

        assert!(tree.iter().any(|(pid, is_root)| *pid == root && *is_root));
        assert!(tree.iter().filter(|(_, is_root)| *is_root).count() == 1);
    }

    #[test]
    fn stream_child_priority_switches_between_above_normal_and_normal() {
        assert_eq!(
            stream_child_priority_class(true),
            ABOVE_NORMAL_PRIORITY_CLASS
        );
        assert_eq!(stream_child_priority_class(false), NORMAL_PRIORITY_CLASS);
        assert_ne!(stream_child_priority_class(true).0, IDLE_PRIORITY_CLASS.0);
        assert_ne!(stream_child_priority_class(false).0, IDLE_PRIORITY_CLASS.0);
    }

    #[test]
    fn memory_snapshot_is_consistent() {
        let snapshot = measure_memory_tree();

        assert!(snapshot.process_count >= 1);
        assert!(snapshot.app_mb > 0.0);
        assert!((snapshot.total_mb - (snapshot.app_mb + snapshot.webview_mb)).abs() < f64::EPSILON);
    }
}
