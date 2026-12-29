mod gpu;

use crate::Msg;
use std::{
    collections::HashMap,
    sync::{mpsc, Mutex, OnceLock},
    thread,
    time::{Duration, Instant},
};
use tao::event_loop::EventLoopProxy;
use windows::Win32::{
    Foundation::FILETIME,
    NetworkManagement::{
        IpHelper::{FreeMibTable, GetIfTable2, IF_TYPE_SOFTWARE_LOOPBACK, MIB_IF_TABLE2},
        Ndis::IfOperStatusUp,
    },
    System::{
        Power::{CallNtPowerInformation, ProcessorInformation, PROCESSOR_POWER_INFORMATION},
        SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
        Threading::GetSystemTimes,
    },
};

enum Command {
    Configure(bool, u64),
    Select(Option<u64>),
}

static CONFIG_TX: OnceLock<Mutex<mpsc::Sender<Command>>> = OnceLock::new();

// LUIDs travel as decimal strings to avoid JavaScript's 53-bit integer limit.
fn select_command(value: &str) -> Option<Option<u64>> {
    if value == "auto" {
        Some(None)
    } else {
        value.parse().ok().map(Some)
    }
}

pub fn select_network(value: &str) -> bool {
    let Some(selection) = select_command(value) else {
        return false;
    };
    if let Some(tx) = CONFIG_TX.get() {
        return tx.lock().unwrap().send(Command::Select(selection)).is_ok();
    }
    false
}

pub fn configure(enabled: bool, interval_ms: u64) {
    if let Some(tx) = CONFIG_TX.get() {
        let _ = tx
            .lock()
            .unwrap()
            .send(Command::Configure(enabled, interval_ms.clamp(250, 10_000)));
    }
}

fn filetime(t: FILETIME) -> u64 {
    ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64
}

// Windows reports per-processor CurrentMhz, not an instantaneous clock measurement.
fn mean_frequency(rows: &[PROCESSOR_POWER_INFORMATION]) -> Option<f64> {
    if rows.is_empty() || rows.iter().any(|r| r.CurrentMhz == 0) {
        return None;
    }
    Some(rows.iter().map(|r| r.CurrentMhz as f64).sum::<f64>() / rows.len() as f64)
}

fn cpu_frequency() -> Option<f64> {
    use windows::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
    unsafe {
        let mut info = SYSTEM_INFO::default();
        GetSystemInfo(&mut info);
        let count = info.dwNumberOfProcessors as usize;
        let bytes = count.checked_mul(std::mem::size_of::<PROCESSOR_POWER_INFORMATION>())?;
        if count == 0 || count > 65536 {
            return None;
        }
        let mut rows = vec![PROCESSOR_POWER_INFORMATION::default(); count];
        let status = CallNtPowerInformation(
            ProcessorInformation,
            None,
            0,
            Some(rows.as_mut_ptr().cast()),
            u32::try_from(bytes).ok()?,
        );
        if status.0 < 0 {
            return None;
        }
        mean_frequency(&rows)
    }
}

fn cpu_times() -> Option<(u64, u64, u64)> {
    let (mut idle, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    unsafe {
        GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).ok()?;
    }
    Some((filetime(idle), filetime(kernel), filetime(user)))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Adapter {
    luid: u64,
    name: String,
    hardware: bool,
    rx: u64,
    tx: u64,
    receive_speed: u64,
    transmit_speed: u64,
}

fn network_adapters() -> Option<Vec<Adapter>> {
    let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
    if unsafe { GetIfTable2(&mut table) }.is_err() || table.is_null() {
        return None;
    }
    let adapters = unsafe {
        let rows =
            std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize);
        let adapters = rows
            .iter()
            .filter(|row| row.Type != IF_TYPE_SOFTWARE_LOOPBACK && row.OperStatus == IfOperStatusUp)
            .map(|row| Adapter {
                luid: row.InterfaceLuid.Value,
                name: String::from_utf16_lossy(
                    &row.Alias[..row
                        .Alias
                        .iter()
                        .position(|c| *c == 0)
                        .unwrap_or(row.Alias.len())],
                ),
                hardware: row.InterfaceAndOperStatusFlags._bitfield & 1 != 0,
                rx: row.InOctets,
                tx: row.OutOctets,
                receive_speed: row.ReceiveLinkSpeed,
                transmit_speed: row.TransmitLinkSpeed,
            })
            .collect();
        FreeMibTable(table.cast());
        adapters
    };
    Some(adapters)
}

