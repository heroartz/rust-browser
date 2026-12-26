//! Low-level 250ms Windows telemetry counters across an entire isolated process tree:
//! - Memory: `PrivateWorkingSetSize` (`PROCESS_MEMORY_COUNTERS_EX2`), `PrivateUsage` (Commit),
//!   `WorkingSetSize`, `PeakWorkingSetSize`
//! - GPU/VRAM: PDH `\GPU Process Memory(pid_<PID>_*)\Dedicated Usage` & `Shared Usage`
//! - CPU & Page Faults: `GetProcessTimes` + `PageFaultCount`
//! - Disk I/O & Kernel Objects: `GetProcessIoCounters`, `GetProcessHandleCount`, `GetGuiResources`

use crate::process::BrowserInstallation;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::mem::size_of;
use std::process::Command;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Performance::{
    PDH_FMT_COUNTERVALUE, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PdhAddEnglishCounterW,
    PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterValue, PdhOpenQueryW,
};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    PROCESS_MEMORY_COUNTERS_EX2,
};
use windows::Win32::System::SystemInformation::{
    GetSystemInfo, GlobalMemoryStatusEx, MEMORYSTATUSEX, SYSTEM_INFO,
};
use windows::Win32::System::Threading::{
    GR_GDIOBJECTS, GR_USEROBJECTS, GetGuiResources, GetProcessHandleCount, GetProcessIoCounters,
    GetProcessTimes, GetSystemTimes, IO_COUNTERS, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_VM_READ,
};
use windows::core::HSTRING;

/// Complete reproducible hardware & OS fingerprint embedded in `results.json` and charts.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(clippy::unsafe_derive_deserialize)]
pub struct HostFingerprint {
    pub timestamp_utc: String,
    pub cpu_brand: String,
    pub logical_cores: u32,
    pub total_ram_mb: u64,
    pub gpu_adapter: String,
    pub gpu_driver_version: String,
    pub windows_version: String,
    pub power_plan: String,
    pub webview2_runtime_version: String,
    pub host_idle_noise_cpu_pct: f64,
    pub noisy_host: bool,
    pub browsers: Vec<BrowserVersionRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserVersionRecord {
    pub browser: String,
    pub installed: bool,
    pub version: String,
}

impl HostFingerprint {
    #[must_use]
    pub fn detect(installs: &[BrowserInstallation], noise_cpu_pct: f64) -> Self {
        let mut sys_info = SYSTEM_INFO::default();
        // SAFETY: Valid pointer to `SYSTEM_INFO`.
        unsafe { GetSystemInfo(&raw mut sys_info) };
        let logical_cores = sys_info.dwNumberOfProcessors.max(1);

        let mut mem = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..MEMORYSTATUSEX::default()
        };
        // SAFETY: `dwLength` properly set.
        let total_ram_mb = if unsafe { GlobalMemoryStatusEx(&raw mut mem) }.is_ok() {
            mem.ullTotalPhys / (1024 * 1024)
        } else {
            0
        };

        let cpu_brand = read_reg_value(
            r"HKLM\HARDWARE\DESCRIPTION\System\CentralProcessor\0",
            "ProcessorNameString",
        )
        .unwrap_or_else(|| format!("x64 ({logical_cores} logical cores)"));

        let win_product = read_reg_value(
            r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion",
            "ProductName",
        )
        .unwrap_or_else(|| String::from("Windows"));
        let win_build = read_reg_value(
            r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion",
            "CurrentBuildNumber",
        )
        .unwrap_or_default();
        let win_display = read_reg_value(
            r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion",
            "DisplayVersion",
        )
        .unwrap_or_default();
        let windows_version = format!("{win_product} {win_display} (Build {win_build})")
            .trim()
            .to_owned();

        let (gpu_adapter, gpu_driver_version) = detect_gpu_info();
        let power_plan = detect_power_plan();
        let webview2_runtime_version = detect_webview2_version();

        let timestamp_utc = Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "(Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')",
            ])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| String::from("unknown"));

        let browsers = installs
            .iter()
            .map(|b| BrowserVersionRecord {
                browser: b.kind.display_name().to_owned(),
                installed: b.installed,
                version: b.version.clone(),
            })
            .collect();

        Self {
            timestamp_utc,
            cpu_brand: cpu_brand.trim().to_owned(),
            logical_cores,
            total_ram_mb,
            gpu_adapter,
            gpu_driver_version,
            windows_version,
            power_plan,
            webview2_runtime_version,
            host_idle_noise_cpu_pct: round2(noise_cpu_pct),
            noisy_host: noise_cpu_pct > 8.0,
            browsers,
        }
    }

    #[must_use]
    pub fn short_footer(&self) -> String {
        let ram_gb = (self.total_ram_mb as f64 / 1024.0).round() as u64;
        let short_cpu: String = self.cpu_brand.chars().take(24).collect();
        let short_gpu: String = self.gpu_adapter.chars().take(22).collect();
        format!(
            "{} ({}T, {ram_gb}GB) · {} · WV2 {}",
            short_cpu.trim(),
            self.logical_cores,
            short_gpu.trim(),
            self.webview2_runtime_version
        )
    }
}

