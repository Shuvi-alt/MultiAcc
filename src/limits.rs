use std::mem::size_of;
use std::os::windows::io::AsRawHandle;
use std::process::Child;

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_CPU_RATE_CONTROL_ENABLE,
    JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
    JOBOBJECT_CPU_RATE_CONTROL_INFORMATION, JOBOBJECT_CPU_RATE_CONTROL_INFORMATION_0,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectCpuRateControlInformation,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows::Win32::System::Memory::{
    QUOTA_LIMITS_HARDWS_MAX_DISABLE, QUOTA_LIMITS_HARDWS_MIN_DISABLE, SetProcessWorkingSetSizeEx,
};
use windows::Win32::System::Threading::{
    BELOW_NORMAL_PRIORITY_CLASS, IDLE_PRIORITY_CLASS, SetPriorityClass,
};
use windows::core::PCWSTR;

pub const DEFAULT_CPU_CAP_PERCENT: u32 = 25;
pub const MIN_CPU_CAP_PERCENT: u32 = 5;
pub const MAX_CPU_CAP_PERCENT: u32 = 100;

pub const DEFAULT_MEMORY_LIMIT_MB: u32 = 1024;
pub const MIN_MEMORY_LIMIT_MB: u32 = 512;
pub const MAX_MEMORY_LIMIT_MB: u32 = 8192;

const SOFT_TRIM_MIN_WORKING_SET_BYTES: usize = 64 * 1024 * 1024;

fn default_cpu_cap_percent() -> u32 {
    DEFAULT_CPU_CAP_PERCENT
}

