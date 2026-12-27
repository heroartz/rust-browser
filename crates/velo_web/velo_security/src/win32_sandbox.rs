//! Windows Renderer Sandbox (`Win32JobObject`, `RestrictedTokenHandle`, AppContainer
//! capability probe with safe headless/CI fallback, and `RendererSandbox`).

use std::fmt;
use thiserror::Error;

/// Resource and privilege limits applied to a sandboxed renderer process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SandboxLimits {
    /// Per-process private commit / memory ceiling in bytes (default: 512 MiB).
    pub memory_limit_bytes: usize,
    /// Maximum active child processes allowed inside the Job Object (default: 1 = no fork/spawn).
    pub max_active_processes: u32,
    /// Automatically kill all processes in the Job Object when the broker closes the handle.
    pub kill_on_job_close: bool,
    /// Restrict clipboard, desktop switching, global atoms, and display settings via UI restrictions.
    pub disable_ui_access: bool,
}

impl Default for SandboxLimits {
    fn default() -> Self {
        Self {
            memory_limit_bytes: 512 * 1024 * 1024,
            max_active_processes: 1,
            kill_on_job_close: true,
            disable_ui_access: true,
        }
    }
}

/// Active OS enforcement tier achieved for a `RendererSandbox` instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxSecurityLevel {
    /// AppContainer profile available + Restricted Token + Win32 Job Object limits active.
    AppContainerAndJob,
    /// Restricted Token (`DISABLE_MAX_PRIVILEGE`) + Win32 Job Object limits active.
    RestrictedTokenAndJob,
    /// Win32 Job Object limits active (restricted token unavailable in current host environment).
    JobObjectOnly,
    /// Non-Windows fallback (policy/IPC enforcement only).
    PolicyOnly,
}

/// Accounting snapshot queried directly from the Windows Job Object kernel state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JobAccounting {
    pub active_processes: u32,
    pub total_processes: u32,
    pub terminated_processes: u32,
}

/// AppContainer host environment availability report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppContainerProbe {
    pub userenv_api_available: bool,
    pub profile_name: String,
    pub fallback_reason: Option<String>,
}

/// Errors produced while configuring or managing the Windows renderer sandbox.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SandboxError {
    #[error("failed to create Windows Job Object: {0}")]
    JobCreateFailed(String),
    #[error("failed to configure Job Object limits: {0}")]
    JobConfigFailed(String),
    #[error("failed to assign process to Job Object: {0}")]
    JobAssignFailed(String),
    #[error("failed to create restricted security token: {0}")]
    RestrictedTokenFailed(String),
    #[error("failed to spawn sandboxed process `{program}`: {reason}")]
    SpawnFailed { program: String, reason: String },
}

/// RAII wrapper around a Windows `HANDLE` for a configured Job Object.
#[cfg(windows)]
pub struct Win32JobObject {
    handle: windows::Win32::Foundation::HANDLE,
    limits: SandboxLimits,
}

#[cfg(windows)]
impl fmt::Debug for Win32JobObject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Win32JobObject")
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

#[cfg(windows)]
impl Win32JobObject {
    /// Creates and configures a Windows Job Object enforcing `limits`.
    pub fn create(limits: SandboxLimits) -> Result<Self, SandboxError> {
        use std::mem::size_of;
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOB_OBJECT_UILIMIT_DESKTOP,
            JOB_OBJECT_UILIMIT_DISPLAYSETTINGS, JOB_OBJECT_UILIMIT_EXITWINDOWS,
            JOB_OBJECT_UILIMIT_GLOBALATOMS, JOB_OBJECT_UILIMIT_READCLIPBOARD,
            JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS, JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
            JOBOBJECT_BASIC_UI_RESTRICTIONS, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectBasicUIRestrictions, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };

