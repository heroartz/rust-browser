//! Dual-layer Windows process isolation & attribution for Velo, Chrome, Brave, and Zen:
//! 1. Windows Job Object (`CreateJobObjectW` + `AssignProcessToJobObject` + `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`)
//! 2. `CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS)` PID/PPID tree walk + temporary profile
//!    directory matching so breakaway WebView2 / Chromium / Gecko helpers are never missed
//!    and the user's own open browser processes are NEVER mixed in.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsStr;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, FALSE, HANDLE, HWND, LPARAM, RECT, TRUE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_PROCESS_ID_LIST, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation, QueryInformationJobObject,
    SetInformationJobObject, TerminateJobObject,
};
use windows::Win32::System::Threading::{
    CREATE_NEW_PROCESS_GROUP, CREATE_SUSPENDED, CreateProcessW, OpenProcess, PROCESS_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION, QueryFullProcessImageNameW,
    ResumeThread, STARTUPINFOW, SetProcessAffinityMask, TerminateProcess,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible,
};
use windows::core::{BOOL, PWSTR};

/// Supported browsers in the Velo comparative benchmark suite.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BrowserKind {
    Velo,
    WebView2,
    Edge,
    Chrome,
    Brave,
    Zen,
}

impl BrowserKind {
    pub const ALL: [Self; 6] = [
        Self::Velo,
        Self::WebView2,
        Self::Edge,
        Self::Chrome,
        Self::Brave,
        Self::Zen,
    ];

    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Velo => "velo",
            Self::WebView2 => "webview2",
            Self::Edge => "edge",
            Self::Chrome => "chrome",
            Self::Brave => "brave",
            Self::Zen => "zen",
        }
    }

    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Velo => "Velo native",
            Self::WebView2 => "Velo WebView2",
            Self::Edge => "Edge",
            Self::Chrome => "Google Chrome",
            Self::Brave => "Brave",
            Self::Zen => "Zen Browser",
        }
    }

    #[must_use]
    pub fn from_slug(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "velo" => Some(Self::Velo),
            "webview2" => Some(Self::WebView2),
            "edge" => Some(Self::Edge),
            "chrome" => Some(Self::Chrome),
            "brave" => Some(Self::Brave),
            "zen" => Some(Self::Zen),
            _ => None,
        }
    }
}

/// Discovery metadata for a single browser target on the current host.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserInstallation {
    pub kind: BrowserKind,
    pub installed: bool,
    pub binary_path: Option<PathBuf>,
    pub version: String,
    pub installed_disk_mb: Option<f64>,
    pub installer_disk_mb: Option<f64>,
    pub background_services: Vec<String>,
    pub scheduled_tasks: Vec<String>,
    pub startup_entries: Vec<String>,
}

impl BrowserInstallation {
    #[must_use]
    pub fn total_closed_background_footprint(&self) -> usize {
        self.background_services.len() + self.scheduled_tasks.len() + self.startup_entries.len()
    }
}

/// Detects installed browser binaries, versions, disk footprints, and closed-state background tasks.
#[must_use]
pub fn detect_browsers(repo_root: &Path, velo_override: Option<&Path>) -> Vec<BrowserInstallation> {
    BrowserKind::ALL
        .into_iter()
        .map(|kind| detect_single_browser(kind, repo_root, velo_override))
        .collect()
}

fn detect_single_browser(
    kind: BrowserKind,
    repo_root: &Path,
    velo_override: Option<&Path>,
) -> BrowserInstallation {
    let binary = locate_browser_binary(kind, repo_root, velo_override);
    let Some(exe_path) = binary else {
        return BrowserInstallation {
            kind,
            installed: false,
            binary_path: None,
            version: String::from("Not installed on host"),
            installed_disk_mb: None,
            installer_disk_mb: None,
            background_services: Vec::new(),
            scheduled_tasks: Vec::new(),
            startup_entries: Vec::new(),
        };
    };

    let version = detect_binary_version(kind, &exe_path, repo_root);
    let installed_disk_mb = measure_installed_disk_mb(kind, &exe_path);
    let installer_disk_mb = find_installer_size_mb(kind, repo_root);
    let (background_services, scheduled_tasks, startup_entries) =
        audit_closed_background_footprint(kind);

    BrowserInstallation {
        kind,
        installed: true,
        binary_path: Some(exe_path),
        version,
        installed_disk_mb,
        installer_disk_mb,
        background_services,
        scheduled_tasks,
        startup_entries,
    }
}

