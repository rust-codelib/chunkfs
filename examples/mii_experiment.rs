use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::time::Instant;

use cdc_chunkers::SizeParams;
use chunkfs::chunkers::seq::{Config as SeqConfig, OperationMode};
use chunkfs::chunkers::{
    FastChunker, MiiChunker, QuickCdcConfig, QuickChunker, RabinChunker, SeqChunker,
};
use chunkfs::hashers::Sha256Hasher;
use chunkfs::{Chunk, ChunkerRef, Hasher, KB, MB};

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
struct EditSpan {
    kind: EditKind,
    /// Inclusive-start, exclusive-end range in the previous version `v(i)`.
    edit_start: usize,
    edit_end: usize,
    inserted_len: usize,
}

impl EditSpan {
    fn edited_bytes(&self) -> usize {
        (self.edit_end - self.edit_start).max(self.inserted_len)
    }

    fn net_delta(&self) -> isize {
        self.inserted_len as isize - (self.edit_end - self.edit_start) as isize
    }
}

#[derive(Clone, Debug)]
struct VersionStep {
    regime: &'static str,
    version_from: usize,
    version_to: usize,
    edit_summary: &'static str,
    /// Sorted, strictly disjoint edit spans in `v(i)`.
    edits: Vec<EditSpan>,
}

impl VersionStep {
    fn total_edited_bytes(&self) -> usize {
        self.edits
            .iter()
            .map(EditSpan::edited_bytes)
            .sum::<usize>()
            .max(1)
    }
}

fn apply_disjoint_edits(
    base: &[u8],
    specs: &[(EditKind, usize, usize)],
    rng: &mut DeterministicRng,
) -> (Vec<EditSpan>, Vec<u8>) {
    // Specs must have non-overlapping `pos` in ascending order.
    let mut sorted = specs.to_vec();
    sorted.sort_by_key(|&(_, pos, _)| pos);

    let mut spans = Vec::with_capacity(sorted.len());
    let mut out = Vec::with_capacity(base.len());
    let mut cursor = 0usize;

    for (kind, pos, len) in sorted {
        let start = pos.max(cursor).min(base.len());
        let (edit_end, inserted) = match kind {
            EditKind::Insert => (start, rng.fill_bytes(len)),
            EditKind::Delete => (start.saturating_add(len).min(base.len()), Vec::new()),
            EditKind::Replace => {
                let end = start.saturating_add(len).min(base.len());
                (end, rng.fill_bytes(end - start))
            }
        };

        out.extend_from_slice(&base[cursor..start]);
        out.extend_from_slice(&inserted);
        spans.push(EditSpan {
            kind,
            edit_start: start,
            edit_end,
            inserted_len: inserted.len(),
        });
        cursor = edit_end;
    }

    out.extend_from_slice(&base[cursor..]);
    (spans, out)
}

fn generate_regime_single_256k(seed: u64) -> (Vec<u8>, Vec<(VersionStep, Vec<u8>)>) {
    let mut rng = DeterministicRng::new(seed);
    let v0 = rng.fill_bytes(256 * KB);
    let mut current = v0.clone();
    let mut steps = Vec::with_capacity(20);

    let sizes = [64, 128, 256, 512, 1024, 2048, 4096];
    for idx in 0..20 {
        let kind = match idx % 3 {
            0 => EditKind::Insert,
            1 => EditKind::Delete,
            _ => EditKind::Replace,
        };
        let len = sizes[idx % sizes.len()];
        // Deterministic interior positions sweeping 15%..85% of the buffer.
        let pct = 15 + ((idx * 19 + 7) % 70);
        let pos = (current.len() * pct) / 100;
        let (edits, next) = apply_disjoint_edits(&current, &[(kind, pos, len)], &mut rng);
        let edit_summary = edits[0].kind.as_str();
        steps.push((
            VersionStep {
                regime: "single-256KiB",
                version_from: idx,
                version_to: idx + 1,
                edit_summary,
                edits,
            },
            next.clone(),
        ));
        current = next;
    }

    (v0, steps)
}

