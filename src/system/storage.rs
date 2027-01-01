use std::cmp::min;
use std::fmt::Formatter;
use std::io;
use std::time::{Duration, Instant};

use super::database::{Database, IterableDatabase};
use super::scrub::{Scrub, ScrubMeasurements};
use crate::{ChunkHash, Hasher, SEG_SIZE};
use crate::{ChunkerRef, WriteMeasurements};

/// Container for storage data.
#[derive(Clone, Debug, Default)]
pub struct DataContainer<K>(Data<K>);

/// Contains either a chunk produced by [`crate::Chunker`], or a vector of target keys, using which the initial chunk can be restored.
#[derive(Clone)]
pub enum Data<K> {
    Chunk(Vec<u8>),
    TargetChunk(Vec<K>),
}

/// Hashed span in a [`file`][crate::file_layer::File] with a certain length.
#[derive(Debug)]
pub struct Span<Hash: ChunkHash> {
    pub hash: Hash,
    pub length: usize,
}

/// Spans received after [Storage::write] or [Storage::flush], along with time measurements.
#[derive(Debug, Default)]
pub struct SpansInfo<Hash: ChunkHash> {
    pub spans: Vec<Span<Hash>>,
    pub measurements: WriteMeasurements,
    total_length: usize,
}

impl<Hash: ChunkHash> Span<Hash> {
    pub fn new(hash: Hash, length: usize) -> Self {
        Self { hash, length }
    }
}

/// Underlying storage for the actual stored data.
pub struct ChunkStorage<Hash, B, K, T>
where
    Hash: ChunkHash,
    B: Database<Hash, DataContainer<K>>,
    T: Database<K, Vec<u8>>,
{
    database: B,
    scrubber: Option<Box<dyn Scrub<Hash, B, K, T>>>,
    target_map: T,
    hasher: Box<dyn Hasher<Hash = Hash>>,
    size_written: usize,
}

impl<Hash, B, K, T> ChunkStorage<Hash, B, K, T>
where
    Hash: ChunkHash,
    B: Database<Hash, DataContainer<K>>,
    T: Database<K, Vec<u8>>,
{
    pub fn new(database: B, hasher: Box<dyn Hasher<Hash = Hash>>, target_map: T) -> Self {
        Self {
            database,
            scrubber: None,
            target_map,
            hasher,
            size_written: 0,
        }
    }

    /// Writes 1 MB of data to the [`base`][crate::base::Base] storage after deduplication.
    ///
    /// Returns resulting lengths of [chunks][crate::chunker::Chunk] with corresponding hash,
    /// along with amount of time spent on chunking and hashing.
    pub fn write(&mut self, data: &[u8], chunker: &ChunkerRef) -> io::Result<Vec<SpansInfo<Hash>>> {
        let mut writer = StorageWriter::new(chunker, &mut self.hasher);

        let mut current = 0;
        let mut all_spans = vec![];

        while current < data.len() {
            let remaining = data.len() - current;
            let to_process = min(SEG_SIZE, remaining);

            let spans = writer.write(&data[current..current + to_process], &mut self.database)?;

            current += to_process;

            all_spans.extend(spans);
        }

        all_spans.extend(writer.flush(&mut self.database)?);

        self.size_written += data.len();

        Ok(all_spans)
    }

    pub fn write_from_stream<R>(
        &mut self,
        mut reader: R,
        chunker: &ChunkerRef,
    ) -> io::Result<Vec<SpansInfo<Hash>>>
    where
        R: io::Read,
    {
        let mut writer = StorageWriter::new(chunker, &mut self.hasher);

        let mut all_spans = vec![];
        let mut buffer = vec![0u8; SEG_SIZE];

        loop {
            let n = reader.read(&mut buffer)?;
            if n == 0 {
                break;
            }

            if let Some(spans) = writer.write(&buffer[..n], &mut self.database)? {
                self.size_written += spans.total_length;
                all_spans.push(spans);
            }
        }

        if let Some(last_span) = writer.flush(&mut self.database)? {
            self.size_written += last_span.total_length;
            all_spans.push(last_span);
        }

        Ok(all_spans)
    }

    /// Retrieves the data from the storage based on hashes of the data [`segments`][Segment],
    /// or Error(NotFound) if some of the hashes were not present in the base.
    pub fn retrieve(&self, request: &[Hash]) -> io::Result<Vec<Vec<u8>>> {
        let retrieved = self.database.get_multi(request)?;

        retrieved
            .into_iter()
            .map(|container| match &container.0 {
                Data::Chunk(chunk) => Ok(chunk.clone()),
                Data::TargetChunk(keys) => Ok(self
                    .target_map
                    .get_multi(keys)?
                    .into_iter()
                    .flatten()
                    .collect()),
            })
            .collect()
    }
}

