//! How much, and how recently, the user has used each command, argument and directory, read from
//! the history, to rank candidates the way zoxide ranks directories.
//!
//! The index reads the most recent [`SCANNED`] history lines. Every command head (and a two-word
//! head such as `str trim`, when that is a command the engine knows), every argument word and
//! every directory the user was in is kept with the time it was used, and a candidate's
//! *frecency* is the sum of the [`weight`] of each of its uses: a use in the last hour counts
//! four times, one in the last day twice, one in the last week half and an older one a quarter.
//!
//! - A command is ranked by its own uses.
//! - An argument is ranked by the uses it had as an argument of the same command (`git checkout`
//!   and `main`), and by the uses it had under any other at [`OTHER_COMMAND`] of the weight. A use
//!   in the directory the user is in now counts [`HERE`] times.
//! - A path is ranked by the times it was named in a command line, resolved against the directory
//!   that line ran in. A directory asked for as one (`cd `) also counts the times the user was in
//!   it, and half of those in the directories below it.
//!
//! What a history without times (the plain text file) has is counted with every use at weight one.
//!
//! A candidate's frecency becomes [`Score::used`](super::rank::Score::used), on a logarithmic
//! scale so that the first uses count most. Where text is typed it is at most [`CAP`], so a better
//! match still wins over a favourite; where nothing is, the scale has no cap and recency leads.

use super::rank::Boost;
use nu_path::expand_path_with;
use reedline::{History, HistoryItem, HistoryItemId, SearchDirection, SearchQuery};
use std::{
    borrow::Cow,
    collections::HashMap,
    path::{Path, PathBuf, is_separator},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

const SCANNED: i64 = 5000;
const CAP: i32 = 40;
const UNCAPPED: i32 = 10_000;
const LONGEST_WORD: usize = 64;
const OTHER_COMMAND: f64 = 0.25;
const HERE: f64 = 2.0;
const BELOW: f64 = 0.5;
const ANCESTORS: usize = 8;

const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;
const WEEK: i64 = 7 * DAY;

const NOT_TIMED: i64 = i64::MIN;
const NO_DIR: u32 = u32::MAX;

/// The key a path is kept and looked up under: where the file system ignores case, so does the
/// key, and on Windows `/` and `\` are the same separator.
fn keyed(path: &str) -> Cow<'_, str> {
    if cfg!(windows) {
        Cow::Owned(path.to_lowercase().replace('/', "\\"))
    } else if cfg!(target_os = "macos") {
        Cow::Owned(path.to_lowercase())
    } else {
        Cow::Borrowed(path)
    }
}

/// Opens a handle on the history of its own, to read it from another thread than the line
/// editor's.
pub(crate) type HistoryReader = Arc<dyn Fn() -> Option<Box<dyn History>> + Send + Sync>;

/// How much a use `age` seconds old counts, as zoxide weighs it.
pub(crate) fn weight(age: i64) -> f64 {
    if age < HOUR {
        4.0
    } else if age < DAY {
        2.0
    } else if age < WEEK {
        0.5
    } else {
        0.25
    }
}

/// The seconds since the Unix epoch.
pub(crate) fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since| i64::try_from(since.as_secs()).ok())
        .unwrap_or_default()
}

#[derive(Debug, Clone, Copy)]
struct Use {
    at: i64,
    head: u32,
    dir: u32,
}

