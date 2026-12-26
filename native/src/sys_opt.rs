//! Linux-specific process priority, memory measurement, and sleep inhibition helpers.

use crate::config::ProcessPriority;
use crate::ipc::MemorySnapshot;
use gtk4::prelude::ToVariant;
use gtk4::{gio, glib};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::rc::Rc;

const KB_PER_MB: f64 = 1024.0;

const SYSTEMD_NAME: &str = "org.freedesktop.systemd1";
const SYSTEMD_PATH: &str = "/org/freedesktop/systemd1";
const SYSTEMD_MANAGER: &str = "org.freedesktop.systemd1.Manager";
const SYSTEMD_TIMEOUT_MS: i32 = 1500;

/// Share of the processor against other applications, which get 100. The raised
/// ones match what the nice values -5 and -10 would give.
fn cpu_weight_for(priority: ProcessPriority) -> u64 {
    match priority {
        ProcessPriority::Normal => 100,
        ProcessPriority::AboveNormal => 300,
        ProcessPriority::High => 900,
    }
}

/// Asks the user's systemd for a bigger share of a busy processor. Linux only
/// lets an administrator lower nice values, and they do not count between
/// applications that systemd keeps in groups of their own.
pub fn apply_process_priority(priority: ProcessPriority) -> Result<(), glib::Error> {
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)?;
    let call = |method: &str, arguments: glib::Variant| {
        bus.call_sync(
            Some(SYSTEMD_NAME),
            SYSTEMD_PATH,
            SYSTEMD_MANAGER,
            method,
            Some(&arguments),
            None,
            gio::DBusCallFlags::NONE,
            SYSTEMD_TIMEOUT_MS,
            gio::Cancellable::NONE,
        )
        .map(|_| ())
    };
    let pid = std::process::id();
    let scope = format!("app-com.thebox.native-{pid}.scope");
    let weight = ("CPUWeight", cpu_weight_for(priority).to_variant());

    // The group exists once a raised priority has been applied.
    let changed = call(
        "SetUnitProperties",
        (&scope, true, vec![weight.clone()]).to_variant(),
    );
    if changed.is_ok() || priority == ProcessPriority::Normal {
        return Ok(());
    }
    let properties = vec![
        ("Description", "The Box Native".to_variant()),
        ("PIDs", vec![pid].to_variant()),
        // Next to the other applications, so that the share is against them.
        ("Slice", "app.slice".to_variant()),
        weight,
    ];
    let auxiliary: Vec<(String, Vec<(String, glib::Variant)>)> = Vec::new();
    call(
        "StartTransientUnit",
        (&scope, "fail", properties, auxiliary).to_variant(),
    )
}

