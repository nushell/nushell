//! The history boost: commands and arguments the user runs often rank first among near-ties.

use super::harness::{Session, World, values};
use reedline::{FileBackedHistory, History, HistoryItem};

/// An in-memory history of `lines`, oldest first.
fn history_of(lines: impl IntoIterator<Item = String>) -> FileBackedHistory {
    let mut history = FileBackedHistory::default();
    for line in lines {
        history
            .save(HistoryItem::from_command_line(line))
            .expect("an in-memory history saves");
    }
    history
}

/// A world with a `cargo` whose first argument is completed from a list.
fn cargo_world() -> World {
    let mut world = World::new(&[]).expect("an empty directory");
    world
        .run(
            "def comp [] { [bench build rebench] }
             def cargo [sub: string@comp] {}",
        )
        .expect("definitions");
    world
}

fn answer(session: &mut Session, line: &str) -> Vec<String> {
    values(&session.complete(line, line.len()))
        .into_iter()
        .map(str::to_owned)
        .collect()
}

#[test]
fn an_argument_used_often_ranks_above_one_that_ties_with_it() {
    let world = cargo_world();
    let mut plain = world.session();
    assert_eq!(answer(&mut plain, "cargo b")[..2], ["bench", "build"]);

    let history = history_of((0..8).map(|_| "cargo build --release".to_owned()));
    let mut learned = world.session();
    learned.learn_usage(&history);
    assert_eq!(answer(&mut learned, "cargo b")[..2], ["build", "bench"]);
}

#[test]
fn a_favourite_does_not_overturn_a_much_better_match() {
    let world = cargo_world();
    let history = history_of((0..5000).map(|_| "cargo rebench".to_owned()));
    let mut session = world.session();
    session.learn_usage(&history);
    // `bench` is the name typed; `rebench` is merely used a great deal.
    assert_eq!(answer(&mut session, "cargo bench")[0], "bench");
    assert_eq!(answer(&mut session, "cargo b")[0], "bench");
}

#[test]
fn a_command_used_often_ranks_above_one_that_ties_with_it() {
    let mut world = World::new(&[]).expect("an empty directory");
    world
        .run("def alpha-run [] {}\ndef alpha-sun [] {}")
        .expect("definitions");
    let mut plain = world.session();
    assert_eq!(answer(&mut plain, "alpha-"), ["alpha-run", "alpha-sun"]);

    let history = history_of((0..4).map(|_| "alpha-sun".to_owned()));
    let mut learned = world.session();
    learned.learn_usage(&history);
    assert_eq!(answer(&mut learned, "alpha-"), ["alpha-sun", "alpha-run"]);
}

/// What a history of lines with the times they ran and the directories they ran in says.
struct TimedHistory(Vec<HistoryItem>);

impl TimedHistory {
    /// Lines run `(seconds ago, directory, line)`, oldest first.
    fn new(lines: &[(u64, String, &str)]) -> Self {
        let now = std::time::SystemTime::now();
        Self(
            lines
                .iter()
                .map(|(ago, cwd, line)| {
                    let mut item = HistoryItem::from_command_line(*line);
                    item.start_timestamp =
                        Some((now - std::time::Duration::from_secs(*ago)).into());
                    item.cwd = Some(cwd.clone());
                    item
                })
                .collect(),
        )
    }
}

impl History for TimedHistory {
    fn save(&mut self, item: HistoryItem) -> reedline::Result<HistoryItem> {
        self.0.push(item.clone());
        Ok(item)
    }

    fn load(&self, _: reedline::HistoryItemId) -> reedline::Result<HistoryItem> {
        Ok(HistoryItem::from_command_line(""))
    }

    fn count(&self, _: reedline::SearchQuery) -> reedline::Result<i64> {
        Ok(self.0.len() as i64)
    }

    fn search(&self, _: reedline::SearchQuery) -> reedline::Result<Vec<HistoryItem>> {
        Ok(self.0.iter().rev().cloned().collect())
    }

    fn update(
        &mut self,
        _: reedline::HistoryItemId,
        _: &dyn Fn(HistoryItem) -> HistoryItem,
    ) -> reedline::Result<()> {
        Ok(())
    }

    fn clear(&mut self) -> reedline::Result<()> {
        self.0.clear();
        Ok(())
    }

    fn delete(&mut self, _: reedline::HistoryItemId) -> reedline::Result<()> {
        Ok(())
    }

    fn sync(&mut self) -> std::io::Result<()> {
        Ok(())
    }

    fn session(&self) -> Option<reedline::HistorySessionId> {
        None
    }
}

#[test]
fn an_argument_is_lifted_after_the_command_it_was_given_to_and_not_after_another() {
    let mut world = World::new(&[]).expect("an empty directory");
    world
        .run(
            "def branches [] { [dev main] }
             def \"mygit checkout\" [branch: string@branches] {}
             def prune [branch: string@branches] {}",
        )
        .expect("definitions");
    let history =
        history_of(["mygit checkout main", "prune dev", "mygit checkout main"].map(str::to_owned));
    let mut session = world.session();
    session.learn_usage(&history);
    assert_eq!(
        answer(&mut session, "mygit checkout ")[..2],
        ["main", "dev"]
    );
    assert_eq!(answer(&mut session, "prune ")[..2], ["dev", "main"]);
}

#[test]
fn with_nothing_typed_what_was_used_leads_and_the_rest_keeps_the_completers_order() {
    let mut world = World::new(&[]).expect("an empty directory");
    world
        .run(
            "def comp [] { [first second third fourth] }
             def tool [x: string@comp] {}",
        )
        .expect("definitions");
    let mut plain = world.session();
    assert_eq!(
        answer(&mut plain, "tool "),
        ["first", "second", "third", "fourth"]
    );

    let history = history_of(["tool fourth", "tool third", "tool fourth"].map(str::to_owned));
    let mut learned = world.session();
    learned.learn_usage(&history);
    assert_eq!(
        answer(&mut learned, "tool "),
        ["fourth", "third", "first", "second"]
    );
}

#[test]
fn directories_are_led_by_where_the_user_has_been_lately() {
    let world = World::new(&["alpha/", "beta/", "gamma/", "file.txt"]).expect("a directory");
    let there = |name: &str| world.cwd().join(name).to_string_lossy().into_owned();
    let history = TimedHistory::new(&[
        (30 * 86_400, there("alpha"), "ls"),
        (7_200, there("gamma"), "ls -a"),
        (60, there("beta"), "ls -l"),
        (50, there("beta"), "ls -t"),
    ]);
    let mut plain = world.session();
    assert_eq!(
        answer(&mut plain, "cd ")[..3],
        ["alpha/", "beta/", "gamma/"]
    );

    let mut learned = world.session();
    learned.learn_usage(&history);
    // `beta` twice a minute ago, `gamma` two hours ago, `alpha` a month ago.
    assert_eq!(
        answer(&mut learned, "cd ")[..3],
        ["beta/", "gamma/", "alpha/"]
    );
    // What is typed still decides which are offered.
    assert_eq!(answer(&mut learned, "cd al"), ["alpha/"]);
    // Files are not the user's places.
    assert!(!answer(&mut learned, "cd ").contains(&"file.txt".to_owned()));
}