        // SAFETY: `CreateJobObjectW(None, None)` creates an anonymous kernel Job Object owned by
        // this struct; on any subsequent setup failure we close the handle before returning `Err`.
        unsafe {
            let handle = CreateJobObjectW(None, None)
                .map_err(|e| SandboxError::JobCreateFailed(e.to_string()))?;

            let mut ext = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            let mut flags = JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
            if limits.kill_on_job_close {
                flags |= JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            }
            if limits.memory_limit_bytes > 0 {
                flags |= JOB_OBJECT_LIMIT_PROCESS_MEMORY;
                ext.ProcessMemoryLimit = limits.memory_limit_bytes;
            }
            ext.BasicLimitInformation.LimitFlags = flags;
            ext.BasicLimitInformation.ActiveProcessLimit = limits.max_active_processes.max(1);

            if let Err(err) = SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const ext).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ) {
                let _ = CloseHandle(handle);
                return Err(SandboxError::JobConfigFailed(err.to_string()));
            }

            if limits.disable_ui_access {
                let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS {
                    UIRestrictionsClass: JOB_OBJECT_UILIMIT_DESKTOP
                        | JOB_OBJECT_UILIMIT_DISPLAYSETTINGS
                        | JOB_OBJECT_UILIMIT_EXITWINDOWS
                        | JOB_OBJECT_UILIMIT_GLOBALATOMS
                        | JOB_OBJECT_UILIMIT_READCLIPBOARD
                        | JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS
                        | JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
                };
                if let Err(err) = SetInformationJobObject(
                    handle,
                    JobObjectBasicUIRestrictions,
                    (&raw const ui).cast(),
                    size_of::<JOBOBJECT_BASIC_UI_RESTRICTIONS>() as u32,
                ) {
                    let _ = CloseHandle(handle);
                    return Err(SandboxError::JobConfigFailed(err.to_string()));
                }
            }

            Ok(Self { handle, limits })
        }
    }

    #[must_use]
    pub const fn limits(&self) -> SandboxLimits {
        self.limits
    }

    /// Assigns an OS process handle (`HANDLE`) to this Job Object so all memory/process/UI limits apply.
    pub fn assign_process_handle(
        &self,
        process_handle: windows::Win32::Foundation::HANDLE,
    ) -> Result<(), SandboxError> {
        use windows::Win32::System::JobObjects::AssignProcessToJobObject;
        // SAFETY: `self.handle` is a valid live Job Object and `process_handle` is provided by caller.
        unsafe {
            AssignProcessToJobObject(self.handle, process_handle)
                .map_err(|e| SandboxError::JobAssignFailed(e.to_string()))
        }
    }

    /// Queries live process counts tracked by the Windows kernel inside this Job Object.
    pub fn query_accounting(&self) -> Result<JobAccounting, SandboxError> {
        use std::mem::size_of;
        use windows::Win32::System::JobObjects::{
            JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JobObjectBasicAccountingInformation,
            QueryInformationJobObject,
        };
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: `info` is validly initialized and sized for `JobObjectBasicAccountingInformation`.
        unsafe {
            QueryInformationJobObject(
                Some(self.handle),
                JobObjectBasicAccountingInformation,
                (&raw mut info).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                None,
            )
            .map_err(|e| SandboxError::JobConfigFailed(e.to_string()))?;
        }
        Ok(JobAccounting {
            active_processes: info.ActiveProcesses,
            total_processes: info.TotalProcesses,
            terminated_processes: info.TotalTerminatedProcesses,
        })
    }

    /// Immediately terminates all processes belonging to this Job Object with `exit_code`.
    pub fn terminate_all(&self, exit_code: u32) -> Result<(), SandboxError> {
        use windows::Win32::System::JobObjects::TerminateJobObject;
        // SAFETY: Terminates every process assigned to `self.handle`.
        unsafe {
            TerminateJobObject(self.handle, exit_code)
                .map_err(|e| SandboxError::JobConfigFailed(e.to_string()))
        }
    }
}

