//! `moonbase-bridge-browser --check`: whether the engine can run here, in its sandbox.
//!
//! That the program starts at all says that every system library of the engine is there. The rest
//! is the sandbox. Chromium builds it from user namespaces, and some systems do not let a program
//! make them: Ubuntu since 23.10, through `AppArmor`. The engine never runs without its sandbox.

use std::fs;

use rustix::thread::UnshareFlags;

/// The exit code for "no sandbox".
const NO_SANDBOX: i32 = 3;

pub(crate) fn main() -> i32 {
    match namespaces_work() {
        Ok(()) => 0,
        Err(_) => NO_SANDBOX,
    }
}

/// Does what the engine does for its sandbox, on this process, which ends right after.
fn namespaces_work() -> std::io::Result<()> {
    let user = rustix::process::getuid().as_raw();
    let group = rustix::process::getgid().as_raw();
    // SAFETY: this process has one thread and holds no memory or files that others share.
    unsafe { rustix::thread::unshare_unsafe(UnshareFlags::NEWUSER) }?;
    fs::write("/proc/self/setgroups", "deny")?;
    fs::write("/proc/self/uid_map", format!("{user} {user} 1"))?;
    fs::write("/proc/self/gid_map", format!("{group} {group} 1"))?;
    // Ubuntu lets the first step pass and takes the rights of the new namespace away.
    // SAFETY: as above.
    unsafe { rustix::thread::unshare_unsafe(UnshareFlags::NEWPID | UnshareFlags::NEWNET) }?;
    Ok(())
}
