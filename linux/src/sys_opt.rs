//! Linux-specific process priority, memory measurement, and sleep inhibition helpers.

use crate::config::ProcessPriority;
use crate::ipc::MemorySnapshot;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::process::{Child, Command, Stdio};

const KB_PER_MB: f64 = 1024.0;

fn nice_value_for(priority: ProcessPriority) -> libc::c_int {
    match priority {
        ProcessPriority::Normal => 0,
        ProcessPriority::AboveNormal => -5,
        ProcessPriority::High => -10,
    }
}

fn set_pid_nice(pid: u32, nice: libc::c_int) {
    // Best-effort: raising priority (negative nice) requires CAP_SYS_NICE or
    // RLIMIT_NICE; lower priority or zero always succeeds for owned processes.
    unsafe {
        let _ = libc::setpriority(libc::PRIO_PROCESS, pid as libc::id_t, nice);
    }
}

/// Applies the configured process priority to the current host process.
pub fn apply_process_priority(priority: ProcessPriority) {
    set_pid_nice(std::process::id(), nice_value_for(priority));
}

/// Applies nice priority across the browser process tree while streaming,
/// restoring normal priority when idle.
pub fn set_browser_tree_priority(browser_pid: u32, streaming: bool, priority: ProcessPriority) {
    let target = if streaming {
        nice_value_for(priority)
    } else {
        0
    };
    for pid in collect_descendant_pids(browser_pid) {
        set_pid_nice(pid, target);
    }
}

/// Manages a `systemd-inhibit` guard that keeps the display and system awake
/// on Wayland/Hyprland/Omarchy while streaming.
#[derive(Default)]
pub struct SleepInhibitor {
    child: Option<Child>,
}

impl SleepInhibitor {
    pub fn set(&mut self, enable: bool) {
        if enable {
            if let Some(child) = &mut self.child {
                if matches!(child.try_wait(), Ok(None)) {
                    return;
                }
                self.child = None;
            }
            if let Ok(child) = Command::new("systemd-inhibit")
                .args([
                    "--what=idle:sleep",
                    "--who=The Box",
                    "--why=Xbox Cloud Gaming stream active",
                    "--mode=block",
                    "sleep",
                    "infinity",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                self.child = Some(child);
            }
        } else {
            self.release();
        }
    }

    pub fn release(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for SleepInhibitor {
    fn drop(&mut self) {
        self.release();
    }
}

/// Collects `root_pid` and all its live descendants by scanning `/proc`.
pub fn collect_descendant_pids(root_pid: u32) -> Vec<u32> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    let Ok(entries) = fs::read_dir("/proc") else {
        return vec![root_pid];
    };

    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        if let Some(ppid) = read_ppid(pid) {
            children.entry(ppid).or_default().push(pid);
        }
    }

    let mut result = vec![root_pid];
    let mut visited = HashSet::from([root_pid]);
    let mut queue = VecDeque::from([root_pid]);

    while let Some(parent) = queue.pop_front() {
        if let Some(kids) = children.get(&parent) {
            for &kid in kids {
                if visited.insert(kid) {
                    result.push(kid);
                    queue.push_back(kid);
                }
            }
        }
    }

    result
}

fn read_ppid(pid: u32) -> Option<u32> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rparen = stat.rfind(')')?;
    let rest = stat.get(rparen + 2..)?;
    let mut fields = rest.split_whitespace();
    let _state = fields.next()?;
    fields.next()?.parse::<u32>().ok()
}

fn read_rss_mb(pid: u32) -> Option<f64> {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb = rest.split_whitespace().next()?.parse::<f64>().ok()?;
            return Some(kb / KB_PER_MB);
        }
    }
    None
}

/// Measures RSS memory for the Rust host and the entire Chrome/Chromium tree.
pub fn measure_memory_tree(browser_pid: u32) -> MemorySnapshot {
    let self_pid = std::process::id();
    let mut snapshot = MemorySnapshot::default();

    if let Some(rss) = read_rss_mb(self_pid) {
        snapshot.app_mb = rss;
        snapshot.process_count += 1;
    }

    for pid in collect_descendant_pids(browser_pid) {
        if pid == self_pid {
            continue;
        }
        if let Some(rss) = read_rss_mb(pid) {
            snapshot.webview_mb += rss;
            snapshot.process_count += 1;
        }
    }

    snapshot.total_mb = snapshot.app_mb + snapshot.webview_mb;
    snapshot
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_snapshot_measures_current_process() {
        let snap = measure_memory_tree(std::process::id());
        assert!(snap.process_count >= 1);
        assert!(snap.app_mb > 0.0);
        assert!((snap.total_mb - (snap.app_mb + snap.webview_mb)).abs() < f64::EPSILON);
    }
}