fn chosen_adapter<'a>(
    adapters: &'a [Adapter],
    previous: &HashMap<u64, (u64, u64)>,
    selection: Option<u64>,
) -> Option<&'a Adapter> {
    match selection {
        Some(luid) => adapters.iter().find(|a| a.luid == luid),
        None => adapters.iter().filter(|a| a.hardware).max_by_key(|a| {
            let delta = previous.get(&a.luid).map_or(0, |&(rx, tx)| {
                a.rx.checked_sub(rx)
                    .zip(a.tx.checked_sub(tx))
                    .map_or(0, |(r, t)| r.saturating_add(t))
            });
            (delta, std::cmp::Reverse(a.luid))
        }),
    }
}

fn adapter_rates(
    previous: &mut HashMap<u64, (u64, u64)>,
    adapters: &[Adapter],
    selected: Option<u64>,
    elapsed: f64,
) -> Option<(u64, f64, f64)> {
    let current: HashMap<_, _> = adapters.iter().map(|a| (a.luid, (a.rx, a.tx))).collect();
    let result = chosen_adapter(adapters, previous, selected).and_then(|a| {
        let (rx, tx) = network_rates(previous.get(&a.luid).copied(), Some((a.rx, a.tx)), elapsed)?;
        Some((a.luid, rx, tx))
    });
    *previous = current;
    result
}

fn network_percent(rx: f64, tx: f64, receive_speed: u64, transmit_speed: u64) -> Option<f64> {
    if receive_speed == 0 || transmit_speed == 0 {
        return None;
    }
    let rx_util = rx * 8.0 * 100.0 / receive_speed as f64;
    let tx_util = tx * 8.0 * 100.0 / transmit_speed as f64;
    Some(rx_util.max(tx_util).clamp(0.0, 100.0))
}

fn cpu_percent(prev: Option<(u64, u64, u64)>, now: Option<(u64, u64, u64)>) -> Option<f64> {
    let (p, n) = (prev?, now?);
    let total = n.1.checked_sub(p.1)?.checked_add(n.2.checked_sub(p.2)?)?;
    let idle = n.0.checked_sub(p.0)?;
    if total == 0 || idle > total {
        return None;
    }
    Some((total - idle) as f64 * 100.0 / total as f64)
}

fn network_rates(
    prev: Option<(u64, u64)>,
    now: Option<(u64, u64)>,
    elapsed: f64,
) -> Option<(f64, f64)> {
    let (p, n) = (prev?, now?);
    if elapsed <= 0.0 {
        return None;
    }
    Some((
        n.0.checked_sub(p.0)? as f64 / elapsed,
        n.1.checked_sub(p.1)? as f64 / elapsed,
    ))
}