/// Measures host background CPU utilization over `duration` using `GetSystemTimes`.
#[must_use]
pub fn measure_host_noise_cpu(duration: Duration) -> f64 {
    let Some((idle0, kern0, user0)) = read_system_times() else {
        return 0.0;
    };
    std::thread::sleep(duration);
    let Some((idle1, kern1, user1)) = read_system_times() else {
        return 0.0;
    };
    let d_idle = idle1.saturating_sub(idle0);
    let d_total = kern1
        .saturating_sub(kern0)
        .saturating_add(user1.saturating_sub(user0));
    if d_total == 0 {
        return 0.0;
    }
    let busy = d_total.saturating_sub(d_idle);
    ((busy as f64 / d_total as f64) * 100.0).clamp(0.0, 100.0)
}

fn read_system_times() -> Option<(u64, u64, u64)> {
    let mut idle = FILETIME::default();
    let mut kern = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: Valid pointers to `FILETIME`.
    unsafe {
        GetSystemTimes(
            Some(&raw mut idle),
            Some(&raw mut kern),
            Some(&raw mut user),
        )
        .ok()?;
    };
    Some((ft_to_u64(idle), ft_to_u64(kern), ft_to_u64(user)))
}

/// Single 250ms sample aggregated across every process in an isolated browser tree.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct ProcessTreeSample {
    pub private_ws_mb: f64,
    pub commit_mb: f64,
    pub working_set_mb: f64,
    pub peak_ws_mb: f64,
    pub gpu_dedicated_mb: f64,
    pub gpu_shared_mb: f64,
    pub cpu_percent: f64,
    pub total_cpu_time_ms: f64,
    pub page_faults_per_sec: f64,
    pub io_read_mb: f64,
    pub io_write_mb: f64,
    pub io_read_ops: u64,
    pub io_write_ops: u64,
    pub process_count: usize,
    pub thread_count: u32,
    pub handle_count: u32,
    pub gdi_objects: u32,
    pub user_objects: u32,
}

/// Stateful sampler tracking per-PID CPU time & page-fault deltas between 250ms ticks.
pub struct TreeTelemetrySampler {
    logical_cores: f64,
    prev_sample_at: Option<Instant>,
    prev_cpu_100ns: HashMap<u32, u64>,
    prev_faults: HashMap<u32, u32>,
}

impl TreeTelemetrySampler {
    #[must_use]
    pub fn new(logical_cores: u32) -> Self {
        Self {
            logical_cores: f64::from(logical_cores.max(1)),
            prev_sample_at: None,
            prev_cpu_100ns: HashMap::new(),
            prev_faults: HashMap::new(),
        }
    }

    /// Samples all memory, CPU, I/O, kernel handle, and GPU/VRAM counters for `pids`.
    #[must_use]
    pub fn sample(&mut self, pids: &[u32], include_gpu_pdh: bool) -> ProcessTreeSample {
        let now = Instant::now();
        let elapsed_secs = self.prev_sample_at.map_or(0.0, |prev| {
            now.saturating_duration_since(prev).as_secs_f64()
        });
        self.prev_sample_at = Some(now);

        let thread_counts = snapshot_thread_counts();
        let mut out = ProcessTreeSample::default();
        let mut total_cpu_delta_100ns = 0_u64;
        let mut total_fault_delta = 0_u64;
        let mut seen_pids = HashSet::with_capacity(pids.len());

        for &pid in pids {
            if !seen_pids.insert(pid) {
                continue;
            }
            // SAFETY: Read-only query handle closed before loop iteration ends.
            let handle = unsafe {
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ,
                    false,
                    pid,
                )
                .or_else(|_| OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid))
            };
            let Ok(h) = handle else {
                continue;
            };

            out.process_count += 1;
            out.thread_count = out
                .thread_count
                .saturating_add(*thread_counts.get(&pid).unwrap_or(&0));

            let (pws, commit, ws, peak, faults) = read_process_memory(h);
            out.private_ws_mb += pws as f64 / (1024.0 * 1024.0);
            out.commit_mb += commit as f64 / (1024.0 * 1024.0);
            out.working_set_mb += ws as f64 / (1024.0 * 1024.0);
            out.peak_ws_mb += peak as f64 / (1024.0 * 1024.0);

            if let Some(&prev_f) = self.prev_faults.get(&pid) {
                total_fault_delta =
                    total_fault_delta.saturating_add(u64::from(faults.saturating_sub(prev_f)));
            }
            self.prev_faults.insert(pid, faults);

