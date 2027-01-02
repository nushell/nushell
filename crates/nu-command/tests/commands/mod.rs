mod alias;
mod all;
mod any;
mod append;
mod assignment;
mod ast;
mod attr_structured;
mod base;
mod break_;
mod bytes;
mod cal;
mod cd;
mod chunk_by;
mod chunks;
mod collect;
mod columns;
mod compact;
mod complete;
mod config_env_default;
mod config_nu_default;
mod config_reset;
mod continue_;
mod conversions;
#[cfg(feature = "sqlite")]
mod database;
mod date;
mod debug_info;
mod def;
mod default;
mod detect_columns;
mod detect_type;
mod do_;
mod drop;
mod du;
mod each;
mod echo;
mod empty;
mod enumerate;
mod error_make;
// Windows has no such file names.
#[cfg(unix)]
mod escapes_in_paths;
mod every;
mod exec;
mod export;
mod export_def;
mod extern_;
mod fill;
mod find;
mod first;
mod flatten;
mod for_;
mod format;
mod generate;
mod generate_completions;
mod get;
mod glob;
mod griddle;
mod group_by;
mod hash_;
mod headers;
mod help;
mod hide_env;
mod histogram;
mod idx;
mod if_;
mod ignore;
mod ignored_pipeline_input;
mod input_taken_by_in;
mod insert;
mod inspect;
mod interleave;
mod into_datetime;
mod into_duration;
mod into_filesize;
mod into_int;
mod join;
mod last;
mod length;
mod let_;
mod lines;
mod loop_;
mod ls;
mod match_;
mod math;
mod matrix;
mod merge;
mod merge_deep;
mod mktemp;
mod move_;
mod mut_;
mod network;
mod nu_check;
mod nu_check_examples;
mod open;
mod other_shell_syntax;
mod par_each;
mod parse;
mod path;
mod peek;
mod platform;
mod prepend;
mod print;
#[cfg(all(
    feature = "os",
    any(
        target_os = "android",
        target_os = "linux",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "macos",
        target_os = "windows"
    )
))]
mod ps;
#[cfg(feature = "sqlite")]
mod query;
mod random;
mod record;
mod redirection;
mod reduce;
mod reject;
mod rename;
mod return_;
mod reverse;
mod rm;
mod roll;
mod rotate;
mod run;
mod run_external;
mod save;
mod select;
mod semicolon;
mod seq;
mod seq_char;
mod seq_date;
mod skip;
mod slice;
mod sort;
mod sort_by;
mod source_env;
mod split_chars;
mod split_column;
mod split_list;
mod split_row;
mod start;
mod stor;
mod str_;
mod stream_errors;
mod table;
mod take;
mod tee;
mod terminal;
mod to_text;
mod transpose;
mod try_;
mod type_;
#[cfg(feature = "os")]
mod ucp;
#[cfg(unix)]
mod ulimit;
#[cfg(unix)]
mod umask_;
mod unlet;
mod window;

mod debug;
mod job;
mod umkdir;
mod uname;
mod uniq;
mod uniq_by;
mod update;
mod upsert;
mod url;
mod use_;
mod utouch;
mod watch;
mod where_;
mod which;
mod while_;
mod with_env;
mod wrap;
mod zip;
