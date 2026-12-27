//! Ties a plugin program, and what it starts, to Bridge. A crash or `taskkill /F` skips
//! destructors, and an orphaned director would keep cameras and the processor busy. Platform code
//! with `unsafe`, as `docs/architecture.md` allows for this boundary.
//!
//! - Windows: each plugin has its own job object that is killed when its last handle closes: when
//!   the plugin is stopped, or when Bridge exits in any way. No console window is opened.
//! - Linux: the program gets `SIGKILL` when the director thread dies, and leads its own process
//!   group, which is killed when the plugin is stopped.

#[cfg(not(windows))]
use std::process::{Child, Command};

#[cfg(windows)]
pub(crate) use windows::ProcessTree;

/// The program and its children.
#[cfg(not(windows))]
#[derive(Debug, Default)]
pub(crate) struct ProcessTree;

#[cfg(not(windows))]
impl ProcessTree {
    /// Prepares the command before spawn.
    pub(crate) fn prepare(command: &mut Command) {
        prepare_unix(command);
    }

    /// Nothing to do: the group is made by `prepare`.
    pub(crate) fn attach(_child: &Child) -> Self {
        Self
    }

    /// Kills the process group of `child`. Call before `child` is waited for, so its id is not
    /// reused.
    #[expect(clippy::unused_self, reason = "the Windows twin holds the job")]
    pub(crate) fn kill(&self, child: &Child) {
        kill_group(child);
    }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn prepare_unix(command: &mut Command) {
    use std::os::unix::process::CommandExt as _;

    command.process_group(0);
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

#[cfg(all(not(windows), not(target_os = "linux")))]
fn prepare_unix(_command: &mut Command) {}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn kill_group(child: &Child) {
    let Ok(group) = libc::pid_t::try_from(child.id()) else {
        return;
    };
    // SAFETY: `kill` takes no pointers. The group was made for this child, whose id is not reused
    // before it is waited for.
    unsafe {
        libc::kill(-group, libc::SIGKILL);
    }
}

#[cfg(all(not(windows), not(target_os = "linux")))]
fn kill_group(_child: &Child) {}

#[cfg(windows)]
#[allow(unsafe_code)]
mod windows {
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
    use std::os::windows::process::CommandExt as _;
    use std::process::{Child, Command};

    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
        TerminateJobObject,
    };

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    /// The job of one plugin. Closing it kills every process in it.
    #[derive(Debug, Default)]
    pub(crate) struct ProcessTree(Option<OwnedHandle>);

    impl ProcessTree {
        pub(crate) fn prepare(command: &mut Command) {
            command.creation_flags(CREATE_NO_WINDOW);
        }

        /// Puts `child` into a new job. A failure only loses the tie, so it is logged.
        pub(crate) fn attach(child: &Child) -> Self {
            match job_for(child) {
                Ok(job) => Self(Some(job)),
                Err(error) => {
                    tracing::warn!(%error, "the director plugin is not tied to Bridge; it may outlive a crash");
                    Self(None)
                }
            }
        }

        pub(crate) fn kill(&self, _child: &Child) {
            if let Some(job) = &self.0 {
                // SAFETY: the handle is a live job handle owned by `self`.
                unsafe {
                    TerminateJobObject(job.as_raw_handle(), 1);
                }
            }
        }
    }

    fn job_for(child: &Child) -> io::Result<OwnedHandle> {
        // SAFETY: null attributes and a null name create an anonymous job owned by this process.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `job` was just created and nothing else owns it.
        let job = unsafe { OwnedHandle::from_raw_handle(job) };
        // SAFETY: an all-zero JOBOBJECT_EXTENDED_LIMIT_INFORMATION is a valid "no limits" value.
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        #[expect(clippy::cast_possible_truncation, reason = "the struct is a few hundred bytes")]
        let size = std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32;
        // SAFETY: `job` is a live job handle, and `info` is the struct the class names, with its size.
        let ok = unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const info).cast::<c_void>(),
                size,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: both handles are live: the job owned here, the process by `child`.
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }
}
