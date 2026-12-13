//! What was run before, as a test says it was: the lines, where they were run, how long ago,
//! and whether they went well.

use reedline::{
    CommandLineSearch, History, HistoryItem, HistoryItemId, HistorySessionId, Result as Fallible,
    SearchDirection, SearchQuery,
};
use std::{
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, SystemTime},
};

/// What was run before, oldest first, and how often it was asked about.
#[derive(Default)]
pub struct Ran {
    items: Vec<HistoryItem>,
    searches: AtomicUsize,
    counts: AtomicUsize,
}

impl Ran {
    /// A history of these lines, of which nothing but the line is known.
    pub fn lines<'a>(lines: impl IntoIterator<Item = &'a str>) -> Self {
        let items = lines.into_iter().map(HistoryItem::from_command_line);
        Self {
            items: items.collect(),
            ..Self::default()
        }
    }

    /// The same history after `line` was run in `dir`, `ago` before now.
    pub fn then_in(self, dir: &Path, ago: Duration, line: &str) -> Self {
        self.then(HistoryItem {
            cwd: Some(dir.to_string_lossy().into_owned()),
            start_timestamp: SystemTime::now().checked_sub(ago).map(Into::into),
            ..HistoryItem::from_command_line(line)
        })
    }

    /// The same history after `line` was run in `dir` and ended with `exit`, which is `None`
    /// where nobody knows.
    pub fn then_ended(self, dir: &str, exit: Option<i64>, line: &str) -> Self {
        self.then(HistoryItem {
            cwd: Some(dir.to_owned()),
            exit_status: exit,
            ..HistoryItem::from_command_line(line)
        })
    }

    fn then(mut self, item: HistoryItem) -> Self {
        let id = HistoryItemId::new(self.items.len() as i64);
        self.items.push(HistoryItem {
            id: Some(id),
            ..item
        });
        self
    }

    /// How many times the history was searched, and how many times what it holds was counted.
    pub fn asked(&self) -> (usize, usize) {
        let read = |times: &AtomicUsize| times.load(Ordering::Relaxed);
        (read(&self.searches), read(&self.counts))
    }
}

/// A history is searched by how a line begins and where it was run, newest first or oldest.
impl History for Ran {
    fn search(&self, query: SearchQuery) -> Fallible<Vec<HistoryItem>> {
        self.searches.fetch_add(1, Ordering::Relaxed);
        let filter = &query.filter;
        let wanted = |item: &&HistoryItem| {
            let begins = match &filter.command_line {
                Some(CommandLineSearch::Prefix(prefix)) => item.command_line.starts_with(prefix),
                _ => true,
            };
            begins
                && filter
                    .cwd_exact
                    .as_ref()
                    .is_none_or(|cwd| item.cwd.as_ref() == Some(cwd))
        };
        let mut found: Vec<_> = self.items.iter().filter(wanted).cloned().collect();
        if matches!(query.direction, SearchDirection::Backward) {
            found.reverse();
        }
        found.truncate(query.limit.map_or(usize::MAX, |limit| limit as usize));
        Ok(found)
    }

    fn count(&self, query: SearchQuery) -> Fallible<i64> {
        self.counts.fetch_add(1, Ordering::Relaxed);
        Ok(self.search(query)?.len() as i64)
    }

    fn save(&mut self, _: HistoryItem) -> Fallible<HistoryItem> {
        unimplemented!("what was run is said by the test")
    }

    fn load(&self, id: HistoryItemId) -> Fallible<HistoryItem> {
        let item = usize::try_from(id.0).ok().and_then(|at| self.items.get(at));
        Ok(item
            .cloned()
            .unwrap_or_else(|| HistoryItem::from_command_line("")))
    }

    fn update(&mut self, _: HistoryItemId, _: &dyn Fn(HistoryItem) -> HistoryItem) -> Fallible<()> {
        unimplemented!("what was run is said by the test")
    }

    fn clear(&mut self) -> Fallible<()> {
        unimplemented!("what was run is said by the test")
    }

    fn delete(&mut self, _: HistoryItemId) -> Fallible<()> {
        unimplemented!("what was run is said by the test")
    }

    fn sync(&mut self) -> std::io::Result<()> {
        Ok(())
    }

    fn session(&self) -> Option<HistorySessionId> {
        None
    }
}
