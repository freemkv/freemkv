//! Memory the allocator keeps after a job.

// Links the allocator where only this module names it, as in a test.
use mimalloc as _;

/// Give the memory of finished work back to the system. The allocator does that only while it
/// is used, so a program that turns idle would keep the buffers of its last job.
pub fn give_back() {
    unsafe extern "C" {
        fn mi_collect(force: bool);
    }
    // SAFETY: mimalloc's own function, callable at any time from any thread.
    unsafe { mi_collect(true) }
}
