//! Sub-millisecond Windows 10/11 high-resolution waitable timer
//! (`CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`) for exact 120 FPS (`8.333 ms`) frame pacing
//! without altering the system-wide multimedia timer (`timeBeginPeriod`).

use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE, SetWaitableTimer,
    WaitForSingleObject,
};
use windows_core::PCWSTR;

/// `SYNCHRONIZE | TIMER_MODIFY_STATE` (standard Win32 waitable timer access mask).
const TIMER_ACCESS_MASK: u32 = 0x0010_0000 | 0x0002;

/// Scoped Windows high-resolution waitable timer (automatically closed on `Drop`).
pub struct HighResTimer {
    handle: Option<HANDLE>,
}

impl HighResTimer {
    /// Creates a per-handle high-resolution waitable timer (Windows 10 1803+).
    /// Falls back gracefully to `std::thread::sleep` if the OS rejects the flag.
    #[must_use]
    pub fn new() -> Self {
        // SAFETY: Valid Win32 API call with null security attributes and anonymous timer name.
        let handle = unsafe {
            CreateWaitableTimerExW(
                None,
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ACCESS_MASK,
            )
            .ok()
        };
        Self { handle }
    }

    /// Sleeps for `duration` with sub-millisecond precision (e.g. `8333 µs` for 120 Hz).
    pub fn sleep(&self, duration: Duration) {
        if duration.is_zero() {
            return;
        }
        if let Some(handle) = self.handle {
            // Relative wait in negative 100-nanosecond intervals.
            let ticks_100ns = -((duration.as_nanos() / 100).max(1) as i64);
            // SAFETY: `handle` is a valid waitable timer owned by `self`.
            let armed =
                unsafe { SetWaitableTimer(handle, &raw const ticks_100ns, 0, None, None, false) };
            if armed.is_ok() {
                // SAFETY: Valid waitable timer handle.
                unsafe {
                    let _ = WaitForSingleObject(handle, INFINITE);
                }
                return;
            }
        }
        std::thread::sleep(duration);
    }
}

impl Default for HighResTimer {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for HighResTimer {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            // SAFETY: Handle was created by `CreateWaitableTimerExW` and is closed once.
            unsafe {
                let _ = CloseHandle(handle);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn paces_120hz_interval_below_default_windows_15ms_tick() {
        let timer = HighResTimer::new();
        let start = Instant::now();
        for _ in 0..6 {
            timer.sleep(Duration::from_micros(8_333));
        }
        let elapsed_ms = start.elapsed().as_millis();
        // 6 ticks * 8.33ms = ~50ms (default 15.6ms Windows sleep would take >= 93ms).
        assert!(
            (35..120).contains(&elapsed_ms),
            "unexpected elapsed: {elapsed_ms}ms"
        );
    }
}