impl<Hash, B, K, T> ChunkStorage<Hash, B, K, T>
where
    Hash: ChunkHash,
    B: IterableDatabase<Hash, DataContainer<K>>,
    T: Database<K, Vec<u8>>,
{
    pub fn new_with_scrubber(
        database: B,
        target_map: T,
        scrubber: Box<dyn Scrub<Hash, B, K, T>>,
        hasher: Box<dyn Hasher<Hash = Hash>>,
    ) -> Self {
        Self {
            database,
            scrubber: Some(scrubber),
            target_map,
            hasher,
            size_written: 0,
        }
    }

    pub fn scrub(&mut self) -> io::Result<ScrubMeasurements> {
        self.scrubber
            .as_mut()
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "scrubber cannot be used with CDC filesystem",
                )
            })?
            .scrub(&mut self.database, &mut self.target_map)
    }

    /// Returns size of CDC chunks in the storage. Doesn't count for chunks processed with SBC or FBC.
    fn total_cdc_size(&self) -> usize {
        self.database
            .values()
            .fold(0, |total_size, container| match container.extract() {
                Data::Chunk(chunk) => total_size + chunk.len(),
                Data::TargetChunk(_) => total_size,
            })
    }

    /// Calculates deduplication ratio of the storage, not accounting for chunks processed with scrubber.
    pub fn cdc_dedup_ratio(&self) -> f64 {
        (self.size_written as f64) / (self.total_cdc_size() as f64)
    }

    fn full_dedup_size(&self) -> usize {
        self.database.iterator().fold(0, |acc, (_, container)| {
            acc + match container.extract() {
                Data::Chunk(chunk) => chunk.len(),
                Data::TargetChunk(k) => k
                    .iter()
                    .filter_map(|k| self.target_map.get(k).ok()) // Skip the target if it doesn't exist
                    .map(|v| v.len())
                    .sum(),
            }
        })
    }

    /// Calculates full deduplication ratio of the storage
    pub fn full_dedup_ratio(&self) -> f64 {
        let key_size = self
            .database
            .keys()
            .map(|key| self.hasher.len(key))
            .sum::<usize>();

        (self.size_written as f64) / (self.full_dedup_size() as f64 + key_size as f64)
    }

    /// Returns the average chunk size in bytes, or 0 if the database is empty.
    pub fn average_chunk_size(&self) -> usize {
        let (count, size) = self
            .database
            .values()
            .fold((0, 0), |(count, size), container| {
                let chunk_size = match container.extract() {
                    Data::Chunk(chunk) => chunk.len(),
                    Data::TargetChunk(_) => 0,
                };
                (count + 1, size + chunk_size)
            });

        size.checked_div(count).unwrap_or(0)
    }

    pub fn full_cdc_dedup_ratio(&self) -> f64 {
        let key_size = self
            .database
            .keys()
            .map(|key| self.hasher.len(key))
            .sum::<usize>();

        (self.size_written as f64) / (self.total_cdc_size() as f64 + key_size as f64)
    }

    pub fn iterator(&self) -> Box<dyn Iterator<Item = (&Hash, &DataContainer<K>)> + '_> {
        self.database.iterator()
    }

    /// Removes all stored data in the database and sets written size to 0.
    pub fn clear_database(&mut self) -> io::Result<()> {
        self.size_written = 0;
        self.database.clear()
    }
}

impl<Hash, B, K, T> ChunkStorage<Hash, B, K, T>
where
    Hash: ChunkHash,
    B: IterableDatabase<Hash, DataContainer<K>>,
    T: IterableDatabase<K, Vec<u8>>,
{
    fn total_size(&self) -> usize {
        let cdc_size = self.total_cdc_size();
        let scrubbed_size = self
            .target_map
            .values()
            .fold(0, |total_size, data| total_size + data.len());
        cdc_size + scrubbed_size
    }

    pub fn total_dedup_ratio(&self) -> f64 {
        (self.size_written as f64) / (self.total_size() as f64)
    }

    fn target_dedup_size(&self) -> usize {
        self.database.iterator().fold(0, |acc, (_, container)| {
            acc + match container.extract() {
                Data::Chunk(_) => 0,
                Data::TargetChunk(k) => k
                    .iter()
                    .filter_map(|k| self.target_map.get(k).ok()) // Skip the target if it doesn't exist
                    .map(|v| v.len())
                    .sum(),
            }
        })
    }

    /// Calculates deduplication ratio for chunks processed by scrubber
    pub fn target_dedup_ratio(&self) -> f64 {
        let l_size = self.target_dedup_size();
        let p_size: usize = self.target_map.values().map(|v| v.len()).sum();
        l_size as f64 / p_size as f64
    }

    /// Removes all stored data in the target map and sets written size to 0.
    pub fn clear_database_full(&mut self) -> io::Result<()> {
        self.size_written = 0;
        self.database.clear()?;
        self.target_map.clear()
    }
}

