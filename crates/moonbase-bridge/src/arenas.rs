//! A limit on the heaps of glibc.
//!
//! glibc gives a new thread a heap ("arena") of its own, up to eight for each core. A camera has
//! one thread per session, and a session closes a few seconds after the last scene that uses it.
//! Every reopened camera so left the memory of its frames in another arena: Bridge grew by about
//! 8 MB with each opening, until some hundreds of MB were kept.

/// Enough for the threads that allocate at the same time. Four arenas cost no measurable
/// processor time against the default.
const ARENAS: libc::c_int = 4;

/// Sets the limit. glibc reads it once, when the first few arenas are used up, so this runs before
/// anything starts a thread.
#[allow(unsafe_code)]
pub(crate) fn limit() {
    // SAFETY: `mallopt` takes two integers and may be called at any time.
    let set = unsafe { libc::mallopt(libc::M_ARENA_MAX, ARENAS) };
    debug_assert_eq!(set, 1, "glibc takes the limit");
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Barrier};

    use super::*;

    /// The arenas of this process, from the report of glibc.
    #[allow(unsafe_code)]
    fn arenas() -> usize {
        let mut text: *mut libc::c_char = std::ptr::null_mut();
        let mut size = 0;
        // SAFETY: both pointers are valid until `fclose`, which finishes the text. It is copied
        // before it is freed.
        let report = unsafe {
            let file = libc::open_memstream(&raw mut text, &raw mut size);
            assert!(!file.is_null());
            assert_eq!(libc::malloc_info(0, file), 0);
            libc::fclose(file);
            let report = std::ffi::CStr::from_ptr(text).to_string_lossy().into_owned();
            libc::free(text.cast());
            report
        };
        report.matches("<heap nr=").count()
    }

    #[test]
    fn many_threads_share_a_few_arenas() {
        limit();
        let threads = 24;
        let barrier = Arc::new(Barrier::new(threads + 1));
        let running: Vec<_> = (0..threads)
            .map(|_| {
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    let block = std::hint::black_box(vec![1_u8; 4096]);
                    barrier.wait();
                    barrier.wait();
                    drop(block);
                })
            })
            .collect();
        barrier.wait();
        let arenas = arenas();
        barrier.wait();
        for thread in running {
            thread.join().unwrap();
        }
        assert!((1..=4).contains(&arenas), "{arenas} arenas");
    }
}
