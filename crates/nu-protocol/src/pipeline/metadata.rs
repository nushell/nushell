use std::{
    collections::{HashMap, HashSet, hash_map::RandomState},
    fmt,
    hash::BuildHasher,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

use rustc_hash::FxBuildHasher;
use serde::{Deserialize, Serialize};

use crate::{Record, Span, Value, record};

pub const TABLE_WIDTH_PRIORITY_COLUMNS_METADATA_KEY: &str = "table_width_priority_columns";
pub const SEARCH_HIGHLIGHT_METADATA_KEY: &str = "search_highlight";
pub const ESCAPE_FILENAMES_METADATA_KEY: &str = "escape_filenames";

/// Control-containing names emitted so far by one `ls`. A later projection can
/// still display any of them, even after the bounded path cache is discarded.
/// Keep one copy per distinct name for the lifetime of the display hint.
#[derive(Default)]
pub struct FilenameSet(OnceLock<Mutex<HashSet<Box<str>>>>);

impl FilenameSet {
    /// No need to traverse ordinary rows before the first such name appears.
    pub fn is_empty(&self) -> bool {
        self.0.get().is_none()
    }

    /// Match the whole string. A generated identical copy gets the same label.
    /// Ordinary strings never take the lock or require a hash lookup.
    pub fn contains(&self, text: &str) -> bool {
        self.0.get().is_some_and(|names| {
            text.chars().any(char::is_control)
                && names
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .contains(text)
        })
    }
}

// Keep transient display state out of diagnostics and metadata comparisons.
impl fmt::Debug for FilenameSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FilenameSet").finish_non_exhaustive()
    }
}

impl PartialEq for FilenameSet {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

/// What `find` searched for. Commands that show the results highlight the matches, so that the
/// data itself stays as it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHighlight {
    pub regex: String,
    /// The columns to highlight matches in, or all of them if empty
    pub columns: Vec<String>,
    /// Whether to highlight only the last match in each string
    pub last_match_only: bool,
}

/// Maximum number of path entries retained in a single [`PathMetadataCache`].
///
/// Caps memory usage to ~2 MiB even on deep recursive listings (`ls **/*`).
const MAX_CACHED_ENTRIES: usize = 65_536;

/// Platform-agnostic file type cached by `ls` for downstream path column rendering.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathFileType {
    File,
    Dir,
    Symlink,
    Fifo,
    Socket,
    BlockDevice,
    CharDevice,
    Other,
}

/// Compact per-entry filesystem metadata cached by `ls` (8 bytes).
///
/// On non-Unix platforms `mode` is `0` and `has_multiple_links` is `false`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PackedPathMeta {
    pub file_type: PathFileType,
    pub mode: u32,
    pub has_multiple_links: bool,
}