pub fn start(proxy: EventLoopProxy<Msg>) {
    let (tx, rx) = mpsc::channel();
    if CONFIG_TX.set(Mutex::new(tx)).is_err() {
        return;
    }
    thread::Builder::new().name("system-monitor".into()).spawn(move || {
        let (mut enabled, mut interval_ms) = (false, 1000u64);
        let (mut prev_cpu, mut prev_adapters) = (None, HashMap::new());
        let mut selected_luid = None;
        let (mut gpu, mut gpu_retry_at, mut gpu_backoff) = (None, Instant::now(), Duration::from_secs(1));
        let mut last = Instant::now();
        loop {
            if !enabled {
                let Ok(command) = rx.recv() else { break };
                match command {
                    Command::Configure(on, ms) => { enabled = on; interval_ms = ms; }
                    Command::Select(selection) => selected_luid = selection,
                }
            } else {
                let now = Instant::now();
                let cpu = cpu_times();
                let frequency = cpu_frequency();
                let adapters = network_adapters().unwrap_or_default();
                let elapsed = now.duration_since(last).as_secs_f64();
                let current = chosen_adapter(&adapters, &prev_adapters, selected_luid);
                let adapter_list: Vec<_> = adapters.iter().map(|a| {
                    let rates = network_rates(prev_adapters.get(&a.luid).copied(), Some((a.rx, a.tx)), elapsed);
                    serde_json::json!({"luid":a.luid.to_string(),"name":a.name,"hardware":a.hardware,"rx":rates.map(|r| r.0),"tx":rates.map(|r| r.1)})
                }).collect();
                let rates = adapter_rates(&mut prev_adapters, &adapters, selected_luid, elapsed);
                if Instant::now() >= gpu_retry_at {
                    let counters = gpu.get_or_insert_with(gpu::GpuPdh::open);
                    counters.retry_missing();
                    gpu_retry_at = Instant::now() + gpu_backoff;
                    gpu_backoff = (gpu_backoff * 2).min(Duration::from_secs(60));
                }
                let engine_sample = gpu.as_ref().and_then(|g| g.engine.as_ref()).map(|c| c.sample(false));
                let memory_sample = gpu.as_ref().and_then(|g| g.memory.as_ref()).map(|c| c.sample(true));
                let failed = engine_sample.as_ref().is_some_and(|r| r.is_err()) || memory_sample.as_ref().is_some_and(|r| r.is_err());
                let engines = engine_sample.and_then(Result::ok);
                let memory = memory_sample.and_then(Result::ok);
                let (gpu_value, gpu_per_adapter) = engines.map(gpu::engine_values).unwrap_or_default();
                let gpu_memory = gpu::memory_values(memory.unwrap_or_default());
                let gpu_list = gpu::enumerate_gpus().map(|adapters| {
                    let temperatures = gpu::temperatures(&adapters);
                    adapters.into_iter().map(|adapter| {
                        let used = gpu_memory.get(&adapter.luid).copied();
                        serde_json::json!({"name":adapter.name,"usage":gpu_per_adapter.get(&adapter.luid).copied(),"temperatureC":temperatures.get(&adapter.luid).copied(),"dedicatedVramUsed":used,"dedicatedVramTotal":adapter.total})
                    }).collect::<Vec<_>>()
                });
                if failed {
                    gpu = None;
                    gpu_retry_at = Instant::now() + gpu_backoff;
                    gpu_backoff = (gpu_backoff * 2).min(Duration::from_secs(60));
                } else if gpu.as_ref().is_some_and(|g| g.engine.is_some() && g.memory.is_some()) {
                    gpu_backoff = Duration::from_secs(1);
                }
                let mut mem = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
                let ram = unsafe { GlobalMemoryStatusEx(&mut mem).ok() }.map(|_| (mem.ullTotalPhys, mem.ullTotalPhys.saturating_sub(mem.ullAvailPhys)));
                let json = serde_json::json!({"cpu":cpu_percent(prev_cpu, cpu), "cpuFrequencyMhz":frequency, "gpus":gpu_list, "gpu":gpu_value, "ramUsed":ram.map(|r| r.1), "ramTotal":ram.map(|r| r.0), "rx":rates.map(|r| r.1), "tx":rates.map(|r| r.2), "networkAdapters":adapter_list,"networkSelection":selected_luid.map_or_else(|| "auto".to_string(), |id| id.to_string()),"networkSelected":current.map(|a| a.luid.to_string()),"netPercent":current.and_then(|a| rates.and_then(|(_, rx, tx)| network_percent(rx, tx, a.receive_speed, a.transmit_speed)))});
                if proxy.send_event(Msg::SystemMonitor(json)).is_err() { break; }
                prev_cpu = cpu; last = now;
                match rx.recv_timeout(Duration::from_millis(interval_ms)) {
                    Ok(Command::Configure(on, ms)) => {
                        enabled = on; interval_ms = ms; prev_cpu = None; prev_adapters.clear(); last = Instant::now();
                        if !on {
                            gpu = None;
                            gpu_retry_at = Instant::now();
                            gpu_backoff = Duration::from_secs(1);
                        }
                    }
                    Ok(Command::Select(selection)) => selected_luid = selection,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        }
    }).expect("start system monitor worker");
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frequency_requires_complete_nonzero_processor_data() {
        assert_eq!(
            mean_frequency(&[
                PROCESSOR_POWER_INFORMATION {
                    CurrentMhz: 2000,
                    ..Default::default()
                },
                PROCESSOR_POWER_INFORMATION {
                    CurrentMhz: 3000,
                    ..Default::default()
                }
            ]),
            Some(2500.0)
        );
        assert_eq!(
            mean_frequency(&[
                PROCESSOR_POWER_INFORMATION {
                    CurrentMhz: 2000,
                    ..Default::default()
                },
                PROCESSOR_POWER_INFORMATION::default()
            ]),
            None
        );
        assert_eq!(mean_frequency(&[]), None);
    }

    #[test]
    fn cpu_uses_idle_in_kernel_total() {
        assert_eq!(
            cpu_percent(Some((10, 20, 10)), Some((20, 40, 20))),
            Some(100.0 * 20.0 / 30.0)
        );
        assert_eq!(cpu_percent(None, Some((1, 2, 3))), None);
    }
    #[test]
    fn percent_uses_directional_link_speeds_and_requires_capacity() {
        assert_eq!(network_percent(125_000.0, 250_000.0, 10_000_000, 4_000_000), Some(50.0));
        assert_eq!(network_percent(1_250_000.0, 0.0, 10_000_000, 4_000_000), Some(100.0));
        assert_eq!(network_percent(2_500_000.0, 0.0, 10_000_000, 4_000_000), Some(100.0));
        assert_eq!(network_percent(0.0, 0.0, 0, 4_000_000), None);
        assert_eq!(network_percent(0.0, 0.0, 10_000_000, 0), None);
        assert_eq!(network_percent(0.0, 0.0, 10_000_000, 4_000_000), Some(0.0));
    }

    #[test]
    fn rates_require_valid_deltas() {
        assert_eq!(
            network_rates(Some((10, 20)), Some((30, 60)), 2.0),
            Some((10.0, 20.0))
        );
        assert_eq!(network_rates(Some((10, 20)), Some((1, 60)), 2.0), None);
    }

    #[test]
    fn selection_is_stable_across_reordering_and_hotplug() {
        let mut previous = HashMap::new();
        let a = Adapter {
            luid: 11,
            name: "a".into(),
            hardware: true,
            rx: 100,
            tx: 50,
            ..Default::default()
        };
        let b = Adapter {
            luid: 22,
            name: "b".into(),
            hardware: true,
            rx: 500,
            tx: 300,
            ..Default::default()
        };
        assert_eq!(
            adapter_rates(&mut previous, &[a.clone(), b.clone()], Some(11), 1.0),
            None
        );
        let a2 = Adapter {
            rx: 150,
            tx: 70,
            ..a.clone()
        };
        let b2 = Adapter {
            rx: 900,
            tx: 600,
            ..b
        };
        assert_eq!(
            adapter_rates(&mut previous, &[b2, a2], Some(11), 2.0),
            Some((11, 25.0, 10.0))
        );
        assert_eq!(
            chosen_adapter(
                &[Adapter {
                    luid: 33,
                    name: "virtual".into(),
                    hardware: false,
                    rx: 9,
                    tx: 9,
                    ..Default::default()
                }],
                &previous,
                None
            ),
            None
        );
        assert_eq!(adapter_rates(&mut previous, &[], Some(11), 1.0), None);
        let appeared = Adapter {
            luid: 11,
            name: "a".into(),
            hardware: true,
            rx: 999,
            tx: 999,
            ..Default::default()
        };
        assert_eq!(
            adapter_rates(&mut previous, &[appeared], Some(11), 1.0),
            None
        );
    }

    #[test]
    fn auto_chooses_hardware_adapter_with_greatest_delta() {
        let previous = HashMap::from([(1, (100, 100)), (2, (100, 100))]);
        let adapters = [
            Adapter {
                luid: 1,
                name: "physical".into(),
                hardware: true,
                rx: 200,
                tx: 100,
                ..Default::default()
            },
            Adapter {
                luid: 2,
                name: "virtual".into(),
                hardware: false,
                rx: 900,
                tx: 900,
                ..Default::default()
            },
        ];
        assert_eq!(
            chosen_adapter(&adapters, &previous, None).map(|a| a.luid),
            Some(1)
        );
        assert!(select_command("auto").is_some());
        assert_eq!(select_command("123"), Some(Some(123)));
        assert_eq!(select_command("bad"), None);
    }
}
