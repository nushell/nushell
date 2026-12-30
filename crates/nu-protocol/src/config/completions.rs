use super::{config_update_string_enum, prelude::*};
use crate as nu_protocol;
use crate::engine::Closure;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Default, IntoValue, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompletionAlgorithm {
    Prefix,
    /// Deprecated: `"substring"` in a config is read as [`CompletionAlgorithm::Fuzzy`], which
    /// finds every substring match and ranks it higher. The variant stays so that old values keep
    /// deserializing.
    Substring,
    #[default]
    Fuzzy,
}

impl FromStr for CompletionAlgorithm {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "prefix" => Ok(Self::Prefix),
            // Deprecated: a substring is a fuzzy match, and ranks first.
            "substring" => Ok(Self::Fuzzy),
            "fuzzy" => Ok(Self::Fuzzy),
            _ => Err("'prefix' or 'fuzzy'"),
        }
    }
}

impl UpdateFromValue for CompletionAlgorithm {
    fn update(&mut self, value: &Value, path: &mut ConfigPath, errors: &mut ConfigErrors) {
        config_update_string_enum(self, value, path, errors)
    }
}

#[derive(Clone, Copy, Debug, Default, IntoValue, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompletionSort {
    #[default]
    Smart,
    Alphabetical,
}

impl FromStr for CompletionSort {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "smart" => Ok(Self::Smart),
            "alphabetical" => Ok(Self::Alphabetical),
            _ => Err("'smart' or 'alphabetical'"),
        }
    }
}

impl UpdateFromValue for CompletionSort {
    fn update(&mut self, value: &Value, path: &mut ConfigPath, errors: &mut ConfigErrors) {
        config_update_string_enum(self, value, path, errors)
    }
}

/// How the examples of a command's help show in a preview.
#[derive(Clone, Copy, Debug, Default, IntoValue, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExamplesMode {
    /// The first few, and how many there are to scroll through.
    #[default]
    Folded,
    /// All of them, and the command's description.
    Shown,
    /// None, only the command's description.
    Off,
}

impl FromStr for ExamplesMode {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "folded" => Ok(Self::Folded),
            "shown" => Ok(Self::Shown),
            "off" => Ok(Self::Off),
            _ => Err("'folded', 'shown' or 'off'"),
        }
    }
}

impl UpdateFromValue for ExamplesMode {
    fn update(&mut self, value: &Value, path: &mut ConfigPath, errors: &mut ConfigErrors) {
        config_update_string_enum(self, value, path, errors)
    }
}

#[derive(Clone, Debug, IntoValue, Serialize, Deserialize)]
pub struct ExternalCompleterConfig {
    pub enable: bool,
    pub max_results: i64,
    /// A closure completing external-command arguments. To drive a picker like `fzf`, have it
    /// call a command carrying the `@interactive` attribute; interactivity is seen through the
    /// closure to that command, so there is no separate switch to set.
    pub completer: Option<Closure>,
}

impl Default for ExternalCompleterConfig {
    fn default() -> Self {
        Self {
            enable: true,
            max_results: 100,
            completer: None,
        }
    }
}

impl UpdateFromValue for ExternalCompleterConfig {
    fn update<'a>(
        &mut self,
        value: &'a Value,
        path: &mut ConfigPath<'a>,
        errors: &mut ConfigErrors,
    ) {
        let Value::Record { val: record, .. } = value else {
            errors.type_mismatch(path, Type::record(), value);
            return;
        };

        for (col, val) in record.iter() {
            let path = &mut path.push(col);
            match col.as_str() {
                "completer" => match val {
                    Value::Nothing { .. } => self.completer = None,
                    Value::Closure { val, .. } => self.completer = Some(val.as_ref().clone()),
                    _ => errors.type_mismatch(path, Type::custom("closure or nothing"), val),
                },
                "max_results" => self.max_results.update(val, path, errors),
                "enable" => self.enable.update(val, path, errors),
                _ => errors.unknown_option(path, val),
            }
        }
    }
}

/// What completion keeps from one request to the next.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CompletionCacheConfig {
    /// The answers of parameter completers kept. `0` keeps nothing at all, of any kind.
    pub answers: i64,
    /// The sources whose rows are kept.
    pub sources: i64,
    /// The cells of rows kept in all.
    pub cells: i64,
    /// How long the rows of a source that runs a program, or reads what can't be traced, stay
    /// fresh, in nanoseconds.
    pub untraced: i64,
    /// The commands whose completions are never kept: their sources run, and their completers
    /// are asked, every time.
    pub live: Vec<String>,
}

impl Default for CompletionCacheConfig {
    fn default() -> Self {
        Self {
            answers: 100,
            sources: 256,
            cells: 250_000,
            untraced: 2_000_000_000,
            live: Vec::new(),
        }
    }
}

impl IntoValue for CompletionCacheConfig {
    fn into_value(self, span: Span) -> Value {
        record! {
            "answers" => self.answers.into_value(span),
            "sources" => self.sources.into_value(span),
            "cells" => self.cells.into_value(span),
            "untraced" => Value::duration(self.untraced, span),
            "live" => self.live.into_value(span),
        }
        .into_value(span)
    }
}

