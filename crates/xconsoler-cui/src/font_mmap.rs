//! Zero-copy read-only `mmap` backing for large system font collections
//! (>= 512 KiB) with heap fallback for small or user-writable fonts.

#[cfg(not(all(unix, target_pointer_width = "64")))]
use std::fs;
#[cfg(all(unix, target_pointer_width = "64"))]
use std::fs::File;
use std::path::Path;

const MMAP_THRESHOLD_BYTES: u64 = 512 * 1024;

/// Read-only font byte backing: heap buffer for small/user-writable fonts,
/// demand-paged read-only `mmap` for large system `.ttc`/`.otc` collections.
pub(crate) enum FontBytes {
    Heap(Vec<u8>),
    #[cfg(all(unix, target_pointer_width = "64"))]
    Mmap(MappedFontBytes),
}

impl FontBytes {
    pub fn as_slice(&self) -> &[u8] {
        match self {
            FontBytes::Heap(v) => v.as_slice(),
            #[cfg(all(unix, target_pointer_width = "64"))]
            FontBytes::Mmap(m) => m.as_slice(),
        }
    }
}

#[cfg(all(unix, target_pointer_width = "64"))]
pub(crate) struct MappedFontBytes {
    ptr: *const u8,
    len: usize,
}

// SAFETY: The mapping is `PROT_READ | MAP_PRIVATE` (immutable) and owned until `Drop`.
#[cfg(all(unix, target_pointer_width = "64"))]
unsafe impl Send for MappedFontBytes {}
#[cfg(all(unix, target_pointer_width = "64"))]
unsafe impl Sync for MappedFontBytes {}

#[cfg(all(unix, target_pointer_width = "64"))]
impl MappedFontBytes {
    fn as_slice(&self) -> &[u8] {
        // SAFETY: `ptr` was returned by a successful `mmap` of `len` bytes and stays valid until `Drop`.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

#[cfg(all(unix, target_pointer_width = "64"))]
impl Drop for MappedFontBytes {
    fn drop(&mut self) {
        if self.len > 0 && !self.ptr.is_null() {
            // SAFETY: matches the exact `(ptr, len)` returned by `mmap`.
            unsafe {
                let _ = munmap(self.ptr as *mut std::ffi::c_void, self.len);
            }
        }
    }
}

#[cfg(all(unix, target_pointer_width = "64"))]
extern "C" {
    fn mmap(
        addr: *mut std::ffi::c_void,
        len: usize,
        prot: std::os::raw::c_int,
        flags: std::os::raw::c_int,
        fd: std::os::raw::c_int,
        offset: i64,
    ) -> *mut std::ffi::c_void;
    fn munmap(addr: *mut std::ffi::c_void, len: usize) -> std::os::raw::c_int;
}

/// Loads `path` into [`FontBytes`], using zero-copy read-only `mmap` on 64-bit
/// Unix for large non-user-writable system fonts (>= 512 KiB) so 20–50 MB CJK
/// `.ttc` collections never copy into heap RSS while user-writable fonts stay
/// SIGBUS-safe on heap.
pub(crate) fn load_font_bytes(path: &Path) -> Option<FontBytes> {
    #[cfg(all(unix, target_pointer_width = "64"))]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        use std::os::unix::io::AsRawFd;
        let mut file = File::open(path).ok()?;
        let meta = file.metadata().ok()?;
        let len_u64 = meta.len();
        let system_readonly = meta.uid() == 0 && (meta.permissions().mode() & 0o022) == 0;
        if len_u64 >= MMAP_THRESHOLD_BYTES && meta.is_file() && system_readonly {
            let len = usize::try_from(len_u64).ok()?;
            const PROT_READ: std::os::raw::c_int = 1;
            const MAP_PRIVATE: std::os::raw::c_int = 2;
            // SAFETY: valid open read-only fd on root-owned non-group/world-writable system font.
            let ptr = unsafe {
                mmap(
                    std::ptr::null_mut(),
                    len,
                    PROT_READ,
                    MAP_PRIVATE,
                    file.as_raw_fd(),
                    0,
                )
            };
            if !ptr.is_null() && ptr as isize != -1 {
                return Some(FontBytes::Mmap(MappedFontBytes {
                    ptr: ptr as *const u8,
                    len,
                }));
            }
        }
        use std::io::Read;
        let mut buf = Vec::with_capacity(usize::try_from(len_u64).unwrap_or(0));
        file.read_to_end(&mut buf).ok().map(|_| FontBytes::Heap(buf))
    }
    #[cfg(not(all(unix, target_pointer_width = "64")))]
    fs::read(path).ok().map(FontBytes::Heap)
}