            let cpu_100ns = read_process_cpu_100ns(h);
            out.total_cpu_time_ms += cpu_100ns as f64 / 10_000.0;
            if let Some(&prev_c) = self.prev_cpu_100ns.get(&pid) {
                total_cpu_delta_100ns =
                    total_cpu_delta_100ns.saturating_add(cpu_100ns.saturating_sub(prev_c));
            }
            self.prev_cpu_100ns.insert(pid, cpu_100ns);

            let (r_bytes, w_bytes, r_ops, w_ops) = read_process_io(h);
            out.io_read_mb += r_bytes as f64 / (1024.0 * 1024.0);
            out.io_write_mb += w_bytes as f64 / (1024.0 * 1024.0);
            out.io_read_ops = out.io_read_ops.saturating_add(r_ops);
            out.io_write_ops = out.io_write_ops.saturating_add(w_ops);

            let mut handles = 0_u32;
            // SAFETY: Valid handle.
            if unsafe { GetProcessHandleCount(h, &raw mut handles) }.is_ok() {
                out.handle_count = out.handle_count.saturating_add(handles);
            }
            // SAFETY: Valid handle.
            unsafe {
                out.gdi_objects = out
                    .gdi_objects
                    .saturating_add(GetGuiResources(h, GR_GDIOBJECTS));
                out.user_objects = out
                    .user_objects
                    .saturating_add(GetGuiResources(h, GR_USEROBJECTS));
                let _ = CloseHandle(h);
            }
        }

        if elapsed_secs > 0.05 {
            let cpu_secs = total_cpu_delta_100ns as f64 / 10_000_000.0;
            out.cpu_percent =
                ((cpu_secs / (elapsed_secs * self.logical_cores)) * 100.0).clamp(0.0, 100.0);
            out.page_faults_per_sec = total_fault_delta as f64 / elapsed_secs;
        }

        if include_gpu_pdh && !pids.is_empty() {
            let (ded, shared) = query_gpu_memory_pdh(pids);
            out.gpu_dedicated_mb = ded;
            out.gpu_shared_mb = shared;
        }

        out
    }
}

fn read_process_memory(h: HANDLE) -> (u64, u64, u64, u64, u32) {
    let mut c2 = PROCESS_MEMORY_COUNTERS_EX2::default();
    let cb2 = size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
    c2.cb = cb2;
    // SAFETY: `PROCESS_MEMORY_COUNTERS_EX2` is ABI-compatible on Windows 10/11.
    if unsafe { GetProcessMemoryInfo(h, (&raw mut c2).cast::<PROCESS_MEMORY_COUNTERS>(), cb2) }
        .is_ok()
    {
        let pws = if c2.PrivateWorkingSetSize > 0 {
            c2.PrivateWorkingSetSize as u64
        } else {
            c2.PrivateUsage as u64
        };
        return (
            pws,
            c2.PrivateUsage as u64,
            c2.WorkingSetSize as u64,
            c2.PeakWorkingSetSize as u64,
            c2.PageFaultCount,
        );
    }

    let mut c1 = PROCESS_MEMORY_COUNTERS_EX::default();
    let cb1 = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    c1.cb = cb1;
    // SAFETY: Fallback for older Windows builds.
    if unsafe { GetProcessMemoryInfo(h, (&raw mut c1).cast::<PROCESS_MEMORY_COUNTERS>(), cb1) }
        .is_ok()
    {
        return (
            c1.PrivateUsage as u64,
            c1.PrivateUsage as u64,
            c1.WorkingSetSize as u64,
            c1.PeakWorkingSetSize as u64,
            c1.PageFaultCount,
        );
    }
    (0, 0, 0, 0, 0)
}

fn read_process_cpu_100ns(h: HANDLE) -> u64 {
    let mut create = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kern = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: Valid handle and pointers.
    if unsafe {
        GetProcessTimes(
            h,
            &raw mut create,
            &raw mut exit,
            &raw mut kern,
            &raw mut user,
        )
    }
    .is_ok()
    {
        ft_to_u64(kern).saturating_add(ft_to_u64(user))
    } else {
        0
    }
}

fn read_process_io(h: HANDLE) -> (u64, u64, u64, u64) {
    let mut io = IO_COUNTERS::default();
    // SAFETY: Valid handle.
    if unsafe { GetProcessIoCounters(h, &raw mut io) }.is_ok() {
        (
            io.ReadTransferCount,
            io.WriteTransferCount,
            io.ReadOperationCount,
            io.WriteOperationCount,
        )
    } else {
        (0, 0, 0, 0)
    }
}

