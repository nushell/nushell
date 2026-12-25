//! What was read of the file system, and whether it has changed since.

use super::lock;
use std::{
    fs::Metadata,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

const DIRECTORY_ENTRIES: usize = 2_048;
pub(super) const TRACED_READS: usize = 64;
/// How long after a change a file is too recent to tell another change of it by its stamp: the
/// times of some file systems are this coarse (FAT keeps two seconds).
const SETTLE: Duration = Duration::from_secs(2);
/// The same for a time with a fraction of a second, which only a finer clock keeps: the clocks
/// that date files tick in milliseconds (a kernel's coarse clock).
const FINE_SETTLE: Duration = Duration::from_millis(100);

/// How far below a path it is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Depth {
    /// The contents of a file, or the names in a directory.
    Itself,
    /// What is in a directory as well.
    Entries,
    /// The whole tree below.
    Tree,
}

/// A file or directory that was read, how deep, and how it looked just before: a change after
/// that is one the reader may not have seen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRead {
    pub path: PathBuf,
    depth: Depth,
    seen: Look,
}

/// How a file or directory looked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Look {
    /// Nothing was there.
    Missing,
    /// Its time, size and identity, and those of what is in it.
    Stamped(u64),
    /// A directory with more entries than [`DIRECTORY_ENTRIES`], whose change cannot be told.
    TooLarge,
    /// Something in it changed so lately that another change of the same size within the tick
    /// of a coarse clock ([`SETTLE`]) would not change the stamp.
    Recent,
}

impl FileRead {
    /// `path` as it looks now, to be read as deep as `depth`.
    pub fn now(path: PathBuf, depth: Depth) -> Self {
        let seen = Look::at(&path, depth);
        Self { path, depth, seen }
    }

    /// Whether the file looks otherwise than when it was read. One that could not be told by
    /// its look is taken to have changed.
    pub fn changed(&self) -> bool {
        matches!(self.seen, Look::TooLarge | Look::Recent)
            || Look::at(&self.path, self.depth) != self.seen
    }
}

/// Files read during a provider run (`open`, `ls`, `glob`), or `None` once they cannot all be
/// watched: at most [`TRACED_READS`] are.
#[derive(Debug, Clone)]
pub struct FileReads(Arc<Mutex<Option<Vec<FileRead>>>>);

impl Default for FileReads {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(Some(Vec::new()))))
    }
}

impl FileReads {
    /// Note that `path` is about to be read, with what is in it or `deep` across its subtree, as
    /// it looks now. It is looked at outside the lock, as the run reads it right after.
    pub fn record(&self, path: &Path, deep: bool) {
        let depth = if deep { Depth::Tree } else { Depth::Entries };
        let known = |reads: &Option<Vec<FileRead>>| {
            let known = |read: &FileRead| read.path == path && read.depth >= depth;
            reads.as_ref().is_none_or(|reads| reads.iter().any(known))
        };
        if known(&lock(&self.0)) {
            return;
        }
        let read = FileRead::now(path.to_owned(), depth);
        let mut reads = lock(&self.0);
        if known(&reads) {
            return;
        }
        // What cannot all be watched is not watched: the run's rows are kept for a while. A
        // path read shallowly before is watched as it looked then, as well as across its tree.
        let watched = (reads.take())
            .filter(|reads| read.seen != Look::TooLarge && reads.len() < TRACED_READS);
        *reads = watched.map(|mut reads| {
            reads.push(read);
            reads
        });
    }

    /// The files read so far, or `None` when they cannot all be watched: more were read than
    /// [`TRACED_READS`], or a directory with more entries than are looked at.
    pub fn traced(&self) -> Option<Vec<FileRead>> {
        lock(&self.0).clone()
    }
}

impl Look {
    fn at(path: &Path, depth: Depth) -> Self {
        let Ok(metadata) = std::fs::metadata(path) else {
            return Self::Missing;
        };
        Self::stamped(path, &metadata, depth).map_or_else(|untold| untold, Self::Stamped)
    }

    /// The stamp of `path` and of what is below it as deep as `depth`, or why there is none.
    fn stamped(path: &Path, metadata: &Metadata, depth: Depth) -> Result<u64, Self> {
        let mut hasher = DefaultHasher::new();
        stamp(metadata, &mut hasher)?;
        let (mut left, mut pending) = (DIRECTORY_ENTRIES, Vec::new());
        if depth > Depth::Itself && metadata.is_dir() {
            pending.push(path.to_owned());
        }
        while let Some(dir) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            let entries = listed(entries.flatten().map(|entry| entry.path()), &mut left);
            for entry in entries.ok_or(Self::TooLarge)? {
                entry.hash(&mut hasher);
                if let Ok(metadata) = std::fs::symlink_metadata(&entry) {
                    stamp(&metadata, &mut hasher)?;
                    if depth == Depth::Tree && metadata.is_dir() {
                        pending.push(entry);
                    }
                }
            }
        }
        Ok(hasher.finish())
    }
}

/// Hash what tells a change of the file `metadata` is of, unless it changed too lately to.
fn stamp(metadata: &Metadata, hasher: &mut DefaultHasher) -> Result<(), Look> {
    let changed = changed_at(metadata).filter(|at| !is_recent(*at));
    changed.ok_or(Look::Recent)?.hash(hasher);
    metadata.len().hash(hasher);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (metadata.dev(), metadata.ino()).hash(hasher);
    }
    Ok(())
}

