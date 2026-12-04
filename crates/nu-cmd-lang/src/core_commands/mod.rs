mod alias;
mod attr;
mod break_;
mod collect;
mod const_;
mod continue_;
mod def;
mod describe;
mod do_;
mod echo;
mod error;
mod error_make;
mod export;
mod export_alias;
mod export_const;
mod export_def;
mod export_extern;
mod export_module;
mod export_type;
mod export_use;
mod extern_;
mod for_;
mod hide;
mod hide_env;
mod if_;
mod ignore;
mod let_;
mod loop_;
mod match_;
mod module;
mod mut_;
pub(crate) mod overlay;
mod return_;
mod scope;
mod try_;
mod type_;
mod use_;
mod version;
mod while_;

pub use alias::Alias;
pub use attr::*;
pub use break_::Break;
pub use collect::Collect;
pub use const_::Const;
pub use continue_::Continue;
pub use def::Def;
pub use describe::Describe;
pub use do_::Do;
pub use echo::Echo;
pub use error::Error;
pub use error_make::ErrorMake;
pub use export::ExportCommand;
pub use export_alias::ExportAlias;
pub use export_const::ExportConst;
pub use export_def::ExportDef;
pub use export_extern::ExportExtern;
pub use export_module::ExportModule;
pub use export_type::ExportTypeKeyword;
pub use export_use::ExportUse;
pub use extern_::Extern;
pub use for_::For;
pub use hide::Hide;
pub use hide_env::HideEnv;
pub use if_::If;
pub use ignore::Ignore;
pub use let_::Let;
pub use loop_::Loop;
pub use match_::Match;
pub use module::Module;
pub use mut_::Mut;
pub use overlay::*;
pub use return_::Return;
pub use scope::*;
pub use try_::Try;
pub use type_::TypeKeyword;
pub use use_::Use;
pub use version::{VERSION, VERSION_NU_FEATURES, Version};
pub use while_::While;

/// The error that a keyword the IR compiler compiles into instructions, like `if` or `for`,
/// returns from [`Command::run`](nu_protocol::engine::Command::run).
///
/// Compiled code never calls `run` for these keywords. Only an indirect call does, like a
/// plugin's `call_decl`. Most of these keywords need the code written in their call, which an
/// indirect call doesn't pass; `collect` would work from values, but it has no `run` of its own.
fn indirect_keyword_call(name: &str, head: nu_protocol::Span) -> nu_protocol::ShellError {
    nu_protocol::shell_error::generic::GenericError::new(
        format!("Can't call `{name}` indirectly"),
        format!(
            "`{name}` runs only where it's written in the source, not through an indirect call"
        ),
        head,
    )
    .into()
}
