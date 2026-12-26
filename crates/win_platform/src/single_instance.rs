//! Windows single-instance guard via Named Mutex + Named Pipe IPC.
//!
//! When Velo is already running and the user clicks the shortcut again or opens a URL
//! from another app, the secondary launch forwards the command over the local named pipe
//! and exits immediately (zero extra iced/WebView2 process startup!).

use std::sync::Arc;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GENERIC_WRITE, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_INBOUND,
    ReadFile, WriteFile,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
    PIPE_WAIT, WaitNamedPipeW,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows_core::{HSTRING, PCWSTR};

/// Command forwarded from a secondary Velo launch to the running primary instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SingleInstanceCommand {
    Focus,
    OpenUrl(String),
}

/// Owns the named single-instance mutex for the lifetime of the primary process.
pub struct SingleInstanceGuard {
    mutex: HANDLE,
    pipe_name: String,
}

// SAFETY: `mutex` is a kernel object handle closed once on `Drop` during process shutdown.
unsafe impl Send for SingleInstanceGuard {}
unsafe impl Sync for SingleInstanceGuard {}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.mutex.is_invalid() {
            // SAFETY: Handle owned exclusively by `SingleInstanceGuard`.
            unsafe {
                let _ = CloseHandle(self.mutex);
            }
        }
    }
}

/// Outcome of attempting to acquire the Velo single-instance lock.
pub enum SingleInstanceOutcome {
    /// We are the primary running instance; keep `guard` alive until process exit.
    Primary(SingleInstanceGuard),
    /// Another instance is already running and we forwarded our focus/URL payload to it.
    ForwardedToExisting,
}

/// Acquires the Windows Named Mutex scoped by `channel_suffix` (e.g. `"Release"` or `"Dev"`).
/// If another instance already holds it, forwards `url_to_open` (or `FOCUS`) over the named pipe.
#[must_use]
pub fn acquire_or_forward(
    channel_suffix: &str,
    url_to_open: Option<&str>,
) -> SingleInstanceOutcome {
    let mutex_name = format!("Local\\VeloBrowserSingleInstance-{channel_suffix}");
    let pipe_name = format!(r"\\.\pipe\VeloBrowserSingleInstance-{channel_suffix}");
    let mutex_w = HSTRING::from(&mutex_name);

    // SAFETY: Valid null-terminated mutex name.
    let handle = unsafe { CreateMutexW(None, false, PCWSTR(mutex_w.as_ptr())) };
    let Ok(mutex) = handle else {
        // Fallback: if mutex creation fails for any reason, still allow app startup.
        return SingleInstanceOutcome::Primary(SingleInstanceGuard {
            mutex: HANDLE::default(),
            pipe_name,
        });
    };

    // SAFETY: `GetLastError` immediately follows `CreateMutexW`.
    let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if already_exists {
        let _ = send_command_to_pipe(&pipe_name, url_to_open);
        // SAFETY: We did not create the mutex; release our duplicate handle before exiting.
        unsafe {
            let _ = CloseHandle(mutex);
        }
        return SingleInstanceOutcome::ForwardedToExisting;
    }

    SingleInstanceOutcome::Primary(SingleInstanceGuard { mutex, pipe_name })
}

impl SingleInstanceGuard {
    /// Spawns a lightweight background listener thread on the Windows Named Pipe
    /// that invokes `on_command` whenever another Velo launch forwards focus or a URL.
    pub fn start_listener<F>(&self, on_command: F)
    where
        F: Fn(SingleInstanceCommand) + Send + Sync + 'static,
    {
        let pipe_name = self.pipe_name.clone();
        let cb = Arc::new(on_command);

        let _ = std::thread::Builder::new()
            .name(String::from("velo-single-instance"))
            .spawn(move || {
                let pipe_w = HSTRING::from(&pipe_name);
                loop {
                    // SAFETY: Creating a local inbound byte-stream named pipe with finite buffers.
                    let pipe = unsafe {
                        CreateNamedPipeW(
                            PCWSTR(pipe_w.as_ptr()),
                            PIPE_ACCESS_INBOUND,
                            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                            4,
                            4096,
                            4096,
                            0,
                            None,
                        )
                    };
                    if pipe == INVALID_HANDLE_VALUE || pipe.is_invalid() {
                        std::thread::sleep(std::time::Duration::from_millis(500));
                        continue;
                    }

                    // SAFETY: Blocks until a secondary launch connects (0% CPU while idle).
                    let connected = unsafe { ConnectNamedPipe(pipe, None) };
                    if connected.is_ok() || unsafe { GetLastError() }.0 == 535
                    // ERROR_PIPE_CONNECTED
                    {
                        let mut buf = [0_u8; 4096];
                        let mut read = 0_u32;
                        let ok =
                            unsafe { ReadFile(pipe, Some(&mut buf), Some(&raw mut read), None) };
                        if ok.is_ok() && read > 0 {
                            let text = String::from_utf8_lossy(&buf[..read as usize]);
                            let trimmed = text.trim();
                            if let Some(url) = trimmed.strip_prefix("OPEN:")
                                && !url.is_empty()
                            {
                                cb(SingleInstanceCommand::OpenUrl(url.to_owned()));
                            } else {
                                cb(SingleInstanceCommand::Focus);
                            }
                        }
                    }

                    // SAFETY: Disconnect and close this server pipe instance cleanly.
                    unsafe {
                        let _ = DisconnectNamedPipe(pipe);
                        let _ = CloseHandle(pipe);
                    }
                }
            });
    }
}

fn send_command_to_pipe(pipe_name: &str, url_to_open: Option<&str>) -> bool {
    let pipe_w = HSTRING::from(pipe_name);
    let payload = match url_to_open {
        Some(url) if !url.trim().is_empty() => format!("OPEN:{}", url.trim()),
        _ => String::from("FOCUS"),
    };

    // Wait briefly in case the primary instance is still spinning up its listener.
    // SAFETY: Valid HSTRING pointer.
    unsafe {
        let _ = WaitNamedPipeW(PCWSTR(pipe_w.as_ptr()), 1500);
    }

    // SAFETY: Open existing local named pipe for write-only single-message delivery.
    let Ok(handle) = (unsafe {
        CreateFileW(
            PCWSTR(pipe_w.as_ptr()),
            GENERIC_WRITE.0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }) else {
        return false;
    };

    if handle == INVALID_HANDLE_VALUE || handle.is_invalid() {
        return false;
    }

    let bytes = payload.as_bytes();
    let mut written = 0_u32;
    // SAFETY: `handle` is valid and `bytes` stays alive for `WriteFile`.
    let ok = unsafe { WriteFile(handle, Some(bytes), Some(&raw mut written), None).is_ok() };
    let _ = written;
    // SAFETY: Close client pipe handle cleanly.
    unsafe {
        let _ = CloseHandle(handle);
    }
    ok
}
