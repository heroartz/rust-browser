//! Live Task Manager-consistent RAM telemetry via Windows Process API:
//! - `CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS)` PID/PPID tree walk scoped strictly
//!   to THIS browser instance (main `velo.exe` PID + its descendants + its WebView2
//!   browser host PID and all WebView2 Renderer/GPU/Network/Storage/Crashpad children).
//!   Never includes unrelated WebView2 processes owned by other apps.
//! - `GetProcessMemoryInfo` with `PROCESS_MEMORY_COUNTERS_EX::PrivateUsage` (private
//!   committed memory, avoiding double-counting shared DLL pages across multi-process
//!   WebView2 trees), falling back to `WorkingSetSize` only if `PrivateUsage == 0`.

use crate::{PlatformError, PlatformResult};
use std::collections::{HashMap, HashSet, VecDeque};
use std::mem::size_of;
use windows::Win32::Foundation::{CloseHandle, HANDLE, STILL_ACTIVE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::{
    EmptyWorkingSet, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    PROCESS_MEMORY_COUNTERS_EX2,
};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetExitCodeProcess, OpenProcess,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA, PROCESS_VM_READ,
};

/// System-wide RAM pressure level derived from Windows `GlobalMemoryStatusEx`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MemoryPressureLevel {
    #[default]
    Normal,
    Moderate,
    Critical,
}

/// Real-time OS physical memory snapshot from `GlobalMemoryStatusEx`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SystemMemoryStatus {
    pub total_phys_mb: u64,
    pub available_phys_mb: u64,
    pub memory_load_percent: u32,
    pub pressure: MemoryPressureLevel,
}

/// Classifies OS memory pressure cleanly:
/// - `Critical`: `< 300 MB` free OR `>= 90%` system memory load (2–4 GB RAM emergency guard)
/// - `Moderate`: `< 600 MB` free OR `>= 82%` system memory load
/// - `Normal`: healthy headroom
#[must_use]
pub const fn classify_memory_pressure(
    available_phys_mb: u64,
    memory_load_percent: u32,
) -> MemoryPressureLevel {
    if available_phys_mb < 300 || memory_load_percent >= 90 {
        MemoryPressureLevel::Critical
    } else if available_phys_mb < 600 || memory_load_percent >= 82 {
        MemoryPressureLevel::Moderate
    } else {
        MemoryPressureLevel::Normal
    }
}

/// Queries live system RAM availability and pressure via Win32 `GlobalMemoryStatusEx`.
#[must_use]
pub fn query_system_memory_status() -> SystemMemoryStatus {
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..MEMORYSTATUSEX::default()
    };
    // SAFETY: `dwLength` is initialized to `size_of::<MEMORYSTATUSEX>()` per Win32 spec.
    if unsafe { GlobalMemoryStatusEx(&raw mut status) }.is_err() {
        return SystemMemoryStatus::default();
    }
    let total_phys_mb = status.ullTotalPhys / (1024 * 1024);
    let available_phys_mb = status.ullAvailPhys / (1024 * 1024);
    let memory_load_percent = status.dwMemoryLoad;
    let pressure = classify_memory_pressure(available_phys_mb, memory_load_percent);
    SystemMemoryStatus {
        total_phys_mb,
        available_phys_mb,
        memory_load_percent,
        pressure,
    }
}

/// Snapshot of memory consumption in bytes across Velo and all its owned child processes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MemorySnapshot {
    /// Private memory usage of the main Rust browser chrome process (`velo.exe`).
    pub browser_working_set_bytes: u64,
    /// Combined private memory of all child & WebView2 processes owned by this instance.
    pub engine_working_set_bytes: u64,
    /// Number of live child/WebView2 processes included in `engine_working_set_bytes`.
    pub engine_process_count: usize,
    /// Current host OS physical RAM pressure (`Normal` / `Moderate` / `Critical`).
    pub system_status: SystemMemoryStatus,
}