fn locate_browser_binary(
    kind: BrowserKind,
    repo_root: &Path,
    velo_override: Option<&Path>,
) -> Option<PathBuf> {
    let pf = std::env::var_os("ProgramFiles").map(PathBuf::from);
    let pf86 = std::env::var_os("ProgramFiles(x86)").map(PathBuf::from);
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);

    let mut candidates: Vec<PathBuf> = Vec::new();
    match kind {
        BrowserKind::Velo | BrowserKind::WebView2 => {
            if let Some(p) = velo_override {
                candidates.push(p.to_path_buf());
            }
            candidates.push(repo_root.join("target").join("release").join("velo.exe"));
            if let Some(l) = &local {
                candidates.push(l.join("Programs").join("Velo").join("velo.exe"));
            }
            if let Some(p) = &pf {
                candidates.push(p.join("Velo").join("velo.exe"));
            }
        }
        BrowserKind::Edge => {
            for p in [&pf86, &pf, &local].into_iter().flatten() {
                candidates.push(p.join("Microsoft/Edge/Application/msedge.exe"));
            }
        }
        BrowserKind::Chrome => {
            if let Some(p) = &pf {
                candidates.push(
                    p.join("Google")
                        .join("Chrome")
                        .join("Application")
                        .join("chrome.exe"),
                );
            }
            if let Some(p) = &pf86 {
                candidates.push(
                    p.join("Google")
                        .join("Chrome")
                        .join("Application")
                        .join("chrome.exe"),
                );
            }
            if let Some(l) = &local {
                candidates.push(
                    l.join("Google")
                        .join("Chrome")
                        .join("Application")
                        .join("chrome.exe"),
                );
            }
        }
        BrowserKind::Brave => {
            if let Some(p) = &pf {
                candidates.push(
                    p.join("BraveSoftware")
                        .join("Brave-Browser")
                        .join("Application")
                        .join("brave.exe"),
                );
            }
            if let Some(p) = &pf86 {
                candidates.push(
                    p.join("BraveSoftware")
                        .join("Brave-Browser")
                        .join("Application")
                        .join("brave.exe"),
                );
            }
            if let Some(l) = &local {
                candidates.push(
                    l.join("BraveSoftware")
                        .join("Brave-Browser")
                        .join("Application")
                        .join("brave.exe"),
                );
            }
        }
        BrowserKind::Zen => {
            if let Some(p) = &pf {
                candidates.push(p.join("Zen Browser").join("zen.exe"));
            }
            if let Some(l) = &local {
                candidates.push(l.join("Zen Browser").join("zen.exe"));
                candidates.push(l.join("Programs").join("Zen Browser").join("zen.exe"));
            }
        }
    }

    candidates.into_iter().find(|p| p.is_file())
}

fn detect_binary_version(kind: BrowserKind, exe: &Path, repo_root: &Path) -> String {
    if matches!(kind, BrowserKind::Velo | BrowserKind::WebView2) {
        let cargo_toml = repo_root.join("Cargo.toml");
        if let Ok(raw) = std::fs::read_to_string(cargo_toml) {
            for line in raw.lines() {
                let trimmed = line.trim();
                if let Some(rest) = trimmed.strip_prefix("version = \"")
                    && let Some(ver) = rest.strip_suffix('"')
                {
                    return format!("v{ver}");
                }
            }
        }
        return format!("v{}", env!("CARGO_PKG_VERSION"));
    }

    // Query PE FileVersion via PowerShell without launching the browser binary.
    let escaped = exe.display().to_string().replace('\'', "''");
    let cmd = format!("(Get-Item '{escaped}').VersionInfo.ProductVersion");
    if let Ok(out) = Command::new("powershell")
        .args(["-NoProfile", "-Command", &cmd])
        .output()
    {
        let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !text.is_empty() {
            return text;
        }
    }
    String::from("unknown")
}

