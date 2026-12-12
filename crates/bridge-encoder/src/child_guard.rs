//! Ends `ffmpeg` when Bridge dies without stopping it.
//!
//! `kill_on_drop` covers a normal exit. A crash or `taskkill /F` skips destructors, and an
//! orphaned `ffmpeg` would keep publishing on the operator's key. Platform code with `unsafe`,
//! as `docs/architecture.md` allows for this boundary.

use tokio::process::{Child, Command};

/// Prepares the command before spawn.
pub(crate) fn prepare(command: &mut Command) {
    prepare_std(command.as_std_mut());
}

/// [`prepare`] for a child that a thread runs without tokio. On Linux the child gets `SIGKILL` when Bridge dies.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
pub(crate) fn prepare_std(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt as _;

    // SAFETY: the closure runs in the forked child before `exec`. It calls only `prctl`, which is
    // async-signal-safe, and allocates nothing.
    unsafe {
        command.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// Prepares the command before spawn. On Windows the child gets no console window.
#[cfg(windows)]
pub(crate) fn prepare_std(command: &mut std::process::Command) {
    use std::os::windows::process::CommandExt as _;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

/// Prepares the command before spawn.
#[cfg(not(any(windows, target_os = "linux")))]
pub(crate) fn prepare_std(_command: &mut std::process::Command) {}

/// Ties a spawned child to Bridge. On Windows it joins a job that is killed when Bridge exits.
#[cfg(windows)]
pub(crate) fn attach(child: &Child) {
    if let Some(handle) = child.raw_handle() {
        assign(handle);
    }
}

/// [`attach`] for a child that a thread runs without tokio.
#[cfg(windows)]
pub(crate) fn attach_std(child: &std::process::Child) {
    use std::os::windows::io::AsRawHandle as _;

    assign(child.as_raw_handle());
}

#[cfg(windows)]
fn assign(process: std::os::windows::io::RawHandle) {
    if let Err(error) = windows::assign(process) {
        tracing::warn!(%error, "ffmpeg is not tied to Bridge; it may outlive a crash");
    }
}

/// Ties a spawned child to Bridge. Linux does it in [`prepare`].
#[cfg(not(windows))]
pub(crate) fn attach(_child: &Child) {}

/// [`attach`] for a child that a thread runs without tokio.
#[cfg(not(windows))]
pub(crate) fn attach_std(_child: &std::process::Child) {}

#[cfg(windows)]
#[allow(unsafe_code)]
mod windows {
    use std::ffi::c_void;
    use std::io;
    use std::sync::OnceLock;

    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
    };

    /// The job handle as an address, so it can live in a `static`. Never closed: the system
    /// closes it when Bridge exits, and that kills every process in the job.
    static JOB: OnceLock<Result<usize, String>> = OnceLock::new();

    fn job() -> io::Result<*mut c_void> {
        match JOB.get_or_init(create) {
            Ok(address) => Ok(*address as *mut c_void),
            Err(message) => Err(io::Error::other(message.clone())),
        }
    }

    fn create() -> Result<usize, String> {
        // SAFETY: null attributes and a null name create an anonymous job owned by this process.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return Err(io::Error::last_os_error().to_string());
        }
        // SAFETY: an all-zero JOBOBJECT_EXTENDED_LIMIT_INFORMATION is a valid "no limits" value.
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        #[expect(clippy::cast_possible_truncation, reason = "the struct is a few hundred bytes")]
        let size = std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32;
        // SAFETY: `job` is a live job handle, and `info` is the struct the class names, with its size.
        let ok = unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast::<c_void>(),
                size,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error().to_string());
        }
        Ok(job as usize)
    }

    pub(super) fn assign(process: *mut c_void) -> io::Result<()> {
        let job = job()?;
        // SAFETY: `job` stays open for the life of Bridge, and `process` is the handle of a child
        // the caller still owns.
        if unsafe { AssignProcessToJobObject(job, process) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}
