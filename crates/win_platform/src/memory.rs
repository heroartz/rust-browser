//! Live physical RAM (Working Set) telemetry via Windows Process API
//! (`GetProcessMemoryInfo` + ToolHelp32 process-tree walk for WebView2).

use crate::{PlatformError, PlatformResult};
use std::collections::{HashMap, HashSet, VecDeque};
use std::mem::size_of;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::{
    EmptyWorkingSet, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SET_QUOTA, PROCESS_VM_READ,
};

/// Snapshot of physical memory consumption in bytes across Velo and its WebView2 tree.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MemorySnapshot {
    /// Working set of the main Rust browser chrome process.
    pub browser_working_set_bytes: u64,
    /// Combined working set of the WebView2 browser process and all its renderer/GPU/utility children.
    pub engine_working_set_bytes: u64,
    /// Number of live WebView2 processes included in `engine_working_set_bytes`.
    pub engine_process_count: usize,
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
}

/// Queries the current browser process Working Set in bytes via `GetProcessMemoryInfo`.
pub fn current_process_working_set_bytes() -> PlatformResult<u64> {
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle that does not require closing.
    let process = unsafe { GetCurrentProcess() };
    working_set_for_handle(process)
}

/// Queries the Working Set in bytes of an arbitrary process by PID.
pub fn process_working_set_bytes(pid: u32) -> PlatformResult<u64> {
    // SAFETY: Opening a process handle with read-only query flags and closing it before returning.
    unsafe {
        let handle = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ,
            false,
            pid,
        )
        .map_err(|source| PlatformError::Win32 {
            operation: "OpenProcess",
            source,
        })?;

        let result = working_set_for_handle(handle);
        let _ = CloseHandle(handle);
        result
    }
}

/// Measures the true Working Set of the browser chrome process PLUS the entire
/// Microsoft Edge WebView2 process tree (browser + renderer + GPU + network children).
#[must_use]
pub fn measure_browser_memory_tree(webview2_browser_pid: Option<u32>) -> MemorySnapshot {
    let browser_bytes = current_process_working_set_bytes().unwrap_or(0);
    let self_pid = unsafe { GetCurrentProcessId() };

    let Some(root_wv_pid) = webview2_browser_pid else {
        return MemorySnapshot {
            browser_working_set_bytes: browser_bytes,
            engine_working_set_bytes: 0,
            engine_process_count: 0,
        };
    };

    let tree_pids = collect_descendant_pids(root_wv_pid, self_pid);
    let mut engine_bytes = 0_u64;
    let mut count = 0_usize;

    for pid in tree_pids {
        if let Ok(ws) = process_working_set_bytes(pid) {
            engine_bytes = engine_bytes.saturating_add(ws);
            count += 1;
        }
    }

    MemorySnapshot {
        browser_working_set_bytes: browser_bytes,
        engine_working_set_bytes: engine_bytes,
        engine_process_count: count,
    }
}

/// Calls Win32 `EmptyWorkingSet` on the main browser chrome process AND every
/// WebView2 descendant process to immediately return unused standby RAM pages
/// to the Windows Memory Manager. Returns the number of processes trimmed.
#[must_use]
pub fn trim_working_set(webview2_browser_pid: Option<u32>) -> usize {
    let mut trimmed = 0_usize;

    // SAFETY: `GetCurrentProcess` returns a valid pseudo-handle.
    unsafe {
        if EmptyWorkingSet(GetCurrentProcess()).is_ok() {
            trimmed += 1;
        }
    }

    if let Some(root_wv_pid) = webview2_browser_pid {
        let self_pid = unsafe { GetCurrentProcessId() };
        for pid in collect_descendant_pids(root_wv_pid, self_pid) {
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
    }

    trimmed
}

fn collect_descendant_pids(root_pid: u32, exclude_pid: u32) -> Vec<u32> {
    let mut children_map: HashMap<u32, Vec<u32>> = HashMap::new();

    // SAFETY: Taking a read-only process snapshot and closing the handle before returning.
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return vec![root_pid];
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

    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    let mut result = Vec::new();

    if root_pid != exclude_pid {
        visited.insert(root_pid);
        queue.push_back(root_pid);
    }

    while let Some(pid) = queue.pop_front() {
        result.push(pid);
        if let Some(kids) = children_map.get(&pid) {
            for &child in kids {
                if child != exclude_pid && visited.insert(child) {
                    queue.push_back(child);
                }
            }
        }
    }

    result
}

fn working_set_for_handle(handle: HANDLE) -> PlatformResult<u64> {
    let mut counters = PROCESS_MEMORY_COUNTERS::default();
    let cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;

    // SAFETY: `counters` is properly zero-initialized and `cb` matches its exact byte size.
    unsafe {
        GetProcessMemoryInfo(handle, &raw mut counters, cb).map_err(|source| {
            PlatformError::Win32 {
                operation: "GetProcessMemoryInfo",
                source,
            }
        })?;
    }

    Ok(counters.WorkingSetSize as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_non_zero_working_set_for_current_process() {
        let bytes = current_process_working_set_bytes()
            .expect("GetProcessMemoryInfo should succeed for current process");
        assert!(bytes > 0, "working set must be non-zero");
    }

    #[test]
    fn measures_memory_tree_without_engine() {
        let snap = measure_browser_memory_tree(None);
        assert!(snap.browser_working_set_bytes > 0);
        assert_eq!(snap.engine_working_set_bytes, 0);
        assert_eq!(snap.engine_process_count, 0);
    }
}