impl Use {
    fn weight(&self, now: i64) -> f64 {
        if self.at == NOT_TIMED {
            1.0
        } else {
            weight(now.saturating_sub(self.at))
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Visit {
    at: i64,
    exact: bool,
}

#[derive(Debug, Default)]
struct Names(HashMap<String, u32>);

impl Names {
    fn id(&mut self, name: &str) -> u32 {
        let next = u32::try_from(self.0.len()).unwrap_or(NO_DIR - 1);
        *self.0.entry(name.to_owned()).or_insert(next)
    }

    fn get(&self, name: &str) -> Option<u32> {
        self.0.get(name).copied()
    }
}

/// Where a history stands: how many lines it has, and which is the newest. A history that keeps
/// a fixed number of lines drops the oldest as it takes a new one, and only the newest says so.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Mark {
    pub(crate) len: i64,
    pub(crate) newest: Option<(Option<HistoryItemId>, String)>,
}

impl Mark {
    /// Where `history` stands, or `None` where it cannot be read.
    pub(crate) fn of(history: &dyn History) -> Option<Self> {
        let query = SearchQuery {
            limit: Some(1),
            ..SearchQuery::everything(SearchDirection::Backward, None)
        };
        let newest = history.search(query).ok()?.into_iter().next();
        Some(Self {
            len: history.count_all().ok()?,
            newest: newest.map(|item| (item.id, item.command_line)),
        })
    }
}

/// What the history says about how much each command, argument and directory is used.
#[derive(Debug, Default)]
pub(crate) struct UsageIndex {
    /// Where the history stood when it was read.
    mark: Mark,
    heads: HashMap<String, Vec<Use>>,
    words: HashMap<String, Vec<Use>>,
    named: HashMap<String, Vec<Use>>,
    visits: HashMap<String, Vec<Visit>>,
    head_names: Names,
    dir_names: Names,
}

/// Which kind of candidate a boost is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Used {
    Command,
    Argument,
    Path { directories: bool },
}

/// What a candidate is asked for, which decides which of its uses count.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Asking<'a> {
    pub(crate) head: Option<&'a str>,
    pub(crate) cwd: Option<&'a str>,
    pub(crate) beneath: Option<&'a Path>,
    pub(crate) nothing_typed: bool,
    pub(crate) now: i64,
}

impl UsageIndex {
    /// Reads the newest [`SCANNED`] lines of `history`, or `None` where it cannot be read: an
    /// index of a history that could not be read would say nothing was ever used.
    pub(crate) fn scan(history: &dyn History, is_command: impl Fn(&str) -> bool) -> Option<Self> {
        let query = SearchQuery {
            limit: Some(SCANNED),
            ..SearchQuery::everything(SearchDirection::Backward, None)
        };
        let lines = history.search(query).ok()?;
        let mark = Mark {
            len: history.count_all().ok()?,
            newest: lines
                .first()
                .map(|item| (item.id, item.command_line.clone())),
        };
        Some(Self::from_items(&lines, mark, is_command))
    }

    fn from_items(lines: &[HistoryItem], mark: Mark, is_command: impl Fn(&str) -> bool) -> Self {
        let mut index = Self {
            mark,
            ..Self::default()
        };
        let mut visited: HashMap<&str, Vec<i64>> = HashMap::new();
        for item in lines {
            let at = item
                .start_timestamp
                .map_or(NOT_TIMED, |at| at.to_millis().div_euclid(1000));
            let cwd = item.cwd.as_deref().filter(|cwd| !cwd.is_empty());
            index.count_line(&item.command_line, at, cwd, &is_command);
            if let Some(cwd) = cwd.filter(|_| at != NOT_TIMED) {
                visited.entry(cwd).or_default().push(at);
            }
        }
        for (dir, times) in visited {
            for (steps, ancestor) in Path::new(dir).ancestors().enumerate() {
                if ancestor.parent().is_none() {
                    break;
                }
                index
                    .visits
                    .entry(keyed(&ancestor.to_string_lossy()).into_owned())
                    .or_default()
                    .extend(times.iter().map(|&at| Visit {
                        at,
                        exact: steps == 0,
                    }));
            }
        }
        index
    }

    /// Where the history stood when it was read.
    pub(crate) fn mark(&self) -> &Mark {
        &self.mark
    }

