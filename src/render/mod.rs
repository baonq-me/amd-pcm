pub mod bar;
pub mod console;
pub mod csv;
pub mod iio;
pub mod json;
pub mod prom;
pub mod term;

/// Static description of the machine printed above the tables.
#[derive(Debug, Clone, Default)]
pub struct Header {
    pub cpu: String,
    pub gen: String,
    pub backend: String,
    pub mem: String,
    pub populated: String,
    pub channel_map: String,
}

/// Local date/time strings without pulling in chrono.
pub fn local_datetime(ts: f64) -> (String, String) {
    let t = ts as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    let ms = ((ts.fract()) * 1000.0) as u32;
    (
        format!(
            "{:04}-{:02}-{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday
        ),
        format!(
            "{:02}:{:02}:{:02}.{:03}",
            tm.tm_hour, tm.tm_min, tm.tm_sec, ms
        ),
    )
}