impl MemorySnapshot {
    #[must_use]
    pub const fn total_bytes(self) -> u64 {
        self.browser_working_set_bytes
            .saturating_add(self.engine_working_set_bytes)
    }

    #[must_use]
    pub const fn total_megabytes(self) -> u64 {
        self.total_bytes() / (1024 * 1024)
    }

    #[must_use]
    pub const fn browser_megabytes(self) -> u64 {
        self.browser_working_set_bytes / (1024 * 1024)
    }

    #[must_use]
    pub const fn engine_megabytes(self) -> u64 {
        self.engine_working_set_bytes / (1024 * 1024)
    }

    /// Returns `true` if displayed megabytes, child process count, or OS pressure changed meaningfully.
    #[must_use]
    pub const fn differs_meaningfully(self, other: Self) -> bool {
        self.total_megabytes() != other.total_megabytes()
            || self.browser_megabytes() != other.browser_megabytes()
            || self.engine_process_count != other.engine_process_count
            || self.system_status.pressure as u8 != other.system_status.pressure as u8
    }
}

/// Queries the current browser process private memory in bytes via `GetProcessMemoryInfo`.
pub fn current_process_working_set_bytes() -> PlatformResult<u64> {
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle that does not require closing.
    let process = unsafe { GetCurrentProcess() };
    private_memory_for_handle(process)
}

/// Queries private memory in bytes of an arbitrary process by PID.
///
/// An exited process uses none. Windows keeps its record, with a few leftover kilobytes,
/// for as long as any program still holds a handle to it.
pub fn process_working_set_bytes(pid: u32) -> PlatformResult<u64> {
    // SAFETY: Opening a process handle with read-only query flags and closing it before returning.
    unsafe {
        let handle = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ,
            false,
            pid,
        )
        .or_else(|_| OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid))
        .map_err(|source| PlatformError::Win32 {
            operation: "OpenProcess",
            source,
        })?;

        let mut exit_code = 0;
        let exited = GetExitCodeProcess(handle, &raw mut exit_code).is_ok()
            && exit_code != STILL_ACTIVE.0.cast_unsigned();
        let result = if exited {
            Ok(0)
        } else {
            private_memory_for_handle(handle)
        };
        let _ = CloseHandle(handle);
        result
    }
}

/// Measures the true Task Manager-consistent private RAM of the main browser process
/// PLUS every child process and WebView2 descendant (Browser, Renderer, GPU, Network,
/// Storage, Utility, Crashpad) strictly belonging to THIS browser instance.
#[must_use]
pub fn measure_browser_memory_tree(webview2_browser_pid: Option<u32>) -> MemorySnapshot {
    let browser_bytes = current_process_working_set_bytes().unwrap_or(0);
    let self_pid = unsafe { GetCurrentProcessId() };

    let children_map = snapshot_process_children();
    let child_pids = collect_owned_child_pids(&children_map, self_pid, webview2_browser_pid);

    let mut engine_bytes = 0_u64;
    let mut count = 0_usize;

    for pid in child_pids {
        if let Ok(bytes) = process_working_set_bytes(pid)
            && bytes > 0
        {
            engine_bytes = engine_bytes.saturating_add(bytes);
            count += 1;
        }
    }

    let system_status = query_system_memory_status();

    MemorySnapshot {
        browser_working_set_bytes: browser_bytes,
        engine_working_set_bytes: engine_bytes,
        engine_process_count: count,
        system_status,
    }
}

