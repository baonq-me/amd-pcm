//! CSV in pcm-memory column order (Date, Time, per-channel R/W, per-socket, system).
use super::local_datetime;
use crate::sampler::Snapshot;

pub fn header(s: &Snapshot) -> String {
    let mut cols = vec!["Date".to_string(), "Time".to_string()];
    for so in &s.sockets {
        for c in s.channels.iter().filter(|c| c.socket == so.socket) {
            if s.split_rw {
                cols.push(format!("SKT{}Ch{}Read", c.socket, c.channel));
                cols.push(format!("SKT{}Ch{}Write", c.socket, c.channel));
            } else {
                cols.push(format!("SKT{}Ch{}Total", c.socket, c.channel));
            }
        }
        if s.split_rw {
            cols.push(format!("SKT{}Mem Read (MB/s)", so.socket));
            cols.push(format!("SKT{}Mem Write (MB/s)", so.socket));
        }
        cols.push(format!("SKT{}Memory (MB/s)", so.socket));
    }
    if s.split_rw {
        cols.push("System Read".into());
        cols.push("System Write".into());
    }
    cols.push("System Memory".into());
    cols.join(",")
}

pub fn row(s: &Snapshot) -> String {
    let (d, t) = local_datetime(s.timestamp);
    let mut v = vec![d, t];
    let f = |x: f64| format!("{:.2}", x);
    for so in &s.sockets {
        for c in s.channels.iter().filter(|c| c.socket == so.socket) {
            if s.split_rw {
                v.push(f(c.read_mbs.unwrap_or(0.0)));
                v.push(f(c.write_mbs.unwrap_or(0.0)));
            } else {
                v.push(f(c.total_mbs));
            }
        }
        if s.split_rw {
            v.push(f(so.read_mbs.unwrap_or(0.0)));
            v.push(f(so.write_mbs.unwrap_or(0.0)));
        }
        v.push(f(so.total_mbs));
    }
    if s.split_rw {
        v.push(f(s.system_read_mbs.unwrap_or(0.0)));
        v.push(f(s.system_write_mbs.unwrap_or(0.0)));
    }
    v.push(f(s.system_total_mbs));
    v.join(",")
}
