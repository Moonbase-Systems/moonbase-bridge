//! Free space of the recording folder.

use std::io;
use std::path::Path;
use std::sync::Arc;

const GIB: u64 = 1 << 30;

/// How the recorder asks for free space. A test puts its own function here.
pub type FreeSpace = Arc<dyn Fn(&Path) -> io::Result<u64> + Send + Sync>;

/// Free space at which a recording is refused, flagged, and stopped, in bytes. A value is a
/// threshold: less than it is the case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskLimits {
    /// Less than this at the start: the recording is refused.
    pub start: u64,
    /// Less than this: Studio is told the disk is low.
    pub warn: u64,
    /// Less than this while recording: the recording is stopped, with its file complete.
    pub stop: u64,
}

impl Default for DiskLimits {
    fn default() -> Self {
        Self {
            start: 2 * GIB,
            warn: 5 * GIB,
            stop: GIB,
        }
    }
}

impl DiskLimits {
    /// Too little to start.
    pub fn refuses_start(&self, free: u64) -> bool {
        free < self.start
    }

    /// Little enough to warn about.
    pub fn is_low(&self, free: u64) -> bool {
        free < self.warn
    }

    /// Too little to go on.
    pub fn must_stop(&self, free: u64) -> bool {
        free < self.stop
    }
}

/// Bytes a normal user can still write on the volume of `dir`, which must exist. It may block on
/// a slow or unplugged drive: call it from a thread that can wait.
pub fn free_bytes(dir: &Path) -> io::Result<u64> {
    free_bytes_on(dir)
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn free_bytes_on(dir: &Path) -> io::Result<u64> {
    use std::os::unix::ffi::OsStrExt as _;

    let path = std::ffi::CString::new(dir.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "the path holds a NUL byte"))?;
    // SAFETY: an all-zero `statvfs` is a valid value, and it is only read after `statvfs` filled it.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `path` is a NUL-terminated string that outlives the call, and `stat` is a live struct of the type the call writes.
    if unsafe { libc::statvfs(path.as_ptr(), &raw mut stat) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // `f_bavail` is what a normal user may use (`f_bfree` includes the root's reserve).
    #[expect(clippy::useless_conversion, reason = "the field types differ between targets")]
    Ok(u64::from(stat.f_bavail).saturating_mul(u64::from(stat.f_frsize)))
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn free_bytes_on(dir: &Path) -> io::Result<u64> {
    use std::os::windows::ffi::OsStrExt as _;

    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut available = 0_u64;
    // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives the call, `available` is a
    // live `u64`, and the two optional out pointers are null.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &raw mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // The bytes available to the caller, which counts a disk quota.
    Ok(available)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn free_bytes_on(_dir: &Path) -> io::Result<u64> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "free space is not read on this system",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limits_are_thresholds() {
        let limits = DiskLimits::default();
        assert_eq!((limits.start, limits.warn, limits.stop), (2 * GIB, 5 * GIB, GIB));
        assert!(limits.refuses_start(2 * GIB - 1));
        assert!(!limits.refuses_start(2 * GIB));
        assert!(limits.is_low(5 * GIB - 1));
        assert!(!limits.is_low(5 * GIB));
        assert!(limits.must_stop(GIB - 1));
        assert!(!limits.must_stop(GIB));
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn free_space_of_an_existing_folder_is_read() {
        let dir = tempfile::tempdir().expect("dir");
        let free = free_bytes(dir.path()).expect("free space");
        assert!(free > 0, "{free}");
        assert!(free < 1 << 60, "{free}");
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn a_folder_that_is_not_there_is_an_error() {
        let dir = tempfile::tempdir().expect("dir");
        assert!(free_bytes(&dir.path().join("missing")).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_number_matches_df() {
        let dir = tempfile::tempdir().expect("dir");
        let out = std::process::Command::new("df")
            .args(["-B1", "--output=avail"])
            .arg(dir.path())
            .output()
            .expect("df");
        let text = String::from_utf8_lossy(&out.stdout);
        let want: u64 = text.lines().nth(1).expect("a line").trim().parse().expect("a number");
        let got = free_bytes(dir.path()).expect("free space");
        // Other programs write meanwhile: allow a megabyte.
        assert!(got.abs_diff(want) < 1 << 20, "{got} against df {want}");
    }
}