/// Calls Win32 `EmptyWorkingSet` on the main browser chrome process AND every
/// owned child / WebView2 descendant process to return standby RAM pages to Windows.
#[must_use]
pub fn trim_working_set(webview2_browser_pid: Option<u32>) -> usize {
    let mut trimmed = 0_usize;

    // SAFETY: `GetCurrentProcess` returns a valid pseudo-handle.
    unsafe {
        if EmptyWorkingSet(GetCurrentProcess()).is_ok() {
            trimmed += 1;
        }
    }

    let self_pid = unsafe { GetCurrentProcessId() };
    let children_map = snapshot_process_children();
    let child_pids = collect_owned_child_pids(&children_map, self_pid, webview2_browser_pid);

    for pid in child_pids {
        // SAFETY: Request only `PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA`
        // required by `EmptyWorkingSet`, and close the handle immediately.
        unsafe {
            if let Ok(handle) = OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA,
                false,
                pid,
            ) {
                if EmptyWorkingSet(handle).is_ok() {
                    trimmed += 1;
                }
                let _ = CloseHandle(handle);
            }
        }
    }

    trimmed
}

fn snapshot_process_children() -> HashMap<u32, Vec<u32>> {
    let mut children_map: HashMap<u32, Vec<u32>> = HashMap::new();

    // SAFETY: Taking a read-only process snapshot and closing the handle before returning.
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return children_map;
        };

        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..PROCESSENTRY32W::default()
        };

        if Process32FirstW(snapshot, &raw mut entry).is_ok() {
            loop {
                children_map
                    .entry(entry.th32ParentProcessID)
                    .or_default()
                    .push(entry.th32ProcessID);
                if Process32NextW(snapshot, &raw mut entry).is_err() {
                    break;
                }
            }
        }

        let _ = CloseHandle(snapshot);
    }

    children_map
}

/// Pure graph traversal collecting every unique descendant PID of `self_pid` PLUS
/// `webview2_browser_pid` and all its descendants, excluding `self_pid` itself.
fn collect_owned_child_pids(
    children_map: &HashMap<u32, Vec<u32>>,
    self_pid: u32,
    webview2_browser_pid: Option<u32>,
) -> Vec<u32> {
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    let mut result = Vec::new();

    visited.insert(self_pid);

    // 1. Direct children of `velo.exe` itself
    if let Some(direct) = children_map.get(&self_pid) {
        for &child in direct {
            if visited.insert(child) {
                queue.push_back(child);
            }
        }
    }

    // 2. The WebView2 Browser host PID for THIS Velo instance (may be COM-spawned
    // with a different PPID than `self_pid`) and all its Renderer/GPU/Utility children.
    if let Some(root_wv_pid) = webview2_browser_pid
        && root_wv_pid != 0
        && visited.insert(root_wv_pid)
    {
        queue.push_back(root_wv_pid);
    }

    while let Some(pid) = queue.pop_front() {
        result.push(pid);
        if let Some(kids) = children_map.get(&pid) {
            for &child in kids {
                if visited.insert(child) {
                    queue.push_back(child);
                }
            }
        }
    }

    result
}