    fn count_line(
        &mut self,
        line: &str,
        at: i64,
        cwd: Option<&str>,
        is_command: &impl Fn(&str) -> bool,
    ) {
        let dir = cwd.map_or(NO_DIR, |cwd| self.dir_names.id(&keyed(cwd)));
        for stage in line.split(['|', ';', '\n']) {
            let mut words = stage
                .split_whitespace()
                .map(|w| w.trim_matches(['"', '\'', '`']))
                .filter(|w| !w.is_empty() && w.len() <= LONGEST_WORD);
            let Some(head) = words.next().map(|h| h.trim_start_matches(['^', '%'])) else {
                continue;
            };
            let mut head_id = self.head_names.id(head);
            let used = |head| Use { at, head, dir };
            self.heads
                .entry(head.to_owned())
                .or_default()
                .push(used(head_id));

            let mut arguments = words.filter(|w| !w.starts_with(['-', '$', '(', '{', '[']));
            if let Some(second) = arguments.next() {
                self.count_word(second, used(head_id), cwd);
                let two_words = format!("{head} {second}");
                if is_command(&two_words) {
                    head_id = self.head_names.id(&two_words);
                    self.heads.entry(two_words).or_default().push(used(head_id));
                }
            }
            for word in arguments {
                self.count_word(word, used(head_id), cwd);
            }
        }
    }

    fn count_word(&mut self, word: &str, used: Use, cwd: Option<&str>) {
        self.words.entry(word.to_owned()).or_default().push(used);
        let Some(cwd) = cwd else {
            return;
        };
        let mut credited = expand_path_with(word, cwd, true);
        for _ in 0..=ANCESTORS {
            self.named
                .entry(keyed(&credited.to_string_lossy()).into_owned())
                .or_default()
                .push(used);
            match credited.parent() {
                Some(parent)
                    if parent.parent().is_some() && !Path::new(cwd).starts_with(parent) =>
                {
                    credited = parent.to_path_buf();
                }
                _ => break,
            }
        }
    }

    fn argument(&self, uses: Option<&Vec<Use>>, asking: &Asking) -> f64 {
        let head = asking.head.and_then(|h| self.head_names.get(h));
        let here = asking.cwd.and_then(|c| self.dir_names.get(&keyed(c)));
        uses.map_or(0.0, |uses| {
            uses.iter()
                .map(|used| {
                    let cmd = match (asking.head, head) {
                        (None, _) => 1.0,
                        (Some(_), Some(h)) if used.head == h => 1.0,
                        _ => OTHER_COMMAND,
                    };
                    let place = if here == Some(used.dir) { HERE } else { 1.0 };
                    used.weight(asking.now) * cmd * place
                })
                .sum()
        })
    }

    /// The frecency of `name`, as a candidate of `kind`.
    pub(crate) fn frecency(&self, kind: Used, name: &str, asking: &Asking) -> f64 {
        match kind {
            Used::Command => self
                .heads
                .get(name)
                .map_or(0.0, |uses| uses.iter().map(|u| u.weight(asking.now)).sum()),
            Used::Argument => self.argument(self.words.get(name), asking),
            Used::Path { directories } => {
                let Some(path) = asking.beneath.map(|b| b.join(name)) else {
                    return 0.0;
                };
                let path = path.to_string_lossy();
                let path = keyed(path.trim_end_matches(is_separator));
                let named = self.argument(self.named.get(path.as_ref()), asking);
                if !directories {
                    return named;
                }
                let visited = self.visits.get(path.as_ref()).map_or(0.0, |visits| {
                    visits
                        .iter()
                        .map(|v| {
                            weight(asking.now.saturating_sub(v.at))
                                * if v.exact { 1.0 } else { BELOW }
                        })
                        .sum()
                });
                named + visited
            }
        }
    }

    /// The boost for `name`, as a candidate of `kind`.
    pub(crate) fn boost(&self, kind: Used, name: &str, asking: &Asking) -> Boost {
        let cap = if asking.nothing_typed { UNCAPPED } else { CAP };
        Boost {
            used: scaled(self.frecency(kind, name, asking), cap),
            git: 0,
        }
    }
}

fn scaled(frecency: f64, cap: i32) -> i32 {
    ((8.0 * (1.0 + frecency).log2()) as i32).min(cap)
}

