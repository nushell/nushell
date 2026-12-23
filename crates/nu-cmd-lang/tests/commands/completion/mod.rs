//! The completion language, tested as it is written: each test declares externs in Nushell source
//! and says what a line offers at its cursor (`⌶`), or what `extern --strict` reports of it.

mod declarations;
mod grammars;
mod lines;

use miette::Diagnostic;
use nu_completion::{
    Answer, Asked, Atom, CallView, Catalog, Declarations, Deferred, Files, Freshness, Offer,
    Provided, Router, Site, Table, TypeDef, Verdict, World,
};
use nu_parser::{WorkingSetCatalog, parse};
use nu_protocol::{
    BuiltinTable, DeclId, ExternDecl, ParseError, Record, RoutePart, Signature, TypeAliasId, Value,
    ast::Expr,
    engine::{Command, EngineState, StateWorkingSet},
};
use std::{collections::HashMap, sync::Arc};

/// Declarations, and what their providers and the system would answer.
struct Shelf {
    /// Leaked, so that the working set the catalog lends from can live in the same struct: a test
    /// makes a handful of these.
    engine_state: &'static EngineState,
    working_set: StateWorkingSet<'static>,
    signatures: HashMap<DeclId, Arc<Signature>>,
    /// The rows of a provider, by its name and the arguments it is given: `jq-keys file=a.json`.
    /// `None` for one that is still running for the first time.
    tables: HashMap<String, Option<Arc<Table>>>,
    /// The rows a provider last gave in a directory.
    kept: HashMap<(String, Option<String>), Arc<Table>>,
    system: Vec<(BuiltinTable, &'static [&'static str])>,
    aliases: HashMap<&'static str, &'static [&'static str]>,
}

impl Declarations for Shelf {
    fn family(&self, head: &str) -> Vec<Arc<ExternDecl>> {
        WorkingSetCatalog(&self.working_set).family(head)
    }

    fn resolve_type(&self, id: TypeAliasId) -> Option<TypeDef<'_>> {
        Some(WorkingSetCatalog(&self.working_set).type_def(id))
    }
}

impl Catalog for Shelf {
    fn system(&self, table: BuiltinTable, _: &World) -> Option<Vec<(String, Option<String>)>> {
        let (_, names) = self.system.iter().find(|(known, _)| *known == table)?;
        Some(names.iter().map(|name| (name.to_string(), None)).collect())
    }

    fn provider_signature(&self, decl_id: DeclId) -> Option<Arc<Signature>> {
        self.signatures.get(&decl_id).cloned()
    }

    fn provide_table(
        &self,
        decl_id: DeclId,
        params: &[(String, Vec<String>)],
        _: &Asked<'_>,
    ) -> Option<Provided> {
        let name = &self.signatures.get(&decl_id)?.name;
        let given: String = params
            .iter()
            .map(|(param, values)| format!(" {param}={}", values.join(",")))
            .collect();
        let rows =
            (self.tables.get(&format!("{name}{given}"))).or_else(|| self.tables.get(name))?;
        Some(Provided {
            freshness: match rows {
                Some(_) => Freshness::Fresh,
                None => Freshness::Refreshing,
            },
            table: rows.clone().unwrap_or_default(),
            envelope: None,
        })
    }

    fn expand(&self, _: DeclId, word: &str) -> Option<Vec<String>> {
        let words = self.aliases.get(word)?;
        Some(words.iter().map(|word| word.to_string()).collect())
    }

    fn expand_names(&self, _: DeclId) -> Vec<(String, Option<String>)> {
        let names = self.aliases.keys();
        names.map(|name| (name.to_string(), None)).collect()
    }

    fn kept_table(&self, decl_id: DeclId, cwd: Option<&str>) -> Option<Arc<Table>> {
        let name = self.signatures.get(&decl_id)?.name.clone();
        self.kept.get(&(name, cwd.map(str::to_owned))).cloned()
    }
}

/// A table of `columns` from its rows, written `a b, c d`.
fn table_of(columns: &str, rows: &str) -> Arc<Table> {
    let row = |row: &str| {
        let cells = row.split_whitespace().map(Value::test_string);
        let columns = columns.split(' ').map(str::to_owned);
        Value::test_record(columns.zip(cells).collect::<Record>())
    };
    let rows = Value::test_list(rows.split(',').map(row).collect());
    Arc::new(Table::from_value(&rows).expect("valid table"))
}