fn private_memory_for_handle(handle: HANDLE) -> PlatformResult<u64> {
    // Prefer `PROCESS_MEMORY_COUNTERS_EX2::PrivateWorkingSetSize` (matches Windows Task Manager's
    // "Memory (active private working set)" byte-for-byte without double-counting shared DLLs).
    let mut counters2 = PROCESS_MEMORY_COUNTERS_EX2::default();
    let cb2 = size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
    counters2.cb = cb2;
    // SAFETY: `PROCESS_MEMORY_COUNTERS_EX2` is ABI-compatible with `PROCESS_MEMORY_COUNTERS`
    // when `cb == size_of::<PROCESS_MEMORY_COUNTERS_EX2>()` on Windows 10/11.
    if unsafe {
        GetProcessMemoryInfo(
            handle,
            (&raw mut counters2).cast::<PROCESS_MEMORY_COUNTERS>(),
            cb2,
        )
    }
    .is_ok()
    {
        if counters2.PrivateWorkingSetSize > 0 {
            return Ok(counters2.PrivateWorkingSetSize as u64);
        }
        if counters2.PrivateUsage > 0 {
            return Ok(counters2.PrivateUsage as u64);
        }
        return Ok(counters2.WorkingSetSize as u64);
    }

    let mut counters = PROCESS_MEMORY_COUNTERS_EX::default();
    let cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    counters.cb = cb;

    // SAFETY: `PROCESS_MEMORY_COUNTERS_EX` fallback for older Windows builds.
    unsafe {
        GetProcessMemoryInfo(
            handle,
            (&raw mut counters).cast::<PROCESS_MEMORY_COUNTERS>(),
            cb,
        )
        .map_err(|source| PlatformError::Win32 {
            operation: "GetProcessMemoryInfo",
            source,
        })?;
    }

    let bytes = if counters.PrivateUsage > 0 {
        counters.PrivateUsage as u64
    } else {
        counters.WorkingSetSize as u64
    };
    Ok(bytes)
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn queries_non_zero_private_memory_for_current_process() {
        let bytes = current_process_working_set_bytes()
            .expect("GetProcessMemoryInfo should succeed for current process");
        assert!(bytes > 0, "private memory must be non-zero");
    }

    #[test]
    fn measures_memory_tree_without_engine() {
        let snap = measure_browser_memory_tree(None);
        assert!(snap.browser_working_set_bytes > 0);
        assert_eq!(snap.engine_working_set_bytes, 0);
        assert_eq!(snap.engine_process_count, 0);

        // A child counts while it runs. After it exits it no longer does, even though
        // `child` still holds its handle and Windows keeps a few kilobytes of records.
        let mut child = std::process::Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("ping starts");
        let pid = child.id();
        assert!(measure_browser_memory_tree(Some(pid)).engine_process_count >= 1);
        child.kill().expect("ping stops");
        child.wait().expect("ping exits");
        assert!(private_memory_of_exited(pid) > 0);
        assert_eq!(process_working_set_bytes(pid).expect("record is kept"), 0);
        let snap = measure_browser_memory_tree(Some(pid));
        assert_eq!(snap.engine_working_set_bytes, 0);
        assert_eq!(snap.engine_process_count, 0);
    }

    /// What Windows itself reports for the process, exited or not.
    fn private_memory_of_exited(pid: u32) -> u64 {
        // SAFETY: opens a read-only query handle and closes it before returning.
        unsafe {
            let handle =
                OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).expect("record is kept");
            let bytes = private_memory_for_handle(handle).expect("record is readable");
            let _ = CloseHandle(handle);
            bytes
        }
    }

    #[test]
    fn process_tree_includes_owned_webview2_and_excludes_unrelated_apps() {
        let mut map: HashMap<u32, Vec<u32>> = HashMap::new();
        // Velo (100) spawned helper (101); WebView2 host (200) spawned GPU (201), Renderer (202), Network (203)
        map.insert(100, vec![101]);
        map.insert(200, vec![201, 202, 203]);
        map.insert(202, vec![204]); // nested child
        // Unrelated app (900) with its own WebView2 (901, 902) — must NEVER be included!
        map.insert(900, vec![901, 902]);

        let owned = collect_owned_child_pids(&map, 100, Some(200));
        let set: HashSet<u32> = owned.into_iter().collect();
        assert_eq!(set, HashSet::from([101, 200, 201, 202, 203, 204]));
        assert!(!set.contains(&900));
        assert!(!set.contains(&901));
        assert!(!set.contains(&902));
    }

    #[test]
    fn classifies_system_memory_pressure_thresholds() {
        assert_eq!(
            classify_memory_pressure(2048, 55),
            MemoryPressureLevel::Normal
        );
        assert_eq!(
            classify_memory_pressure(550, 75),
            MemoryPressureLevel::Moderate
        );
        assert_eq!(
            classify_memory_pressure(1024, 84),
            MemoryPressureLevel::Moderate
        );
        assert_eq!(
            classify_memory_pressure(280, 85),
            MemoryPressureLevel::Critical
        );
        assert_eq!(
            classify_memory_pressure(800, 92),
            MemoryPressureLevel::Critical
        );
    }
}
