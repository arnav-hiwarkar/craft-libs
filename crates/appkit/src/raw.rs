//! Safe entry points to the macOS QoS and power-source calls used by craft-platform.

use std::ffi::c_int;
use std::io;

// C uses an unsigned integer for qos_class_t. An unknown future value is safely readable.
unsafe extern "C" {
    fn pthread_set_qos_class_self_np(class: u32, relative_priority: c_int) -> c_int;
    fn pthread_get_qos_class_np(thread: libc::pthread_t, class: *mut u32, relative_priority: *mut c_int) -> c_int;
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPSGetTimeRemainingEstimate() -> f64;
}

/// The calling thread's QoS class and relative priority.
pub fn current_qos() -> io::Result<(u32, i32)> {
    let mut class = 0;
    let mut relative = 0;
    // SAFETY: pthread_self names the calling thread and both out-pointers are writable locals.
    let result = unsafe { pthread_get_qos_class_np(libc::pthread_self(), &mut class, &mut relative) };
    if result == 0 { Ok((class, relative)) } else { Err(io::Error::from_raw_os_error(result)) }
}

/// Set the calling thread's QoS class and relative priority. Darwin rejects invalid values.
pub fn set_qos_self(class: u32, relative: i32) -> io::Result<()> {
    // SAFETY: the call updates only the calling thread. It rejects invalid integers with an error.
    let result = unsafe { pthread_set_qos_class_self_np(class, relative) };
    if result == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(result)) }
}

/// IOKit's time remaining in seconds. The OS returns -2 on unlimited power and -1 while
/// estimating the remaining time on limited power.
pub fn time_remaining_estimate() -> f64 {
    // SAFETY: takes no arguments and returns a plain double.
    unsafe { IOPSGetTimeRemainingEstimate() }
}