impl Shelf {
    fn of(source: &str) -> Self {
        let engine_state: &'static EngineState = Box::leak(Box::new(parse_ok(source)));
        let working_set = StateWorkingSet::new(engine_state);
        let mut signatures = HashMap::new();
        working_set.traverse_commands(|_, id| {
            signatures
                .entry(id)
                .or_insert_with(|| working_set.get_decl_signature_shared(id));
        });
        Self {
            engine_state,
            working_set,
            signatures,
            tables: HashMap::new(),
            kept: HashMap::new(),
            system: Vec::new(),
            aliases: HashMap::new(),
        }
    }

    fn table(mut self, asked: &str, columns: &str, rows: &str) -> Self {
        self.tables
            .insert(asked.into(), Some(table_of(columns, rows)));
        self
    }

    fn kept(mut self, name: &str, cwd: Option<&str>, columns: &str, rows: &str) -> Self {
        let key = (name.to_owned(), cwd.map(str::to_owned));
        self.kept.insert(key, table_of(columns, rows));
        self
    }

    fn system(mut self, table: BuiltinTable, names: &'static [&'static str]) -> Self {
        self.system.push((table, names));
        self
    }

    /// What `read` makes of the words of `line` and the one at its `⌶`, read as the editor reads
    /// them.
    fn at<T>(
        &self,
        line: &str,
        read: impl FnOnce(Router<'_>, &[Atom<'_>], usize, usize) -> T,
    ) -> T {
        let (before, after) = line.split_once('⌶').expect("a cursor");
        let mut ws = StateWorkingSet::new(self.engine_state);
        let base = ws.next_span_start();
        let block = parse(&mut ws, None, format!("{before}{after}").as_bytes(), false);
        let element = &block.pipelines[0].elements[0].expr;
        let cursor = base + before.len();
        let (atoms, hole, typed) = match &element.expr {
            Expr::Call(call) => nu_parser::cursor::native_atoms(&ws, call, cursor, base),
            Expr::ExternalCall(head, args) => {
                nu_parser::cursor::external_atoms(&ws, head, args, cursor, base)
            }
            other => panic!("expected a call, got {other:?}"),
        };
        let router = Router {
            catalog: self,
            world: &World::Local,
        };
        read(router, &atoms, hole, typed)
    }

    /// What `line` offers at its `⌶`, read as the editor reads it.
    fn answer(&self, line: &str) -> Answer {
        self.at(line, |router, atoms, hole, typed| {
            router.answer(atoms, hole, typed, &|typed, name| name.starts_with(typed))
        })
    }

    /// Where the word at the `⌶` of `line` is, and what the words before it give.
    fn site(&self, line: &str) -> Site {
        let site = self.at(line, |router, atoms, hole, typed| {
            router.site_at(atoms, hole, typed)
        });
        site.unwrap_or_else(|| panic!("`{line}` is no declared call"))
    }

    /// The values `line` offers and no rule blocks, sorted.
    fn offered(&self, line: &str) -> Vec<String> {
        let answer = self.answer(line);
        let free = answer.offers().filter(|(_, o)| o.blocked_by.is_none());
        let mut values: Vec<String> = free.map(|(_, o)| o.value.clone()).collect();
        values.sort();
        values.dedup();
        values
    }

    /// Checks what each line offers, its values written `a b`.
    #[track_caller]
    fn offers(&self, lines: &[(&str, &str)]) {
        for (line, expected) in lines {
            let expected: Vec<&str> = expected.split_whitespace().collect();
            assert_eq!(self.offered(line), expected, "{line}");
        }
    }

    /// The offer of `value` that `line` makes.
    #[track_caller]
    fn offer(&self, line: &str, value: &str) -> Offer {
        let answer = self.answer(line);
        let offer = answer.offers().find(|(_, o)| o.value == value);
        let (_, offer) = offer.unwrap_or_else(|| panic!("`{line}` doesn't offer `{value}`"));
        offer.clone()
    }

    fn readings(&self, route: &str) -> Vec<CallView> {
        let words: Vec<String> = route.split(' ').map(str::to_owned).collect();
        let is_word =
            |part: &RoutePart, word: &String| matches!(part, RoutePart::Word(w) if w.item == *word);
        self.family(&words[0])
            .iter()
            .filter(|decl| {
                decl.route.len() == words.len()
                    && (decl.route.iter().zip(&words).skip(1))
                        .all(|(part, word)| is_word(part, word))
            })
            .flat_map(|decl| {
                let views = |reading| CallView::variants_of(self, &words, decl, reading, &[], &[]);
                decl.readings.iter().flat_map(views).collect::<Vec<_>>()
            })
            .collect()
    }

    /// The directory paths are offered from, where `line` offers paths.
    fn paths_in(&self, line: &str) -> Option<Option<String>> {
        let answer = self.answer(line);
        answer.sections.iter().find_map(|s| match &s.verdict {
            Verdict::Deferred(Deferred::Paths(Files { cwd, .. })) => Some(cwd.clone()),
            _ => None,
        })
    }

    /// The word the command line that `line` is completed as begins at.
    fn command_starts(&self, line: &str) -> Option<usize> {
        let answer = self.answer(line);
        answer.sections.iter().find_map(|s| match s.verdict {
            Verdict::Deferred(Deferred::CommandLine { from_atom, .. }) => Some(from_atom),
            _ => None,
        })
    }
}