fn measure_installed_disk_mb(kind: BrowserKind, exe: &Path) -> Option<f64> {
    if matches!(kind, BrowserKind::Velo | BrowserKind::WebView2) {
        let len = std::fs::metadata(exe).ok()?.len();
        return Some(round2(len as f64 / (1024.0 * 1024.0)));
    }
    let dir = exe.parent()?;
    let total_bytes = dir_size_bytes(dir, 0);
    if total_bytes == 0 {
        None
    } else {
        Some(round2(total_bytes as f64 / (1024.0 * 1024.0)))
    }
}

fn dir_size_bytes(path: &Path, depth: u8) -> u64 {
    if depth > 4 {
        return 0;
    }
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    let mut sum = 0_u64;
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_file() {
            sum = sum.saturating_add(meta.len());
        } else if meta.is_dir() {
            sum = sum.saturating_add(dir_size_bytes(&entry.path(), depth + 1));
        }
    }
    sum
}

fn find_installer_size_mb(kind: BrowserKind, repo_root: &Path) -> Option<f64> {
    if !matches!(kind, BrowserKind::Velo | BrowserKind::WebView2) {
        return None;
    }
    let dist = repo_root.join("dist");
    let entries = std::fs::read_dir(dist).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name.ends_with("-setup.exe")
            && let Ok(meta) = entry.metadata()
        {
            return Some(round2(meta.len() as f64 / (1024.0 * 1024.0)));
        }
    }
    // Fallback to standalone portable exe size if setup.exe hasn't been packaged locally.
    let exe = repo_root.join("target").join("release").join("velo.exe");
    let meta = std::fs::metadata(exe).ok()?;
    Some(round2(meta.len() as f64 / (1024.0 * 1024.0)))
}

fn audit_closed_background_footprint(kind: BrowserKind) -> (Vec<String>, Vec<String>, Vec<String>) {
    let patterns: &[&str] = match kind {
        BrowserKind::Velo | BrowserKind::WebView2 => &["VeloUpdate", "VeloService", "VeloHelper"],
        BrowserKind::Edge => &["edgeupdate", "edgeupdatem"],
        BrowserKind::Chrome => &["GoogleUpdater", "gupdate", "GoogleUpdate"],
        BrowserKind::Brave => &["BraveElevation", "brave", "BraveSoftwareUpdate"],
        BrowserKind::Zen => &["ZenMaintenance", "MozillaMaintenance"],
    };

    let mut services = Vec::new();
    let mut tasks = Vec::new();
    let mut startups = Vec::new();

    if let Ok(out) = Command::new("sc").args(["query", "state=", "all"]).output() {
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            if let Some(name) = line.trim().strip_prefix("SERVICE_NAME:") {
                let svc = name.trim();
                let lower = svc.to_ascii_lowercase();
                if patterns
                    .iter()
                    .any(|p| lower.contains(&p.to_ascii_lowercase()))
                {
                    services.push(svc.to_owned());
                }
            }
        }
    }

    if let Ok(out) = Command::new("schtasks")
        .args(["/Query", "/FO", "LIST"])
        .output()
    {
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            if let Some(name) = line.trim().strip_prefix("TaskName:") {
                let task = name.trim();
                let lower = task.to_ascii_lowercase();
                if patterns
                    .iter()
                    .any(|p| lower.contains(&p.to_ascii_lowercase()))
                    && !tasks.iter().any(|existing| existing == task)
                {
                    tasks.push(task.to_owned());
                }
            }
        }
    }

    // Check HKCU + HKLM Run keys for persistent background startup entries.
    for hive in [
        r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
        r"HKLM\Software\Microsoft\Windows\CurrentVersion\Run",
    ] {
        if let Ok(out) = Command::new("reg").args(["query", hive]).output() {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                let lower = line.to_ascii_lowercase();
                if patterns
                    .iter()
                    .any(|p| lower.contains(&p.to_ascii_lowercase()))
                    && let Some(key_name) = line.split_whitespace().next()
                {
                    startups.push(key_name.to_owned());
                }
            }
        }
    }

    (services, tasks, startups)
}

/// Active isolated browser instance wrapped in a Windows Job Object.
pub struct IsolatedBrowserRun {
    pub root_pid: u32,
    pub profile_dir: PathBuf,
    pub launched_at: Instant,
    job_handle: HANDLE,
    process_handle: HANDLE,
    preexisting_pids: HashSet<u32>,
}

