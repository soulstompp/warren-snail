//! The calling thread's stack, as PostgreSQL's `check_stack_depth` measures its own: its lowest
//! address, read from glibc once a thread, and how much of it lies below the current frame.

use std::cell::Cell;

thread_local! {
    /// The lowest address of the thread's stack, once read; zero where glibc gave none.
    static END: Cell<Option<usize>> = const { Cell::new(None) };
}

/// The lowest address of the calling thread's stack, as glibc reports it, or none.
fn read_end() -> Option<usize> {
    // SAFETY: the attribute is set by pthread_getattr_np before it is read, and destroyed once.
    unsafe {
        let mut attr: libc::pthread_attr_t = std::mem::zeroed();
        if libc::pthread_getattr_np(libc::pthread_self(), &mut attr) != 0 {
            return None;
        }
        let mut addr: *mut libc::c_void = std::ptr::null_mut();
        let mut size: libc::size_t = 0;
        let found = libc::pthread_attr_getstack(&attr, &mut addr, &mut size) == 0;
        libc::pthread_attr_destroy(&mut attr);
        found.then_some(addr as usize).filter(|&a| a != 0)
    }
}

/// The bytes of the calling thread's stack below the current frame; none where glibc gives no
/// bounds.
pub(crate) fn left() -> Option<usize> {
    let end = END.with(|e| match e.get() {
        Some(a) => a,
        None => {
            let a = read_end().unwrap_or(0);
            e.set(Some(a));
            a
        }
    });
    let here = 0u8;
    let at = std::ptr::addr_of!(here) as usize;
    (end != 0).then(|| at.saturating_sub(end))
}
