use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::time::Instant;

use cdc_chunkers::SizeParams;
use chunkfs::chunkers::seq::{Config as SeqConfig, OperationMode};
use chunkfs::chunkers::{FastChunker, MiiChunker, RabinChunker, SeqChunker};
use chunkfs::hashers::Sha256Hasher;
use chunkfs::{Chunk, ChunkerRef, Hasher, KB, MB};

const BASE_SIZE: usize = 4 * MB;
const THROUGHPUT_REPEATS: usize = 5;
const OUTPUT_CSV: &str = "experiments/mii/results.csv";

struct DeterministicRng {
    state: u64,
}

impl DeterministicRng {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn fill_bytes(&mut self, len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            let word = self.next_u64().to_le_bytes();
            let take = (len - out.len()).min(word.len());
            out.extend_from_slice(&word[..take]);
        }
        out
    }
}

#[derive(Clone, Copy, Debug)]
enum EditKind {
    Insert,
    Delete,
    Replace,
}

impl EditKind {
    fn as_str(self) -> &'static str {
        match self {
            EditKind::Insert => "insert",
            EditKind::Delete => "delete",
            EditKind::Replace => "replace",
        }
    }
}

#[derive(Clone, Debug)]
struct EditStep {
    version_from: usize,
    version_to: usize,
    kind: EditKind,
    edit_start: usize,
    edit_end: usize,
    inserted_len: usize,
}

impl EditStep {
    fn edited_bytes(&self) -> usize {
        let deleted_len = self.edit_end - self.edit_start;
        deleted_len.max(self.inserted_len).max(1)
    }

    fn net_delta(&self) -> isize {
        let deleted_len = self.edit_end - self.edit_start;
        self.inserted_len as isize - deleted_len as isize
    }
}

fn generate_versions(seed: u64) -> (Vec<u8>, Vec<(EditStep, Vec<u8>)>) {
    let mut rng = DeterministicRng::new(seed);
    let v0 = rng.fill_bytes(BASE_SIZE);

    // Deterministic schedule of localized edits in the interior of the file:
    // (kind, fractional_pos_numerator / 100, size_bytes)
    let schedule = [
        (EditKind::Insert, 25, 256),
        (EditKind::Delete, 50, 128),
        (EditKind::Replace, 75, 512),
        (EditKind::Insert, 40, 1024),
        (EditKind::Delete, 60, 512),
        (EditKind::Replace, 30, 64),
        (EditKind::Insert, 55, 4096),
        (EditKind::Delete, 20, 2048),
    ];

    let mut current = v0.clone();
    let mut steps = Vec::with_capacity(schedule.len());

    for (idx, &(kind, pct, len)) in schedule.iter().enumerate() {
        let pos = (current.len() * pct) / 100;
        let (edit_start, edit_end, inserted_bytes) = match kind {
            EditKind::Insert => (pos, pos, rng.fill_bytes(len)),
            EditKind::Delete => (pos, (pos + len).min(current.len()), Vec::new()),
            EditKind::Replace => {
                let end = (pos + len).min(current.len());
                (pos, end, rng.fill_bytes(end - pos))
            }
        };

        let mut next =
            Vec::with_capacity(current.len() - (edit_end - edit_start) + inserted_bytes.len());
        next.extend_from_slice(&current[..edit_start]);
        next.extend_from_slice(&inserted_bytes);
        next.extend_from_slice(&current[edit_end..]);

        let step = EditStep {
            version_from: idx,
            version_to: idx + 1,
            kind,
            edit_start,
            edit_end,
            inserted_len: inserted_bytes.len(),
        };
        current = next;
        steps.push((step, current.clone()));
    }

    (v0, steps)
}

struct ChunkerSpec {
    name: &'static str,
    family: &'static str,
    factory: fn() -> ChunkerRef,
}

