use std::alloc::{alloc, dealloc, Layout};
use windows::{
    core::HSTRING,
    Win32::{Graphics::Dxgi::*, System::Performance::*},
};

const ENGINE_PATH: &str = r"\GPU Engine(*)\Utilization Percentage";
const MEMORY_PATH: &str = r"\GPU Adapter Memory(*)\Dedicated Usage";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct EngineInstance {
    pub luid: String,
    pub phys: u32,
    pub eng: u32,
    pub pid: u32,
}

fn luid_parts(parts: &mut std::str::Split<'_, char>) -> Option<String> {
    let high = u32::from_str_radix(parts.next()?.strip_prefix("0x")?, 16).ok()?;
    let low = u32::from_str_radix(parts.next()?.strip_prefix("0x")?, 16).ok()?;
    Some(format!("0x{high:08x}_0x{low:08x}"))
}

pub(super) fn parse_instance(name: &str) -> Option<EngineInstance> {
    let mut p = name.split('_');
    if p.next()? != "pid" {
        return None;
    }
    let pid = p.next()?.parse().ok()?;
    if p.next()? != "luid" {
        return None;
    }
    let luid = luid_parts(&mut p)?;
    if p.next()? != "phys" {
        return None;
    }
    let phys = p.next()?.parse().ok()?;
    if p.next()? != "eng" {
        return None;
    }
    let eng = p.next()?.parse().ok()?;
    if p.next()? != "engtype" || p.next()?.is_empty() {
        return None;
    }
    Some(EngineInstance {
        luid,
        phys,
        eng,
        pid,
    })
}

fn memory_instance(name: &str) -> Option<(String, u32)> {
    let mut p = name.split('_');
    if p.next()? != "luid" {
        return None;
    }
    let luid = luid_parts(&mut p)?;
    if p.next()? != "phys" {
        return None;
    }
    let phys = p.next()?.parse().ok()?;
    if p.next().is_some() {
        return None;
    }
    Some((luid, phys))
}

pub(super) fn aggregate(entries: impl IntoIterator<Item = (String, f64)>) -> Option<f64> {
    let mut engines = std::collections::HashMap::<String, f64>::new();
    for (engine, value) in entries {
        if value.is_finite() && value >= 0.0 {
            *engines.entry(engine).or_default() += value;
        }
    }
    Some(
        engines
            .values()
            .copied()
            .reduce(f64::max)?
            .clamp(0.0, 100.0),
    )
}

#[derive(Debug, Clone)]
pub(super) struct GpuInfo {
    pub luid: String,
    pub name: String,
    pub vendor_id: u32,
    pub total: Option<u64>,
}

fn luid_key(high: i32, low: u32) -> String {
    format!("0x{:08x}_0x{low:08x}", high as u32)
}

pub(super) fn enumerate_gpus() -> Option<Vec<GpuInfo>> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut result = Vec::new();
        for index in 0.. {
            let adapter = match factory.EnumAdapters1(index) {
                Ok(a) => a,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(_) => return None,
            };
            let Ok(desc) = adapter.GetDesc1() else {
                continue;
            };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            let end = desc
                .Description
                .iter()
                .position(|c| *c == 0)
                .unwrap_or(desc.Description.len());
            let name = String::from_utf16_lossy(&desc.Description[..end]);
            if name.is_empty() {
                continue;
            }
            result.push(GpuInfo {
                luid: luid_key(desc.AdapterLuid.HighPart, desc.AdapterLuid.LowPart),
                name,
                vendor_id: desc.VendorId,
                total: (desc.DedicatedVideoMemory != 0).then_some(desc.DedicatedVideoMemory as u64),
            });
        }
        Some(result)
    }
}

struct Query(PDH_HQUERY);
impl Drop for Query {
    fn drop(&mut self) {
        unsafe {
            let _ = PdhCloseQuery(self.0);
        }
    }
}

