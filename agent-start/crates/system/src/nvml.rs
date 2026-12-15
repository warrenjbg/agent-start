//! NVML (the NVIDIA driver's nvml.dll), loaded at run time: no NVIDIA driver means `init()` answers false and the
//! VRAM graph says unavailable. Device-level memory, and the card's energy counter / power reading for the usage
//! history (optional: a driver without them meters nothing); NVML creates no GPU context, so reading takes no VRAM.
//!
//! The DLL is looked up where pynvml looks (System32, then %ProgramFiles%\NVIDIA Corporation\NVSMI) by full path,
//! never through the default search order (no DLL planted next to the app or in the working folder is loaded).

use agent_start_core::vram_sampler::NvmlApi;

#[repr(C)]
#[derive(Default)]
struct NvmlMemory {
    total: u64,
    free: u64,
    used: u64,
}

type Device = *mut core::ffi::c_void;
type FnVoid = unsafe extern "C" fn() -> i32;
type FnCount = unsafe extern "C" fn(*mut u32) -> i32;
type FnHandle = unsafe extern "C" fn(u32, *mut Device) -> i32;
type FnMem = unsafe extern "C" fn(Device, *mut NvmlMemory) -> i32;
type FnEnergy = unsafe extern "C" fn(Device, *mut u64) -> i32;
type FnPower = unsafe extern "C" fn(Device, *mut u32) -> i32;

struct Fns {
    init: FnVoid,
    shutdown: FnVoid,
    count: FnCount,
    handle: FnHandle,
    memory: FnMem,
    energy: Option<FnEnergy>,
    power: Option<FnPower>,
}

/// The real NVML. Loading is tried on the first `init()` and again on every later one until it works.
#[derive(Default)]
pub struct Nvml {
    fns: Option<Fns>,
}

// SAFETY: NVML's functions are thread-safe; the struct holds only function pointers into a DLL never unloaded.
unsafe impl Send for Nvml {}

impl NvmlApi for Nvml {
    fn init(&mut self) -> bool {
        if self.fns.is_none() {
            self.fns = win::load();
        }
        // SAFETY: a function of the loaded nvml.dll with its documented signature.
        self.fns.as_ref().is_some_and(|f| unsafe { (f.init)() } == 0)
    }

    fn shutdown(&mut self) {
        if let Some(f) = &self.fns {
            // SAFETY: as above; one shutdown per successful init (the sampler keeps that balance).
            unsafe { (f.shutdown)() };
        }
    }

    fn device_count(&mut self) -> Option<u32> {
        let f = self.fns.as_ref()?;
        let mut n = 0u32;
        // SAFETY: out-parameter.
        (unsafe { (f.count)(&mut n) } == 0).then_some(n)
    }

    fn memory(&mut self, index: u32) -> Option<(u64, u64)> {
        let f = self.fns.as_ref()?;
        let mut dev: Device = std::ptr::null_mut();
        let mut m = NvmlMemory::default();
        // SAFETY: out-parameters; the handle is only passed back to NVML.
        unsafe {
            if (f.handle)(index, &mut dev) != 0 || (f.memory)(dev, &mut m) != 0 {
                return None;
            }
        }
        let _ = m.free;
        Some((m.total, m.used))
    }

    fn energy_mj(&mut self, index: u32) -> Option<f64> {
        let f = self.fns.as_ref()?;
        let read = f.energy?;
        let (mut dev, mut mj): (Device, u64) = (std::ptr::null_mut(), 0);
        // SAFETY: out-parameters; the handle is only passed back to NVML.
        unsafe { ((f.handle)(index, &mut dev) == 0 && read(dev, &mut mj) == 0).then_some(mj as f64) }
    }

