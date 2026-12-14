//! A global allocator for tests that counts what a thread allocates while it is forbidden to.
//! `assert_no_alloc` proves a call does not allocate, in debug builds.

#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    static FORBIDDEN: Cell<bool> = const { Cell::new(false) };
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

/// `System`, counting the calls of a thread that called [`assert_no_alloc`].
#[derive(Debug)]
pub(crate) struct CountingAllocator;

fn note() {
    if FORBIDDEN.with(Cell::get) {
        ALLOCATIONS.with(|count| count.set(count.get() + 1));
    }
}

// SAFETY: every call goes to `System` with the same arguments. The bookkeeping touches only
// const-initialised thread-locals, which do not allocate.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note();
        // SAFETY: the caller's contract is passed on unchanged.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note();
        // SAFETY: the caller's contract is passed on unchanged.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note();
        // SAFETY: the caller's contract is passed on unchanged.
        unsafe { System.realloc(pointer, layout, new_size) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        note();
        // SAFETY: the caller's contract is passed on unchanged.
        unsafe { System.dealloc(pointer, layout) }
    }
}

/// Clears the flag when the closure ends, also by panic.
struct Forbid;

impl Forbid {
    fn start() -> Self {
        ALLOCATIONS.with(|count| count.set(0));
        FORBIDDEN.with(|flag| flag.set(true));
        Self
    }
}

impl Drop for Forbid {
    fn drop(&mut self) {
        FORBIDDEN.with(|flag| flag.set(false));
    }
}

/// Runs `f` and panics if this thread allocated or freed memory inside it.
pub(crate) fn assert_no_alloc<T>(f: impl FnOnce() -> T) -> T {
    let guard = Forbid::start();
    let result = f();
    drop(guard);
    let count = ALLOCATIONS.with(Cell::get);
    assert!(count == 0, "{count} allocations or frees where none are allowed");
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_sees_an_allocation_and_lets_plain_code_pass() {
        assert_eq!(assert_no_alloc(|| 2 + 2), 4);
        let caught = std::panic::catch_unwind(|| {
            assert_no_alloc(|| std::hint::black_box(Vec::<u8>::with_capacity(64)));
        });
        assert!(caught.is_err());
        // The flag is off again.
        drop(Vec::<u8>::with_capacity(8));
    }
}
