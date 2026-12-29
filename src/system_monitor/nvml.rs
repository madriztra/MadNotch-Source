//! Optional NVML access. Never search the working directory or PATH.
use super::GpuInfo;
use std::collections::HashMap;

// NVML returns the Windows LUID as eight bytes in native LUID layout.
fn luid_key(bytes: [u8; 8]) -> String {
    let low = u32::from_le_bytes(bytes[..4].try_into().unwrap());
    let high = u32::from_le_bytes(bytes[4..].try_into().unwrap());
    super::luid_key(high as i32, low)
}

// A linked adapter can expose the same LUID for multiple NVML devices. Do not
// attribute a physical-device temperature to an ambiguous DXGI adapter.
fn unique_temperatures(
    devices: Vec<(String, Option<u32>)>,
    gpus: &[GpuInfo],
) -> HashMap<String, f64> {
    let mut candidates = HashMap::<String, Option<u32>>::new();
    for (luid, temp) in devices {
        candidates.entry(luid).and_modify(|v| *v = None).or_insert(temp);
    }
    candidates.into_iter().filter_map(|(luid, temp)| {
        let matches = gpus.iter().filter(|gpu| gpu.luid == luid).collect::<Vec<_>>();
        if matches.len() != 1 || matches[0].vendor_id != 0x10de { return None; }
        let temp = temp.filter(|&t| t <= 150)?;
        Some((luid, f64::from(temp)))
    }).collect()
}

#[cfg(windows)]
mod windows_nvml {
    use super::*;
    use std::ffi::c_void;
    use windows::{core::{PCSTR, PCWSTR}, Win32::System::{LibraryLoader::*, SystemInformation::GetSystemDirectoryW}};
    use windows::Win32::Foundation::{FreeLibrary, HMODULE};

    type Device = *mut c_void;
    type Init = unsafe extern "C" fn() -> i32;
    type Shutdown = unsafe extern "C" fn() -> i32;
    type Count = unsafe extern "C" fn(*mut u32) -> i32;
    type ByIndex = unsafe extern "C" fn(u32, *mut Device) -> i32;
    type GetLuid = unsafe extern "C" fn(Device, *mut i8, *mut u32) -> i32;
    type GetTemp = unsafe extern "C" fn(Device, u32, *mut u32) -> i32;

    struct Library(HMODULE);
    impl Drop for Library {
        fn drop(&mut self) { unsafe { let _ = FreeLibrary(self.0); } }
    }
    struct Session(Shutdown);
    impl Drop for Session {
        fn drop(&mut self) { unsafe { (self.0)(); } }
    }

    // Callers use only the corresponding documented NVML function signatures.
    unsafe fn symbol<T: Copy>(lib: HMODULE, name: &'static [u8]) -> Option<T> {
        let ptr = GetProcAddress(lib, PCSTR(name.as_ptr()))?;
        assert_eq!(std::mem::size_of::<T>(), std::mem::size_of_val(&ptr));
        Some(std::mem::transmute_copy(&ptr))
    }

    pub(super) fn temperatures(gpus: &[GpuInfo]) -> HashMap<String, f64> {
        if !gpus.iter().any(|g| g.vendor_id == 0x10de) { return HashMap::new(); }
        unsafe {
            // SEARCH_SYSTEM32 restricts both the DLL search and its dependencies.
            // Do not fall back to LoadLibrary, PATH, or an environment-derived path.
            let mut system_dir = [0u16; 32_768];
            let len = GetSystemDirectoryW(Some(&mut system_dir));
            if len == 0 || len as usize >= system_dir.len() { return HashMap::new(); }
            let path = std::path::PathBuf::from(String::from_utf16_lossy(&system_dir[..len as usize])).join("nvml.dll");
            let wide: Vec<u16> = std::os::windows::ffi::OsStrExt::encode_wide(path.as_os_str()).chain(Some(0)).collect();
            let Ok(module) = LoadLibraryExW(PCWSTR(wide.as_ptr()), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else {
                return HashMap::new();
            };
            let lib = Library(module);
            let (Some(init), Some(shutdown), Some(count), Some(by_index), Some(get_luid), Some(get_temp)) = (
                symbol::<Init>(lib.0, b"nvmlInit_v2\0"),
                symbol::<Shutdown>(lib.0, b"nvmlShutdown\0"),
                symbol::<Count>(lib.0, b"nvmlDeviceGetCount_v2\0"),
                symbol::<ByIndex>(lib.0, b"nvmlDeviceGetHandleByIndex_v2\0"),
                symbol::<GetLuid>(lib.0, b"nvmlDeviceGetLuid\0"),
                symbol::<GetTemp>(lib.0, b"nvmlDeviceGetTemperature\0"),
            ) else { return HashMap::new(); };
            if init() != 0 { return HashMap::new(); }
            let _session = Session(shutdown); // dropped before the library
            let mut n = 0;
            if count(&mut n) != 0 || n > 256 { return HashMap::new(); }
            let mut devices = Vec::new();
            for index in 0..n {
                let mut device = std::ptr::null_mut();
                if by_index(index, &mut device) != 0 || device.is_null() {
                    // An unreadable device might share a LUID with another one.
                    return HashMap::new();
                }
                let mut bytes = [0i8; 8];
                let mut node_mask = 0;
                if get_luid(device, bytes.as_mut_ptr(), &mut node_mask) != 0 {
                    // An unknown LUID could belong to an already matched linked adapter.
                    return HashMap::new();
                }
                // DXGI's LUID identifies an adapter, not an individual node.
                // A linked/multi-node device cannot supply a single adapter temperature.
                let bytes = bytes.map(|b| b as u8);
                let key = luid_key(bytes);
                let mut temp = 0;
                let temp = (node_mask.count_ones() == 1 && bytes != [0; 8]
                    && get_temp(device, 0, &mut temp) == 0).then_some(temp);
                devices.push((key, temp));
            }
            unique_temperatures(devices, gpus)
        }
    }
}

pub(super) fn temperatures(gpus: &[GpuInfo]) -> HashMap<String, f64> {
    #[cfg(windows)]
    { windows_nvml::temperatures(gpus) }
    #[cfg(not(windows))]
    { let _ = gpus; HashMap::new() }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn gpu(luid: &str, vendor_id: u32) -> GpuInfo {
        GpuInfo { luid: luid.into(), vendor_id, name: String::new(), total: None }
    }
    #[test]
    fn decodes_windows_luid_layout() {
        assert_eq!(luid_key([0x78, 0x56, 0x34, 0x12, 0xef, 0xcd, 0xab, 0x89]),
            "0x89abcdef_0x12345678");
    }
    #[test]
    fn requires_unique_nvidia_luid_and_valid_reading() {
        let gpus = [gpu("a", 0x10de), gpu("b", 0x1002), gpu("c", 0x10de)];
        let result = unique_temperatures(vec![
            ("a".into(), Some(65)), ("b".into(), Some(70)),
            ("c".into(), Some(55)), ("c".into(), None),
            ("unknown".into(), Some(60)),
        ], &gpus);
        assert_eq!(result.len(), 1);
        assert_eq!(result.get("a"), Some(&65.0));
        assert!(unique_temperatures(vec![("a".into(), Some(151))], &gpus).is_empty());
        assert!(unique_temperatures(vec![("a".into(), Some(60))], &[gpu("a", 0x10de), gpu("a", 0x10de)]).is_empty());
    }
}
