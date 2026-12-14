//! glibc allocator tuning for long-running, mostly idle VEXEL processes.
//!
//! VEXEL processes allocate large, short-lived pixel buffers (popup canvases, dialogs,
//! decoded images). With glibc defaults:
//! - the dynamic mmap threshold grows up to 32 MiB after the first large `free`, so later
//!   multi-MiB canvases come from the main heap and stay resident after being freed;
//! - every thread may get its own malloc arena (8 × cores), which inflates RSS/PSS.
//!
//! [`tune_allocator`] fixes both at startup; [`trim`] hands freed heap pages back to the OS
//! after transient UI (start menu, polkit dialog, image switch) has been closed.

/// Caps malloc arenas and pins the mmap threshold so big pixel buffers are always
/// `mmap`ed (and therefore returned to the kernel immediately on `free`).
///
/// Call once at the very top of `main`, before any threads are spawned.
pub fn tune_allocator() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 2);
        libc::mallopt(libc::M_MMAP_THRESHOLD, 128 * 1024);
    }
}

/// Returns free heap memory at the top of every arena back to the OS (`malloc_trim(0)`).
///
/// Cheap enough to call whenever a large transient surface/dialog/image has been dropped.
pub fn trim() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::malloc_trim(0);
    }
}