impl PackedPathMeta {
    /// Returns the expected `"type"` column string emitted by standard `ls`
    /// for this file type, or `None` for [`PathFileType::Other`].
    pub const fn expected_type_str(&self) -> Option<&'static str> {
        match self.file_type {
            PathFileType::File => Some("file"),
            PathFileType::Dir => Some("dir"),
            PathFileType::Symlink => Some("symlink"),
            PathFileType::Fifo => Some("pipe"),
            PathFileType::Socket => Some("socket"),
            PathFileType::BlockDevice => Some("block device"),
            PathFileType::CharDevice => Some("char device"),
            PathFileType::Other => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct EntryKey {
    h1: u64,
    h2: u64,
    len: usize,
}

struct PathMetadataCacheInner {
    cwd: PathBuf,
    check_type_column: bool,
    /// Whether the cached display names can be resolved relative to `cwd`.
    ///
    /// Short-name listings of other directories (`ls -s subdir`, `ls -Ds`) still
    /// carry accurate per-entry metadata, but their bare basenames do not name
    /// the entries under `cwd`; for those, the listing's full entry paths are kept
    /// alongside the metadata so viewers can still style and link each row.
    paths_resolvable_from_cwd: bool,
    hash_state: (RandomState, RandomState),
    full: AtomicBool,
    entries: Mutex<HashMap<EntryKey, PackedPathMeta, FxBuildHasher>>,
    /// Full entry paths for names that do not resolve relative to `cwd`.
    ///
    /// `None` marks a display name that was inserted with two different full
    /// paths, so viewers cannot tell which entry a row refers to and must not
    /// use either path or the cached metadata.
    unresolved_paths: Mutex<HashMap<EntryKey, Option<Arc<PathBuf>>, FxBuildHasher>>,
}

impl PathMetadataCacheInner {
    fn key_for(&self, display_name: &str) -> EntryKey {
        EntryKey {
            h1: self.hash_state.0.hash_one(display_name),
            h2: self.hash_state.1.hash_one(display_name),
            len: display_name.len(),
        }
    }
}

/// Bounded, non-serialized cache of per-path filesystem metadata attached by `ls`
/// so viewers such as `table` can style path columns without redundant `stat` syscalls.
///
/// Entries are keyed by a per-cache 128-bit keyed SipHash-1-3 of the display name
/// plus its byte length, avoiding per-entry `String` allocations while remaining
/// HashDoS-resistant.
#[derive(Clone, Default)]
pub struct PathMetadataCache(Option<Arc<PathMetadataCacheInner>>);

impl PathMetadataCache {
    /// Creates an active cache scoped to `cwd`.
    ///
    /// Set `check_type_column` to `true` for standard `ls` output and `false`
    /// when `"type"` carries MIME types (`ls -m`).
    ///
    /// Set `paths_resolvable_from_cwd` to `false` for short-name listings of other
    /// directories, where the cached metadata describes the listed entries but their
    /// displayed basenames do not point to entries inside `cwd`.
    pub fn new(cwd: PathBuf, check_type_column: bool, paths_resolvable_from_cwd: bool) -> Self {
        Self(Some(Arc::new(PathMetadataCacheInner {
            cwd,
            check_type_column,
            paths_resolvable_from_cwd,
            hash_state: (RandomState::new(), RandomState::new()),
            full: AtomicBool::new(false),
            entries: Mutex::new(HashMap::with_hasher(FxBuildHasher)),
            unresolved_paths: Mutex::new(HashMap::with_hasher(FxBuildHasher)),
        })))
    }

    /// Working directory this cache was populated relative to, if active.
    pub fn cwd(&self) -> Option<&Path> {
        self.0.as_ref().map(|inner| inner.cwd.as_path())
    }

    /// Whether consumers should validate the record's `"type"` column against the cached type.
    pub fn check_type_column(&self) -> bool {
        self.0.as_ref().is_some_and(|inner| inner.check_type_column)
    }

    /// Returns whether this cache is active (`Some`).
    pub fn is_active(&self) -> bool {
        self.0.is_some()
    }

    /// Returns the number of cached entries.
    pub fn len(&self) -> usize {
        self.0.as_ref().map_or(0, |inner| {
            inner
                .entries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .len()
        })
    }

    /// Returns `true` if the cache contains no entries (or is inactive).
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Detaches and drops any cached entries from this handle.
    pub fn clear(&mut self) {
        self.0 = None;
    }

    /// Reserves capacity for up to `additional` entries, clamped so the map never
    /// over-allocates beyond the bounded cache limit.
    pub fn reserve(&self, additional: usize) {
        let Some(inner) = &self.0 else {
            return;
        };
        if inner.full.load(Ordering::Relaxed) {
            return;
        }
        let mut map = inner.entries.lock().unwrap_or_else(|e| e.into_inner());
        let remaining = MAX_CACHED_ENTRIES.saturating_sub(map.len());
        let to_reserve = additional.min(remaining);
        if to_reserve > 0 {
            map.reserve(to_reserve);
        }
    }

    /// Inserts metadata for `display_name` if the cache is active and below capacity.
    ///
    /// `full_path` is retained only for caches whose display names do not resolve
    /// relative to `cwd`, allowing viewers to style and link short-name listings
    /// of other directories without guessing from the bare basename.
    pub fn insert(&self, display_name: &str, meta: PackedPathMeta, full_path: &Path) {
        let Some(inner) = &self.0 else {
            return;
        };
        if inner.paths_resolvable_from_cwd && inner.full.load(Ordering::Relaxed) {
            return;
        }
        let key = inner.key_for(display_name);
        let mut map = inner.entries.lock().unwrap_or_else(|e| e.into_inner());
        // Once the cache has been full it stays full: dropping an ambiguous
        // entry must not free a slot for a name that was skipped earlier.
        let at_capacity = inner.full.load(Ordering::Relaxed) || map.len() >= MAX_CACHED_ENTRIES;
        if !inner.paths_resolvable_from_cwd {
            let mut paths = inner
                .unresolved_paths
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match paths.get(&key) {
                // The same short name came from a second directory: neither path
                // identifies the row reliably, so drop both the path and metadata.
                Some(Some(previous)) if previous.as_path() != full_path => {
                    paths.insert(key, None);
                    map.remove(&key);
                    return;
                }
                Some(None) => return,
                _ => {}
            }
            if !at_capacity {
                paths.insert(key, Some(Arc::new(full_path.to_path_buf())));
            }
        }
        if at_capacity {
            inner.full.store(true, Ordering::Relaxed);
            return;
        }
        map.insert(key, meta);
    }

    /// Looks up cached metadata for `display_name`.
    pub fn get(&self, display_name: &str) -> Option<PackedPathMeta> {
        let inner = self.0.as_ref()?;
        let key = inner.key_for(display_name);
        let map = inner.entries.lock().unwrap_or_else(|e| e.into_inner());
        map.get(&key).copied()
    }

    /// Looks up the full entry path stored for an unresolved display name.
    ///
    /// Returns `None` when the cache is inactive or the name resolves relative to
    /// `cwd`, `Some(None)` when the name maps to multiple full paths, and
    /// `Some(Some(path))` when it identifies a unique entry.
    pub fn get_full_path(&self, display_name: &str) -> Option<Option<Arc<PathBuf>>> {
        let inner = self.0.as_ref()?;
        let key = inner.key_for(display_name);
        inner
            .unresolved_paths
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned()
    }
}

impl fmt::Debug for PathMetadataCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Some(inner) => {
                let len = inner
                    .entries
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .len();
                f.debug_struct("PathMetadataCache")
                    .field("cwd", &inner.cwd)
                    .field("entries", &len)
                    .finish()
            }
            None => f.write_str("PathMetadataCache(None)"),
        }
    }
}