/// When a file last changed. Where the system keeps a time that nobody can set, it is that one:
/// a file that is put in the place of another often keeps its modification time (`cp -p`,
/// `rsync -a`, `tar`), and says of a change just made that it is of long ago.
fn changed_at(metadata: &Metadata) -> Option<SystemTime> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let nanos = metadata.ctime_nsec().try_into().ok()?;
        let since = Duration::new(metadata.ctime().try_into().ok()?, nanos);
        SystemTime::UNIX_EPOCH.checked_add(since)
    }
    #[cfg(not(unix))]
    metadata.modified().ok()
}

/// The `entries` of a directory, sorted, where there are no more than are `left` to look at,
/// which are fewer by as many: no more are read than one past those.
fn listed(entries: impl Iterator<Item = PathBuf>, left: &mut usize) -> Option<Vec<PathBuf>> {
    let mut listed: Vec<_> = entries.take(*left + 1).collect();
    *left = left.checked_sub(listed.len())?;
    listed.sort();
    Some(listed)
}

/// Whether a change at `at` is too recent for the clock that dated it to tell another one. One
/// that is still to come was dated by another clock, which says nothing of how long ago it was.
fn is_recent(at: SystemTime) -> bool {
    let fine = (at.duration_since(SystemTime::UNIX_EPOCH)).is_ok_and(|t| t.subsec_nanos() != 0);
    let settle = if fine { FINE_SETTLE } else { SETTLE };
    !(SystemTime::now().duration_since(at)).is_ok_and(|age| age >= settle)
}

/// Wait until what was written before can be told from what is written after.
#[cfg(test)]
pub(super) fn settle() {
    std::thread::sleep(FINE_SETTLE);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rows of more files than are watched are kept as those of a source that is not traced.
    #[test]
    fn more_reads_than_are_traced_are_not_traced() {
        let reads = FileReads::default();
        (0..TRACED_READS).for_each(|i| reads.record(Path::new(&format!("/nowhere/{i}")), false));
        assert_eq!(reads.traced().map(|reads| reads.len()), Some(TRACED_READS));
        reads.record(Path::new("/nowhere/more"), false);
        assert_eq!(reads.traced(), None);
    }

    /// A directory is listed no further than one entry past those left to look at, however
    /// many it has.
    #[test]
    fn a_directory_is_listed_no_further_than_is_looked_at() {
        let read = std::cell::Cell::new(0);
        let entries = (0..).map(|i| {
            read.set(read.get() + 1);
            PathBuf::from(format!("{i}"))
        });
        let mut left = 3;
        assert_eq!(listed(entries, &mut left), None);
        assert_eq!(read.get(), 4);
        let few = ["b", "a"].map(PathBuf::from).into_iter();
        assert_eq!(
            listed(few, &mut left),
            Some(["a", "b"].map(PathBuf::from).to_vec())
        );
        assert_eq!(left, 1);
    }

    #[test]
    fn a_change_is_too_recent_to_tell_for_as_long_as_its_clock_ticks() {
        let now = SystemTime::now();
        let since = (now.duration_since(SystemTime::UNIX_EPOCH)).expect("after the epoch");
        let whole = SystemTime::UNIX_EPOCH + Duration::from_secs(since.as_secs());
        // A whole second a second ago may be a coarse clock's, ticking once in two.
        assert!(is_recent(whole - Duration::from_secs(1)));
        // A fraction of a second only a fine clock keeps.
        assert!(!is_recent(whole - Duration::from_millis(1500)));
        assert!(is_recent(now - Duration::from_millis(10)));
        assert!(is_recent(now + Duration::from_secs(3600)));
    }

    /// What a change leaves as it was hides it no more than what is changed below does: a file
    /// as long and as old as the one it is put in place of, in a directory that is as it was.
    #[test]
    fn a_change_is_seen_as_deep_as_was_read() {
        let dir = tempfile::tempdir().expect("created");
        let file = dir.path().join("sub/file");
        std::fs::create_dir(dir.path().join("sub")).expect("created");
        std::fs::write(&file, "1").expect("written");
        let dated = (std::fs::metadata(&file).and_then(|md| md.modified())).expect("dated");
        let read = || {
            let of = |path: &Path, depth| FileRead::now(path.to_owned(), depth);
            let [itself, entries, tree] = [Depth::Itself, Depth::Entries, Depth::Tree];
            [
                of(&file, itself),
                of(dir.path(), tree),
                of(dir.path(), entries),
                of(dir.path().join("sub").as_path(), itself),
            ]
        };
        let changed = |reads: &[FileRead; 4]| reads.each_ref().map(FileRead::changed);

        // What was read right after it was written may have changed since, unseen.
        let unsettled = read();
        settle();
        let settled = read();
        assert_eq!(changed(&unsettled), [true; 4]);
        assert_eq!(changed(&settled), [false; 4]);

        std::fs::write(&file, "2").expect("written");
        filetime::set_file_mtime(&file, dated.into()).expect("dated");
        settle();
        // Only where a file's time can be set back does such a change go unseen.
        let seen = cfg!(unix);
        assert_eq!(changed(&settled), [seen, seen, false, false]);
    }

    /// A path read shallowly and then across its tree is watched as it looked the first time,
    /// as well: a change between the reads is one the run may not have seen.
    #[test]
    fn a_path_is_watched_as_it_looked_when_it_was_first_read() {
        let dir = tempfile::tempdir().expect("created");
        settle();
        let reads = FileReads::default();
        reads.record(dir.path(), false);
        std::fs::write(dir.path().join("new"), "").expect("written");
        settle();
        reads.record(dir.path(), true);
        let traced = reads.traced().expect("traced");
        let changed: Vec<_> = traced.iter().map(FileRead::changed).collect();
        assert_eq!(changed, [true, false]);
    }
}
