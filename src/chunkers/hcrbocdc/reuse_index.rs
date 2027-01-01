//! Historical chunk boundaries for HcrboCDC.

use crate::Chunk;
use std::collections::HashMap;

pub type Fingerprint = u64;
pub type ContentHash = [u8; 32];

/// Position in the index that issued this ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkId(usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub chunk: Chunk,
    pub fp: Fingerprint,
    pub hash: ContentHash,
}

/// Append-only history of one file version, in file order.
#[derive(Debug, Default)]
pub struct ReuseIndex {
    entries: Vec<Entry>,
    by_fp: HashMap<Fingerprint, Vec<ChunkId>>,
}

impl ReuseIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn first(&self) -> Option<ChunkId> {
        self.entries.first().map(|_| ChunkId(0))
    }

    pub fn get(&self, id: ChunkId) -> &Entry {
        &self.entries[id.0]
    }

    /// Append a confirmed chunk. The caller must withhold provisional buffer tails.
    pub fn push(&mut self, entry: Entry) -> ChunkId {
        let id = ChunkId(self.entries.len());
        self.by_fp.entry(entry.fp).or_default().push(id);
        self.entries.push(entry);
        id
    }

    /// Yield every matching occurrence in file order, including repeated chunks.
    pub fn matches<'a>(
        &'a self,
        fp: Fingerprint,
        hash: &'a ContentHash,
    ) -> impl Iterator<Item = ChunkId> + 'a {
        self.by_fp
            .get(&fp)
            .into_iter()
            .flatten()
            .copied()
            .filter(move |id| self.entries[id.0].hash == *hash)
    }

    /// Return the historical successor of the matched chunk.
    pub fn next(&self, id: ChunkId) -> Option<&Entry> {
        self.entries.get(id.0 + 1)
    }

    /// Return the successor's historical ID and its predicted range in the new version.
    /// Returns None at the end of history or if the predicted end overflows.
    /// The caller must verify the candidate against the new data.
    pub fn predict_next(&self, id: ChunkId, current_end: usize) -> Option<(ChunkId, Chunk)> {
        let length = self.next(id)?.chunk.length();
        current_end.checked_add(length)?;
        Some((ChunkId(id.0 + 1), Chunk::new(current_end, length)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_keep_distinct_successors_and_filter_collisions() {
        let mut index = ReuseIndex::new();
        assert_eq!(index.matches(1, &[1; 32]).count(), 0);

        let first = index.push(Entry {
            chunk: Chunk {
                offset: 0,
                length: 4,
            },
            fp: 1,
            hash: [1; 32],
        });
        let c = Entry {
            chunk: Chunk {
                offset: 4,
                length: 6,
            },
            fp: 1,
            hash: [2; 32],
        };
        index.push(c);
        let second = index.push(Entry {
            chunk: Chunk {
                offset: 10,
                length: 4,
            },
            fp: 1,
            hash: [1; 32],
        });
        let d = Entry {
            chunk: Chunk {
                offset: 14,
                length: 5,
            },
            fp: 2,
            hash: [3; 32],
        };
        index.push(d);

        let ids: Vec<_> = index.matches(1, &[1; 32]).collect();
        assert_eq!(ids, [first, second]);
        assert_eq!(index.next(ids[0]), Some(&c));
        assert_eq!(index.next(ids[1]), Some(&d));
        assert_eq!(index.matches(2, &[1; 32]).count(), 0);
    }

    #[test]
    fn matched_chunk_predicts_successor_after_insertion_and_deletion() {
        let mut index = ReuseIndex::new();
        let anchor = Entry {
            chunk: Chunk {
                offset: 10,
                length: 5,
            },
            fp: 2,
            hash: [2; 32],
        };
        index.push(Entry {
            chunk: Chunk {
                offset: 0,
                length: 10,
            },
            fp: anchor.fp,
            hash: [1; 32],
        });
        index.push(anchor);
        let successor = index.push(Entry {
            chunk: Chunk {
                offset: 15,
                length: 4,
            },
            fp: 3,
            hash: [3; 32],
        });

        // Insert or delete two bytes before the unchanged anchor.
        for (offset, expected) in [(12, 17..21), (8, 13..17)] {
            let current = Chunk::new(offset, anchor.chunk.length());
            let id = index.matches(anchor.fp, &anchor.hash).next().unwrap();
            let (next_id, predicted) = index.predict_next(id, current.range().end).unwrap();
            assert_eq!(next_id, successor);
            assert_eq!(predicted.range(), expected);
        }
    }

    #[test]
    fn prediction_tracks_insertions_and_deletions() {
        let mut index = ReuseIndex::new();
        index.push(Entry {
            chunk: Chunk {
                offset: 0,
                length: 10,
            },
            fp: 1,
            hash: [1; 32],
        });
        let c = index.push(Entry {
            chunk: Chunk {
                offset: 10,
                length: 5,
            },
            fp: 2,
            hash: [2; 32],
        });
        let d = index.push(Entry {
            chunk: Chunk {
                offset: 15,
                length: 4,
            },
            fp: 3,
            hash: [3; 32],
        });

        assert_eq!(index.predict_next(c, 17), Some((d, Chunk::new(17, 4))));
        assert_eq!(index.predict_next(c, 13), Some((d, Chunk::new(13, 4))));
        assert_eq!(index.predict_next(c, usize::MAX - 3), None);
        assert_eq!(index.predict_next(d, 19), None);
    }
}