fn parse_source(source: &str) -> (EngineState, Vec<ParseError>) {
    let mut engine_state = nu_cmd_lang::create_default_context();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, source.as_bytes(), false);
    let errors = working_set.parse_errors.clone();
    engine_state
        .merge_delta(working_set.render())
        .expect("merge");
    (engine_state, errors)
}

#[track_caller]
fn parse_ok(source: &str) -> EngineState {
    let (engine_state, errors) = parse_source(source);
    assert!(errors.is_empty(), "unexpected errors: {errors:#?}");
    engine_state
}

/// Checks that each source is reported with the error `code`, or for one without a code, with that
/// message.
#[track_caller]
fn rejected(code: &str, sources: &[&str]) {
    for source in sources {
        let codes: Vec<String> = (parse_source(source).1.iter())
            .map(|error| {
                error
                    .code()
                    .map_or(error.to_string(), |code| code.to_string())
            })
            .collect();
        assert!(
            (codes.iter()).any(|known| known.trim_start_matches("nu::parser::") == code),
            "`{source}` should be `{code}`, is {codes:?}"
        );
    }
}

/// What is reported of `call`, parsed after `declarations`.
fn reported(declarations: &EngineState, call: &str) -> Vec<String> {
    let mut working_set = StateWorkingSet::new(declarations);
    let _ = parse(&mut working_set, None, call.as_bytes(), false);
    let errors = working_set.parse_errors.iter();
    errors.map(|error| error.to_string()).collect()
}

/// The text of the line each error of `call` is reported at, parsed after `declarations`.
fn reported_at(declarations: &EngineState, call: &str) -> Vec<String> {
    let mut working_set = StateWorkingSet::new(declarations);
    let _ = parse(&mut working_set, None, call.as_bytes(), false);
    let errors = working_set.parse_errors.iter();
    let text = |error: &ParseError| working_set.get_span_contents(error.span()).to_vec();
    let text = errors
        .map(text)
        .map(|text| String::from_utf8(text).unwrap_or_else(|e| format!("{e}")));
    text.collect()
}

/// Checks how many errors are reported of each call, parsed after `declarations`.
#[track_caller]
fn strict(declarations: &str, calls: &[(&str, usize)]) {
    let declarations = parse_ok(declarations);
    for (call, count) in calls {
        let errors = reported(&declarations, call);
        assert_eq!(errors.len(), *count, "{call}: {errors:#?}");
    }
}

/// Checks what is reported of each call, one error at most, parsed after `declarations`.
#[track_caller]
fn strict_says(declarations: &str, calls: &[(&str, Option<&str>)]) {
    let declarations = parse_ok(declarations);
    for (call, error) in calls {
        assert_eq!(
            reported(&declarations, call),
            Vec::from_iter(*error),
            "{call}"
        );
    }
}

fn decl<'a>(es: &'a EngineState, name: &str) -> &'a dyn Command {
    es.get_decl(es.find_decl(name.as_bytes(), &[]).expect(name))
}
