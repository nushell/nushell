//! What a cache keeps of what its sources gave, and the room there is for it.

use super::{FileRead, Kept, RequestId, SourceKey};
use nu_protocol::RefreshPolicy;
use nu_utils::time::Instant;
use std::{collections::HashMap, sync::Arc};

/// The most sources whose rows are kept.
const CAPACITY: usize = 256;
/// The most cells of rows that are kept in all, by what each [weighs](super::Weigh): the rows of
/// a couple of sources that give as many as completion reads, or of hundreds that give few.
const CELLS: usize = 250_000;

/// A value that is kept, and what says how long it is good.
pub(super) struct Entry<V> {
    pub(super) value: V,
    /// What the value [weighs](super::Weigh).
    pub(super) cells: usize,
    pub(super) fetched: Instant,
    pub(super) refresh: RefreshPolicy,
    pub(super) reads: Arc<[FileRead]>,
    /// The active requests the value was fetched for.
    pub(super) wanted: Vec<RequestId>,
}

/// An [`Entry`] where it is kept.
struct Shelved<V> {
    entry: Entry<V>,
    used: Instant,
    /// Whether the value is to be fetched again before it is offered as fresh, as if a file it
    /// was read from had changed: see [`Shelf::invalidate`].
    invalidated: bool,
}

/// The entries there is room for. Each change of what is kept, of who reads it or of the room
/// there is makes room again, so there is never more than fits between two of them: but for what
/// a request that is not over was given, which reads its rows here for as long as it asks, and
/// for what is too large to fit at all, which is kept alone.
pub(super) struct Shelf<V> {
    entries: HashMap<SourceKey, Shelved<V>>,
    /// The most sources, and cells of their rows in all.
    room: (usize, usize),
}

impl<V> Default for Shelf<V> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            room: (CAPACITY, CELLS),
        }
    }
}

impl<V> Shelf<V> {
    pub(super) fn contains(&self, key: &SourceKey) -> bool {
        self.entries.contains_key(key)
    }

    /// Every entry with its source, as they are found by a request that is yet to be made.
    pub(super) fn iter(&self) -> impl Iterator<Item = (&SourceKey, &Entry<V>, Found<V>)>
    where
        V: Clone,
    {
        (self.entries.iter()).map(|(key, kept)| (key, &kept.entry, kept.found_by(None)))
    }

    /// What `request` finds of `key`, which is used by that.
    pub(super) fn find(&mut self, key: &SourceKey, request: RequestId) -> Option<Found<V>>
    where
        V: Clone,
    {
        let kept = self.entries.get_mut(key)?;
        kept.used = Instant::now();
        Some(kept.found_by(Some(request)))
    }

    /// Keep `entry` as what `key` gave.
    pub(super) fn put(&mut self, key: SourceKey, entry: Entry<V>) {
        let kept = Shelved {
            used: entry.fetched,
            invalidated: false,
            entry,
        };
        self.entries.insert(key, kept);
        self.make_room();
    }

    /// Keep no more than `sources` sources, and `cells` cells of their rows in all.
    pub(super) fn set_room(&mut self, sources: usize, cells: usize) {
        self.room = (sources, cells);
        self.make_room();
    }

    /// Have every entry fetched again before it is offered as fresh.
    pub(super) fn invalidate(&mut self) {
        let entries = self.entries.values_mut();
        entries.for_each(|kept| kept.invalidated = true);
    }

    /// Forget what `request` alone asked, and that it reads the rest.
    pub(super) fn release(&mut self, request: RequestId) {
        self.entries.retain(|key, kept| {
            kept.entry.wanted.retain(|&id| id != request);
            key.alone != Some(request)
        });
        self.make_room();
    }

    /// Forget the entries used longest ago that there is no room for.
    fn make_room(&mut self) {
        let (sources, most) = self.room;
        let mut cells: usize = self.entries.values().map(|kept| kept.entry.cells).sum();
        while self.entries.len() > sources || (cells > most && self.entries.len() > 1) {
            let unread = (self.entries.iter()).filter(|(_, kept)| kept.entry.wanted.is_empty());
            let oldest = unread.min_by_key(|(_, kept)| kept.used);
            let oldest = oldest.map(|(key, _)| key.clone());
            let Some(gone) = oldest.and_then(|key| self.entries.remove(&key)) else {
                break;
            };
            cells -= gone.entry.cells;
        }
    }
}

impl<V: Clone> Shelved<V> {
    /// What `request` finds, or a request that is yet to be made.
    fn found_by(&self, request: Option<RequestId>) -> Found<V> {
        let Entry { value, wanted, .. } = &self.entry;
        let value = value.clone();
        let kept = if request.is_some_and(|id| wanted.contains(&id)) {
            Kept::Own(value)
        } else if self.invalidated {
            Kept::Invalidated(value)
        } else {
            let ttl = self.entry.refresh.ttl();
            let expired = ttl.is_some_and(|ttl| self.entry.fetched.elapsed() >= ttl);
            let kept = if expired { Kept::Stale } else { Kept::Fresh };
            return Found(kept(value), Arc::clone(&self.entry.reads));
        };
        Found(kept, Arc::default())
    }
}

/// What is found kept while the cache is locked, and the files that make less of it where they
/// have changed, which [`Found::looked_at`] looks at once it is not.
pub(super) struct Found<V>(Kept<V>, Arc<[FileRead]>);

impl<V> Found<V> {
    pub(super) fn looked_at(self) -> Kept<V> {
        match self {
            Self(Kept::Fresh(value) | Kept::Stale(value), reads)
                if reads.iter().any(FileRead::changed) =>
            {
                Kept::Invalidated(value)
            }
            Self(kept, _) => kept,
        }
    }
}
