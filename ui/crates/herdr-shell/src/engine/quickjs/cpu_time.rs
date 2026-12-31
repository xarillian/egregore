//! The CPU time of the current thread.

use std::time::Duration;

/// Returns how long the current thread has run, without the time in which it waited or the system ran other work.
///
/// The result only has a meaning next to an earlier one from the same thread. Windows updates it about every 16 ms.
#[cfg(unix)]
pub(super) fn thread_cpu_time() -> anyhow::Result<Duration> {
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `time` is a valid, writable `timespec` for the whole call.
    if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(Duration::new(u64::try_from(time.tv_sec)?, u32::try_from(time.tv_nsec)?))
}

/// Returns how long the current thread has run, without the time in which it waited or the system ran other work.
///
/// The result only has a meaning next to an earlier one from the same thread. Windows updates it about every 16 ms.
#[cfg(windows)]
pub(super) fn thread_cpu_time() -> anyhow::Result<Duration> {
    use windows::Win32::{
        Foundation::FILETIME,
        System::Threading::{GetCurrentThread, GetThreadTimes},
    };

    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: the four arguments are valid, writable `FILETIME`s for the whole call, and the pseudo handle of the
    // current thread needs no closing.
    unsafe { GetThreadTimes(GetCurrentThread(), &mut created, &mut exited, &mut kernel, &mut user) }?;
    Ok(duration(kernel) + duration(user))
}

/// Converts a count of 100 ns units.
#[cfg(windows)]
fn duration(time: windows::Win32::Foundation::FILETIME) -> Duration {
    let units = (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    Duration::from_nanos(units.saturating_mul(100))
}
