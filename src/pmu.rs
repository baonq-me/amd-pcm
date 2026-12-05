//! sysfs PMU discovery, `format/` field encoding and a thin perf_event_open wrapper.
use anyhow::{anyhow, bail, Context, Result};
use perf_event_open_sys as sys;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

pub const SYSFS_PMU: &str = "/sys/bus/event_source/devices";

/// One `format/<field>` description, e.g. `config:0-7,32-35,59-60`.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldFormat {
    pub word: String,
    pub ranges: Vec<(u32, u32)>, // inclusive (lo, hi)
}

impl FieldFormat {
    pub fn parse(s: &str) -> Result<Self> {
        let s = s.trim();
        let (word, bits) = s
            .split_once(':')
            .ok_or_else(|| anyhow!("bad format '{s}'"))?;
        let mut ranges = Vec::new();
        for part in bits.split(',') {
            let (lo, hi) = match part.split_once('-') {
                Some((a, b)) => (a.parse()?, b.parse()?),
                None => {
                    let v: u32 = part.parse()?;
                    (v, v)
                }
            };
            if hi < lo || hi > 63 {
                bail!("bad bit range '{part}'");
            }
            ranges.push((lo, hi));
        }
        Ok(Self {
            word: word.to_string(),
            ranges,
        })
    }

    /// Scatter `value` into the bit ranges (low bits of value fill the first range first).
    pub fn encode(&self, mut value: u64) -> Result<u64> {
        let mut out = 0u64;
        for &(lo, hi) in &self.ranges {
            let width = hi - lo + 1;
            let mask = if width == 64 {
                u64::MAX
            } else {
                (1u64 << width) - 1
            };
            out |= (value & mask) << lo;
            value = if width == 64 { 0 } else { value >> width };
        }
        if value != 0 {
            bail!("value does not fit in format field");
        }
        Ok(out)
    }
}

/// A PMU as exposed under /sys/bus/event_source/devices/<name>.
#[derive(Debug, Clone)]
pub struct Pmu {
    pub name: String,
    pub type_id: u32,
    pub cpumask: Vec<usize>,
    pub formats: HashMap<String, FieldFormat>,
}

impl Pmu {
    pub fn load(name: &str) -> Result<Self> {
        Self::load_from(Path::new(SYSFS_PMU), name)
    }

    pub fn load_from(root: &Path, name: &str) -> Result<Self> {
        let dir = root.join(name);
        let type_id = fs::read_to_string(dir.join("type"))
            .with_context(|| format!("PMU '{name}' not found (is amd_uncore loaded?)"))?
            .trim()
            .parse()?;
        let cpumask = fs::read_to_string(dir.join("cpumask"))
            .map(|s| parse_cpulist(&s))
            .unwrap_or_default();
        let mut formats = HashMap::new();
        if let Ok(rd) = fs::read_dir(dir.join("format")) {
            for e in rd.flatten() {
                let f = e.file_name().to_string_lossy().to_string();
                if let Ok(txt) = fs::read_to_string(e.path()) {
                    if let Ok(ff) = FieldFormat::parse(&txt) {
                        formats.insert(f, ff);
                    }
                }
            }
        }
        Ok(Self {
            name: name.to_string(),
            type_id,
            cpumask,
            formats,
        })
    }

    /// Build `[config, config1, config2]` from named fields that may live in any config word
    /// (e.g. amd_iommu keeps `devid`/`devid_mask` in config1).
    pub fn config_words(&self, fields: &[(&str, u64)]) -> Result<[u64; 3]> {
        let mut w = [0u64; 3];
        for (k, v) in fields {
            let f = self
                .formats
                .get(*k)
                .ok_or_else(|| anyhow!("PMU {} has no format field '{k}'", self.name))?;
            let i = match f.word.as_str() {
                "config" => 0,
                "config1" => 1,
                "config2" => 2,
                o => bail!("field {k} lives in unknown word {o}"),
            };
            w[i] |= f.encode(*v)?;
        }
        Ok(w)
    }

    /// Build `config` from named fields, e.g. [("event", 0x147), ("umask", 0x20)].
    pub fn config(&self, fields: &[(&str, u64)]) -> Result<u64> {
        let mut cfg = 0u64;
        for (k, v) in fields {
            let f = self
                .formats
                .get(*k)
                .ok_or_else(|| anyhow!("PMU {} has no format field '{k}'", self.name))?;
            if f.word != "config" {
                bail!("field {k} lives in {}, only config is supported", f.word);
            }
            cfg |= f.encode(*v)?;
        }
        Ok(cfg)
    }
}

pub fn list_pmus(prefix: &str) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(SYSFS_PMU)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|n| n.starts_with(prefix))
                .collect()
        })
        .unwrap_or_default();
    v.sort_by_key(|n| natural_key(n));
    v
}

fn natural_key(s: &str) -> (String, u64) {
    let digits: String = s.chars().rev().take_while(|c| c.is_ascii_digit()).collect();
    let n = digits
        .chars()
        .rev()
        .collect::<String>()
        .parse()
        .unwrap_or(0);
    (
        s.trim_end_matches(|c: char| c.is_ascii_digit()).to_string(),
        n,
    )
}