#[cfg(test)]
use tests::elapsed;

#[cfg(not(test))]
fn elapsed(start: Instant) -> Duration {
    start.elapsed()
}

/// Stores chunks for one slice or stream, retaining the provisional tail between reads.
/// Each batch of spans includes all chunking time since the previous batch.
struct StorageWriter<'handle, Hash>
where
    Hash: ChunkHash,
{
    chunker: &'handle ChunkerRef,
    hasher: &'handle mut Box<dyn Hasher<Hash = Hash>>,
    pending_chunk_time: Duration,
    rest: Vec<u8>,
    context: usize,
}

impl<'handle, Hash> StorageWriter<'handle, Hash>
where
    Hash: ChunkHash,
{
    fn new(
        chunker: &'handle ChunkerRef,
        hasher: &'handle mut Box<dyn Hasher<Hash = Hash>>,
    ) -> Self {
        Self {
            chunker,
            hasher,
            pending_chunk_time: Duration::ZERO,
            rest: vec![],
            context: 0,
        }
    }

    /// Accepts up to `SEG_SIZE` bytes from the input stream.
    ///
    /// Stores only chunks with stable boundaries, which may include bytes from
    /// previous calls. Returns their spans and timing measurements. The remaining
    /// bytes wait for more input or [`Self::flush`].
    fn write<K, B: Database<Hash, DataContainer<K>>>(
        &mut self,
        data: &[u8],
        base: &mut B,
    ) -> io::Result<Option<SpansInfo<Hash>>> {
        self.rest.extend_from_slice(data);
        self.process(base, false)
    }

    fn process<K, B: Database<Hash, DataContainer<K>>>(
        &mut self,
        base: &mut B,
        eof: bool,
    ) -> io::Result<Option<SpansInfo<Hash>>> {
        let buffer = &self.rest;
        let mut chunker = self.chunker.lock().unwrap();
        let empty = Vec::with_capacity(chunker.estimate_chunk_count(buffer));
        let start = Instant::now();
        let (chunks, keep) = chunker.chunk_stream(buffer, self.context, eof, empty);
        self.pending_chunk_time += elapsed(start);
        drop(chunker);

        let Some(last) = chunks.last() else {
            debug_assert!(!eof || self.context == buffer.len());
            return Ok(None);
        };
        let consumed = last.range().end;
        debug_assert_eq!(chunks[0].range().start, self.context);
        debug_assert!(keep <= consumed && consumed <= buffer.len());
        debug_assert!(!eof || consumed == buffer.len());

        let start = Instant::now();
        let hashes = chunks
            .iter()
            .map(|chunk| self.hasher.hash(&buffer[chunk.range()]))
            .collect::<Vec<_>>();
        let hash_time = elapsed(start);

        let total_length = consumed - self.context;
        let (spans, pairs) = hashes
            .into_iter()
            .zip(chunks)
            .map(|(hash, chunk)| {
                let span = Span::new(hash.clone(), chunk.length());
                let data = DataContainer(Data::Chunk(buffer[chunk.range()].to_vec()));
                (span, (hash, data))
            })
            .unzip();
        base.insert_multi(pairs)?;
        self.rest.drain(..consumed - keep);
        self.context = keep;

        Ok(Some(SpansInfo {
            spans,
            measurements: WriteMeasurements::new(
                std::mem::take(&mut self.pending_chunk_time),
                hash_time,
            ),
            total_length,
        }))
    }

    /// Resolve any remaining boundaries with the true end of input.
    fn flush<K, B: Database<Hash, DataContainer<K>>>(
        &mut self,
        base: &mut B,
    ) -> io::Result<Option<SpansInfo<Hash>>> {
        if self.rest.len() == self.context {
            return Ok(None);
        }
        self.process(base, true)
    }
}