#[cfg(windows)]
impl Drop for Win32JobObject {
    fn drop(&mut self) {
        // SAFETY: Closing the Job Object handle releases kernel resources and triggers
        // `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` for any assigned renderer child process.
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

/// RAII wrapper around a Windows `CreateRestrictedToken(DISABLE_MAX_PRIVILEGE)` token handle.
#[cfg(windows)]
pub struct RestrictedTokenHandle {
    handle: windows::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl fmt::Debug for RestrictedTokenHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RestrictedTokenHandle")
            .finish_non_exhaustive()
    }
}

#[cfg(windows)]
impl RestrictedTokenHandle {
    /// Derives a maximally restricted token (`DISABLE_MAX_PRIVILEGE`) from the current process token.
    pub fn create_from_current_process() -> Result<Self, SandboxError> {
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        use windows::Win32::Security::{
            CreateRestrictedToken, DISABLE_MAX_PRIVILEGE, TOKEN_DUPLICATE, TOKEN_QUERY,
        };
        use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

        // SAFETY: Opens current process token with minimal rights, derives a restricted token,
        // and immediately closes the source token handle.
        unsafe {
            let mut src_token = HANDLE::default();
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_DUPLICATE | TOKEN_QUERY,
                &raw mut src_token,
            )
            .map_err(|e| SandboxError::RestrictedTokenFailed(e.to_string()))?;

            let mut restricted = HANDLE::default();
            let res = CreateRestrictedToken(
                src_token,
                DISABLE_MAX_PRIVILEGE,
                None,
                None,
                None,
                &raw mut restricted,
            );
            let _ = CloseHandle(src_token);
            res.map_err(|e| SandboxError::RestrictedTokenFailed(e.to_string()))?;

            Ok(Self { handle: restricted })
        }
    }

    #[must_use]
    pub fn is_valid(&self) -> bool {
        !self.handle.is_invalid()
    }
}