/// Parse "0-3,8,10-11" into a list of CPU ids.
pub fn parse_cpulist(s: &str) -> Vec<usize> {
    let mut v = Vec::new();
    for part in s.trim().split(',').filter(|p| !p.is_empty()) {
        if let Some((a, b)) = part.split_once('-') {
            if let (Ok(a), Ok(b)) = (a.parse::<usize>(), b.parse::<usize>()) {
                v.extend(a..=b);
            }
        } else if let Ok(a) = part.parse() {
            v.push(a);
        }
    }
    v
}

pub fn cpu_package(cpu: usize) -> usize {
    let p: PathBuf =
        format!("/sys/devices/system/cpu/cpu{cpu}/topology/physical_package_id").into();
    fs::read_to_string(p)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

/// Raw reading of one counting event.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Reading {
    pub value: u64,
    pub enabled: u64,
    pub running: u64,
}

/// A system-wide counting event bound to one CPU (uncore PMUs require cpu >= 0, pid = -1).
pub struct PerfCounter {
    fd: i32,
}

impl PerfCounter {
    pub fn open(type_id: u32, config: u64, cpu: usize) -> Result<Self> {
        Self::open_words(type_id, [config, 0, 0], cpu)
    }

    /// Open with config, config1 and config2 (config1/2 are the `bp_addr`/`bp_len` unions).
    pub fn open_words(type_id: u32, words: [u64; 3], cpu: usize) -> Result<Self> {
        let config = words[0];
        let mut attr: sys::bindings::perf_event_attr = unsafe { std::mem::zeroed() };
        attr.type_ = type_id;
        attr.size = std::mem::size_of::<sys::bindings::perf_event_attr>() as u32;
        attr.config = config;
        attr.__bindgen_anon_3.config1 = words[1];
        attr.__bindgen_anon_4.config2 = words[2];
        attr.read_format = (sys::bindings::PERF_FORMAT_TOTAL_TIME_ENABLED
            | sys::bindings::PERF_FORMAT_TOTAL_TIME_RUNNING) as u64;
        attr.set_disabled(1);
        let fd = unsafe {
            sys::perf_event_open(
                &mut attr,
                -1,
                cpu as i32,
                -1,
                sys::bindings::PERF_FLAG_FD_CLOEXEC as _,
            )
        };
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            let exe = std::env::current_exe()
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .unwrap_or_else(|| "amd-pcm-memory".into());
            let hint = match err.raw_os_error() {
                Some(libc::EACCES) | Some(libc::EPERM) => format!(
                    " — run as root, or `sudo setcap cap_perfmon+ep $(which {exe})`, or lower /proc/sys/kernel/perf_event_paranoid \
                     (inside a container the host must allow perf_event_open)"
                ),
                Some(libc::ENOENT) | Some(libc::EINVAL) => " — event not supported by this PMU".into(),
                Some(libc::EBUSY) => " — counters busy (another profiler is using them)".into(),
                _ => String::new(),
            };
            bail!("perf_event_open(type={type_id}, config={config:#x}, cpu={cpu}) failed: {err}{hint}");
        }
        Ok(Self { fd })
    }

    pub fn enable(&self) -> Result<()> {
        if unsafe { sys::ioctls::ENABLE(self.fd, 0) } < 0 {
            bail!("PERF_EVENT_IOC_ENABLE: {}", std::io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn disable(&self) -> Result<()> {
        if unsafe { sys::ioctls::DISABLE(self.fd, 0) } < 0 {
            bail!(
                "PERF_EVENT_IOC_DISABLE: {}",
                std::io::Error::last_os_error()
            );
        }
        Ok(())
    }

    pub fn read(&self) -> Result<Reading> {
        let mut buf = [0u64; 3];
        let n = unsafe { libc::read(self.fd, buf.as_mut_ptr() as *mut libc::c_void, 24) };
        if n != 24 {
            bail!("read perf counter: {}", std::io::Error::last_os_error());
        }
        Ok(Reading {
            value: buf[0],
            enabled: buf[1],
            running: buf[2],
        })
    }
}

impl Drop for PerfCounter {
    fn drop(&mut self) {
        unsafe { libc::close(self.fd) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn df_event_encoding_matches_perf() {
        // amd_df on Zen3: event=config:0-7,32-35,59-60  umask=config:8-15
        let ev = FieldFormat::parse("config:0-7,32-35,59-60").unwrap();
        let um = FieldFormat::parse("config:8-15").unwrap();
        assert_eq!(ev.encode(0x07).unwrap(), 0x07);
        assert_eq!(ev.encode(0x147).unwrap(), 0x47 | (1 << 32));
        assert_eq!(ev.encode(0x1c7).unwrap(), 0xc7 | (1 << 32));
        assert_eq!(ev.encode(0x7c7).unwrap(), 0xc7 | (7 << 32));
        assert_eq!(um.encode(0x38).unwrap(), 0x3800);
        assert!(um.encode(0x100).is_err());
    }

    #[test]
    fn cpulist() {
        assert_eq!(parse_cpulist("0\n"), vec![0]);
        assert_eq!(parse_cpulist("0,24-26"), vec![0, 24, 25, 26]);
    }
}