impl PartialEq for PathMetadataCache {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

/// Metadata that is valid for the whole [`PipelineData`](crate::PipelineData)
///
/// ## Custom Metadata
///
/// The `custom` field allows commands and plugins to attach arbitrary metadata to pipeline data.
/// To avoid key collisions, it is recommended to use namespaced keys with an underscore separator:
///
/// - `"http_response"` - HTTP response metadata (status, headers, etc.)
/// - `"polars_schema"` - DataFrame schema information
/// - `"custom_plugin_field"` - Plugin-specific metadata
///
/// This convention helps ensure different commands and plugins don't overwrite each other's metadata.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct PipelineMetadata {
    pub data_source: DataSource,
    pub path_columns: Vec<String>,
    pub content_type: Option<String>,
    #[serde(default)]
    pub custom: Record,
    #[doc(hidden)]
    #[serde(skip)]
    pub path_metadata_cache: PathMetadataCache,
    #[doc(hidden)]
    #[serde(skip)]
    pub filenames: Option<Arc<FilenameSet>>,
}

impl PipelineMetadata {
    pub fn with_data_source(self, data_source: DataSource) -> Self {
        Self {
            data_source,
            ..self
        }
    }

    pub fn with_path_columns(self, path_columns: Vec<String>) -> Self {
        Self {
            path_columns,
            path_metadata_cache: PathMetadataCache::default(),
            ..self
        }
    }