    fn power_mw(&mut self, index: u32) -> Option<f64> {
        let f = self.fns.as_ref()?;
        let read = f.power?;
        let (mut dev, mut mw): (Device, u32) = (std::ptr::null_mut(), 0);
        // SAFETY: as above.
        unsafe { ((f.handle)(index, &mut dev) == 0 && read(dev, &mut mw) == 0).then_some(f64::from(mw)) }
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
    use windows::core::{HSTRING, PCSTR};

    fn candidates() -> Vec<String> {
        // System32 from Windows itself (GetSystemDirectoryW), not from %WINDIR%, which any process can set
        let mut buf = [0u16; 260];
        // SAFETY: buf is a writable u16 buffer; the API writes at most its length.
        let n = unsafe { windows::Win32::System::SystemInformation::GetSystemDirectoryW(Some(&mut buf)) } as usize;
        let mut out = Vec::new();
        if n > 0 && n < buf.len() {
            out.push(format!("{}\\nvml.dll", String::from_utf16_lossy(&buf[..n])));
        }
        let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| "C:\\Program Files".into());
        out.push(format!("{pf}\\NVIDIA Corporation\\NVSMI\\nvml.dll"));
        out
    }

    pub fn load() -> Option<Fns> {
        for path in candidates() {
            if !std::path::Path::new(&path).is_file() {
                continue;
            }
            // SAFETY: loading the NVIDIA driver's DLL by its full path; it stays loaded for the process's life.
            let Ok(module) = (unsafe { LoadLibraryExW(&HSTRING::from(path.as_str()), None,
                                                      LOAD_WITH_ALTERED_SEARCH_PATH) }) else { continue };
            // SAFETY: each symbol is looked up by name and cast to its documented C signature.
            unsafe {
                let sym = |name: &[u8]| GetProcAddress(module, PCSTR(name.as_ptr()));
                let (Some(i), Some(s), Some(c), Some(h), Some(m)) = (
                    sym(b"nvmlInit_v2\0"),
                    sym(b"nvmlShutdown\0"),
                    sym(b"nvmlDeviceGetCount_v2\0"),
                    sym(b"nvmlDeviceGetHandleByIndex_v2\0"),
                    sym(b"nvmlDeviceGetMemoryInfo\0"),
                ) else {
                    continue;
                };
                return Some(Fns {
                    init: std::mem::transmute::<unsafe extern "system" fn() -> isize, FnVoid>(i),
                    shutdown: std::mem::transmute::<unsafe extern "system" fn() -> isize, FnVoid>(s),
                    count: std::mem::transmute::<unsafe extern "system" fn() -> isize, FnCount>(c),
                    handle: std::mem::transmute::<unsafe extern "system" fn() -> isize, FnHandle>(h),
                    memory: std::mem::transmute::<unsafe extern "system" fn() -> isize, FnMem>(m),
                    // optional: older drivers / some cards have no energy counter or power reading
                    energy: sym(b"nvmlDeviceGetTotalEnergyConsumption\0")
                        .map(|e| std::mem::transmute::<unsafe extern "system" fn() -> isize, FnEnergy>(e)),
                    power: sym(b"nvmlDeviceGetPowerUsage\0")
                        .map(|p| std::mem::transmute::<unsafe extern "system" fn() -> isize, FnPower>(p)),
                });
            }
        }
        None
    }
}

#[cfg(not(windows))]
mod win {
    pub fn load() -> Option<super::Fns> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_start_core::vram_sampler::VramSampler;

    #[test]
    fn real_nvml_reads_or_degrades_quietly() {
        // read-only: device-level memory of this PC's NVIDIA card, or "unavailable" without one
        let mut s = VramSampler::new(Nvml::default());
        let ok = s.sample_once(0.0);
        let snap = s.snapshot(0.0);
        if ok {
            let total = snap.total_mb.unwrap();
            let used = snap.samples[0].1;
            assert!(total > 512.0 && used > 0.0 && used <= total, "{snap:?}");
            println!("NVML: {used:.0} / {total:.0} MB");
            assert!(s.sample_once(2.0));
            println!("GPU energy since the first sample: {:?} J", s.energy_j());
        } else {
            assert_eq!(snap.available, Some(false));
            println!("NVML unavailable on this PC");
        }
    }
}