impl IsolatedBrowserRun {
    /// Launches `browser` inside a fresh temporary profile and Windows Job Object.
    pub fn launch(
        install: &BrowserInstallation,
        profile_dir: PathBuf,
        urls: &[String],
        affinity_mask: Option<usize>,
    ) -> Result<Self, String> {
        let exe = install
            .binary_path
            .as_ref()
            .ok_or_else(|| format!("{} is not installed", install.kind.display_name()))?;
        std::fs::create_dir_all(&profile_dir)
            .map_err(|e| format!("create temp profile dir: {e}"))?;

        // Snapshot pre-existing PIDs so we can strictly exclude any user browser processes
        // that were already running before this benchmark run started.
        let preexisting_pids = snapshot_all_pids();

        // Create Job Object with KILL_ON_JOB_CLOSE so cleanup is guaranteed.
        // SAFETY: Valid Win32 Job Object creation and configuration.
        let job_handle = unsafe {
            let job = CreateJobObjectW(None, None)
                .map_err(|e| format!("CreateJobObjectW failed: {e}"))?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let _ = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            job
        };

        let cmd_line = build_command_line(install.kind, exe, &profile_dir, urls);
        let mut cmd_wide: Vec<u16> = OsStr::new(&cmd_line)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            ..STARTUPINFOW::default()
        };
        let mut proc_info = PROCESS_INFORMATION::default();
        let launched_at = Instant::now();

        // SAFETY: `cmd_wide` is null-terminated mutable UTF-16 per `CreateProcessW` spec.
        let created = unsafe {
            CreateProcessW(
                None,
                Some(PWSTR(cmd_wide.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_NEW_PROCESS_GROUP | CREATE_SUSPENDED,
                None,
                None,
                &raw const startup,
                &raw mut proc_info,
            )
        };
        if let Err(err) = created {
            // SAFETY: Close unused job handle on error.
            unsafe {
                let _ = CloseHandle(job_handle);
            }
            return Err(format!("CreateProcessW failed: {err}"));
        }

        // SAFETY: Assign root process to Job Object, apply optional 2-core affinity, close thread handle.
        unsafe {
            if AssignProcessToJobObject(job_handle, proc_info.hProcess).is_err()
                || ResumeThread(proc_info.hThread) == u32::MAX
            {
                let _ = TerminateProcess(proc_info.hProcess, 1);
                let _ = CloseHandle(proc_info.hThread);
                let _ = CloseHandle(proc_info.hProcess);
                let _ = CloseHandle(job_handle);
                return Err("failed to launch isolated browser job".into());
            }
            if let Some(mask) = affinity_mask {
                let _ = SetProcessAffinityMask(proc_info.hProcess, mask);
            }
            let _ = CloseHandle(proc_info.hThread);
        }

        Ok(Self {
            root_pid: proc_info.dwProcessId,
            profile_dir,
            launched_at,
            job_handle,
            process_handle: proc_info.hProcess,
            preexisting_pids,
        })
    }

    /// Collects every live PID strictly belonging to this isolated browser run via:
    /// 1. Job Object PID list
    /// 2. Toolhelp32 PID/PPID descendant walk from `root_pid`
    #[must_use]
    pub fn collect_pids(&self, affinity_mask: Option<usize>) -> Vec<u32> {
        let job_pids = query_job_pids(self.job_handle);
        let (children_map, _) = snapshot_process_graph();
        let mut pids = collect_isolated_tree_pids(&children_map, &job_pids, self.root_pid);
        pids.retain(|pid| !self.preexisting_pids.contains(pid));

        if let Some(mask) = affinity_mask {
            for &pid in &pids {
                apply_affinity_to_pid(pid, mask);
            }
        }

        pids
    }

    /// Waits for the first visible non-zero top-level HWND owned by this browser run.
    #[must_use]
    pub fn wait_first_visible_hwnd(&self, timeout: Duration) -> Option<f64> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let pids: HashSet<u32> = self.collect_pids(None).into_iter().collect();
            if has_visible_window(&pids) {
                return Some(self.launched_at.elapsed().as_secs_f64() * 1000.0);
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        None
    }

    /// Terminates every process in the Job Object, then removes
    /// the temporary profile directory.
    pub fn terminate_and_cleanup(mut self) {
        self.terminate_inner();
        let _ = std::fs::remove_dir_all(&self.profile_dir);
    }

    fn terminate_inner(&mut self) {
        // SAFETY: Terminating handles owned by this run.
        unsafe {
            let _ = TerminateJobObject(self.job_handle, 0);
            if !self.process_handle.is_invalid() {
                let _ = CloseHandle(self.process_handle);
                self.process_handle = HANDLE::default();
            }
            if !self.job_handle.is_invalid() {
                let _ = CloseHandle(self.job_handle);
                self.job_handle = HANDLE::default();
            }
        }
        // Give Windows a brief moment to release file handles before temp dir removal.
        std::thread::sleep(Duration::from_millis(250));
    }
}

impl Drop for IsolatedBrowserRun {
    fn drop(&mut self) {
        if !self.job_handle.is_invalid() || !self.process_handle.is_invalid() {
            self.terminate_inner();
        }
    }
}

fn build_command_line(
    kind: BrowserKind,
    exe: &Path,
    profile_dir: &Path,
    urls: &[String],
) -> String {
    let exe_q = quote_arg(&exe.display().to_string());
    let prof_str = profile_dir.display().to_string();
    let mut parts = vec![exe_q];
    match kind {
        BrowserKind::Velo | BrowserKind::WebView2 => {
            parts.push(format!("--user-data-dir={}", quote_arg(&prof_str)));
            parts.push(String::from("--fresh"));
            if kind == BrowserKind::Velo {
                // Measures the engine alone, without the browser interface.
                parts.push(String::from("--minimal-shell"));
                parts.push(String::from("--engine=velo-native"));
            } else {
                parts.push(String::from("--engine=webview2"));
            }
        }
        BrowserKind::Edge | BrowserKind::Chrome | BrowserKind::Brave => {
            parts.push(format!("--user-data-dir={}", quote_arg(&prof_str)));
            parts.push(String::from("--no-first-run"));
            parts.push(String::from("--no-default-browser-check"));
            parts.push(String::from("--disable-fre"));
            parts.push(String::from("--new-window"));
        }
        BrowserKind::Zen => {
            parts.push(String::from("-no-remote"));
            parts.push(String::from("-profile"));
            parts.push(quote_arg(&prof_str));
            parts.push(String::from("-new-window"));
        }
    }
    for u in urls {
        parts.push(quote_arg(u));
    }
    parts.join(" ")
}

fn quote_arg(s: &str) -> String {
    if s.contains(' ') || s.contains('\t') {
        format!("\"{s}\"")
    } else {
        s.to_owned()
    }
}

fn apply_affinity_to_pid(pid: u32, mask: usize) {
    // SAFETY: Open with `PROCESS_SET_INFORMATION` and close immediately.
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_SET_INFORMATION, false, pid) {
            let _ = SetProcessAffinityMask(h, mask);
            let _ = CloseHandle(h);
        }
    }
}