    pub fn with_content_type(self, content_type: Option<String>) -> Self {
        Self {
            content_type,
            ..self
        }
    }

    /// Set table width-priority columns in custom metadata.
    ///
    /// This helper accepts plain strings to avoid manually constructing `Value::list`.
    pub fn set_table_width_priority_columns<I, S>(&mut self, span: Span, columns: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let columns: Vec<Value> = columns
            .into_iter()
            .map(|column| Value::string(column.as_ref(), span))
            .collect();

        // Replace an existing entry if present.
        self.custom
            .retain(|key, _| key != TABLE_WIDTH_PRIORITY_COLUMNS_METADATA_KEY);

        if !columns.is_empty() {
            self.custom.push(
                TABLE_WIDTH_PRIORITY_COLUMNS_METADATA_KEY.to_string(),
                Value::list(columns, span),
            );
        }
    }

    /// Return a recorder for the streaming producer. Only consumers holding
    /// the display hint keep the names alive. Ordinary names take no lock.
    pub fn track_filenames(&mut self) -> impl Fn(&str) + use<> {
        let filenames = Arc::new(FilenameSet::default());
        let sink = Arc::downgrade(&filenames);
        self.filenames = Some(filenames);
        move |name| {
            if name.chars().any(char::is_control)
                && let Some(filenames) = sink.upgrade()
            {
                filenames
                    .0
                    .get_or_init(Mutex::default)
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(name.into());
            }
        }
    }

    /// The output no longer represents filenames from `ls`.
    pub fn clear_escape_filenames(&mut self) {
        self.filenames = None;
    }

    /// Ask the command that shows the data to highlight matches.
    pub fn set_search_highlight(&mut self, span: Span, highlight: &SearchHighlight) {
        let columns = highlight
            .columns
            .iter()
            .map(|column| Value::string(column, span))
            .collect();
        self.custom.insert(
            SEARCH_HIGHLIGHT_METADATA_KEY,
            Value::record(
                record! {
                    "regex" => Value::string(&highlight.regex, span),
                    "columns" => Value::list(columns, span),
                    "last_match_only" => Value::bool(highlight.last_match_only, span),
                },
                span,
            ),
        );
    }

    /// Forget what to highlight, because the data has been replaced with new values.
    pub fn clear_search_highlight(&mut self) {
        self.custom.remove(SEARCH_HIGHLIGHT_METADATA_KEY);
    }

    /// The matches to highlight, if any.
    pub fn search_highlight(&self) -> Option<SearchHighlight> {
        let highlight = self
            .custom
            .get(SEARCH_HIGHLIGHT_METADATA_KEY)?
            .as_record()
            .ok()?;
        let columns = match highlight.get("columns") {
            Some(columns) => columns
                .as_list()
                .ok()?
                .iter()
                .map(|column| column.as_str().map(str::to_owned))
                .collect::<Result<_, _>>()
                .ok()?,
            None => vec![],
        };
        Some(SearchHighlight {
            regex: highlight.get("regex")?.as_str().ok()?.to_owned(),
            columns,
            last_match_only: highlight
                .get("last_match_only")
                .is_some_and(|last| last.as_bool().unwrap_or(false)),
        })
    }

    /// Builder-style variant of [`PipelineMetadata::set_table_width_priority_columns`].
    pub fn with_table_width_priority_columns<I, S>(mut self, span: Span, columns: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.set_table_width_priority_columns(span, columns);
        self
    }