impl<K> DataContainer<K> {
    /// Replaces stored data with the vector of target map keys, using which the chunk can be restored.
    pub fn make_target(&mut self, keys: Vec<K>) {
        self.0 = Data::TargetChunk(keys);
    }

    /// Gets the reference to the data stored in the container.
    pub fn extract(&self) -> &Data<K> {
        &self.0
    }

    /// Gets the mutable reference to the data stored in the container.
    pub fn extract_mut(&mut self) -> &mut Data<K> {
        &mut self.0
    }

    /// Returns a contained chunk if it is of type `Data::Chunk`.
    ///
    /// Will panic otherwise.
    pub fn unwrap_chunk(&self) -> &Vec<u8> {
        match &self.0 {
            Data::Chunk(chunk) => chunk,
            Data::TargetChunk(_) => {
                panic!("Target chunk found in DataContainer; expected simple chunk")
            }
        }
    }
}

impl<K> From<Vec<u8>> for DataContainer<K> {
    fn from(value: Vec<u8>) -> Self {
        Self(Data::Chunk(value))
    }
}

impl<K> std::fmt::Debug for Data<K> {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Data::Chunk(chunk) => write!(f, "Chunk with len {}", chunk.len()),
            Data::TargetChunk(keys) => write!(f, "TargetChunk with {} keys", keys.len()),
        }
    }
}

impl<K> Default for Data<K> {
    fn default() -> Self {
        Self::Chunk(vec![])
    }
}

#[cfg(test)]
mod tests {
    use super::ChunkStorage;
    use super::DataContainer;
    use crate::chunkers::{FSChunker, SuperChunker};
    use crate::hashers::SimpleHasher;
    use crate::system::scrub::DumbScrubber;
    use crate::system::ScrubMeasurements;
    use crate::WriteMeasurements;
    use std::cell::Cell;
    use std::collections::HashMap;
    use std::io::Read;
    use std::time::{Duration, Instant};

    thread_local! {
        static TIMINGS_MS: Cell<Option<&'static [u64]>> = const { Cell::new(None) };
    }

    pub(super) fn elapsed(start: Instant) -> Duration {
        let Some(times) = TIMINGS_MS.get() else {
            return start.elapsed();
        };
        let (first, rest) = times.split_first().expect("unexpected measurement");
        TIMINGS_MS.set(Some(rest));
        Duration::from_millis(*first)
    }

    #[test]
    fn short_reads_charge_each_chunking_pass_once() {
        let mut storage = ChunkStorage::new(
            HashMap::<Vec<u8>, DataContainer<()>>::new(),
            SimpleHasher.into(),
            HashMap::default(),
        );
        let chunker = FSChunker::new(3).into();
        let reader = (&b"a"[..])
            .chain(&b"b"[..])
            .chain(&b"c"[..])
            .chain(&b"d"[..])
            .chain(&b"e"[..]);
        // Four passes produce "abc", one more defers "de" until flush.
        let ms = Duration::from_millis;
        TIMINGS_MS.set(Some(&[1, 2, 3, 4, 50, 6, 5, 70]));
        let spans = storage.write_from_stream(reader, &chunker).unwrap();
        assert_eq!(TIMINGS_MS.take(), Some([].as_slice()));
        assert_eq!(spans.len(), 2);
        assert_eq!(
            spans[0].measurements,
            WriteMeasurements::new(ms(10), ms(50))
        );
        assert_eq!(
            spans[1].measurements,
            WriteMeasurements::new(ms(11), ms(70))
        );
        let hashes: Vec<_> = spans
            .into_iter()
            .flat_map(|info| info.spans)
            .map(|span| span.hash)
            .collect();
        assert_eq!(storage.retrieve(&hashes).unwrap().concat(), b"abcde");
        assert_eq!(storage.size_written, 5);
    }

    #[test]
    fn flush_includes_chunking_time_for_a_single_chunk() {
        let mut fs = crate::create_cdc_filesystem(HashMap::new(), SimpleHasher);
        let mut file = fs.create_file("test", FSChunker::default()).unwrap();
        let ms = Duration::from_millis;
        TIMINGS_MS.set(Some(&[2, 8, 3]));
        fs.write_to_file(&mut file, &[]).unwrap();
        fs.write_from_stream(&mut file, std::io::empty()).unwrap();
        fs.write_to_file(&mut file, b"tail").unwrap();
        assert_eq!(TIMINGS_MS.take(), Some([].as_slice()));
        assert_eq!(fs.read_file_complete(&file).unwrap(), b"tail");
        assert_eq!(
            fs.close_file(file).unwrap(),
            WriteMeasurements::new(ms(10), ms(3))
        );
    }