/// Registered algorithms for comparison.
///
/// Extensible to upcoming chunkers (`Gear`, `PCI`) once merged into `chunkfs::chunkers`.
fn chunker_specs() -> Vec<ChunkerSpec> {
    fn mii_pure() -> ChunkerRef {
        MiiChunker::with_interval_len(
            SizeParams {
                min: 0,
                avg: 5480,
                max: 32 * KB,
            },
            7,
        )
        .into()
    }

    fn mii_bounded() -> ChunkerRef {
        MiiChunker::new(SizeParams {
            min: 2 * KB,
            avg: 8 * KB,
            max: 32 * KB,
        })
        .into()
    }

    fn rabin_matched() -> ChunkerRef {
        RabinChunker::new(SizeParams {
            min: 2 * KB,
            avg: 8 * KB,
            max: 32 * KB,
        })
        .into()
    }

    fn fast_matched() -> ChunkerRef {
        FastChunker::new(SizeParams {
            min: 2 * KB,
            avg: 8 * KB,
            max: 32 * KB,
        })
        .into()
    }

    fn seq_matched() -> ChunkerRef {
        SeqChunker::new(
            OperationMode::Increasing,
            SizeParams {
                min: 2 * KB,
                avg: 8 * KB,
                max: 32 * KB,
            },
            SeqConfig::default(),
        )
        .into()
    }

    vec![
        ChunkerSpec {
            name: "MII-pure-h7",
            family: "MII",
            factory: mii_pure,
        },
        ChunkerSpec {
            name: "MII-bounded-h7",
            family: "MII",
            factory: mii_bounded,
        },
        ChunkerSpec {
            name: "RabinCDC",
            family: "BSW",
            factory: rabin_matched,
        },
        ChunkerSpec {
            name: "FastCDC",
            family: "BSW",
            factory: fast_matched,
        },
        ChunkerSpec {
            name: "SeqCDC",
            family: "Extrema",
            factory: seq_matched,
        },
    ]
}

fn chunk_once(chunker: &ChunkerRef, data: &[u8]) -> (Vec<Chunk>, f64) {
    let mut guard = chunker.lock().unwrap();
    let cap = guard.estimate_chunk_count(data);
    let chunks = guard.chunk_data(data, Vec::with_capacity(cap));

    let start = Instant::now();
    for _ in 0..THROUGHPUT_REPEATS {
        let out = guard.chunk_data(data, Vec::with_capacity(cap));
        std::hint::black_box(out);
    }
    let elapsed = start.elapsed().as_secs_f64();
    let total_mib = (data.len() * THROUGHPUT_REPEATS) as f64 / MB as f64;
    let throughput_mbs = total_mib / elapsed.max(1e-9);
    (chunks, throughput_mbs)
}

fn chunk_stats(chunks: &[Chunk]) -> (f64, f64) {
    if chunks.is_empty() {
        return (0.0, 0.0);
    }
    let n = chunks.len() as f64;
    let sum: usize = chunks.iter().map(Chunk::length).sum();
    let avg = sum as f64 / n;
    let var = chunks
        .iter()
        .map(|c| {
            let d = c.length() as f64 - avg;
            d * d
        })
        .sum::<f64>()
        / n;
    (avg, var.sqrt())
}

fn chunk_hashes(data: &[u8], chunks: &[Chunk], hasher: &mut Sha256Hasher) -> HashSet<[u8; 32]> {
    chunks
        .iter()
        .map(|c| hasher.hash(&data[c.range()]))
        .collect()
}

fn interior_boundaries(chunks: &[Chunk], total_len: usize) -> Vec<usize> {
    chunks
        .iter()
        .map(|c| c.offset() + c.length())
        .filter(|&end| end < total_len)
        .collect()
}

/// Fraction of `prev_bounds` strictly outside `[step.edit_start, step.edit_end)` whose
/// offset-adjusted positions appear in `next_bounds`.
fn compute_boundary_stability(
    prev_bounds: &[usize],
    next_bounds: &[usize],
    step: &EditStep,
) -> f64 {
    let next_set: HashSet<usize> = next_bounds.iter().copied().collect();
    let delta = step.net_delta();
    let mut eligible = 0usize;
    let mut preserved = 0usize;

    for &b in prev_bounds {
        if b < step.edit_start {
            eligible += 1;
            if next_set.contains(&b) {
                preserved += 1;
            }
        } else if b >= step.edit_end {
            eligible += 1;
            let shifted = (b as isize + delta) as usize;
            if next_set.contains(&shifted) {
                preserved += 1;
            }
        }
    }

    if eligible == 0 {
        1.0
    } else {
        preserved as f64 / eligible as f64
    }
}

struct Row {
    algorithm: &'static str,
    family: &'static str,
    transition: String,
    edit_kind: &'static str,
    edited_bytes: usize,
    chunk_count: usize,
    avg_chunk_size: f64,
    chunk_size_sd: f64,
    throughput_mbs: f64,
    boundary_stability: f64,
    affected_bytes: usize,
    change_amplification: f64,
    affected_chunks_per_edit: f64,
}

