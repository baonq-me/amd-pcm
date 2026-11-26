//! Per-generation raw event encodings for DRAM traffic.
//!
//! Zen 2/3 Data Fabric (`amd_df`): DramChannelDataController<N>, 64-byte requests.
//!   event = 0x07 | (N << 6)  (N = 0..7; bits above 7 land in config:32-35 via sysfs format)
//!   umask 0x38 = all requests; on Zen 3 we verified (see docs/phase0.md):
//!     0x20 = reads, 0x08 = writes, 0x10 = small residual (partial writes) => writes = 0x18
//! Zen 4/5 UMC (`amd_umc_*`): event 0x0a (CAS commands), rdwrmask 1 = read, 2 = write.

use crate::topology::ZenGen;

pub const DF_MAX_CHANNELS: usize = 8;
pub const DF_UMASK_TOTAL: u64 = 0x38;
pub const DF_UMASK_READ: u64 = 0x20;
pub const DF_UMASK_WRITE: u64 = 0x18;
pub const BYTES_PER_COUNT: f64 = 64.0;

pub const UMC_EVENT_CAS: u64 = 0x0a;
pub const UMC_RDWR_READ: u64 = 0x1;
pub const UMC_RDWR_WRITE: u64 = 0x2;

pub fn df_channel_event(ch: usize) -> u64 {
    0x07 | ((ch as u64) << 6)
}

/// Whether the DF read/write umask split has been validated for this generation.
pub fn df_rw_split_supported(gen: ZenGen) -> bool {
    matches!(gen, ZenGen::Zen3)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn matches_perf_json_aliases() {
        let expect = [0x07, 0x47, 0x87, 0xc7, 0x107, 0x147, 0x187, 0x1c7];
        for (i, e) in expect.iter().enumerate() {
            assert_eq!(df_channel_event(i), *e);
        }
        assert_eq!(DF_UMASK_READ | DF_UMASK_WRITE, DF_UMASK_TOTAL);
    }
}
