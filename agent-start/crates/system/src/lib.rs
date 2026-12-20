//! Agent Start's only door to Windows. Everything that reads or changes the PC goes through here, behind traits, so
//! the logic crates and tests can run against fakes (AGENTS.md rules 1-3).

pub mod app_names;
pub mod autostart;
pub mod engine_sys;
pub mod file_dialog;
pub mod fit_run;
pub mod hermes;
pub mod hermes_link;
pub mod hf_download;
pub mod launchers;
pub mod llama_finder;
pub mod model_files;
pub mod host;
#[cfg(windows)]
mod job;
pub mod nvml;
pub mod open_folder;
pub mod open_log;
pub mod proc_table;
pub mod scan;
pub mod session;
pub mod singleton;
pub mod strata_delete;
pub mod strata_finder;
pub mod sweep;
pub mod toasts;
pub mod ui_prefs;
pub mod updater;
pub mod usage_file;

pub use host::WinHost;
pub use nvml::Nvml;
pub use proc_table::{ProcessTable, SysProc, WinProcessTable};

/// Physical memory right now, in MB (the figures the memory bar shows).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MemoryStatus {
    pub total_mb: f64,
    pub avail_mb: f64,
}

/// Read-only memory source: the real PC, or a fake in tests.
pub trait Memory {
    fn status(&self) -> Option<MemoryStatus>;
}

/// Hand this app's own pages back to Windows (EmptyWorkingSet on our own process only). Called once after start-up
/// work that touches many pages it will not touch again (NVML's init): the pages come back only if used.
pub fn trim_own_working_set() {
    #[cfg(windows)]
    // SAFETY: the pseudo-handle of this process; no other process is touched.
    unsafe {
        let _ = windows::Win32::System::ProcessStatus::K32EmptyWorkingSet(
            windows::Win32::System::Threading::GetCurrentProcess(),
        );
    }
}

/// The real PC (GlobalMemoryStatusEx).
pub struct WinMemory;

impl Memory for WinMemory {
    fn status(&self) -> Option<MemoryStatus> {
        win::memory_status()
    }
}

#[cfg(windows)]
mod win {
    use super::MemoryStatus;
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    pub fn memory_status() -> Option<MemoryStatus> {
        let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        // SAFETY: m is a properly sized MEMORYSTATUSEX with dwLength set, as the API requires.
        unsafe { GlobalMemoryStatusEx(&mut m) }.ok()?;
        const MB: f64 = 1024.0 * 1024.0;
        Some(MemoryStatus { total_mb: m.ullTotalPhys as f64 / MB, avail_mb: m.ullAvailPhys as f64 / MB })
    }
}

#[cfg(not(windows))]
mod win {
    pub fn memory_status() -> Option<super::MemoryStatus> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_memory_is_sane() {
        // read-only: total > available > 0 on any real Windows PC
        let s = WinMemory.status().expect("GlobalMemoryStatusEx");
        assert!(s.total_mb > 1024.0 && s.avail_mb > 0.0 && s.avail_mb <= s.total_mb, "{s:?}");
    }
}