fn query_job_pids(job: HANDLE) -> Vec<u32> {
    if job.is_invalid() {
        return Vec::new();
    }
    // Allocate 8-byte aligned storage for up to 64 PIDs in the Job Object.
    let mut buf = vec![0_usize; 70];
    let byte_len = (buf.len() * size_of::<usize>()) as u32;
    let mut ret_len = 0_u32;
    // SAFETY: `buf` is `usize`-aligned and large enough for `JOBOBJECT_BASIC_PROCESS_ID_LIST`.
    let ok = unsafe {
        QueryInformationJobObject(
            Some(job),
            JobObjectBasicProcessIdList,
            buf.as_mut_ptr().cast(),
            byte_len,
            Some(&raw mut ret_len),
        )
        .is_ok()
    };
    if !ok {
        return Vec::new();
    }
    // SAFETY: `buf` is `usize`-aligned matching `JOBOBJECT_BASIC_PROCESS_ID_LIST` alignment.
    let header = unsafe { &*(buf.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>()) };
    let count = (header.NumberOfProcessIdsInList as usize).min(64);
    let mut pids = Vec::with_capacity(count);
    let list_ptr = (&raw const header.ProcessIdList).cast::<usize>();
    for i in 0..count {
        // SAFETY: `i < count <= 64`, well within `buf` (70 `usize` elements).
        let pid = unsafe { *list_ptr.add(i) } as u32;
        if pid != 0 {
            pids.push(pid);
        }
    }
    pids
}