fn default_memory_limit_mb() -> u32 {
    DEFAULT_MEMORY_LIMIT_MB
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CpuPriority {
    #[default]
    Normal,
    BelowNormal,
    Idle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum MemoryLimitMode {
    #[default]
    Off,
    SoftTrim,
    HardCap,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResourceLimits {
    pub cpu_priority: CpuPriority,
    pub cpu_cap_enabled: bool,
    #[serde(default = "default_cpu_cap_percent")]
    pub cpu_cap_percent: u32,
    pub memory_mode: MemoryLimitMode,
    #[serde(default = "default_memory_limit_mb")]
    pub memory_limit_mb: u32,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            cpu_priority: CpuPriority::Normal,
            cpu_cap_enabled: false,
            cpu_cap_percent: DEFAULT_CPU_CAP_PERCENT,
            memory_mode: MemoryLimitMode::Off,
            memory_limit_mb: DEFAULT_MEMORY_LIMIT_MB,
        }
    }
}

impl ResourceLimits {
    pub fn normalized(&self) -> Self {
        Self {
            cpu_priority: self.cpu_priority,
            cpu_cap_enabled: self.cpu_cap_enabled,
            cpu_cap_percent: self
                .cpu_cap_percent
                .clamp(MIN_CPU_CAP_PERCENT, MAX_CPU_CAP_PERCENT),
            memory_mode: self.memory_mode,
            memory_limit_mb: self
                .memory_limit_mb
                .clamp(MIN_MEMORY_LIMIT_MB, MAX_MEMORY_LIMIT_MB),
        }
    }

    pub fn is_any_active(&self) -> bool {
        self.cpu_priority != CpuPriority::Normal
            || self.cpu_cap_enabled
            || self.memory_mode != MemoryLimitMode::Off
    }

    pub fn describe_active(&self) -> Vec<String> {
        let norm = self.normalized();
        let mut out = Vec::new();
        match norm.cpu_priority {
            CpuPriority::Normal => {}
            CpuPriority::BelowNormal => out.push("Below Normal".to_string()),
            CpuPriority::Idle => out.push("Idle".to_string()),
        }
        if norm.cpu_cap_enabled {
            out.push(format!("CPU {}%", norm.cpu_cap_percent));
        }
        match norm.memory_mode {
            MemoryLimitMode::Off => {}
            MemoryLimitMode::SoftTrim => out.push(format!("Soft RAM {} MB", norm.memory_limit_mb)),
            MemoryLimitMode::HardCap => out.push(format!("Hard RAM {} MB", norm.memory_limit_mb)),
        }
        out
    }

    pub fn header_badge(&self) -> Option<String> {
        let items = self.describe_active();
        match items.len() {
            0 => None,
            1 => Some(items[0].clone()),
            _ => Some("Limits".to_string()),
        }
    }
}

struct JobHandle(HANDLE);

impl Drop for JobHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a valid unnamed Job Object handle owned exclusively here.
        // Because `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` is never set, closing the handle
        // lets Windows keep the job active until the assigned Roblox process exits.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

pub fn apply_limits_to_child(child: &Child, limits: &ResourceLimits) -> Result<Vec<String>, String> {
    let norm = limits.normalized();
    if !norm.is_any_active() {
        return Ok(Vec::new());
    }

    let proc_handle = HANDLE(child.as_raw_handle());
    let mut applied = Vec::new();

    match norm.cpu_priority {
        CpuPriority::Normal => {}
        CpuPriority::BelowNormal => {
            // SAFETY: `proc_handle` is a valid process handle owned by `child` for this call.
            unsafe { SetPriorityClass(proc_handle, BELOW_NORMAL_PRIORITY_CLASS) }
                .map_err(|err| format!("Failed to set Below Normal priority: {err}"))?;
            applied.push("Below Normal".to_string());
        }
        CpuPriority::Idle => {
            // SAFETY: `proc_handle` is a valid process handle owned by `child` for this call.
            unsafe { SetPriorityClass(proc_handle, IDLE_PRIORITY_CLASS) }
                .map_err(|err| format!("Failed to set Idle priority: {err}"))?;
            applied.push("Idle".to_string());
        }
    }

    if norm.memory_mode == MemoryLimitMode::SoftTrim {
        let max_bytes = (norm.memory_limit_mb as usize).saturating_mul(1024 * 1024);
        let min_bytes = SOFT_TRIM_MIN_WORKING_SET_BYTES.min(max_bytes);
        // SAFETY: `proc_handle` is the valid child process handle; soft working-set flags
        // allow Windows to trim/page excess RAM gently without crashing the client.
        unsafe {
            SetProcessWorkingSetSizeEx(
                proc_handle,
                min_bytes,
                max_bytes,
                QUOTA_LIMITS_HARDWS_MIN_DISABLE | QUOTA_LIMITS_HARDWS_MAX_DISABLE,
            )
        }
        .map_err(|err| format!("Failed to set Soft RAM working set trim: {err}"))?;
        applied.push(format!("Soft RAM {} MB", norm.memory_limit_mb));
    }

    let needs_job = norm.cpu_cap_enabled || norm.memory_mode == MemoryLimitMode::HardCap;
    if needs_job {
        // SAFETY: Creates an unnamed local Job Object with default security attributes.
        let raw_job = unsafe { CreateJobObjectW(None, PCWSTR::null()) }
            .map_err(|err| format!("Failed to create Win32 Job Object: {err}"))?;
        let job = JobHandle(raw_job);

        if norm.cpu_cap_enabled {
            let cpu_info = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION {
                ControlFlags: JOB_OBJECT_CPU_RATE_CONTROL_ENABLE
                    | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
                Anonymous: JOBOBJECT_CPU_RATE_CONTROL_INFORMATION_0 {
                    CpuRate: norm.cpu_cap_percent * 100,
                },
            };
            // SAFETY: `job.0` is a valid Job Object and `cpu_info` matches `JobObjectCpuRateControlInformation`.
            unsafe {
                SetInformationJobObject(
                    job.0,
                    JobObjectCpuRateControlInformation,
                    (&raw const cpu_info).cast(),
                    size_of::<JOBOBJECT_CPU_RATE_CONTROL_INFORMATION>() as u32,
                )
            }
            .map_err(|err| format!("Failed to apply CPU cap to Job Object: {err}"))?;
            applied.push(format!("CPU {}%", norm.cpu_cap_percent));
        }

        if norm.memory_mode == MemoryLimitMode::HardCap {
            let mut ext_info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            ext_info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_PROCESS_MEMORY;
            ext_info.ProcessMemoryLimit =
                (norm.memory_limit_mb as usize).saturating_mul(1024 * 1024);
            // SAFETY: `job.0` is a valid Job Object and `ext_info` matches `JobObjectExtendedLimitInformation`.
            unsafe {
                SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    (&raw const ext_info).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            }
            .map_err(|err| format!("Failed to apply Hard RAM cap to Job Object: {err}"))?;
            applied.push(format!("Hard RAM {} MB", norm.memory_limit_mb));
        }

        // SAFETY: Both `job.0` and `proc_handle` are valid Win32 handles.
        unsafe { AssignProcessToJobObject(job.0, proc_handle) }
            .map_err(|err| format!("Failed to assign Roblox process to Job Object: {err}"))?;
    }

    Ok(applied)
}

#[cfg(test)]
mod tests {
    use super::{
        CpuPriority, DEFAULT_CPU_CAP_PERCENT, DEFAULT_MEMORY_LIMIT_MB, MAX_CPU_CAP_PERCENT,
        MAX_MEMORY_LIMIT_MB, MIN_CPU_CAP_PERCENT, MIN_MEMORY_LIMIT_MB, MemoryLimitMode,
        ResourceLimits,
    };

    #[test]
    fn resource_limits_clamping_and_defaults() {
        let def = ResourceLimits::default();
        assert!(!def.is_any_active());
        assert_eq!(def.cpu_priority, CpuPriority::Normal);
        assert_eq!(def.cpu_cap_percent, DEFAULT_CPU_CAP_PERCENT);
        assert_eq!(def.memory_mode, MemoryLimitMode::Off);
        assert_eq!(def.memory_limit_mb, DEFAULT_MEMORY_LIMIT_MB);
        assert_eq!(def.header_badge(), None);

        let low = ResourceLimits {
            cpu_cap_percent: 1,
            memory_limit_mb: 64,
            ..Default::default()
        }
        .normalized();
        assert_eq!(low.cpu_cap_percent, MIN_CPU_CAP_PERCENT);
        assert_eq!(low.memory_limit_mb, MIN_MEMORY_LIMIT_MB);

        let high = ResourceLimits {
            cpu_cap_percent: 250,
            memory_limit_mb: 65536,
            ..Default::default()
        }
        .normalized();
        assert_eq!(high.cpu_cap_percent, MAX_CPU_CAP_PERCENT);
        assert_eq!(high.memory_limit_mb, MAX_MEMORY_LIMIT_MB);
    }

    #[test]
    fn resource_limits_summary_formatting() {
        let single = ResourceLimits {
            cpu_cap_enabled: true,
            cpu_cap_percent: 30,
            ..Default::default()
        };
        assert_eq!(single.describe_active(), vec!["CPU 30%".to_string()]);
        assert_eq!(single.header_badge(), Some("CPU 30%".to_string()));

        let combined = ResourceLimits {
            cpu_priority: CpuPriority::BelowNormal,
            cpu_cap_enabled: true,
            cpu_cap_percent: 25,
            memory_mode: MemoryLimitMode::SoftTrim,
            memory_limit_mb: 1024,
        };
        assert_eq!(
            combined.describe_active(),
            vec![
                "Below Normal".to_string(),
                "CPU 25%".to_string(),
                "Soft RAM 1024 MB".to_string(),
            ]
        );
        assert_eq!(combined.header_badge(), Some("Limits".to_string()));
    }
}
