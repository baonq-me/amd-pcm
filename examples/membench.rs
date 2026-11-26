//! Calibration load: read-only, non-temporal write-only, or copy, across all CPUs.
//! Usage: cargo run --release --example membench -- r|w|c [seconds] [GiB]
use std::arch::x86_64::*;
use std::time::Instant;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mode = a.get(1).map(|s| s.as_str()).unwrap_or("r").to_string();
    let secs: f64 = a.get(2).and_then(|s| s.parse().ok()).unwrap_or(10.0);
    let gib: usize = a.get(3).and_then(|s| s.parse().ok()).unwrap_or(8);
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(8);
    let n = gib << 30;
    let chunk = (n / threads) & !63;
    let mut src = vec![1u8; n + 64];
    let mut dst = vec![1u8; n + 64];
    let so = src.as_ptr().align_offset(64);
    let d_off = dst.as_ptr().align_offset(64);
    let sp = unsafe { src.as_mut_ptr().add(so) } as usize;
    let dp = unsafe { dst.as_mut_ptr().add(d_off) } as usize;
    let t0 = Instant::now();
    let mut moved = 0f64;
    while t0.elapsed().as_secs_f64() < secs {
        std::thread::scope(|s| {
            for t in 0..threads {
                let mode = mode.clone();
                s.spawn(move || unsafe { kernel(&mode, sp + t * chunk, dp + t * chunk, chunk) });
            }
        });
        moved += if mode == "c" { 2.0 } else { 1.0 } * (chunk * threads) as f64;
    }
    let el = t0.elapsed().as_secs_f64();
    eprintln!(
        "{mode}: {:.0} MB/s over {:.2}s ({threads} threads, {gib} GiB)",
        moved / el / 1e6,
        el
    );
}

#[target_feature(enable = "avx2")]
unsafe fn kernel(mode: &str, s: usize, d: usize, len: usize) {
    let mut acc = _mm256_setzero_si256();
    let z = _mm256_set1_epi8(3);
    let mut i = 0;
    while i < len {
        let ps = (s + i) as *const __m256i;
        let pd = (d + i) as *mut __m256i;
        match mode {
            "w" => {
                _mm256_stream_si256(pd, z);
                _mm256_stream_si256(pd.add(1), z);
            }
            "c" => {
                _mm256_stream_si256(pd, _mm256_load_si256(ps));
                _mm256_stream_si256(pd.add(1), _mm256_load_si256(ps.add(1)));
            }
            _ => {
                acc = _mm256_add_epi64(acc, _mm256_load_si256(ps));
                acc = _mm256_add_epi64(acc, _mm256_load_si256(ps.add(1)));
            }
        }
        i += 64;
    }
    _mm_sfence();
    std::hint::black_box(acc);
}