fn main() -> io::Result<()> {
    let (v0, steps) = generate_versions(0x2026_0019_u64);
    let specs = chunker_specs();
    let mut hasher = Sha256Hasher::default();
    let mut rows = Vec::new();

    for spec in &specs {
        let chunker = (spec.factory)();
        let (v0_chunks, _) = chunk_once(&chunker, &v0);
        let mut prev_hashes = chunk_hashes(&v0, &v0_chunks, &mut hasher);
        let mut prev_bounds = interior_boundaries(&v0_chunks, v0.len());

        for (step, next_data) in &steps {
            let (next_chunks, throughput_mbs) = chunk_once(&chunker, next_data);
            let (avg_chunk_size, chunk_size_sd) = chunk_stats(&next_chunks);
            let next_bounds = interior_boundaries(&next_chunks, next_data.len());
            let boundary_stability = compute_boundary_stability(&prev_bounds, &next_bounds, step);

            let mut affected_bytes = 0usize;
            let mut next_hashes = HashSet::with_capacity(next_chunks.len());
            for c in &next_chunks {
                let h = hasher.hash(&next_data[c.range()]);
                if !prev_hashes.contains(&h) {
                    affected_bytes += c.length();
                }
                next_hashes.insert(h);
            }

            let edited_bytes = step.edited_bytes();
            let change_amplification = affected_bytes as f64 / edited_bytes as f64;
            let affected_chunks_per_edit = if avg_chunk_size > 0.0 {
                affected_bytes as f64 / avg_chunk_size
            } else {
                0.0
            };

            rows.push(Row {
                algorithm: spec.name,
                family: spec.family,
                transition: format!("v{}->v{}", step.version_from, step.version_to),
                edit_kind: step.kind.as_str(),
                edited_bytes,
                chunk_count: next_chunks.len(),
                avg_chunk_size,
                chunk_size_sd,
                throughput_mbs,
                boundary_stability,
                affected_bytes,
                change_amplification,
                affected_chunks_per_edit,
            });

            prev_hashes = next_hashes;
            prev_bounds = next_bounds;
        }
    }

    let out_path = Path::new(OUTPUT_CSV);
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut writer = BufWriter::new(File::create(out_path)?);
    writeln!(
        writer,
        "algorithm,family,transition,edit_kind,edited_bytes,chunk_count,avg_chunk_size,chunk_size_sd,throughput_mbs,boundary_stability,affected_bytes,change_amplification,affected_chunks_per_edit"
    )?;
    for r in &rows {
        writeln!(
            writer,
            "{},{},{},{},{},{},{:.2},{:.2},{:.2},{:.6},{},{:.2},{:.4}",
            r.algorithm,
            r.family,
            r.transition,
            r.edit_kind,
            r.edited_bytes,
            r.chunk_count,
            r.avg_chunk_size,
            r.chunk_size_sd,
            r.throughput_mbs,
            r.boundary_stability,
            r.affected_bytes,
            r.change_amplification,
            r.affected_chunks_per_edit,
        )?;
    }
    writer.flush()?;

    println!(
        "{:<16} {:<7} {:>8} {:>8} {:>10} {:>10} {:>11} {:>10} {:>11}",
        "Algorithm",
        "Family",
        "Avg(B)",
        "SD(B)",
        "MiB/s",
        "BndStab",
        "AffBytes",
        "ChgAmp",
        "AffChunks"
    );
    for spec in &specs {
        let alg_rows: Vec<&Row> = rows.iter().filter(|r| r.algorithm == spec.name).collect();
        let n = alg_rows.len() as f64;
        let mean = |f: fn(&Row) -> f64| alg_rows.iter().map(|r| f(r)).sum::<f64>() / n;
        println!(
            "{:<16} {:<7} {:>8.1} {:>8.1} {:>10.1} {:>10.5} {:>11.1} {:>10.2} {:>11.3}",
            spec.name,
            spec.family,
            mean(|r| r.avg_chunk_size),
            mean(|r| r.chunk_size_sd),
            mean(|r| r.throughput_mbs),
            mean(|r| r.boundary_stability),
            mean(|r| r.affected_bytes as f64),
            mean(|r| r.change_amplification),
            mean(|r| r.affected_chunks_per_edit),
        );
    }
    println!("\nSaved CSV report to {OUTPUT_CSV}");

    Ok(())
}
