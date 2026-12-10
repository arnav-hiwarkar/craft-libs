//! The crate's one module with `unsafe` (the fork's D38 settlement of CL-UNSAFE): the OS calls
//! [`crate::thread_qos`] and [`crate::power`] need that no safe crate offers. Every function here
//! is safe to call, and every block says why its call is sound. Nothing here decides policy.
#![allow(unsafe_code)]

#[cfg(all(target_os = "macos", feature = "power"))]
pub(crate) use macos::time_remaining_estimate;
#[cfg(all(target_os = "macos", feature = "thread-qos"))]
pub(crate) use macos::{current_qos, set_qos_self};

#[cfg(target_os = "macos")]
mod macos {
    #[cfg(feature = "thread-qos")]
    use std::ffi::c_int;
    #[cfg(feature = "thread-qos")]
    use std::io;

    // `qos_class_t` is a C `unsigned int`. Declared here as `u32` (not libc's Rust enum) so a
    // class value the system adds later reads as a number, never as an invalid enum.
    #[cfg(feature = "thread-qos")]
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(class: u32, relative_priority: c_int) -> c_int;
        fn pthread_get_qos_class_np(thread: libc::pthread_t, class: *mut u32, relative_priority: *mut c_int) -> c_int;
    }

    #[cfg(feature = "power")]
    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOPSGetTimeRemainingEstimate() -> f64;
    }

    #[cfg(feature = "thread-qos")]
    /// The calling thread's QoS class (raw value) and relative priority.
    pub(crate) fn current_qos() -> io::Result<(u32, i32)> {
        let mut class = 0u32;
        let mut relative: c_int = 0;
        // SAFETY: `pthread_self` names the calling thread, which is alive for the call; both
        // out-pointers are valid, writable locals of the declared C types.
        let r = unsafe { pthread_get_qos_class_np(libc::pthread_self(), &mut class, &mut relative) };
        if r == 0 { Ok((class, relative)) } else { Err(io::Error::from_raw_os_error(r)) }
    }

    #[cfg(feature = "thread-qos")]
    /// Sets the calling thread's QoS class and relative priority.
    pub(crate) fn set_qos_self(class: u32, relative: i32) -> io::Result<()> {
        // SAFETY: two plain integers; the call changes only the calling thread's own scheduling
        // class, and an invalid value is refused with an error, not undefined behaviour.
        let r = unsafe { pthread_set_qos_class_self_np(class, relative) };
        if r == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(r)) }
    }

    #[cfg(feature = "power")]
    /// IOKit's estimate of the time left on battery, in seconds: `-2.0` when the Mac draws from an
    /// external (unlimited) power source, `-1.0` while on battery and still estimating.
    pub(crate) fn time_remaining_estimate() -> f64 {
        // SAFETY: takes no arguments and returns a plain `double`; documented as callable from
        // any thread.
        unsafe { IOPSGetTimeRemainingEstimate() }
    }
}
