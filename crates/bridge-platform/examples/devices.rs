//! Prints the devices of this machine as JSON, the way `devices.changed` carries them.
//!
//! `just devices-win` runs it on Windows. It polls like Bridge does, so plug a camera in while it
//! runs and watch the list change.

#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::time::Duration;

use bridge_platform::{DeviceWatcher, POLL_INTERVAL, system_backend};

fn main() -> std::io::Result<()> {
    let watcher = DeviceWatcher::spawn(system_backend(), POLL_INTERVAL)?;
    let mut devices = watcher.devices();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build()?;
    runtime.block_on(async {
        let mut printed = false;
        loop {
            if printed || devices.borrow().is_empty() {
                // Wait for the first list, then for every change. An empty machine prints "[]"
                // after the grace period.
                let waited =
                    tokio::time::timeout(Duration::from_secs(if printed { 3600 } else { 3 }), devices.changed()).await;
                if waited.is_err() && printed {
                    continue;
                }
            }
            printed = true;
            let list = devices.borrow_and_update().clone();
            println!("{}", serde_json::to_string_pretty(&list).unwrap_or_default());
            eprintln!("--- {} devices; waiting for changes, Ctrl+C to stop", list.len());
        }
    });
    Ok(())
}