pub(super) struct Counter {
    query: Query,
    counter: PDH_HCOUNTER,
}
impl Counter {
    pub fn open(path: &str) -> Option<Self> {
        unsafe {
            let mut query = PDH_HQUERY::default();
            if PdhOpenQueryW(None, 0, &mut query) != 0 {
                return None;
            }
            let query = Query(query);
            let mut counter = PDH_HCOUNTER::default();
            if PdhAddEnglishCounterW(query.0, &HSTRING::from(path), 0, &mut counter) != 0 {
                return None;
            }
            let status = PdhCollectQueryData(query.0);
            if status != 0 && status != PDH_NO_DATA {
                return None;
            }
            Some(Self { query, counter })
        }
    }

    // Names are copied while the PDH-owned strings in the buffer are still alive.
    pub fn sample(&self, large: bool) -> Result<Vec<(String, f64)>, ()> {
        unsafe {
            let status = PdhCollectQueryData(self.query.0);
            if status == PDH_NO_DATA {
                return Ok(Vec::new());
            }
            if status != 0 {
                return Err(());
            }
            struct Buffer(*mut u8, Layout);
            impl Drop for Buffer {
                fn drop(&mut self) {
                    unsafe {
                        dealloc(self.0, self.1);
                    }
                }
            }
            for _ in 0..3 {
                let (mut bytes, mut count) = (0u32, 0u32);
                let status = PdhGetFormattedCounterArrayW(
                    self.counter,
                    if large { PDH_FMT_LARGE } else { PDH_FMT_DOUBLE },
                    &mut bytes,
                    &mut count,
                    None,
                );
                if status == PDH_NO_DATA {
                    return Ok(Vec::new());
                }
                if status != PDH_MORE_DATA && status != 0 {
                    return Err(());
                }
                if bytes == 0 || count == 0 {
                    return Ok(Vec::new());
                }
                let layout = Layout::from_size_align(
                    bytes as usize,
                    std::mem::align_of::<PDH_FMT_COUNTERVALUE_ITEM_W>(),
                )
                .map_err(|_| ())?;
                let buffer = alloc(layout);
                if buffer.is_null() {
                    return Err(());
                }
                let _buffer = Buffer(buffer, layout);
                let mut actual_bytes = bytes;
                let mut actual_count = 0;
                let status = PdhGetFormattedCounterArrayW(
                    self.counter,
                    if large { PDH_FMT_LARGE } else { PDH_FMT_DOUBLE },
                    &mut actual_bytes,
                    &mut actual_count,
                    Some(buffer.cast()),
                );
                if status == PDH_MORE_DATA {
                    continue;
                }
                if status == PDH_NO_DATA {
                    return Ok(Vec::new());
                }
                if status != 0 {
                    return Err(());
                }
                if actual_bytes > bytes
                    || actual_count as usize
                        > bytes as usize / std::mem::size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>()
                {
                    return Err(());
                }
                let items = std::slice::from_raw_parts(
                    buffer.cast::<PDH_FMT_COUNTERVALUE_ITEM_W>(),
                    actual_count as usize,
                );
                let mut values = Vec::new();
                for item in items {
                    if item.szName.is_null() || !matches!(item.FmtValue.CStatus, 0 | 1) {
                        continue;
                    }
                    let mut len = 0;
                    while *item.szName.0.add(len) != 0 {
                        len += 1;
                    }
                    let name =
                        String::from_utf16_lossy(std::slice::from_raw_parts(item.szName.0, len));
                    let value = if large {
                        item.FmtValue.Anonymous.largeValue as f64
                    } else {
                        item.FmtValue.Anonymous.doubleValue
                    };
                    values.push((name, value));
                }
                return Ok(values);
            }
            Ok(Vec::new())
        }
    }
}

#[path = "nvml.rs"]
mod nvml;

pub(super) fn temperatures(gpus: &[GpuInfo]) -> std::collections::HashMap<String, f64> {
    nvml::temperatures(gpus)
}

pub(super) struct GpuPdh {
    pub engine: Option<Counter>,
    pub memory: Option<Counter>,
}
impl GpuPdh {
    pub fn open() -> Self {
        Self {
            engine: Counter::open(ENGINE_PATH),
            memory: Counter::open(MEMORY_PATH),
        }
    }
    pub fn retry_missing(&mut self) {
        if self.engine.is_none() {
            self.engine = Counter::open(ENGINE_PATH);
        }
        if self.memory.is_none() {
            self.memory = Counter::open(MEMORY_PATH);
        }
    }
}