/// Queries Windows PDH `\GPU Process Memory(pid_<PID>_*)\Dedicated Usage` and `Shared Usage`.
/// Returns `(dedicated_mb, shared_mb)` summed across all matching PIDs.
#[must_use]
pub fn query_gpu_memory_pdh(pids: &[u32]) -> (f64, f64) {
    if pids.is_empty() {
        return (0.0, 0.0);
    }
    let mut query = PDH_HQUERY::default();
    // SAFETY: PDH query opened and closed within this function.
    if unsafe { PdhOpenQueryW(None, 0, &raw mut query) } != 0 {
        return (0.0, 0.0);
    }

    let mut ded_counters = Vec::new();
    let mut shared_counters = Vec::new();

    for &pid in pids.iter().take(24) {
        let ded_path = HSTRING::from(format!(r"\GPU Process Memory(pid_{pid}_*)\Dedicated Usage"));
        let mut h_ded = PDH_HCOUNTER::default();
        // SAFETY: Valid PDH query handle.
        if unsafe { PdhAddEnglishCounterW(query, &ded_path, 0, &raw mut h_ded) } == 0 {
            ded_counters.push(h_ded);
        }

        let sh_path = HSTRING::from(format!(r"\GPU Process Memory(pid_{pid}_*)\Shared Usage"));
        let mut h_sh = PDH_HCOUNTER::default();
        // SAFETY: Valid PDH query handle.
        if unsafe { PdhAddEnglishCounterW(query, &sh_path, 0, &raw mut h_sh) } == 0 {
            shared_counters.push(h_sh);
        }
    }

    let mut dedicated_bytes = 0.0_f64;
    let mut shared_bytes = 0.0_f64;

    // SAFETY: Collect and read formatted doubles; close query afterwards.
    unsafe {
        if PdhCollectQueryData(query) == 0 {
            for c in ded_counters {
                let mut val = PDH_FMT_COUNTERVALUE::default();
                if PdhGetFormattedCounterValue(c, PDH_FMT_DOUBLE, None, &raw mut val) == 0 {
                    let d = val.Anonymous.doubleValue;
                    if d.is_finite() && d > 0.0 {
                        dedicated_bytes += d;
                    }
                }
            }
            for c in shared_counters {
                let mut val = PDH_FMT_COUNTERVALUE::default();
                if PdhGetFormattedCounterValue(c, PDH_FMT_DOUBLE, None, &raw mut val) == 0 {
                    let d = val.Anonymous.doubleValue;
                    if d.is_finite() && d > 0.0 {
                        shared_bytes += d;
                    }
                }
            }
        }
        let _ = PdhCloseQuery(query);
    }

    (
        round2(dedicated_bytes / (1024.0 * 1024.0)),
        round2(shared_bytes / (1024.0 * 1024.0)),
    )
}

fn snapshot_thread_counts() -> HashMap<u32, u32> {
    let mut map = HashMap::new();
    // SAFETY: Read-only Toolhelp32 snapshot.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return map;
        };
        let mut pe = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..PROCESSENTRY32W::default()
        };
        if Process32FirstW(snap, &raw mut pe).is_ok() {
            loop {
                map.insert(pe.th32ProcessID, pe.cntThreads);
                if Process32NextW(snap, &raw mut pe).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    map
}

fn read_reg_value(key: &str, value_name: &str) -> Option<String> {
    let out = Command::new("reg")
        .args(["query", key, "/v", value_name])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        if line.contains(value_name) {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 3 {
                return Some(parts[2..].join(" "));
            }
        }
    }
    None
}

fn detect_gpu_info() -> (String, String) {
    let cmd = "Get-CimInstance Win32_VideoController | Select-Object -First 1 | ForEach-Object { \"$($_.Name)|$($_.DriverVersion)\" }";
    if let Ok(out) = Command::new("powershell")
        .args(["-NoProfile", "-Command", cmd])
        .output()
    {
        let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if let Some((name, drv)) = text.split_once('|') {
            return (name.trim().to_owned(), drv.trim().to_owned());
        }
    }
    (String::from("Windows GPU"), String::from("unknown"))
}

fn detect_power_plan() -> String {
    if let Ok(out) = Command::new("powercfg").args(["/getactivescheme"]).output() {
        let text = String::from_utf8_lossy(&out.stdout);
        if let Some(start) = text.find('(')
            && let Some(end) = text[start + 1..].find(')')
        {
            return text[start + 1..start + 1 + end].trim().to_owned();
        }
    }
    String::from("Balanced")
}

fn detect_webview2_version() -> String {
    for key in [
        r"HKLM\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}",
        r"HKCU\Software\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}",
    ] {
        if let Some(v) = read_reg_value(key, "pv")
            && !v.is_empty()
        {
            return v;
        }
    }
    String::from("Evergreen")
}

#[inline]
const fn ft_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

#[inline]
fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}