fn generate_regime_multi_2m(seed: u64) -> (Vec<u8>, Vec<(VersionStep, Vec<u8>)>) {
    let mut rng = DeterministicRng::new(seed);
    let v0 = rng.fill_bytes(2 * MB);
    let mut current = v0.clone();
    let mut steps = Vec::with_capacity(10);

    for idx in 0..10 {
        let mut specs = Vec::with_capacity(8);
        for slot in 0..8 {
            // 8 disjoint interior edits across 2 MiB (~11%..88%), 64 B..1024 B each.
            let pct = 11 + slot * 11;
            let jitter = ((idx * 29 + slot * 13) % 7) * 97;
            let pos = ((current.len() * pct) / 100) + jitter;
            let kind = match (idx + slot) % 3 {
                0 => EditKind::Insert,
                1 => EditKind::Delete,
                _ => EditKind::Replace,
            };
            let len = 64 << ((idx + slot) % 5); // 64..1024 B
            specs.push((kind, pos, len));
        }

        let (edits, next) = apply_disjoint_edits(&current, &specs, &mut rng);
        steps.push((
            VersionStep {
                regime: "multi-2MiB",
                version_from: idx,
                version_to: idx + 1,
                edit_summary: "multi",
                edits,
            },
            next.clone(),
        ));
        current = next;
    }

    (v0, steps)
}

struct ChunkerSpec {
    name: &'static str,
    family: &'static str,
    factory: fn() -> ChunkerRef,
}