    #[test]
    fn lmc_stream_matches_one_pass_across_short_reads() {
        use crate::chunkers::{ChunkerConfig, LmcChunker, LmcConfig};
        use crate::Chunker;
        use std::io::Read;

        struct ShortReads<'a> {
            data: &'a [u8],
            step: usize,
        }

        impl Read for ShortReads<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let limit = self.step.min(buf.len());
                self.data.read(&mut buf[..limit])
            }
        }

        let sizes = ChunkerConfig::new(2, 4, 6).unwrap();
        for data in [
            vec![0, 0, 0, 0, 255, 0, 0, 0],
            vec![0, 0, 0, 0, 0, 0, 0, 255, 0, 0, 0],
            // With width 7, the peak at index 4 rules out the candidate at
            // index 6 across a cut. The final short tail needs an EOF flush.
            vec![0, 0, 0, 0, 255, 0, 200, 0, 0, 0, 0, 0, 0],
            (0..64).map(|i| (i * 37 % 13) as u8).collect(),
        ] {
            for width in [3, 7, 11] {
                let mut lmc = LmcChunker::new(LmcConfig {
                    sizes,
                    window: Some(width),
                })
                .unwrap();
                let expected = lmc.chunk_data(&data, vec![]);
                let chunker = lmc.into();
                let expected_bytes: Vec<_> =
                    expected.iter().map(|chunk| &data[chunk.range()]).collect();
                let check = |reader: &mut dyn Read| {
                    let mut storage = ChunkStorage::new(
                        HashMap::<Vec<u8>, DataContainer<()>>::new(),
                        SimpleHasher.into(),
                        HashMap::default(),
                    );
                    let spans = storage.write_from_stream(reader, &chunker).unwrap();
                    let actual: Vec<_> = spans
                        .into_iter()
                        .flat_map(|info| info.spans)
                        .map(|span| span.hash)
                        .collect();
                    assert_eq!(actual, expected_bytes, "width={width}, data={data:?}");
                    assert_eq!(storage.size_written, data.len());
                };
                for split in 1..data.len() {
                    check(&mut data[..split].chain(&data[split..]));
                }
                for step in [1, 2, 3, 5] {
                    check(&mut ShortReads { data: &data, step });
                }
            }
        }
    }

    #[test]
    fn hashmap_works_as_cdc_map() {
        let mut map: HashMap<Vec<u8>, DataContainer<()>> = HashMap::new();
        map.insert(vec![1], DataContainer::from(vec![]));
        map.insert(vec![2], DataContainer::from(vec![]));
        let mut chunk_storage = ChunkStorage {
            database: map,
            scrubber: Some(Box::new(DumbScrubber)),
            target_map: HashMap::default(),
            hasher: Box::new(SimpleHasher),
            size_written: 0,
        };

        let measurements = chunk_storage
            .scrubber
            .as_mut()
            .unwrap()
            .scrub(&mut chunk_storage.database, &mut chunk_storage.target_map)
            .unwrap();
        assert_eq!(measurements, ScrubMeasurements::default());

        println!("{:?}", chunk_storage.database)
    }

    #[test]
    fn total_cdc_size_is_calculated_correctly_for_fixed_size_chunker_on_simple_data() {
        let mut chunk_storage = ChunkStorage::new(
            HashMap::<Vec<u8>, DataContainer<()>>::new(),
            SimpleHasher.into(),
            HashMap::default(),
        );

        let data = vec![10; 1024 * 1024];
        let chunker = FSChunker::new(4096).into();

        chunk_storage.write(&data, &chunker).unwrap();

        assert_eq!(chunk_storage.total_cdc_size(), 4096)
    }

    #[test]
    fn size_written_is_calculated_correctly() {
        let mut chunk_storage = ChunkStorage::new(
            HashMap::<Vec<u8>, DataContainer<()>>::new(),
            SimpleHasher.into(),
            HashMap::default(),
        );

        let data = [
            vec![4; 1024 * 256],
            vec![8; 1024 * 256],
            vec![16; 1024 * 256],
            vec![32; 1024 * 256],
        ]
        .concat();

        let chunker = SuperChunker::default().into();

        chunk_storage.write(&data, &chunker).unwrap();
        chunk_storage.write(&data, &chunker).unwrap();

        assert_eq!(chunk_storage.size_written, 1024 * 1024 * 2);
    }
}