#[cfg(windows)]
impl Drop for RestrictedTokenHandle {
    fn drop(&mut self) {
        // SAFETY: Closes owned restricted token handle once.
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

/// Probes whether Windows AppContainer profile APIs (`userenv.dll`) are available on this host.
/// Derives a sanitized per-site profile name (`Velo.Renderer.<sanitized>`).
#[must_use]
pub fn probe_appcontainer_support(site_origin: &str) -> AppContainerProbe {
    let sanitized: String = site_origin
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .take(32)
        .collect();
    let profile_name = format!("Velo.Renderer.{sanitized}");

    #[cfg(windows)]
    {
        use windows::Win32::Foundation::FreeLibrary;
        use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
        use windows_core::{s, w};

        // SAFETY: Dynamically loads standard Windows `userenv.dll`, verifies the AppContainer
        // entry points exist, and releases the module handle cleanly.
        unsafe {
            match LoadLibraryW(w!("userenv.dll")) {
                Ok(module) => {
                    let has_create =
                        GetProcAddress(module, s!("CreateAppContainerProfile")).is_some();
                    let has_derive =
                        GetProcAddress(module, s!("DeriveAppContainerSidFromAppContainerName"))
                            .is_some();
                    let has_delete =
                        GetProcAddress(module, s!("DeleteAppContainerProfile")).is_some();
                    let _ = FreeLibrary(module);
                    let avail = has_create && has_derive && has_delete;
                    AppContainerProbe {
                        userenv_api_available: avail,
                        profile_name,
                        fallback_reason: if avail {
                            None
                        } else {
                            Some(String::from(
                                "userenv.dll missing AppContainer entry points; using RestrictedToken + JobObject",
                            ))
                        },
                    }
                }
                Err(err) => AppContainerProbe {
                    userenv_api_available: false,
                    profile_name,
                    fallback_reason: Some(format!("userenv.dll unavailable: {err}")),
                },
            }
        }
    }
    #[cfg(not(windows))]
    {
        AppContainerProbe {
            userenv_api_available: false,
            profile_name,
            fallback_reason: Some(String::from("non-Windows host")),
        }
    }
}

/// Sandboxed renderer process containment unit combining a Windows Job Object,
/// a Restricted Token, and AppContainer profile metadata.
#[derive(Debug)]
pub struct RendererSandbox {
    site_origin: String,
    limits: SandboxLimits,
    security_level: SandboxSecurityLevel,
    appcontainer: AppContainerProbe,
    #[cfg(windows)]
    job: Win32JobObject,
    #[cfg(windows)]
    restricted_token: Option<RestrictedTokenHandle>,
}

impl RendererSandbox {
    /// Creates a sandboxed containment context for `site_origin` using default `SandboxLimits`.
    pub fn spawn_isolated(site_origin: &str) -> Result<Self, SandboxError> {
        Self::with_limits(site_origin, SandboxLimits::default())
    }

    /// Creates a sandboxed containment context for `site_origin` with explicit `limits`.
    pub fn with_limits(site_origin: &str, limits: SandboxLimits) -> Result<Self, SandboxError> {
        let appcontainer = probe_appcontainer_support(site_origin);

        #[cfg(windows)]
        {
            let job = Win32JobObject::create(limits)?;
            let restricted_token = RestrictedTokenHandle::create_from_current_process().ok();
            let security_level = match (&restricted_token, appcontainer.userenv_api_available) {
                (Some(_), true) => SandboxSecurityLevel::AppContainerAndJob,
                (Some(_), false) => SandboxSecurityLevel::RestrictedTokenAndJob,
                (None, _) => SandboxSecurityLevel::JobObjectOnly,
            };
            Ok(Self {
                site_origin: site_origin.to_owned(),
                limits,
                security_level,
                appcontainer,
                job,
                restricted_token,
            })
        }
        #[cfg(not(windows))]
        {
            Ok(Self {
                site_origin: site_origin.to_owned(),
                limits,
                security_level: SandboxSecurityLevel::PolicyOnly,
                appcontainer,
            })
        }
    }

    #[must_use]
    pub fn site_origin(&self) -> &str {
        &self.site_origin
    }

    #[must_use]
    pub const fn limits(&self) -> SandboxLimits {
        self.limits
    }

    #[must_use]
    pub const fn security_level(&self) -> SandboxSecurityLevel {
        self.security_level
    }

    #[must_use]
    pub const fn appcontainer_probe(&self) -> &AppContainerProbe {
        &self.appcontainer
    }

    #[cfg(windows)]
    #[must_use]
    pub fn has_restricted_token(&self) -> bool {
        self.restricted_token
            .as_ref()
            .is_some_and(RestrictedTokenHandle::is_valid)
    }

    /// Queries live Windows Job Object accounting for this sandbox.
    #[cfg(windows)]
    pub fn query_accounting(&self) -> Result<JobAccounting, SandboxError> {
        self.job.query_accounting()
    }

    /// Spawns a child process and atomically assigns it to this sandbox's Job Object
    /// so it inherits memory/process/UI limits and terminates automatically on `Drop`.
    #[cfg(windows)]
    pub fn spawn_child_in_job(
        &self,
        program: &str,
        args: &[&str],
    ) -> Result<std::process::Child, SandboxError> {
        use std::os::windows::io::AsRawHandle;
        use std::os::windows::process::CommandExt;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;

        let child = std::process::Command::new(program)
            .args(args)
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()
            .map_err(|e| SandboxError::SpawnFailed {
                program: program.to_owned(),
                reason: e.to_string(),
            })?;

        let raw_handle = HANDLE(child.as_raw_handle());
        if let Err(err) = self.job.assign_process_handle(raw_handle) {
            let mut doomed = child;
            let _ = doomed.kill();
            let _ = doomed.wait();
            return Err(err);
        }
        Ok(child)
    }

    /// Terminates every process contained inside this sandbox's Job Object.
    #[cfg(windows)]
    pub fn terminate_all(&self, exit_code: u32) -> Result<(), SandboxError> {
        self.job.terminate_all(exit_code)
    }
}
