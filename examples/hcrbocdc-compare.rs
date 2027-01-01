//! Run with cargo run --release --features chunkers --example hcrbocdc-compare.
use chunkfs::bench::incremental::chunk_version;
use chunkfs::chunkers::{ChunkerConfig, FastChunker, GearChunker, HcrboChunker, HcrboStats};
use chunkfs::Chunker;
use rand::{RngCore, SeedableRng};
use std::collections::HashSet;
use std::time::Instant;

fn compare<C: Chunker>(
    scenario: &str,
    name: &str,
    base: &[u8],
    edited: &[u8],
    make: impl Fn() -> C,
    stats_of: impl Fn(&C) -> Option<HcrboStats>,
) {
    let mut times = [0; 7];
    let mut old = Vec::new();
    let mut new = Vec::new();
    let mut stats = None;
    for elapsed in &mut times {
        let mut cdc = make();
        old = chunk_version(&mut cdc, base);
        let start = Instant::now();
        new = chunk_version(&mut cdc, edited);
        stats = stats_of(&cdc);
        *elapsed = start.elapsed().as_nanos();
    }
    times.sort_unstable();
    let median = times[times.len() / 2];
    let throughput = edited.len() as f64 / 1048576.0 * 1e9 / median as f64;
    let history: HashSet<_> = old.iter().map(|chunk| &base[chunk.range()]).collect();
    let mut offset = 0;
    let mut reused = 0;
    for chunk in &new {
        assert_eq!(chunk.offset(), offset);
        offset += chunk.length();
        if history.contains(&edited[chunk.range()]) {
            reused += chunk.length();
        }
    }
    assert_eq!(offset, edited.len());
    let dedup = reused as f64 / edited.len() as f64;
    let counters = match stats {
        Some(s) => format!(
            "{},{},{}",
            s.reused_boundaries, s.scanned_bytes, s.hashed_bytes
        ),
        None => ",,".to_owned(),
    };
    println!(
        "{scenario},{name},{},{},{counters},{dedup:.8},{median},{throughput:.2}",
        edited.len(),
        new.len()
    );
}

fn main() {
    let sizes = ChunkerConfig::new(2048, 8192, 65536).unwrap();
    let mut base = vec![0; 16 * 1024 * 1024];
    rand::rngs::StdRng::seed_from_u64(42).fill_bytes(&mut base);
    println!("scenario,algorithm,bytes,chunks,reused_boundaries,scanned_bytes,sha256_bytes,reused_byte_fraction,median_ns,mib_per_second");
    for scenario in ["unchanged", "insert", "delete", "replace"] {
        let mut edited = base.clone();
        let middle = base.len() / 2;
        match scenario {
            "unchanged" => {}
            "insert" => edited.insert(0, 1),
            "delete" => {
                edited.drain(middle..middle + 4096);
            }
            "replace" => {
                for byte in &mut edited[middle..middle + 4096] {
                    *byte ^= 0xff;
                }
            }
            _ => unreachable!(),
        }
        compare(
            scenario,
            "HcrboCDC",
            &base,
            &edited,
            || HcrboChunker::new(sizes),
            |cdc| Some(cdc.last_version_stats()),
        );
        compare(
            scenario,
            "Gear",
            &base,
            &edited,
            || GearChunker::new(sizes.into()).unwrap(),
            |_| None,
        );
        compare(
            scenario,
            "FastCDC",
            &base,
            &edited,
            || FastChunker::new(sizes.into()),
            |_| None,
        );
    }
}