// GPU Adapter Memory is system-wide, unlike GPU Process Memory or DXGI
// QueryVideoMemoryInfo.CurrentUsage (which is scoped to the calling process).
// Ignore duplicate physical instances rather than double-counting them.
pub(super) fn memory_values(values: Vec<(String, f64)>) -> std::collections::HashMap<String, u64> {
    let mut physical = std::collections::HashMap::<(String, u32), u64>::new();
    for (name, value) in values {
        let Some(key) = memory_instance(&name) else {
            continue;
        };
        if !value.is_finite() || value < 0.0 || value >= u64::MAX as f64 {
            continue;
        }
        physical
            .entry(key)
            .and_modify(|v| *v = (*v).max(value as u64))
            .or_insert(value as u64);
    }
    let mut result = std::collections::HashMap::<String, u64>::new();
    for ((luid, _), value) in physical {
        let sum = result.entry(luid).or_default();
        *sum = sum.saturating_add(value);
    }
    result
}

pub(super) fn engine_values(
    values: Vec<(String, f64)>,
) -> (Option<f64>, std::collections::HashMap<String, f64>) {
    let entries: Vec<_> = values
        .into_iter()
        .filter_map(|(name, v)| {
            let p = parse_instance(&name)?;
            Some((p.luid, format!("{}:{}", p.phys, p.eng), v))
        })
        .collect();
    let mut grouped = std::collections::HashMap::<String, Vec<(String, f64)>>::new();
    let mut all = Vec::new();
    for (luid, engine, v) in entries {
        all.push((format!("{luid}:{engine}"), v));
        grouped.entry(luid).or_default().push((engine, v));
    }
    (
        aggregate(all),
        grouped
            .into_iter()
            .filter_map(|(k, v)| Some((k, aggregate(v)?)))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_instances_and_luid() {
        let p =
            parse_instance("pid_42_luid_0x00000000_0x0000abcd_phys_0_eng_3_engtype_3D").unwrap();
        assert_eq!((p.pid, p.phys, p.eng), (42, 0, 3));
        assert_eq!(p.luid, luid_key(0, 0xabcd));
        assert_eq!(
            memory_instance("luid_0x00000000_0x0000abcd_phys_0"),
            Some((p.luid, 0))
        );
        assert!(parse_instance("bad-instance").is_none());
        assert!(memory_instance("luid_bad_0x1_phys_0").is_none());
    }
    #[test]
    fn system_memory_is_not_process_memory_and_duplicates_are_not_summed() {
        let values = vec![
            ("luid_0x0_0x1_phys_0".into(), 100.0),
            ("luid_0x0_0x1_phys_0".into(), 120.0),
            ("luid_0x0_0x1_phys_1".into(), 30.0),
            ("pid_42_luid_0x0_0x1_phys_0".into(), 999.0),
            ("luid_0x0_0x2_phys_0".into(), f64::NAN),
        ];
        let result = memory_values(values);
        assert_eq!(result.get(&luid_key(0, 1)), Some(&150));
        assert!(!result.contains_key(&luid_key(0, 2)));
    }
    #[test]
    fn aggregates_per_adapter_and_ignores_invalid_values() {
        let (total, per) = engine_values(vec![
            ("pid_1_luid_0x0_0x1_phys_0_eng_0_engtype_3D".into(), 20.0),
            ("pid_2_luid_0x0_0x1_phys_0_eng_0_engtype_3D".into(), 30.0),
            ("pid_3_luid_0x0_0x2_phys_0_eng_0_engtype_3D".into(), 80.0),
        ]);
        assert_eq!(total, Some(80.0));
        assert_eq!(per[&luid_key(0, 1)], 50.0);
        assert_eq!(aggregate([("a".into(), f64::NAN)]), None);
        assert_eq!(aggregate([("a".into(), 130.0)]), Some(100.0));
    }
}