impl UpdateFromValue for CompletionCacheConfig {
    fn update<'a>(
        &mut self,
        value: &'a Value,
        path: &mut ConfigPath<'a>,
        errors: &mut ConfigErrors,
    ) {
        let Value::Record { val: record, .. } = value else {
            errors.type_mismatch(path, Type::record(), value);
            return;
        };
        for (col, val) in record.iter() {
            let path = &mut path.push(col);
            let count = |field: &mut i64, errors: &mut ConfigErrors| match val.as_int() {
                Ok(n) if n >= 0 => *field = n,
                Ok(_) => errors.invalid_value(path, "a count of zero or more", val),
                Err(_) => errors.type_mismatch(path, Type::Int, val),
            };
            match col.as_str() {
                "answers" => count(&mut self.answers, errors),
                "sources" => count(&mut self.sources, errors),
                "cells" => count(&mut self.cells, errors),
                "untraced" => match val.as_duration() {
                    Ok(duration) if duration >= 0 => self.untraced = duration,
                    Ok(_) => errors.invalid_value(path, "a non-negative duration", val),
                    Err(_) => errors.type_mismatch(path, Type::Duration, val),
                },
                "live" => update_strings(&mut self.live, val, path, errors),
                _ => errors.unknown_option(path, val),
            }
        }
    }
}

/// `strings` set from a list of strings, or an error at `path` for anything else.
fn update_strings<'a>(
    strings: &mut Vec<String>,
    value: &'a Value,
    path: &mut ConfigPath<'a>,
    errors: &mut ConfigErrors,
) {
    let read = value.as_list().and_then(|list| {
        list.iter()
            .map(|item| item.as_str().map(String::from))
            .collect::<Result<Vec<_>, _>>()
    });
    match read {
        Ok(read) => *strings = read,
        Err(_) => errors.type_mismatch(path, Type::list(Type::String), value),
    }
}

#[derive(Clone, Debug, IntoValue, Serialize, Deserialize)]
pub struct CompletionConfig {
    pub sort: CompletionSort,
    pub case_sensitive: bool,
    /// Let the editor process more input while waiting for completions.
    pub background: bool,
    pub quick: bool,
    pub partial: bool,
    pub persistent_menus: bool,
    pub algorithm: CompletionAlgorithm,
    pub external: ExternalCompleterConfig,
    pub use_ls_colors: bool,
    /// What completion keeps from one request to the next.
    pub cache: CompletionCacheConfig,
    /// The directories of completion modules that are loaded the first time a line names one of
    /// their commands, besides `completions` in the data directory.
    pub modules: Vec<String>,
    /// What previews each kind of suggestion in place of the shell's own preview, by the name of
    /// the kind (`file`, `directory`, `command`, ...): a closure given the suggestion.
    pub previewers: HashMap<String, Closure>,
    /// Open the closure that a completed command or flag takes (`each {  }`), with the cursor
    /// where its body goes.
    pub opening: bool,
    /// How the examples of a command's help show in its preview.
    pub examples: ExamplesMode,
}

impl Default for CompletionConfig {
    fn default() -> Self {
        Self {
            sort: CompletionSort::default(),
            case_sensitive: false,
            background: true,
            quick: true,
            partial: true,
            persistent_menus: false,
            algorithm: CompletionAlgorithm::default(),
            external: ExternalCompleterConfig::default(),
            use_ls_colors: true,
            cache: CompletionCacheConfig::default(),
            modules: Vec::new(),
            previewers: HashMap::new(),
            opening: true,
            examples: ExamplesMode::default(),
        }
    }
}

impl UpdateFromValue for CompletionConfig {
    fn update<'a>(
        &mut self,
        value: &'a Value,
        path: &mut ConfigPath<'a>,
        errors: &mut ConfigErrors,
    ) {
        let Value::Record { val: record, .. } = value else {
            errors.type_mismatch(path, Type::record(), value);
            return;
        };

        for (col, val) in record.iter() {
            let path = &mut path.push(col);
            match col.as_str() {
                "sort" => self.sort.update(val, path, errors),
                "background" => self.background.update(val, path, errors),
                "quick" => self.quick.update(val, path, errors),
                "partial" => self.partial.update(val, path, errors),
                "opening" => self.opening.update(val, path, errors),
                "examples" => self.examples.update(val, path, errors),
                "persistent_menus" => self.persistent_menus.update(val, path, errors),
                "algorithm" => self.algorithm.update(val, path, errors),
                "case_sensitive" => self.case_sensitive.update(val, path, errors),
                "external" => self.external.update(val, path, errors),
                "use_ls_colors" => self.use_ls_colors.update(val, path, errors),
                "cache" => self.cache.update(val, path, errors),
                // What `cache.answers` was called before it had company.
                "cache_size" => self.cache.answers.update(val, path, errors),
                "modules" => update_strings(&mut self.modules, val, path, errors),
                "previewers" => {
                    let Value::Record { val: kinds, .. } = val else {
                        errors.type_mismatch(path, Type::record(), val);
                        continue;
                    };
                    self.previewers.clear();
                    for (kind, previewer) in kinds.iter() {
                        let path = &mut path.push(kind);
                        match previewer {
                            Value::Closure { val, .. } => {
                                self.previewers.insert(kind.clone(), val.as_ref().clone());
                            }
                            Value::Nothing { .. } => {}
                            _ => errors.type_mismatch(path, Type::custom("closure"), previewer),
                        }
                    }
                }
                _ => errors.unknown_option(path, val),
            }
        }
    }
}