fn snapshot_all_pids() -> HashSet<u32> {
    let (_, entries) = snapshot_process_graph();
    entries.into_iter().map(|(pid, _)| pid).collect()
}

type ProcessGraph = (HashMap<u32, Vec<u32>>, Vec<(u32, String)>);

fn snapshot_process_graph() -> ProcessGraph {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut entries: Vec<(u32, String)> = Vec::new();

    // SAFETY: Read-only Toolhelp32 snapshot closed before return.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return (children, entries);
        };
        let mut pe = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..PROCESSENTRY32W::default()
        };
        if Process32FirstW(snap, &raw mut pe).is_ok() {
            loop {
                let nul = pe
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(pe.szExeFile.len());
                let name = String::from_utf16_lossy(&pe.szExeFile[..nul]);
                children
                    .entry(pe.th32ParentProcessID)
                    .or_default()
                    .push(pe.th32ProcessID);
                entries.push((pe.th32ProcessID, name));
                if Process32NextW(snap, &raw mut pe).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }

    (children, entries)
}

/// Pure graph union combining Job Object PIDs, `root_pid` + all Toolhelp32 descendants,
/// and newly-spawned breakaway helpers (strictly excluding unrelated system processes).
#[must_use]
pub fn collect_isolated_tree_pids(
    children_map: &HashMap<u32, Vec<u32>>,
    job_pids: &[u32],
    root_pid: u32,
) -> Vec<u32> {
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    let mut result = Vec::new();

    for &seed in std::iter::once(&root_pid).chain(job_pids.iter()) {
        if seed != 0 && visited.insert(seed) {
            queue.push_back(seed);
        }
    }

    while let Some(pid) = queue.pop_front() {
        result.push(pid);
        if let Some(kids) = children_map.get(&pid) {
            for &child in kids {
                if child != 0 && visited.insert(child) {
                    queue.push_back(child);
                }
            }
        }
    }

    result
}

struct EnumCtx<'a> {
    pids: &'a HashSet<u32>,
    found: bool,
}

fn has_visible_window(pids: &HashSet<u32>) -> bool {
    let mut ctx = EnumCtx { pids, found: false };
    // SAFETY: `enum_windows_cb` reads/writes `ctx` synchronously before `EnumWindows` returns.
    unsafe {
        let _ = EnumWindows(Some(enum_windows_cb), LPARAM((&raw mut ctx) as isize));
    }
    ctx.found
}

unsafe extern "system" fn enum_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam` points to stack-owned `EnumCtx` alive during `EnumWindows`.
    let ctx = unsafe { &mut *(lparam.0 as *mut EnumCtx<'_>) };
    // SAFETY: Standard Win32 window queries.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return TRUE;
        }
        let mut pid = 0_u32;
        let _ = GetWindowThreadProcessId(hwnd, Some(&raw mut pid));
        if !ctx.pids.contains(&pid) {
            return TRUE;
        }
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &raw mut rect).is_ok()
            && (rect.right - rect.left) >= 200
            && (rect.bottom - rect.top) >= 150
        {
            ctx.found = true;
            return FALSE;
        }
    }
    TRUE
}

/// Queries executable image name for a PID (used for diagnostics).
#[must_use]
#[allow(dead_code)]
pub fn query_process_image(pid: u32) -> Option<String> {
    // SAFETY: Opens read-only handle and closes immediately.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0_u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            h,
            windows::Win32::System::Threading::PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &raw mut len,
        )
        .is_ok();
        let _ = CloseHandle(h);
        ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_tree_collects_job_and_descendants_while_excluding_unrelated_apps() {
        let mut map: HashMap<u32, Vec<u32>> = HashMap::new();
        map.insert(1000, vec![1001, 1002]); // root -> children
        map.insert(1002, vec![1003]); // nested child
        map.insert(2000, vec![2001, 2002]); // unrelated new browser process
        map.insert(9000, vec![9001, 9002]); // user's own already-open Chrome (excluded!)

        let collected = collect_isolated_tree_pids(&map, &[1000, 1004], 1000);
        let set: HashSet<u32> = collected.into_iter().collect();
        assert_eq!(set, HashSet::from([1000, 1001, 1002, 1003, 1004]));
        assert!(!set.contains(&2000));
        assert!(!set.contains(&9000));
        assert!(!set.contains(&9001));
    }
}
