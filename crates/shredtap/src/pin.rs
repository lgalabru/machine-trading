//! Pinning a thread to one core, so the scheduler never moves it off a
//! warm cache or behind another thread on a busy host.

/// Pin the calling thread to `core`; whether it took. Linux only: elsewhere
/// it is left where the scheduler puts it.
#[cfg(target_os = "linux")]
pub fn current_thread(core: usize) -> bool {
    // A CPU set holds `CPU_SETSIZE` (1,024) cores: a larger index can't be
    // named, so it is refused rather than wrap.
    if core >= libc::CPU_SETSIZE as usize {
        return false;
    }
    // SAFETY: the set is plain data, zeroed then filled by the libc macros,
    // and passed by reference with its own size for the calling thread (0).
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_SET(core, &mut set);
        libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set) == 0
    }
}

#[cfg(not(target_os = "linux"))]
pub fn current_thread(_core: usize) -> bool {
    false
}
