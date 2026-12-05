//! Layer B for NVIDIA GPUs: NVML loaded at runtime (`libnvidia-ml.so.1`, no CUDA at build).
//!
//! NVML is only asked for the *direction share* of a GPU's traffic; the IOMMU count fixes
//! the volume. Two NVML sources, chosen per GPU by `NvmlMode`:
//!
//! * throughput samples — `nvmlDeviceGetPcieThroughput` (KB/s over a ~20 ms window, ~3 ms of
//!   CPU per rx+tx pair) every 500 ms, integrated over time. Cheap, and exact enough for
//!   one-way traffic (the minor direction snaps to zero), but noisy for bidirectional
//!   traffic under contention.
//! * field counters — `NVML_FI_DEV_PCIE_COUNT_{TX,RX}_BYTES` (ids 197/198): exact but 32-bit,
//!   wrapping every ~0.15 s at Gen4 x16, so they are polled at a wrap-safe period derived from
//!   the link capacity (~55 ms at Gen4 x16; ~1–2% of a core per GPU).
//!
//! `Auto` (default) samples throughput and switches a GPU to field counters only while its
//! traffic is genuinely bidirectional. GPUs the IOMMU shows as idle are not polled at all
//! (`set_active`).
use crate::pcie::PcieDevice;
use anyhow::{anyhow, bail, Result};
use libloading::{Library, Symbol};
use std::ffi::{c_char, c_int, c_uint, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Handle = *mut c_void;

#[repr(C)]
struct PciInfoV3 {
    bus_id_legacy: [c_char; 16],
    domain: c_uint,
    bus: c_uint,
    device: c_uint,
    pci_device_id: c_uint,
    pci_sub_system_id: c_uint,
    bus_id: [c_char; 32],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FieldValue {
    field_id: c_uint,
    scope_id: c_uint,
    timestamp: i64,
    latency_usec: i64,
    value_type: c_uint,
    nvml_return: c_uint,
    value: u64,
}

const PCIE_UTIL_TX_BYTES: c_uint = 0;
const PCIE_UTIL_RX_BYTES: c_uint = 1;
const FI_PCIE_COUNT_TX_BYTES: c_uint = 197;
const FI_PCIE_COUNT_RX_BYTES: c_uint = 198;
const THROUGHPUT_EVERY: Duration = Duration::from_millis(500);
const MIN_EVERY: Duration = Duration::from_millis(20);
/// Auto: switch to field counters when the minor direction carries more than this share.
const BIDIR_ON: f64 = 0.10;
/// Auto: switch back when it stays below this share for `BIDIR_HOLD` field polls' worth of 2 s.
const BIDIR_OFF: f64 = 0.04;
const BIDIR_HOLD: Duration = Duration::from_secs(2);
const RATE_HEADROOM: f64 = 2.5;
const RATE_FLOOR: f64 = 4e9;

/// How NVML is sampled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NvmlMode {
    #[default]
    Auto,
    /// throughput samples only (lowest overhead)
    Fast,
    /// field counters for every active GPU (exact split, highest overhead)
    Exact,
}
const WRAP: f64 = 4294967296.0;

type FieldFn = unsafe extern "C" fn(Handle, c_int, *mut FieldValue) -> c_int;

struct Api {
    _lib: Library,
    throughput: unsafe extern "C" fn(Handle, c_uint, *mut c_uint) -> c_int,
    fields: Option<FieldFn>,
}

impl Api {
    /// (tx, rx) raw 32-bit counters, or None if unsupported.
    fn read_fields(&self, h: Handle) -> Option<(u32, u32)> {
        let f = self.fields?;
        let mut v = [FieldValue {
            field_id: FI_PCIE_COUNT_TX_BYTES,
            scope_id: 0,
            timestamp: 0,
            latency_usec: 0,
            value_type: 0,
            nvml_return: 0,
            value: 0,
        }; 2];
        v[1].field_id = FI_PCIE_COUNT_RX_BYTES;
        if unsafe { f(h, 2, v.as_mut_ptr()) } != 0 || v[0].nvml_return != 0 || v[1].nvml_return != 0
        {
            return None;
        }
        Some((v[0].value as u32, v[1].value as u32))
    }

    /// (rx, tx) bytes/s from the sampled throughput API.
    fn read_throughput(&self, h: Handle) -> (f64, f64) {
        let (mut tx, mut rx) = (0 as c_uint, 0 as c_uint);
        let ok_tx = unsafe { (self.throughput)(h, PCIE_UTIL_TX_BYTES, &mut tx) } == 0;
        let ok_rx = unsafe { (self.throughput)(h, PCIE_UTIL_RX_BYTES, &mut rx) } == 0;
        // KB/s with 1 KB = 1000 B (cross-checked against the IOMMU counts)
        (
            if ok_rx { rx as f64 * 1e3 } else { 0.0 },
            if ok_tx { tx as f64 * 1e3 } else { 0.0 },
        )
    }
}

/// Per-GPU sampling state inside the thread.
struct Gpu {
    handle: usize,
    /// wrap-safe field-counter period for this GPU's link
    field_every: Duration,
    fields_ok: bool,
    /// currently using field counters
    on_fields: bool,
    last_raw: Option<(u32, u32)>,
    last_poll: Instant,
    next: Instant,
    /// since when the traffic has looked one-way while on field counters
    oneway_since: Option<Instant>,
    /// busier-direction rate seen at the last field poll (bytes/s)
    rate: f64,
}

/// Field-counter poll period: at most one wrap per poll even if the busier direction grows
/// to `RATE_HEADROOM`x its last rate (floor `RATE_FLOOR`), and never faster than the
/// link-capacity bound `fastest`.
fn field_period(rate: f64, fastest: Duration) -> Duration {
    Duration::from_secs_f64(WRAP / (RATE_HEADROOM * rate.max(RATE_FLOOR)))
        .clamp(fastest, THROUGHPUT_EVERY)
}

fn minor_share(rx: f64, tx: f64) -> f64 {
    let (h, d) = super::nvml_estimate(rx, tx);
    if h + d <= 0.0 {
        0.0
    } else {
        h.min(d) / (h + d)
    }
}

pub struct NvmlSource {
    /// sampling strategy in use, for the header / warnings
    pub mode: &'static str,
    /// device index → slot in `cum`
    slot: Vec<Option<usize>>,
    cum: Arc<Mutex<Vec<(f64, f64)>>>,
    active: Arc<Vec<AtomicBool>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

unsafe fn sym<T: Copy>(lib: &Library, name: &[u8]) -> Result<T> {
    let s: Symbol<T> = lib
        .get(name)
        .map_err(|e| anyhow!("{}: {e}", String::from_utf8_lossy(name)))?;
    Ok(*s)
}

impl NvmlSource {
    /// Map NVML GPUs onto `devs` by PCI address and replace their names with NVML's.
    pub fn open(devs: &mut [PcieDevice], mode: NvmlMode) -> Result<Self> {
        let lib = unsafe { Library::new("libnvidia-ml.so.1") }
            .map_err(|e| anyhow!("cannot load libnvidia-ml.so.1 ({e})"))?;
        let (init, count, by_index, pci, name, throughput) = unsafe {
            (
                sym::<unsafe extern "C" fn() -> c_int>(&lib, b"nvmlInit_v2\0")?,
                sym::<unsafe extern "C" fn(*mut c_uint) -> c_int>(
                    &lib,
                    b"nvmlDeviceGetCount_v2\0",
                )?,
                sym::<unsafe extern "C" fn(c_uint, *mut Handle) -> c_int>(
                    &lib,
                    b"nvmlDeviceGetHandleByIndex_v2\0",
                )?,
                sym::<unsafe extern "C" fn(Handle, *mut PciInfoV3) -> c_int>(
                    &lib,
                    b"nvmlDeviceGetPciInfo_v3\0",
                )?,
                sym::<unsafe extern "C" fn(Handle, *mut c_char, c_uint) -> c_int>(
                    &lib,
                    b"nvmlDeviceGetName\0",
                )?,
                sym::<unsafe extern "C" fn(Handle, c_uint, *mut c_uint) -> c_int>(
                    &lib,
                    b"nvmlDeviceGetPcieThroughput\0",
                )?,
            )
        };
        let rc = unsafe { init() };
        if rc != 0 {
            bail!("nvmlInit failed (code {rc})");
        }
        let mut n: c_uint = 0;
        if unsafe { count(&mut n) } != 0 {
            bail!("nvmlDeviceGetCount failed");
        }
        let fields: Option<FieldFn> =
            unsafe { sym::<FieldFn>(&lib, b"nvmlDeviceGetFieldValues\0").ok() };
        let mut slot = vec![None; devs.len()];
        let mut handles: Vec<usize> = Vec::new();
        let mut caps: Vec<f64> = Vec::new();
        for i in 0..n {
            let mut h: Handle = std::ptr::null_mut();
            if unsafe { by_index(i, &mut h) } != 0 {
                continue;
            }
            let mut info: PciInfoV3 = unsafe { std::mem::zeroed() };
            if unsafe { pci(h, &mut info) } != 0 {
                continue;
            }
            let Some(k) = devs.iter().position(|d| {
                d.domain == info.domain
                    && d.bus as c_uint == info.bus
                    && (d.devfn >> 3) as c_uint == info.device
                    && d.devfn & 7 == 0
            }) else {
                continue;
            };
            let mut buf = [0 as c_char; 96];
            if unsafe { name(h, buf.as_mut_ptr(), buf.len() as c_uint) } == 0 {
                let s = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }
                    .to_string_lossy()
                    .to_string();
                devs[k].name = s.trim_start_matches("NVIDIA ").to_string();
            }
            slot[k] = Some(handles.len());
            handles.push(h as usize);
            caps.push(devs[k].capacity_bps().unwrap_or(64e9));
        }
        if handles.is_empty() {
            bail!("NVML reports no GPU matching a discovered PCI device");
        }
        let api = Api {
            _lib: lib,
            throughput,
            fields,
        };
        let now = Instant::now();
        let gpus: Vec<Gpu> = handles
            .iter()
            .zip(&caps)
            .map(|(&h, &cap)| {
                let fields_ok = mode != NvmlMode::Fast && api.read_fields(h as Handle).is_some();
                // NVML counts include ~8% TLP overhead on top of payload: budget 1.25x
                let field_every = Duration::from_secs_f64(0.5 * WRAP / (cap * 1.25))
                    .clamp(MIN_EVERY, THROUGHPUT_EVERY);
                Gpu {
                    handle: h,
                    field_every,
                    fields_ok,
                    on_fields: false,
                    last_raw: None,
                    last_poll: now,
                    next: now,
                    oneway_since: None,
                    rate: 0.0,
                }
            })
            .collect();
        let mode_label = match (mode, gpus.iter().all(|g| g.fields_ok)) {
            (NvmlMode::Fast, _) => "throughput samples",
            (_, false) => "throughput samples (no field counters)",
            (NvmlMode::Exact, true) => "field counters",
            (NvmlMode::Auto, true) => "auto",
        };
        let cum = Arc::new(Mutex::new(vec![(0.0, 0.0); handles.len()]));
        let stop = Arc::new(AtomicBool::new(false));
        let active: Arc<Vec<AtomicBool>> =
            Arc::new((0..handles.len()).map(|_| AtomicBool::new(true)).collect());
        let (c2, s2, a2) = (cum.clone(), stop.clone(), active.clone());
        let thread = std::thread::Builder::new()
            .name("nvml-pcie".into())
            .spawn(move || sample_loop(api, gpus, mode, c2, a2, s2))?;
        Ok(Self {
            mode: mode_label,
            slot,
            cum,
            active,
            stop,
            thread: Some(thread),
        })
    }

    /// Poll device `i` only while it is active (the IOMMU sees DMA from it).
    pub fn set_active(&self, i: usize, on: bool) {
        if let Some(Some(s)) = self.slot.get(i) {
            self.active[*s].store(on, Ordering::Relaxed);
        }
    }

    pub fn has(&self, i: usize) -> bool {
        self.slot.get(i).map(|s| s.is_some()).unwrap_or(false)
    }

    /// (h2d, d2h) = (GPU RX, GPU TX) cumulative bytes.
    pub fn fill(&self, out: &mut [Option<(f64, f64)>]) {
        let cum = self.cum.lock().map(|c| c.clone()).unwrap_or_default();
        for (i, s) in self.slot.iter().enumerate() {
            if let (Some(s), Some(o)) = (s, out.get_mut(i)) {
                if let Some(v) = cum.get(*s) {
                    *o = Some(*v);
                }
            }
        }
    }
}

fn sample_loop(
    api: Api,
    mut gpus: Vec<Gpu>,
    mode: NvmlMode,
    cum: Arc<Mutex<Vec<(f64, f64)>>>,
    active: Arc<Vec<AtomicBool>>,
    stop: Arc<AtomicBool>,
) {
    while !stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        let mut adds = vec![(0.0, 0.0); gpus.len()];
        for (k, g) in gpus.iter_mut().enumerate() {
            if !active[k].load(Ordering::Relaxed) {
                // idle: stop polling; field counters must restart from a fresh baseline
                g.on_fields = false;
                g.last_raw = None;
                g.last_poll = now;
                g.next = now;
                continue;
            }
            if now < g.next {
                continue;
            }
            let h = g.handle as Handle;
            let dt = now.duration_since(g.last_poll).as_secs_f64();
            g.last_poll = now;
            let want_fields = g.fields_ok && (mode == NvmlMode::Exact || g.on_fields);
            if want_fields {
                if let Some((tx, rx)) = api.read_fields(h) {
                    if let Some((ptx, prx)) = g.last_raw {
                        let (drx, dtx) = (rx.wrapping_sub(prx) as f64, tx.wrapping_sub(ptx) as f64);
                        adds[k] = (drx, dtx);
                        g.rate = drx.max(dtx) / dt.max(1e-3);
                        if mode == NvmlMode::Auto {
                            if minor_share(drx, dtx) < BIDIR_OFF {
                                let since = *g.oneway_since.get_or_insert(now);
                                if now.duration_since(since) >= BIDIR_HOLD {
                                    g.on_fields = false;
                                    g.last_raw = None;
                                }
                            } else {
                                g.oneway_since = None;
                            }
                        }
                    }
                    if g.on_fields || mode == NvmlMode::Exact {
                        g.last_raw = Some((tx, rx));
                    }
                }
                g.next = now
                    + if g.on_fields || mode == NvmlMode::Exact {
                        field_period(g.rate, g.field_every)
                    } else {
                        THROUGHPUT_EVERY
                    };
            } else {
                let (rx, tx) = api.read_throughput(h);
                adds[k] = (rx * dt, tx * dt);
                if mode == NvmlMode::Auto && g.fields_ok && minor_share(rx, tx) > BIDIR_ON {
                    g.on_fields = true;
                    g.oneway_since = None;
                    g.last_raw = api.read_fields(h);
                    g.rate = rx.max(tx);
                    g.next = now + field_period(g.rate, g.field_every);
                } else {
                    g.next = now + THROUGHPUT_EVERY;
                }
            }
        }
        if adds.iter().any(|a| a.0 > 0.0 || a.1 > 0.0) {
            if let Ok(mut c) = cum.lock() {
                for (c, a) in c.iter_mut().zip(&adds) {
                    c.0 += a.0;
                    c.1 += a.1;
                }
            }
        }
        let wake = gpus
            .iter()
            .map(|g| g.next)
            .min()
            .unwrap_or(now + THROUGHPUT_EVERY)
            .saturating_duration_since(Instant::now())
            .clamp(Duration::from_millis(5), MIN_EVERY);
        std::thread::sleep(wake);
    }
}

impl Drop for NvmlSource {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