/// Registered algorithms calibrated around ~8 KiB empirical mean chunk size
/// (plus `MII-pure-h7` with `min=0` to isolate `min`-skipping effects).
///
/// Extensible to upcoming chunkers (`Gear`, `PCI`) once merged into `chunkfs::chunkers`.
fn chunker_specs() -> Vec<ChunkerSpec> {
    fn mii_pure() -> ChunkerRef {
        MiiChunker::with_interval_len(
            SizeParams {
                min: 0,
                avg: 5482,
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
        // Note: cdc-chunkers::rabin uses a fixed internal mask (~11.5-15.4 KiB empirical avg)
        // regardless of `sizes.avg`, so chunk-normalized metrics (`AffCnt`, `Aff/Avg`) should be
        // compared alongside raw `AffBytes`.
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

    fn quick_matched() -> ChunkerRef {
        QuickChunker::new(QuickCdcConfig::new(SizeParams {
            min: 2 * KB,
            avg: 8 * KB,
            max: 32 * KB,
        }))
        .expect("valid QuickCDC config")
        .into()
    }

    fn seq_matched() -> ChunkerRef {
        // SeqCDC ignores `avg` and triggers after `min`, so min=5KiB calibrates Avg near ~8 KiB.
        SeqChunker::new(
            OperationMode::Increasing,
            SizeParams {
                min: 5 * KB,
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
            name: "QuickCDC",
            family: "BSW",
            factory: quick_matched,
        },
        ChunkerSpec {
            name: "SeqCDC-cal",
            family: "Extrema",
            factory: seq_matched,
        },
    ]
}

fn chunk_once(spec: &ChunkerSpec, data: &[u8]) -> (Vec<Chunk>, f64) {
    let chunker = (spec.factory)();
    let cap = chunker.lock().unwrap().estimate_chunk_count(data);
    let chunks = chunker
        .lock()
        .unwrap()
        .chunk_data(data, Vec::with_capacity(cap));

    // Measure cold single-pass chunking throughput (excluding factory & Vec allocation)
    // so stateful chunkers like QuickCDC do not benefit from cross-repeat cache hits.
    let mut total_secs = 0.0_f64;
    for _ in 0..THROUGHPUT_REPEATS {
        let fresh = (spec.factory)();
        let mut guard = fresh.lock().unwrap();
        let empty = Vec::with_capacity(cap);
        let start = Instant::now();
        let out = guard.chunk_data(data, empty);
        total_secs += start.elapsed().as_secs_f64();
        std::hint::black_box(out);
    }
    let total_mib = (data.len() * THROUGHPUT_REPEATS) as f64 / MB as f64;
    let throughput_mbs = total_mib / total_secs.max(1e-9);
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

/// Computes boundary stability strictly outside all modified spans `[edit_start, edit_end]`
/// (and corresponding `[next_start, next_end]` in `v(i+1)`).
///
/// Returns `(recall_stability, jaccard_stability)`:
/// - `recall_stability`: fraction of eligible `prev_bounds` preserved at shifted positions.
/// - `jaccard_stability`: symmetric Jaccard similarity `preserved / (|prev_elig| + |next_elig| - preserved)`
///   penalizing both lost old boundaries and spurious new boundaries outside edited spans.
fn compute_boundary_stability(
    prev_bounds: &[usize],
    next_bounds: &[usize],
    edits: &[EditSpan],
) -> (f64, f64) {
    // Build corresponding intervals in v(i+1) using cumulative net delta.
    let mut cum_delta = 0isize;
    let mut next_edit_ranges = Vec::with_capacity(edits.len());
    for e in edits {
        let next_start = (e.edit_start as isize + cum_delta) as usize;
        let next_end = next_start + e.inserted_len;
        next_edit_ranges.push((next_start, next_end));
        cum_delta += e.net_delta();
    }

    let eligible_next: HashSet<usize> = next_bounds
        .iter()
        .copied()
        .filter(|&b| !next_edit_ranges.iter().any(|&(ns, ne)| b >= ns && b <= ne))
        .collect();

    let mut eligible_prev_count = 0usize;
    let mut preserved = 0usize;

    for &b in prev_bounds {
        // Strict exclusion: skip boundaries inside OR on the boundary of [edit_start, edit_end].
        if edits.iter().any(|e| b >= e.edit_start && b <= e.edit_end) {
            continue;
        }

        eligible_prev_count += 1;
        let shift: isize = edits
            .iter()
            .filter(|e| e.edit_end < b)
            .map(EditSpan::net_delta)
            .sum();
        let mapped = (b as isize + shift) as usize;
        if eligible_next.contains(&mapped) {
            preserved += 1;
        }
    }

    let recall = if eligible_prev_count == 0 {
        1.0
    } else {
        preserved as f64 / eligible_prev_count as f64
    };

    let union = eligible_prev_count + eligible_next.len() - preserved;
    let jaccard = if union == 0 {
        1.0
    } else {
        preserved as f64 / union as f64
    };

    (recall, jaccard)
}

struct Row {
    regime: &'static str,
    algorithm: &'static str,
    family: &'static str,
    transition: String,
    edit_kind: &'static str,
    edited_bytes: usize,
    chunk_count: usize,
    avg_chunk_size: f64,
    chunk_size_sd: f64,
    throughput_mbs: f64,
    boundary_recall: f64,
    boundary_jaccard: f64,
    affected_chunks_count: usize,
    affected_bytes: usize,
    change_amplification: f64,
    affected_chunks_per_edit: f64,
}

fn run_regime(
    v0: &[u8],
    steps: &[(VersionStep, Vec<u8>)],
    specs: &[ChunkerSpec],
    hasher: &mut Sha256Hasher,
    rows: &mut Vec<Row>,
) {
    for spec in specs {
        let (v0_chunks, _) = chunk_once(spec, v0);
        let mut prev_hashes = chunk_hashes(v0, &v0_chunks, hasher);
        let mut prev_bounds = interior_boundaries(&v0_chunks, v0.len());

        for (step, next_data) in steps {
            let (next_chunks, throughput_mbs) = chunk_once(spec, next_data);
            let (avg_chunk_size, chunk_size_sd) = chunk_stats(&next_chunks);
            let next_bounds = interior_boundaries(&next_chunks, next_data.len());
            let (boundary_recall, boundary_jaccard) =
                compute_boundary_stability(&prev_bounds, &next_bounds, &step.edits);

            let mut affected_chunks_count = 0usize;
            let mut affected_bytes = 0usize;
            let mut next_hashes = HashSet::with_capacity(next_chunks.len());
            for c in &next_chunks {
                let h = hasher.hash(&next_data[c.range()]);
                if !prev_hashes.contains(&h) {
                    affected_chunks_count += 1;
                    affected_bytes += c.length();
                }
                next_hashes.insert(h);
            }

            let edited_bytes = step.total_edited_bytes();
            let change_amplification = affected_bytes as f64 / edited_bytes as f64;
            let affected_chunks_per_edit = if avg_chunk_size > 0.0 {
                affected_bytes as f64 / avg_chunk_size
            } else {
                0.0
            };

            rows.push(Row {
                regime: step.regime,
                algorithm: spec.name,
                family: spec.family,
                transition: format!("v{}->v{}", step.version_from, step.version_to),
                edit_kind: step.edit_summary,
                edited_bytes,
                chunk_count: next_chunks.len(),
                avg_chunk_size,
                chunk_size_sd,
                throughput_mbs,
                boundary_recall,
                boundary_jaccard,
                affected_chunks_count,
                affected_bytes,
                change_amplification,
                affected_chunks_per_edit,
            });

            prev_hashes = next_hashes;
            prev_bounds = next_bounds;
        }
    }
}

fn main() -> io::Result<()> {
    let (v0_single, steps_single) = generate_regime_single_256k(0x2026_0019_u64);
    let (v0_multi, steps_multi) = generate_regime_multi_2m(0x2026_0020_u64);
    let specs = chunker_specs();
    let mut hasher = Sha256Hasher::default();
    let mut rows = Vec::new();

    run_regime(&v0_single, &steps_single, &specs, &mut hasher, &mut rows);
    run_regime(&v0_multi, &steps_multi, &specs, &mut hasher, &mut rows);

    let out_path = Path::new(OUTPUT_CSV);
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut writer = BufWriter::new(File::create(out_path)?);
    writeln!(
        writer,
        "regime,algorithm,family,transition,edit_kind,edited_bytes,chunk_count,avg_chunk_size,chunk_size_sd,throughput_mbs,boundary_recall,boundary_jaccard,affected_chunks_count,affected_bytes,change_amplification,affected_chunks_per_edit"
    )?;
    for r in &rows {
        writeln!(
            writer,
            "{},{},{},{},{},{},{},{:.2},{:.2},{:.2},{:.6},{:.6},{},{},{:.2},{:.4}",
            r.regime,
            r.algorithm,
            r.family,
            r.transition,
            r.edit_kind,
            r.edited_bytes,
            r.chunk_count,
            r.avg_chunk_size,
            r.chunk_size_sd,
            r.throughput_mbs,
            r.boundary_recall,
            r.boundary_jaccard,
            r.affected_chunks_count,
            r.affected_bytes,
            r.change_amplification,
            r.affected_chunks_per_edit,
        )?;
    }
    writer.flush()?;

    for regime in ["single-256KiB", "multi-2MiB"] {
        println!("\n=== Regime: {regime} ===");
        println!(
            "{:<16} {:<7} {:>8} {:>8} {:>8} {:>9} {:>9} {:>8} {:>10} {:>8} {:>9}",
            "Algorithm",
            "Family",
            "Avg(B)",
            "SD(B)",
            "MiB/s",
            "BndRec",
            "BndJac",
            "AffCnt",
            "AffBytes",
            "ChgAmp",
            "Aff/Avg"
        );
        for spec in &specs {
            let alg_rows: Vec<&Row> = rows
                .iter()
                .filter(|r| r.regime == regime && r.algorithm == spec.name)
                .collect();
            let n = alg_rows.len() as f64;
            let mean = |f: fn(&Row) -> f64| alg_rows.iter().map(|r| f(r)).sum::<f64>() / n;
            println!(
                "{:<16} {:<7} {:>8.1} {:>8.1} {:>8.1} {:>9.5} {:>9.5} {:>8.2} {:>10.1} {:>8.2} {:>9.3}",
                spec.name,
                spec.family,
                mean(|r| r.avg_chunk_size),
                mean(|r| r.chunk_size_sd),
                mean(|r| r.throughput_mbs),
                mean(|r| r.boundary_recall),
                mean(|r| r.boundary_jaccard),
                mean(|r| r.affected_chunks_count as f64),
                mean(|r| r.affected_bytes as f64),
                mean(|r| r.change_amplification),
                mean(|r| r.affected_chunks_per_edit),
            );
        }
    }
    println!("\nSaved CSV report to {OUTPUT_CSV}");

    Ok(())
}
