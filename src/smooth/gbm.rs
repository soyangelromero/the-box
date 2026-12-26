//! The few calls needed from Mesa's buffer manager.

use std::ffi::c_int;
use std::ffi::c_void;
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

#[link(name = "gbm")]
extern "C" {
    fn gbm_create_device(fd: c_int) -> *mut c_void;
    fn gbm_device_destroy(device: *mut c_void);
    fn gbm_bo_create_with_modifiers2(
        device: *mut c_void,
        width: u32,
        height: u32,
        format: u32,
        modifiers: *const u64,
        count: u32,
        flags: u32,
    ) -> *mut c_void;
    fn gbm_bo_get_fd(buffer: *mut c_void) -> c_int;
    fn gbm_bo_get_stride(buffer: *mut c_void) -> u32;
    fn gbm_bo_get_modifier(buffer: *mut c_void) -> u64;
    fn gbm_bo_destroy(buffer: *mut c_void);
}

const USE_RENDERING: u32 = 1 << 2;
pub const R8: u32 = u32::from_le_bytes(*b"R8  ");
pub const GR88: u32 = u32::from_le_bytes(*b"GR88");

pub struct Device {
    raw: *mut c_void,
    _file: File,
}

/// Memory of the graphics card that other programs can also read.
pub struct Memory {
    pub fd: OwnedFd,
    pub stride: u32,
    pub modifier: u64,
}

/// Asks Intel cards to work at full speed for the drawings of a context, which
/// are short and always in a hurry. To be called right after creating it: the
/// card accepts this only until its first use, so no other context changes.
/// Cards of other makers simply refuse.
pub fn hurry_new_context() -> bool {
    #[repr(C)]
    struct Parameter {
        context: u32,
        size: u32,
        name: u64,
        value: u64,
    }
    const LOW_LATENCY: u64 = 0xe;
    // `DRM_IOWR(0x40 + 0x35, struct drm_i915_gem_context_param)`
    const SET_PARAMETER: libc::c_ulong = 0xc018_6475;

    // Mesa shares one connection with the card among everything in the
    // program, so the new context can be in any of the open ones.
    let Ok(open) = std::fs::read_dir("/proc/self/fd") else {
        return false;
    };
    let cards = open.flatten().filter_map(|entry| {
        let target = std::fs::read_link(entry.path()).ok()?;
        let fd = entry.file_name().to_str()?.parse::<RawFd>().ok()?;
        target.starts_with("/dev/dri").then_some(fd)
    });
    let mut done = false;
    for fd in cards {
        for context in 1..=32 {
            let mut parameter = Parameter {
                context,
                size: 0,
                name: LOW_LATENCY,
                value: 1,
            };
            // SAFETY: the structure is the one the call reads and writes.
            done |= unsafe { libc::ioctl(fd, SET_PARAMETER, &mut parameter) } == 0;
        }
    }
    done
}

impl Device {
    pub fn open() -> Result<Self, String> {
        let mut nodes: Vec<_> = std::fs::read_dir("/dev/dri")
            .map_err(|err| err.to_string())?
            .filter_map(|entry| Some(entry.ok()?.path()))
            .filter(|path| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("renderD"))
            })
            .collect();
        nodes.sort();
        let node = nodes.first().ok_or("no graphics card")?;
        let file = File::options()
            .read(true)
            .write(true)
            .open(node)
            .map_err(|err| err.to_string())?;
        // SAFETY: the descriptor stays open for as long as the device lives.
        let raw = unsafe { gbm_create_device(file.as_raw_fd()) };
        if raw.is_null() {
            return Err("gbm refused the graphics card".to_string());
        }
        Ok(Self { raw, _file: file })
    }

    pub fn raw(&self) -> *mut c_void {
        self.raw
    }

    pub fn bytes(&self, width: u32, height: u32, modifier: u64) -> Result<Memory, String> {
        // SAFETY: the device is valid and the list holds the one modifier told.
        unsafe {
            let buffer = gbm_bo_create_with_modifiers2(
                self.raw,
                width,
                height,
                R8,
                &modifier,
                1,
                USE_RENDERING,
            );
            if buffer.is_null() {
                return Err(format!("no memory with layout {modifier:#x}"));
            }
            let fd = gbm_bo_get_fd(buffer);
            let memory = (fd >= 0).then(|| Memory {
                fd: OwnedFd::from_raw_fd(fd),
                stride: gbm_bo_get_stride(buffer),
                modifier: gbm_bo_get_modifier(buffer),
            });
            // The descriptor keeps the memory alive by itself.
            gbm_bo_destroy(buffer);
            memory.ok_or_else(|| "the memory cannot be shared".to_string())
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: created by `gbm_create_device` and destroyed only here.
        unsafe { gbm_device_destroy(self.raw) }
    }
}