    /// Transform metadata for the `collect` operation.
    ///
    /// After collecting a stream into a value, `FilePath` data sources are no longer meaningful
    /// and should be converted to `None`. If all metadata fields become empty after this
    /// transformation, returns `None` to avoid carrying around empty metadata.
    pub fn for_collect(self) -> Option<Self> {
        let Self {
            data_source,
            path_columns,
            content_type,
            custom,
            mut path_metadata_cache,
            filenames,
        } = self;

        // Transform FilePath to None after collect
        let data_source = match data_source {
            DataSource::FilePath(_) => DataSource::None,
            other => other,
        };

        if path_columns.is_empty() {
            path_metadata_cache.clear();
        }

        // Return None if completely empty
        if matches!(data_source, DataSource::None)
            && path_columns.is_empty()
            && content_type.is_none()
            && custom.is_empty()
            && filenames.is_none()
        {
            None
        } else {
            Some(Self {
                data_source,
                path_columns,
                content_type,
                custom,
                path_metadata_cache,
                filenames,
            })
        }
    }
}

/// Describes where the particular [`PipelineMetadata`] originates.
///
/// This can either be a particular family of commands or the opened file to protect against
/// overwrite-attempts properly.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub enum DataSource {
    HtmlThemes,
    FilePath(PathBuf),
    #[default]
    None,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filename_tracking_is_sparse_and_follows_the_display_hint() {
        let mut metadata = PipelineMetadata::default();
        let track = metadata.track_filenames();
        let mut collected = metadata.clone().for_collect().expect("display hint");
        metadata.clear_escape_filenames();
        assert!(metadata.filenames.is_none());

        let names = collected.filenames.as_ref().expect("shared names");
        track("plain");
        assert!(names.is_empty());
        track("a\tb");
        track("a\tb");
        assert!(names.contains("a\tb"));
        assert!(!names.contains("prefix a\tb"));
        assert_eq!(names.0.get().unwrap().lock().unwrap().len(), 1);
        let json = serde_json::to_string(&collected).expect("serialize metadata");
        assert!(!json.contains("filenames"));
        let weak = Arc::downgrade(names);
        collected.clear_escape_filenames();
        assert!(weak.upgrade().is_none());
    }

    fn sample_meta(file_type: PathFileType) -> PackedPathMeta {
        PackedPathMeta {
            file_type,
            mode: 0o100755,
            has_multiple_links: true,
        }
    }

    #[test]
    fn path_metadata_cache_insert_get_and_expected_type_str() {
        let cache = PathMetadataCache::new(PathBuf::from("/tmp/work"), true, true);
        assert!(cache.is_active());
        assert!(cache.is_empty());
        assert_eq!(cache.cwd(), Some(Path::new("/tmp/work")));
        assert!(cache.check_type_column());

        let file_meta = sample_meta(PathFileType::File);
        let dir_meta = PackedPathMeta {
            file_type: PathFileType::Dir,
            mode: 0o040755,
            has_multiple_links: false,
        };
        cache.insert("Cargo.toml", file_meta, Path::new("/tmp/work/Cargo.toml"));
        cache.insert("src", dir_meta, Path::new("/tmp/work/src"));

        assert_eq!(cache.len(), 2);
        assert_eq!(cache.get("Cargo.toml"), Some(file_meta));
        assert_eq!(cache.get("src"), Some(dir_meta));
        assert_eq!(cache.get("missing"), None);

        assert_eq!(
            sample_meta(PathFileType::File).expected_type_str(),
            Some("file")
        );
        assert_eq!(
            sample_meta(PathFileType::Dir).expected_type_str(),
            Some("dir")
        );
        assert_eq!(
            sample_meta(PathFileType::Symlink).expected_type_str(),
            Some("symlink")
        );
        assert_eq!(
            sample_meta(PathFileType::Fifo).expected_type_str(),
            Some("pipe")
        );
        assert_eq!(
            sample_meta(PathFileType::Socket).expected_type_str(),
            Some("socket")
        );
        assert_eq!(
            sample_meta(PathFileType::BlockDevice).expected_type_str(),
            Some("block device")
        );
        assert_eq!(
            sample_meta(PathFileType::CharDevice).expected_type_str(),
            Some("char device")
        );
        assert_eq!(sample_meta(PathFileType::Other).expected_type_str(), None);
    }

    #[test]
    fn path_metadata_cache_unresolved_names_store_metadata_and_reject_ambiguous_names() {
        let cache = PathMetadataCache::new(PathBuf::from("/tmp/work"), true, false);
        assert!(cache.is_active());
        assert!(cache.cwd().is_some());

        let dir_meta = sample_meta(PathFileType::Dir);
        cache.insert("subdir", dir_meta, Path::new("/tmp/other/subdir"));
        assert_eq!(cache.get("subdir"), Some(dir_meta));
        assert_eq!(
            cache
                .get_full_path("subdir")
                .flatten()
                .as_deref()
                .map(PathBuf::as_path),
            Some(Path::new("/tmp/other/subdir"))
        );

        // The same display name from a different path is ambiguous: neither the
        // cached metadata nor either full path can identify a row reliably.
        let file_meta = sample_meta(PathFileType::File);
        cache.insert("subdir", file_meta, Path::new("/tmp/elsewhere/subdir"));
        assert_eq!(cache.get("subdir"), None);
        assert_eq!(cache.get_full_path("subdir"), Some(None));
        cache.insert("subdir", file_meta, Path::new("/tmp/third/subdir"));
        assert_eq!(cache.get("subdir"), None);
        assert_eq!(cache.get_full_path("subdir"), Some(None));

        let resolved = PathMetadataCache::new(PathBuf::from("/tmp/work"), true, true);
        resolved.insert("a.txt", dir_meta, Path::new("/tmp/work/a.txt"));
        assert!(resolved.get_full_path("a.txt").is_none());
        let inactive = PathMetadataCache::default();
        assert!(inactive.get_full_path("a.txt").is_none());
    }

    #[test]
    fn path_metadata_cache_cap_reserve_clamping_and_full_fast_reject() {
        let cache = PathMetadataCache::new(PathBuf::from("/tmp"), true, true);
        // Huge reservation must clamp to MAX_CACHED_ENTRIES instead of OOMing.
        cache.reserve(usize::MAX);
        let inner = cache.0.as_ref().expect("active cache");
        {
            let map = inner.entries.lock().unwrap_or_else(|e| e.into_inner());
            // HashMap capacity rounds up to a power-of-two bucket count, well below 4x cap.
            assert!(map.capacity() <= MAX_CACHED_ENTRIES * 2);
        }

        let meta = sample_meta(PathFileType::File);
        for i in 0..(MAX_CACHED_ENTRIES + 128) {
            let name = format!("entry_{i}");
            cache.insert(&name, meta, Path::new(&name));
        }

        assert_eq!(cache.len(), MAX_CACHED_ENTRIES);
        assert!(inner.full.load(Ordering::Relaxed));
        // Entries beyond the cap were rejected.
        assert_eq!(cache.get(&format!("entry_{MAX_CACHED_ENTRIES}")), None);
        assert_eq!(cache.get("entry_0"), Some(meta));
    }

    #[test]
    fn path_metadata_cache_rejects_ambiguous_names_after_capacity() {
        let cache = PathMetadataCache::new(PathBuf::from("/tmp/work"), true, false);
        let meta = sample_meta(PathFileType::File);
        cache.insert("early", meta, Path::new("/tmp/first/early"));
        for i in 0..MAX_CACHED_ENTRIES {
            let name = format!("entry_{i}");
            cache.insert(&name, meta, Path::new(&name));
        }
        assert_eq!(cache.len(), MAX_CACHED_ENTRIES);

        // Even after the cache is full, seeing `early` from another directory must
        // invalidate the cached path and metadata instead of keeping the first path.
        cache.insert("early", meta, Path::new("/tmp/second/early"));
        assert_eq!(cache.get("early"), None);
        assert_eq!(cache.get_full_path("early"), Some(None));

        // A name skipped while the cache was full is not cached afterwards either.
        cache.insert("late", meta, Path::new("/tmp/third/late"));
        assert_eq!(cache.get("late"), None);
        assert_eq!(cache.get_full_path("late"), None);
    }

    #[test]
    fn path_metadata_cache_debug_is_concise() {
        let empty = PathMetadataCache::default();
        assert_eq!(format!("{empty:?}"), "PathMetadataCache(None)");

        let cache = PathMetadataCache::new(PathBuf::from("/tmp/dir"), true, true);
        cache.insert("a.txt", sample_meta(PathFileType::File), Path::new("a.txt"));
        cache.insert("b.txt", sample_meta(PathFileType::File), Path::new("b.txt"));
        let dbg = format!("{cache:?}");
        assert!(dbg.contains("PathMetadataCache"));
        assert!(dbg.contains("entries: 2"));
        assert!(dbg.len() < 128, "Debug output should stay concise: {dbg}");
    }

    #[test]
    fn path_metadata_cache_partial_eq_transparency_and_serde_skip() {
        let cache = PathMetadataCache::new(PathBuf::from("/tmp"), true, true);
        cache.insert(
            "foo.rs",
            sample_meta(PathFileType::File),
            Path::new("foo.rs"),
        );

        let with_cache = PipelineMetadata {
            path_columns: vec!["name".to_string()],
            path_metadata_cache: cache,
            ..Default::default()
        };
        let without_cache = PipelineMetadata {
            path_columns: vec!["name".to_string()],
            ..Default::default()
        };

        assert_eq!(with_cache, without_cache);

        let json = serde_json::to_string(&with_cache).expect("serialize metadata");
        assert!(!json.contains("path_metadata_cache"));
        let roundtrip: PipelineMetadata =
            serde_json::from_str(&json).expect("deserialize metadata");
        assert!(!roundtrip.path_metadata_cache.is_active());
        assert_eq!(roundtrip, with_cache);
    }

    #[test]
    fn pipeline_metadata_clears_cache_on_with_path_columns_and_for_collect() {
        let cache = PathMetadataCache::new(PathBuf::from("/tmp"), true, true);
        cache.insert("a.rs", sample_meta(PathFileType::File), Path::new("a.rs"));

        let meta = PipelineMetadata {
            path_columns: vec!["name".to_string()],
            path_metadata_cache: cache.clone(),
            ..Default::default()
        };
        let updated = meta.with_path_columns(vec!["path".to_string()]);
        assert!(!updated.path_metadata_cache.is_active());

        // for_collect ignores cache in emptiness check (returns None when only cache is set).
        let only_cache = PipelineMetadata {
            path_metadata_cache: cache.clone(),
            ..Default::default()
        };
        assert!(only_cache.for_collect().is_none());

        // for_collect drops cache when path_columns is empty even if content_type keeps metadata alive.
        let content_only = PipelineMetadata {
            content_type: Some("text/plain".to_string()),
            path_metadata_cache: cache.clone(),
            ..Default::default()
        };
        let collected = content_only
            .for_collect()
            .expect("content_type keeps metadata");
        assert!(!collected.path_metadata_cache.is_active());

        // for_collect preserves cache when path_columns is non-empty.
        let with_paths = PipelineMetadata {
            path_columns: vec!["name".to_string()],
            path_metadata_cache: cache,
            ..Default::default()
        };
        let collected = with_paths
            .for_collect()
            .expect("path_columns keeps metadata");
        assert!(collected.path_metadata_cache.is_active());
        assert_eq!(collected.path_metadata_cache.len(), 1);
    }
}