/// A reader of the history `engine_state` is configured with, if it can be opened a second time.
pub(crate) fn history_reader(
    engine_state: &nu_protocol::engine::EngineState,
) -> Option<HistoryReader> {
    use nu_protocol::HistoryFileFormat;
    let config = engine_state.history_config()?;
    let path: PathBuf = engine_state.history_path()?;
    Some(Arc::new(move || -> Option<Box<dyn History>> {
        match config.file_format {
            HistoryFileFormat::Plaintext => {
                reedline::FileBackedHistory::with_file(config.max_size as usize, path.clone())
                    .ok()
                    .map(|h| Box::new(h) as Box<dyn History>)
            }
            #[cfg(feature = "sqlite")]
            HistoryFileFormat::Sqlite => {
                reedline::SqliteBackedHistory::with_file(path.clone(), None, None)
                    .ok()
                    .map(|h| Box::new(h) as Box<dyn History>)
            }
            #[cfg(not(feature = "sqlite"))]
            HistoryFileFormat::Sqlite => None,
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use reedline::{FileBackedHistory, HistoryTimestamp};

    const NOW: i64 = 1_800_000_000;

    fn history(lines: &[&str]) -> FileBackedHistory {
        let mut history = FileBackedHistory::new(2 * SCANNED as usize).expect("capacity");
        for line in lines {
            history
                .save(HistoryItem::from_command_line(*line))
                .expect("saves");
        }
        history
    }

    fn timed(lines: &[(i64, &str, &str)]) -> UsageIndex {
        let items: Vec<_> = lines
            .iter()
            .rev()
            .map(|(ago, cwd, line)| {
                let mut item = HistoryItem::from_command_line(*line);
                item.start_timestamp = Some(HistoryTimestamp::from_millis((NOW - ago) * 1000));
                item.cwd = Some((*cwd).to_owned());
                item
            })
            .collect();
        let mark = Mark {
            len: items.len() as i64,
            ..Mark::default()
        };
        UsageIndex::from_items(&items, mark, |name| name == "git checkout")
    }

    fn asking(head: Option<&str>) -> Asking<'_> {
        Asking {
            head,
            now: NOW,
            ..Asking::default()
        }
    }

    #[test]
    fn heads_arguments_weights_frecency_paths_and_scan_bounds() {
        let index = UsageIndex::scan(
            &history(&["cargo build --release", "ls src | str trim", "cargo build"]),
            |n| n == "str trim",
        )
        .expect("a history that is read");
        assert_eq!(index.mark().len, 3);
        for (name, count) in [("cargo", 2), ("ls", 1), ("str trim", 1), ("str", 1)] {
            assert_eq!(index.heads.get(name).map(Vec::len), Some(count), "{name}");
        }
        assert_eq!(
            (
                index.words.get("build").map(Vec::len),
                index.words.get("src").map(Vec::len)
            ),
            (Some(2), Some(1))
        );
        assert!(!index.words.contains_key("--release"));
        let idx2 = UsageIndex::scan(&history(&["str trim", "ls", "str trim"]), |n| {
            n == "str trim"
        })
        .expect("a history that is read");
        assert_eq!(idx2.heads.get("str trim").map(Vec::len), Some(2));

        #[rustfmt::skip]
        let ages = [
            (-5, 4.0), (0, 4.0), (HOUR - 1, 4.0), (HOUR, 2.0), (DAY - 1, 2.0),
            (DAY, 0.5), (WEEK - 1, 0.5), (WEEK, 0.25), (100 * WEEK, 0.25),
        ];
        for (age, w) in ages {
            assert_eq!(weight(age), w, "{age}");
        }

        let decayed = timed(&[
            (10, "/p", "ls a"),
            (2 * HOUR, "/p", "ls b"),
            (3 * DAY, "/p", "ls c"),
            (30 * DAY, "/p", "ls d"),
            (30 * DAY, "/p", "rm e"),
        ]);
        for (cmd, want) in [("ls", 4.0 + 2.0 + 0.5 + 0.25), ("rm", 0.25), ("mv", 0.0)] {
            assert_eq!(decayed.frecency(Used::Command, cmd, &asking(None)), want);
        }

        let args = timed(&[
            (10, "/p", "git checkout main"),
            (2 * HOUR, "/p", "rm main"),
            (30, "/p", "rm other"),
        ]);
        for (name, head, want) in [
            ("main", Some("git checkout"), 4.0 + 2.0 * OTHER_COMMAND),
            ("main", Some("rm"), 2.0 + 4.0 * OTHER_COMMAND),
            ("other", Some("rm"), 4.0),
            ("other", Some("git checkout"), 4.0 * OTHER_COMMAND),
            ("main", None, 6.0),
        ] {
            assert_eq!(args.frecency(Used::Argument, name, &asking(head)), want);
        }

        let by_dir = timed(&[(10, "/here", "vim notes"), (10, "/there", "vim notes")]);
        for (cwd, want) in [
            (Some("/here"), 4.0 * HERE + 4.0),
            (Some("/elsewhere"), 8.0),
            (None, 8.0),
        ] {
            assert_eq!(
                by_dir.frecency(
                    Used::Argument,
                    "notes",
                    &Asking {
                        cwd,
                        ..asking(Some("vim"))
                    }
                ),
                want
            );
        }

        let tree = timed(&[
            (10, "/p/app/src", "ls a"),
            (20, "/p/app/src", "ls b"),
            (30, "/p/app", "ls c"),
            (30 * DAY, "/p/docs", "ls d"),
        ]);
        let visits = |directories, name| {
            tree.frecency(
                Used::Path { directories },
                name,
                &Asking {
                    beneath: Some(Path::new("/p")),
                    ..asking(Some("cd"))
                },
            )
        };
        assert_eq!(
            (
                visits(true, "app"),
                visits(true, "docs"),
                visits(true, "elsewhere"),
                visits(false, "app")
            ),
            (4.0 + 2.0 * 4.0 * BELOW, 0.25, 0.0, 0.0)
        );

        let paths = timed(&[(10, "/p", "hx crates/lib/src/main.rs")]);
        for (beneath, name, want) in [
            ("/p/crates/lib/src", "main.rs", 4.0),
            ("/p/crates", "lib", 4.0),
            ("/p", "crates", 4.0),
            ("/p", "other", 0.0),
        ] {
            assert_eq!(
                paths.frecency(
                    Used::Path { directories: false },
                    name,
                    &Asking {
                        beneath: Some(Path::new(beneath)),
                        ..asking(Some("hx"))
                    }
                ),
                want
            );
        }

        let boost = |count| scaled(f64::from(count), CAP);
        assert_eq!((boost(0), boost(1), boost(u32::MAX)), (0, 8, CAP));
        assert!(boost(3) > boost(1) && boost(7) < 2 * boost(3));

        let lines: Vec<String> = (0..200).map(|n| format!("ls {n}")).collect();
        let heavy = timed(
            &lines
                .iter()
                .map(|l| (10, "/p", l.as_str()))
                .collect::<Vec<_>>(),
        );
        assert_eq!(
            heavy
                .boost(
                    Used::Command,
                    "ls",
                    &Asking {
                        nothing_typed: false,
                        ..asking(None)
                    }
                )
                .used,
            CAP
        );
        assert!(
            heavy
                .boost(
                    Used::Command,
                    "ls",
                    &Asking {
                        nothing_typed: true,
                        ..asking(None)
                    }
                )
                .used
                > CAP
        );
        assert_eq!(
            UsageIndex::default().boost(Used::Command, "ls", &asking(None)),
            Boost::default()
        );

        let all_lines: Vec<String> = (0..SCANNED + 10).map(|n| format!("cmd{n}")).collect();
        let bounded = UsageIndex::scan(
            &history(&all_lines.iter().map(String::as_str).collect::<Vec<_>>()),
            |_| false,
        )
        .expect("a history that is read");
        assert_eq!(bounded.heads.len(), SCANNED as usize);
        assert!(
            bounded.heads.contains_key(&format!("cmd{}", SCANNED + 9))
                && !bounded.heads.contains_key("cmd0")
        );
    }
}