/// Opens a file or address with the user's application and reaps the helper.
pub fn open_external(target: &std::ffi::OsStr) -> std::io::Result<()> {
    let mut child = Command::new("xdg-open")
        .arg(target)
        .stdin(Stdio::null())
        .spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

const SCREENSAVER_NAME: &str = "org.freedesktop.ScreenSaver";
const SCREENSAVER_PATH: &str = "/org/freedesktop/ScreenSaver";

#[derive(Default)]
struct ScreenSaverHold {
    released: Cell<bool>,
    granted: RefCell<Option<(gio::DBusConnection, u32)>>,
}

/// Holds off the desktop's screensaver and lock. Those run in the session, on
/// Omarchy and hypridle as on GNOME and KDE, and do not look at logind.
struct ScreenSaverGuard {
    unwatch: Option<Box<dyn FnOnce()>>,
    hold: Rc<ScreenSaverHold>,
}

impl ScreenSaverGuard {
    fn new() -> Self {
        let hold = Rc::new(ScreenSaverHold::default());
        let on_appear = Rc::clone(&hold);
        let on_vanish = Rc::clone(&hold);
        // Watching the name asks again whenever the desktop shell restarts.
        let watcher = gio::bus_watch_name(
            gio::BusType::Session,
            SCREENSAVER_NAME,
            gio::BusNameWatcherFlags::AUTO_START,
            move |connection, _, _| inhibit_screensaver(&connection, &on_appear),
            move |_, _| {
                on_vanish.granted.take();
            },
        );
        Self {
            unwatch: Some(Box::new(move || gio::bus_unwatch_name(watcher))),
            hold,
        }
    }
}

impl Drop for ScreenSaverGuard {
    fn drop(&mut self) {
        self.hold.released.set(true);
        if let Some(unwatch) = self.unwatch.take() {
            unwatch();
        }
        if let Some((connection, cookie)) = self.hold.granted.take() {
            uninhibit_screensaver(&connection, cookie);
        }
    }
}

fn inhibit_screensaver(connection: &gio::DBusConnection, hold: &Rc<ScreenSaverHold>) {
    let hold = Rc::clone(hold);
    let bus = connection.clone();
    connection.call(
        Some(SCREENSAVER_NAME),
        SCREENSAVER_PATH,
        SCREENSAVER_NAME,
        "Inhibit",
        Some(&("The Box Native", "Xbox stream active").to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        -1,
        gio::Cancellable::NONE,
        move |reply| {
            let Some((cookie,)) = reply.ok().and_then(|reply| reply.get::<(u32,)>()) else {
                return;
            };
            // The game may have ended before the answer came.
            if hold.released.get() {
                uninhibit_screensaver(&bus, cookie);
            } else {
                hold.granted.replace(Some((bus, cookie)));
            }
        },
    );
}

fn uninhibit_screensaver(connection: &gio::DBusConnection, cookie: u32) {
    connection.call(
        Some(SCREENSAVER_NAME),
        SCREENSAVER_PATH,
        SCREENSAVER_NAME,
        "UnInhibit",
        Some(&(cookie,).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        -1,
        gio::Cancellable::NONE,
        |_| {},
    );
}

/// Keeps the computer awake: `systemd-inhibit` stops logind from suspending,
/// and the session's screensaver service stops the screensaver and the lock.
#[derive(Default)]
pub struct SleepInhibitor {
    child: Option<Child>,
    screensaver: Option<ScreenSaverGuard>,
}

impl SleepInhibitor {
    pub fn set(&mut self, enable: bool) {
        if enable {
            self.screensaver.get_or_insert_with(ScreenSaverGuard::new);
            if let Some(child) = &mut self.child {
                if matches!(child.try_wait(), Ok(None)) {
                    return;
                }
                self.child = None;
            }
            let mut command = Command::new("systemd-inhibit");
            command
                .args([
                    "--what=idle:sleep",
                    "--who=The Box Native",
                    "--why=Xbox stream active",
                    "--mode=block",
                    "sleep",
                    "infinity",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            // SAFETY: only async-signal-safe calls run between fork and exec.
            // The parent-death signal is tied to the spawning thread, so this
            // must stay on the long-lived GTK thread.
            unsafe {
                command.pre_exec(|| {
                    let signal = libc::SIGTERM as libc::c_ulong;
                    if libc::prctl(libc::PR_SET_PDEATHSIG, signal) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            if let Ok(child) = command.spawn() {
                self.child = Some(child);
            }
        } else {
            self.release();
        }
    }

    pub fn release(&mut self) {
        self.screensaver = None;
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

fn read_ppid(pid: u32) -> Option<u32> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rparen = stat.rfind(')')?;
    let rest = stat.get(rparen + 2..)?;
    let mut fields = rest.split_whitespace();
    let _state = fields.next()?;
    fields.next()?.parse::<u32>().ok()
}

fn collect_descendant_pids(root_pid: u32) -> Vec<u32> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    let Ok(entries) = fs::read_dir("/proc") else {
        return vec![];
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

    let mut result = Vec::new();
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

/// Reads only the current process's RSS in MiB from `/proc/self/status` without
/// scanning `/proc` for descendants.
pub fn measure_app_rss_mb() -> f64 {
    read_rss_mb(std::process::id()).unwrap_or(0.0)
}

/// Measures RSS memory for this native process and any child processes.
pub fn measure_self_memory() -> MemorySnapshot {
    let self_pid = std::process::id();
    let mut snapshot = MemorySnapshot::default();

    if let Some(rss) = read_rss_mb(self_pid) {
        snapshot.app_mb = rss;
        snapshot.process_count += 1;
    }

    for pid in collect_descendant_pids(self_pid) {
        if let Some(rss) = read_rss_mb(pid) {
            snapshot.webview_mb += rss;
            snapshot.process_count += 1;
        }
    }

    snapshot.total_mb = snapshot.app_mb + snapshot.webview_mb;
    snapshot
}

/// Gives freed heap pages back to the system, off the caller's thread.
pub fn trim_memory() {
    std::thread::spawn(|| {
        // SAFETY: `malloc_trim` takes no pointers and is thread safe in glibc.
        #[cfg(target_env = "gnu")]
        unsafe {
            libc::malloc_trim(0);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measure_self_memory_reports_positive_rss() {
        let snap = measure_self_memory();
        assert!(snap.process_count >= 1);
        assert!(snap.app_mb > 0.0);
        assert!((snap.total_mb - (snap.app_mb + snap.webview_mb)).abs() < f64::EPSILON);
    }

    #[test]
    fn measure_app_rss_mb_is_positive() {
        assert!(measure_app_rss_mb() > 0.0);
    }
}
