use crate::{
    BlockId, Category, CompileError, Config, DeclId, FileId, GetSpan, Module, ModuleId, OverlayId,
    ParseError, ParseWarning, ReportMode, ResolvedImportPattern, ResolvedSpan, RoutePart,
    Signature, Span, SpanId, SyntaxShape, Type, TypeAlias, TypeAliasId, TypeSet, Value, VarId,
    VirtualPathId,
    ast::Block,
    engine::{
        BoundNames, BracketTable, CachedFile, Command, CommandType, DEFAULT_OVERLAY_NAME, Declared,
        EngineState, OverlayFrame, Pending, ScopeBindings, ScopeFrame, StateDelta, Variable,
        VirtualPath, Visibility, VisibilityStack, description::build_desc, engine_state::FileHint,
        signature_cache::SignatureCache,
    },
    parser_path::ParserPath,
};
use core::panic;
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

#[cfg(feature = "plugin")]
use crate::{PluginIdentity, PluginRegistryItem, RegisteredPlugin};

struct ImporterScope {
    frames: Vec<ScopeFrame>,
    module_file: Span,
    warned: HashMap<Vec<u8>, (usize, Span)>,
}

/// A temporary extension to the global state. This handles bridging between the global state and the
/// additional declarations and scope changes that are not yet part of the global scope.
///
/// This working set is created by the parser as a way of handling declarations and scope changes that
/// may later be merged or dropped (and not merged) depending on the needs of the code calling the parser.
pub struct StateWorkingSet<'a> {
    pub permanent_state: &'a EngineState,
    pub delta: StateDelta,
    pub files: FileStack,
    /// Whether or not predeclarations are searched when looking up a command (used with aliases)
    pub search_predecls: bool,
    /// When true, `use` / `export use` / `overlay use` / `module <file>` parse as
    /// syntax only and do not load modules from disk or the virtual filesystem.
    /// The REPL highlighter sets this so typing `use std` does not parse-time-load
    /// the standard library on every keystroke.
    pub skip_module_load: bool,
    /// Set when [`skip_module_load`](Self::skip_module_load) left a module
    /// unloaded, so what it would have imported is missing from the parse.
    pub skipped_module_load: bool,
    /// When true, files that aren't regular files, like `/dev/stdin` or a named pipe, are not
    /// read. Reading one can block or never end, and takes its input away from whoever runs the
    /// code. Set by [`for_editing`](Self::for_editing).
    pub skip_special_files: bool,
    pub parse_errors: Vec<ParseError>,
    pub parse_warnings: Vec<ParseWarning>,
    /// Maps an imported or sourced file's covered span to the root file's import span.
    imported_file_spans: Vec<(Span, Span)>,
    /// Suspended importers and names already warned about in each file module.
    importer_scopes: Vec<ImporterScope>,
    pub compile_errors: Vec<CompileError>,
    /// Whether the lexer records and uses [`bracket_tables`](Self::bracket_tables) to skip over
    /// nested groups. Always on; it only changes how fast the lexer is, never what it produces,
    /// so tests turn it off to show that a parse comes out the same both ways.
    pub lex_once: bool,
    /// Bracket tables of the files being parsed, innermost last, when [`lex_once`](Self::lex_once)
    /// is on. nu-parser's lexer records one when it lexes a whole file of 1 KiB to 16 MiB (a parsed
    /// script or a module file), later lexes of parts of that file use it, and nu-parser drops it
    /// when it finishes parsing the file. Files nest only through `use` and `source`, so this is a
    /// short list.
    pub bracket_tables: Vec<BracketTable>,
    /// The span of the body of the `def` being parsed. `parse_def` compiles the body itself once it
    /// has closed the body's scope, so the closure parser leaves the closure with this span
    /// uncompiled instead of compiling it a first time.
    pub def_body_span: Option<Span>,
    /// The ids of the blocks that were created for the aliases defined in this working set. See
    /// [`is_shared_block`](Self::is_shared_block).
    pub alias_blocks: Vec<Range<usize>>,
    /// The exported commands of the module being parsed, under the names `use <module>` gives
    /// them (`mymod sub`, or `mymod` for `main`). The module's `@example` blocks are parsed with
    /// these names in scope, because an example calls a command by its public name. Commands
    /// from `export use` and `export alias` join the list when their line is parsed.
    pub module_example_decls: Vec<(Vec<u8>, DeclId)>,
    /// Modules imported while parsing the body of a module, including `use` statements inside
    /// command bodies. The innermost module being parsed is last; its imports are moved onto the
    /// module when parsing finishes so reload checks can follow them.
    pub module_imports_stack: Vec<Vec<ModuleId>>,
    /// The `@example`s of the module being parsed that had errors while some of its public names
    /// were still unknown. The parser checks them again at the end of the module.
    pub module_example_rechecks: Vec<ExampleRecheck>,
    /// The index in `delta.files` of the file the last span lookup found (see
    /// [`Self::get_span_contents`]).
    last_file_hit: FileHint,
    /// What [`Self::find_custom_type`] has learned from the declarations it already scanned.
    custom_types: CustomTypeNames,
}

/// An `@example` call to parse again once its module's public names are all known (see
/// [`StateWorkingSet::module_example_rechecks`]). An example above an `export use` line can call
/// a command that the module only gets from that line on.
pub struct ExampleRecheck {
    /// The `example` part of the attribute.
    pub name_span: Span,
    /// The attribute's arguments.
    pub args: Vec<Span>,
    /// The `attr example` command.
    pub decl_id: DeclId,
    /// The span of the example's code.
    pub code: Span,
    /// How many of the module's public names the parser knew when it parsed the example.
    pub known_names: usize,
}

/// The custom value type names (such as `matrix` or `polars_dataframe`) that the built-in and
/// plugin commands among the first `scanned` declarations use in their signatures, so
/// [`StateWorkingSet::find_custom_type`] only has to look at declarations added since its last
/// call.
#[derive(Default)]
struct CustomTypeNames {
    scanned: usize,
    names: HashSet<Box<[u8]>>,
}

impl CustomTypeNames {
    /// Records the custom value types in `signature`'s input/output types and parameter shapes.
    fn add_signature(&mut self, signature: &Signature) {
        for (input, output) in &signature.input_output_types {
            self.add_type(input);
            self.add_type(output);
        }
        let positionals = signature
            .required_positional
            .iter()
            .chain(&signature.optional_positional)
            .chain(&signature.rest_positional);
        for arg in positionals {
            self.add_shape(&arg.shape);
        }
        for shape in signature.named.iter().filter_map(|flag| flag.arg.as_ref()) {
            self.add_shape(shape);
        }
    }

    /// Records the custom value types in `ty`, including those nested in lists, records, tables
    /// and `oneof`s.
    fn add_type(&mut self, ty: &Type) {
        match ty {
            Type::Custom(name) => self.add_name(name),
            Type::List(item) => self.add_type(item),
            Type::OneOf(types) => types.iter().for_each(|ty| self.add_type(ty)),
            Type::Record(columns) | Type::Table(columns) => {
                columns.iter().for_each(|(_, ty)| self.add_type(ty))
            }
            _ => {}
        }
    }

    /// Records the custom value types in `shape`, including those nested in lists, records,
    /// tables, `oneof`s, keyword arguments and closure parameters.
    fn add_shape(&mut self, shape: &SyntaxShape) {
        match shape {
            SyntaxShape::Custom(name) => self.add_name(name),
            _ => shape.visit_children(|child| self.add_shape(child)),
        }
    }

    /// Records `name`, allocating only the first time it is seen.
    fn add_name(&mut self, name: &str) {
        if !self.names.contains(name.as_bytes()) {
            self.names.insert(name.as_bytes().into());
        }
    }
}

impl<'a> StateWorkingSet<'a> {
    pub fn new(permanent_state: &'a EngineState) -> Self {
        // Initialize the file stack with the top-level file.
        let files = if let Some(file) = permanent_state.file.clone() {
            FileStack::with_file(file)
        } else {
            FileStack::new()
        };

        Self {
            delta: StateDelta::new(permanent_state),
            permanent_state,
            files,
            search_predecls: true,
            skip_module_load: false,
            skipped_module_load: false,
            skip_special_files: false,
            parse_errors: vec![],
            parse_warnings: vec![],
            imported_file_spans: vec![],
            importer_scopes: vec![],
            compile_errors: vec![],
            lex_once: true,
            bracket_tables: vec![],
            def_body_span: None,
            alias_blocks: vec![],
            module_example_decls: vec![],
            module_example_rechecks: vec![],
            module_imports_stack: vec![],
            last_file_hit: FileHint::default(),
            custom_types: CustomTypeNames::default(),
        }
    }

    /// A working set for parsing code that is being edited or displayed, not run: highlighting,
    /// validation, completion and the language server.
    pub fn for_editing(permanent_state: &'a EngineState) -> Self {
        Self {
            skip_special_files: true,
            ..Self::new(permanent_state)
        }
    }

    /// Whether [`skip_special_files`](Self::skip_special_files) keeps `path` from being read.
    pub fn skips_file(&self, path: &Path) -> bool {
        self.skip_special_files
            && match std::fs::metadata(path) {
                Ok(metadata) => !metadata.is_file() && !metadata.is_dir(),
                // Windows has no metadata for devices like `CON`.
                Err(_) => true,
            }
    }

    pub fn permanent(&self) -> &EngineState {
        self.permanent_state
    }

    pub fn error(&mut self, parse_error: ParseError) {
        self.parse_errors.push(parse_error)
    }

    pub fn warning(&mut self, parse_warning: ParseWarning) {
        self.parse_warnings.push(parse_warning)
    }

    /// Records the root file's active import span for `file_span`, if an import chain is active.
    pub fn record_file_import_span(&mut self, file_span: Span) {
        if let Some(import_span) = self.files.root_import_span()
            && !self
                .imported_file_spans
                .iter()
                .any(|(existing, _)| *existing == file_span)
        {
            self.imported_file_spans.push((file_span, import_span));
        }
    }

    /// Returns the root file's import span that brought in the file containing `span`, if any.
    pub fn import_span_for(&self, span: Span) -> Option<Span> {
        self.imported_file_spans
            .iter()
            .find(|(file_span, _)| file_span.contains_span(span))
            .map(|(_, import_span)| *import_span)
    }

    pub fn num_files(&self) -> usize {
        self.delta.num_files() + self.permanent_state.num_files()
    }

    pub fn num_virtual_paths(&self) -> usize {
        self.delta.num_virtual_paths() + self.permanent_state.num_virtual_paths()
    }

    pub fn num_vars(&self) -> usize {
        self.delta.num_vars() + self.permanent_state.num_vars()
    }

    pub fn num_decls(&self) -> usize {
        self.delta.num_decls() + self.permanent_state.num_decls()
    }

    pub fn num_blocks(&self) -> usize {
        self.delta.num_blocks() + self.permanent_state.num_blocks()
    }

    /// Whether the block must be copied rather than changed in place, because it is in the
    /// permanent state, or because the expansions of an alias can share it (#7562).
    pub fn is_shared_block(&self, block_id: BlockId) -> bool {
        let id = block_id.get();
        id < self.permanent_state.num_blocks()
            || self.alias_blocks.iter().any(|blocks| blocks.contains(&id))
    }

    pub fn num_modules(&self) -> usize {
        self.delta.num_modules() + self.permanent_state.num_modules()
    }

    pub fn num_type_aliases(&self) -> usize {
        self.delta.num_type_aliases() + self.permanent_state.num_type_aliases()
    }

    pub fn unique_overlay_names(&self) -> HashSet<&[u8]> {
        let mut names: HashSet<&[u8]> = self.permanent_state.active_overlay_names(&[]).collect();

        for scope_frame in self.delta.scope.iter().rev() {
            // Skipping the frame also skips its `removed_overlays`, so an overlay hidden in a
            // block frame with no overlays of its own stays in this set.
            if scope_frame.active_overlays.is_empty() {
                continue;
            }
            for overlay_id in scope_frame.active_overlays.iter().rev() {
                let (overlay_name, _) = scope_frame
                    .overlays
                    .get(overlay_id.get())
                    .expect("internal error: missing overlay");

                names.insert(overlay_name);
            }
            for removed in &scope_frame.removed_overlays {
                names.remove(removed.as_slice());
            }
        }

        names
    }

    pub fn num_overlays(&self) -> usize {
        self.unique_overlay_names().len()
    }

    pub fn add_decl(&mut self, decl: Box<dyn Command>) -> DeclId {
        let name = decl.name().as_bytes().to_vec();

        self.delta.decls.push(decl);
        let decl_id = self.num_decls() - 1;
        let decl_id = DeclId::new(decl_id);

        self.insert_decl(name, decl_id);

        decl_id
    }

    pub fn use_decls(&mut self, decls: Vec<(Vec<u8>, DeclId)>) {
        for (name, decl_id) in decls {
            self.insert_decl(name, decl_id)
                .visibility
                .use_decl_id(&decl_id);
        }
    }

    /// Bind `name` to `decl_id` in the active overlay and return that overlay.
    ///
    /// An extern is indexed there (see [`OverlayFrame::index_extern`]) under the first word of
    /// `name`, `myps` for `use ps.nu as myps`, and under the program it declares where that is
    /// another word. So a module `use`d without `*` (`find-completions find`) completes `^find`,
    /// and `find` stays the command it was. A module's `main` declares the command it is bound as.
    fn insert_decl(&mut self, name: Vec<u8>, decl_id: DeclId) -> &mut OverlayFrame {
        let declared = self.get_decl(decl_id).as_extern();
        let program = match declared.and_then(|declared| declared.route.first()) {
            Some(RoutePart::Word(program)) => Some(program.item.as_bytes().to_vec()),
            _ => None,
        };
        let overlay_frame = self.last_overlay_mut();
        if let Some(program) = program {
            let mut words = name.split(u8::is_ascii_whitespace);
            let head = words
                .find(|word| !word.is_empty())
                .unwrap_or(&name)
                .to_vec();
            if program != head && program != b"main" {
                overlay_frame.index_extern(program, name.clone(), decl_id);
            }
            overlay_frame.index_extern(head, name.clone(), decl_id);
        }
        overlay_frame.insert_decl(name, decl_id);
        overlay_frame
    }

    pub fn use_modules(&mut self, modules: Vec<(Vec<u8>, ModuleId)>) {
        // Binding a module again undoes a `hide_module` of it in this frame.
        self.delta
            .last_scope_frame_mut()
            .hidden_modules
            .retain(|hidden| !modules.iter().any(|(_, id)| id == hidden));

        let overlay_frame = self.last_overlay_mut();

        for (name, module_id) in modules {
            overlay_frame.insert_module(name, module_id);
        }
    }

    pub fn use_type_aliases(&mut self, type_aliases: Vec<(Vec<u8>, TypeAliasId)>) {
        let overlay_frame = self.last_overlay_mut();

        for (name, type_alias_id) in type_aliases {
            overlay_frame.type_aliases.insert(name, type_alias_id);
            overlay_frame.visibility.use_type_alias_id(&type_alias_id);
        }
    }

    pub fn use_variables(&mut self, variables: Vec<(Vec<u8>, VarId)>) {
        for (name, var_id) in variables {
            self.insert_variable_into_scope(name, var_id);
        }
    }

    pub fn add_predecl(&mut self, decl: Box<dyn Command>) -> Option<DeclId> {
        let name = decl.name().as_bytes().to_vec();

        self.delta.decls.push(decl);
        let decl_id = self.num_decls() - 1;
        let decl_id = DeclId::new(decl_id);

        self.delta
            .last_scope_frame_mut()
            .predecls
            .insert(name, decl_id)
    }

    #[cfg(feature = "plugin")]
    pub fn find_or_create_plugin(
        &mut self,
        identity: &PluginIdentity,
        make: impl FnOnce() -> Arc<dyn RegisteredPlugin>,
    ) -> Arc<dyn RegisteredPlugin> {
        // Check in delta first, then permanent_state
        if let Some(plugin) = self
            .delta
            .plugins
            .iter()
            .chain(self.permanent_state.plugins())
            .find(|p| p.identity() == identity)
        {
            plugin.clone()
        } else {
            let plugin = make();
            self.delta.plugins.push(plugin.clone());
            plugin
        }
    }

    #[cfg(feature = "plugin")]
    pub fn update_plugin_registry(&mut self, item: PluginRegistryItem) {
        self.delta.plugin_registry_items.push(item);
    }

    pub fn merge_predecl(&mut self, name: &[u8]) -> Option<DeclId> {
        self.move_one_predecl_to_overlay(name);

        let decl_id = self.last_overlay_mut().predecls.remove(name)?;
        self.insert_decl(name.into(), decl_id);

        Some(decl_id)
    }

    /// Drop the predeclaration of `name` without defining it, wherever [`Self::merge_predecl`]
    /// would find it, so that later calls to `name` don't resolve to a declaration without a body.
    pub fn remove_predecl(&mut self, name: &[u8]) -> Option<DeclId> {
        self.move_one_predecl_to_overlay(name);
        self.last_overlay_mut().predecls.remove(name)
    }

    fn move_one_predecl_to_overlay(&mut self, name: &[u8]) {
        self.delta
            .last_scope_frame_mut()
            .predecls
            .remove_entry(name)
            .map(|(name, decl_id)| self.last_overlay_mut().predecls.insert(name, decl_id));
    }

    /// Hide the declaration `name` from here to the end of the current block.
    ///
    /// The hide is recorded in the current scope frame, not in the frame that declared `name`, so
    /// a `hide` inside a nested block (`do { hide f }`, a command body) doesn't hide `name` in the
    /// enclosing block.
    ///
    /// Returns the declaration that was hidden, or `None` if no declaration `name` was visible.
    /// Consider outer predeclarations, but skip those in the current block so that
    /// `hide foo; def foo [] { ... }` doesn't hide the following definition.
    pub fn hide_decl(&mut self, name: &[u8]) -> Option<DeclId> {
        let mut removed_overlays = vec![];
        let mut visibility: Visibility = Visibility::new();

        let mut found = None;
        'frames: for (depth, scope_frame) in self.delta.scope.iter().rev().enumerate() {
            let search_predecls = depth > 0 && self.search_predecls;
            if search_predecls
                && let Some(id) = scope_frame.predecls.get(name)
                && visibility.is_decl_id_visible(id)
            {
                found = Some(*id);
                break;
            }
            for overlay_id in scope_frame
                .active_overlay_ids(&mut removed_overlays)
                .iter()
                .rev()
            {
                let overlay_frame = scope_frame.get_overlay(*overlay_id);

                visibility.append(&overlay_frame.visibility);

                if search_predecls
                    && let Some(id) = overlay_frame.predecls.get(name)
                    && visibility.is_decl_id_visible(id)
                {
                    found = Some(*id);
                    break 'frames;
                }

                if let Some(decl_id) = overlay_frame.get_decl(name)
                    && visibility.is_decl_id_visible(&decl_id)
                {
                    found = Some(decl_id);
                    break 'frames;
                }
            }
        }
        if let Some(decl_id) = found {
            self.last_overlay_mut().visibility.hide_decl_id(&decl_id);
            return Some(decl_id);
        }

        // The permanent state can't be changed, so the hide goes in the current overlay frame too
        for overlay_frame in self
            .permanent_state
            .active_overlays(&removed_overlays)
            .rev()
        {
            visibility.append(&overlay_frame.visibility);

            if let Some(decl_id) = overlay_frame.get_decl(name)
                && visibility.is_decl_id_visible(&decl_id)
            {
                // Hide decl only if it's not already hidden
                self.last_overlay_mut().visibility.hide_decl_id(&decl_id);
                return Some(decl_id);
            }
        }

        let id = self.find_importer_decl(name)?;
        self.last_overlay_mut().visibility.hide_decl_id(&id);
        Some(id)
    }

    /// Hide the type alias `name`, the way [`Self::hide_decl`] hides a declaration.
    ///
    /// Returns the alias that was hidden, or `None` if no type alias `name` was visible.
    pub fn hide_type_alias(&mut self, name: &[u8]) -> Option<TypeAliasId> {
        let mut removed_overlays = vec![];
        let mut visibility: Visibility = Visibility::new();

        let mut found = None;
        'frames: for scope_frame in self.delta.scope.iter().rev() {
            for overlay_id in scope_frame
                .active_overlay_ids(&mut removed_overlays)
                .iter()
                .rev()
            {
                let overlay_frame = scope_frame.get_overlay(*overlay_id);

                visibility.append(&overlay_frame.visibility);

                if let Some(type_alias_id) = overlay_frame.type_aliases.get(name).copied()
                    && visibility.is_type_alias_id_visible(&type_alias_id)
                {
                    found = Some(type_alias_id);
                    break 'frames;
                }
            }
        }
        if let Some(type_alias_id) = found {
            self.last_overlay_mut()
                .visibility
                .hide_type_alias_id(&type_alias_id);
            return Some(type_alias_id);
        }

        // The permanent state can't be changed, so the hide goes in the current overlay frame too
        for overlay_frame in self
            .permanent_state
            .active_overlays(&removed_overlays)
            .rev()
        {
            visibility.append(&overlay_frame.visibility);

            if let Some(type_alias_id) = overlay_frame.type_aliases.get(name).copied()
                && visibility.is_type_alias_id_visible(&type_alias_id)
            {
                self.last_overlay_mut()
                    .visibility
                    .hide_type_alias_id(&type_alias_id);
                return Some(type_alias_id);
            }
        }

        self.importer_scopes.last()?;
        let id = self.lookup_type_alias(name, self.module_and_importer_frames(), false)?;
        self.last_overlay_mut().visibility.hide_type_alias_id(&id);
        Some(id)
    }

    pub fn hide_type_aliases(&mut self, type_aliases: &[Vec<u8>]) {
        for type_alias in type_aliases {
            self.hide_type_alias(type_alias);
        }
    }

    pub fn hide_decls(&mut self, decls: &[Vec<u8>]) {
        for decl in decls.iter() {
            self.hide_decl(decl); // let's assume no errors
        }
    }

    pub fn add_block(&mut self, block: Arc<Block>) -> BlockId {
        log::trace!(
            "block id={} added, has IR = {:?}",
            self.num_blocks(),
            block.ir_block.is_some()
        );

        self.delta.blocks.push(block);

        BlockId::new(self.num_blocks() - 1)
    }

    pub fn add_module(&mut self, name: &str, module: Module, comments: Vec<Span>) -> ModuleId {
        let name = name.as_bytes().to_vec();

        self.delta.modules.push(Arc::new(module));
        let module_id = self.num_modules() - 1;
        let module_id = ModuleId::new(module_id);

        if !comments.is_empty() {
            self.delta
                .doccomments
                .add_module_comments(module_id, comments);
        }

        self.last_overlay_mut().modules.insert(name, module_id);

        module_id
    }

    /// Define a type alias in the current scope. A later definition of the same name replaces it
    /// from here on.
    pub fn add_type_alias(&mut self, type_alias: TypeAlias) -> TypeAliasId {
        let name = type_alias.name.as_bytes().to_vec();

        self.delta.type_aliases.push(type_alias);
        let type_alias_id = TypeAliasId::new(self.num_type_aliases() - 1);

        self.last_overlay_mut()
            .type_aliases
            .insert(name, type_alias_id);

        type_alias_id
    }

    /// Reserve a [`TypeAliasId`] for a `type` statement in the block being parsed before its
    /// statement runs, without exposing it in the overlay yet.
    ///
    /// Sequence types may resolve it via [`Self::find_type_predecls`]; [`Self::finish_type_alias`]
    /// fills in its final shape and exposes it in the overlay when the statement is parsed.
    pub fn add_type_predecl(&mut self, name: Vec<u8>, span: Span) -> TypeAliasId {
        let alias = TypeAlias::new(
            String::from_utf8_lossy(&name).into_owned(),
            SyntaxShape::Any,
            span,
        );
        self.delta.type_aliases.push(alias);
        let id = TypeAliasId::new(self.num_type_aliases() - 1);
        let frame = self.delta.last_scope_frame_mut();
        (frame.type_predecls.entry(name).or_default()).push((id, span));
        self.expect(Declared::Type(id), span);
        id
    }

    /// Predeclared `type` statements for `name` that have not yet finished parsing, innermost
    /// scope first.
    pub fn find_type_predecls<'b>(
        &'b self,
        name: &'b [u8],
    ) -> impl Iterator<Item = (TypeAliasId, Span)> + 'b {
        self.delta.scope.iter().rev().flat_map(move |frame| {
            let declared = frame.type_predecls.get(name).into_iter().flatten().copied();
            declared.filter(|(id, _)| frame.is_unread(Declared::Type(*id)))
        })
    }

    /// Note that the statement at `statement` of the current block, not parsed yet, declares
    /// `declared`.
    pub fn expect(&mut self, declared: Declared, statement: Span) {
        let frame = self.delta.last_scope_frame_mut();
        frame.unread.push((declared, statement));
    }

    /// Note the statement at `statement` of the current block as parsed, and give what it was
    /// [expected](Self::expect) to declare.
    pub fn finish_statement(&mut self, statement: Span) -> Option<Declared> {
        let unread = &mut self.delta.last_scope_frame_mut().unread;
        let at = unread.iter().position(|(_, span)| *span == statement)?;
        Some(unread.swap_remove(at).0)
    }

    /// The innermost frame whose block has still to parse a statement that declares `declared`.
    pub fn frame_expecting(&self, declared: Declared) -> Option<usize> {
        (self.delta.scope.iter()).rposition(|frame| frame.is_unread(declared))
    }

    /// Leave `pending` to be checked once the block of the frame at `frame` is parsed, or the
    /// current block when `frame` is `None`.
    pub fn defer(&mut self, frame: Option<usize>, pending: Pending) {
        let current = self.delta.scope.len().saturating_sub(1);
        if let Some(frame) = self.delta.scope.get_mut(frame.unwrap_or(current)) {
            frame.pending.push(pending);
        }
    }

    /// Fill in the `type` alias the statement at `statement_span` of the current block was
    /// predeclared as, and expose it in the active overlay as `name`, or define a new alias if
    /// none was predeclared.
    pub fn finish_type_alias(
        &mut self,
        name: Vec<u8>,
        statement_span: Span,
        alias: TypeAlias,
    ) -> TypeAliasId {
        let Some(Declared::Type(id)) = self.finish_statement(statement_span) else {
            return self.add_type_alias(alias);
        };
        *self.get_type_alias_mut(id) = alias;
        self.last_overlay_mut().type_aliases.insert(name, id);
        id
    }

    /// The names of the commands that the blocks inside that of the frame at `frame` declare, or
    /// have still to.
    pub fn names_declared_within(&self, frame: usize) -> impl Iterator<Item = &[u8]> {
        let frames = self.delta.scope.iter().skip(frame + 1);
        let declared = frames.flat_map(|frame| {
            let overlays = frame.overlays.iter().map(|(_, overlay)| overlay);
            let in_overlays = overlays.flat_map(|overlay| [&overlay.predecls, &overlay.decls]);
            std::iter::once(&frame.predecls).chain(in_overlays)
        });
        declared.flat_map(|names| names.keys().map(Vec::as_slice))
    }

    /// Take what the current block left to check.
    pub fn take_pending(&mut self) -> Vec<Pending> {
        std::mem::take(&mut self.delta.last_scope_frame_mut().pending)
    }

    pub fn get_module_comments(&self, module_id: ModuleId) -> Option<&[Span]> {
        self.delta
            .doccomments
            .get_module_comments(module_id)
            .or_else(|| self.permanent_state.get_module_comments(module_id))
    }

    pub fn next_span_start(&self) -> usize {
        let permanent_span_start = self.permanent_state.next_span_start();

        if let Some(cached_file) = self.delta.files.last() {
            cached_file.covered_span.end
        } else {
            permanent_span_start
        }
    }

    pub fn files(&self) -> impl DoubleEndedIterator<Item = &CachedFile> {
        self.permanent_state.files().chain(self.delta.files.iter())
    }

    pub fn get_contents_of_file(&self, file_id: FileId) -> Option<&[u8]> {
        if let Some(cached_file) = self.permanent_state.get_file_contents().get(file_id.get()) {
            return Some(&cached_file.content);
        }
        // The index subtraction will not underflow, if we hit the permanent state first.
        // Check if you try reordering for locality
        if let Some(cached_file) = self
            .delta
            .get_file_contents()
            .get(file_id.get() - self.permanent_state.num_files())
        {
            return Some(&cached_file.content);
        }

        None
    }

    #[must_use]
    pub fn add_file(&mut self, filename: &str, contents: &[u8]) -> FileId {
        // First, look for the file to see if we already have it
        let existing = self
            .files()
            .enumerate()
            .find(|(_, cached_file)| {
                &*cached_file.name == filename && &*cached_file.content == contents
            })
            .map(|(idx, cached_file)| (FileId::new(idx), cached_file.covered_span));
        if let Some((file_id, covered_span)) = existing {
            self.record_file_import_span(covered_span);
            return file_id;
        }

        let next_span_start = self.next_span_start();
        let next_span_end = next_span_start + contents.len();

        let covered_span = Span::new(next_span_start, next_span_end);

        self.delta.files.push(CachedFile {
            name: filename.into(),
            content: contents.into(),
            covered_span,
        });
        self.record_file_import_span(covered_span);

        FileId::new(self.num_files() - 1)
    }

    #[must_use]
    pub fn add_virtual_path(&mut self, name: String, virtual_path: VirtualPath) -> VirtualPathId {
        self.delta.virtual_paths.push((name, virtual_path));

        VirtualPathId::new(self.num_virtual_paths() - 1)
    }

    pub fn get_span_for_filename(&self, filename: &str) -> Option<Span> {
        let predicate = |file: &CachedFile| &*file.name == filename;
        // search from end to start, in case there're duplicated files with the same name
        let file_id = self
            .delta
            .files
            .iter()
            .rposition(predicate)
            .map(|idx| idx + self.permanent_state.num_files())
            .or_else(|| self.permanent_state.files().rposition(predicate))?;
        let file_id = FileId::new(file_id);

        Some(self.get_span_for_file(file_id))
    }

    /// Panics:
    /// On invalid `FileId`
    ///
    /// Use with care
    pub fn get_span_for_file(&self, file_id: FileId) -> Span {
        let result = self
            .files()
            .nth(file_id.get())
            .expect("internal error: could not find source for previously parsed file");

        result.covered_span
    }

    #[inline]
    pub fn get_span_contents(&self, span: Span) -> &[u8] {
        let permanent_end = self.permanent_state.next_span_start();
        if permanent_end <= span.start
            && let Some(contents) = self.last_file_hit.contents(&self.delta.files, span)
        {
            return contents;
        }

        // if no files with span were found, fall back on permanent ones
        self.permanent_state.get_span_contents(span)
    }

    pub fn enter_scope(&mut self) {
        self.delta.enter_scope();
    }

    pub fn exit_scope(&mut self) {
        self.delta.exit_scope();
    }

    /// The predeclaration of `name` made by the block being parsed, not by an enclosing one.
    pub fn find_predecl_in_current_scope(&self, name: &[u8]) -> Option<DeclId> {
        self.delta.scope.last()?.predecls.get(name).copied()
    }

    /// The declaration of `name` that the block being parsed has defined so far, in its active
    /// overlay; a declaration of an enclosing block or an earlier parse does not count.
    pub fn find_decl_in_current_scope(&self, name: &[u8]) -> Option<DeclId> {
        let scope_frame = self.delta.scope.last()?;
        let overlay_id = scope_frame.active_overlays.last()?;
        scope_frame.overlays.get(overlay_id.get())?.1.get_decl(name)
    }

    /// Find the [`DeclId`](crate::DeclId) corresponding to a predeclaration with `name`.
    pub fn find_predecl(&self, name: &[u8]) -> Option<DeclId> {
        let mut removed_overlays = vec![];

        for scope_frame in self.delta.scope.iter().rev() {
            if let Some(decl_id) = scope_frame.predecls.get(name) {
                return Some(*decl_id);
            }

            for overlay_frame in scope_frame.active_overlays(&mut removed_overlays).rev() {
                if let Some(decl_id) = overlay_frame.predecls.get(name) {
                    return Some(*decl_id);
                }
            }
        }

        None
    }

    /// Find the [`DeclId`](crate::DeclId) corresponding to a declaration with `name`.
    ///
    /// Extends [`EngineState::find_decl`] to also search for predeclarations
    /// (if [`StateWorkingSet::search_predecls`] is set), and declarations from scopes existing
    /// only in [`StateDelta`].
    pub fn find_decl(&self, name: &[u8]) -> Option<DeclId> {
        self.lookup_decl(name, self.delta.scope.iter().rev(), true)
    }

    /// Suspend the importer while parsing a file module.
    pub fn enter_module_file(&mut self, module_file: Span) {
        let frames = std::mem::replace(&mut self.delta.scope, vec![ScopeFrame::new()]);
        self.importer_scopes.push(ImporterScope {
            frames,
            module_file,
            warned: HashMap::new(),
        });
    }

    /// The innermost file module, if parsing within one.
    pub fn module_file(&self) -> Option<Span> {
        self.importer_scopes.last().map(|scope| scope.module_file)
    }

    // Carry visibility and removed overlays from the module through all importers.
    fn module_and_importer_frames(&self) -> impl Iterator<Item = &ScopeFrame> {
        self.delta.scope.iter().rev().chain(
            self.importer_scopes
                .iter()
                .rev()
                .flat_map(|scope| scope.frames.iter().rev()),
        )
    }

    /// Resolve a hide target without warning about a command invocation.
    pub fn find_importer_decl(&self, name: &[u8]) -> Option<DeclId> {
        self.importer_scopes.last()?;
        self.lookup_decl(name, self.module_and_importer_frames(), false)
    }

    /// Record the hide locally without changing the suspended importer.
    pub fn hide_importer_overlay(&mut self, name: &[u8]) -> bool {
        let mut removed = vec![];
        let active = !self.importer_scopes.is_empty()
            && self
                .module_and_importer_frames()
                .any(|frame| frame.active_overlay_names(&mut removed).contains(&name));
        if active && let Some(frame) = self.delta.scope.last_mut() {
            frame.removed_overlays.push(name.to_vec());
            return true;
        }
        false
    }

    /// Restore the immediate importer.
    pub fn exit_module_file(&mut self) {
        if let Some(ImporterScope { frames, .. }) = self.importer_scopes.pop() {
            self.delta.scope = frames;
        }
    }

    /// Resolve a command reference, warning only when it needs the importer.
    pub fn find_command_decl(
        &mut self,
        name: &[u8],
        span: Span,
        shorter_names: &[usize],
    ) -> Option<DeclId> {
        if let Some(id) = self.find_decl(name) {
            return Some(id);
        }
        let id = self.find_importer_decl(name)?;
        // Let the caller keep shortening the call if a module-local command owns
        // its prefix. Permanent commands like `str` do not hide importer subcommands.
        if shorter_names.iter().any(|&end| {
            name.get(..end).is_some_and(|prefix| {
                self.lookup_decl(prefix, self.delta.scope.iter().rev(), false)
                    .is_some()
            })
        }) {
            return None;
        }
        self.warn_importer_name(name, span);
        Some(id)
    }

    fn warn_importer_name(&mut self, name: &[u8], span: Span) {
        if let Some(scope) = self.importer_scopes.last_mut() {
            // A speculative parse can discard warnings and reuse their indices.
            if let Some(&(index, previous)) = scope.warned.get(name)
                && matches!(self.parse_warnings.get(index), Some(ParseWarning::Deprecated { span, .. }) if *span == previous)
            {
                return;
            }
            scope
                .warned
                .insert(name.to_vec(), (self.parse_warnings.len(), span));
            self.warning(ParseWarning::Deprecated {
                dep_type: "Implicit importer lookup".into(),
                label: format!("`{}` is defined in a file that imports this module", String::from_utf8_lossy(name)),
                span,
                help: Some("Add a `use` for it to the module. A future release won't find names from the importing file.".into()),
                report_mode: ReportMode::EveryUse,
            });
        }
    }

    fn lookup_decl<'frame>(
        &self,
        name: &[u8],
        frames: impl Iterator<Item = &'frame ScopeFrame>,
        permanent: bool,
    ) -> Option<DeclId> {
        let mut removed_overlays = vec![];
        let mut visibility = VisibilityStack::default();
        for scope_frame in frames {
            if self.search_predecls
                && let Some(decl_id) = scope_frame.predecls.get(name)
                && visibility.is_decl_id_visible(decl_id)
            {
                return Some(*decl_id);
            }

            // check overlay in delta
            for overlay_frame in scope_frame.active_overlays(&mut removed_overlays).rev() {
                visibility.push(&overlay_frame.visibility);

                if self.search_predecls
                    && let Some(decl_id) = overlay_frame.predecls.get(name)
                    && visibility.is_decl_id_visible(decl_id)
                {
                    return Some(*decl_id);
                }

                if let Some(decl_id) = overlay_frame.get_decl(name)
                    && visibility.is_decl_id_visible(&decl_id)
                {
                    return Some(decl_id);
                }
            }
        }

        // check overlay in perma
        if permanent {
            self.permanent_state.find_decl(name, &removed_overlays)
        } else {
            None
        }
    }

    /// Find the name of the declaration corresponding to `decl_id`.
    ///
    /// Extends [`EngineState::find_decl_name`] to also search for predeclarations (if [`StateWorkingSet::search_predecls`] is set),
    /// and declarations from scopes existing only in [`StateDelta`].
    pub fn find_decl_name(&self, decl_id: DeclId) -> Option<&[u8]> {
        let mut removed_overlays = vec![];

        let mut visibility = VisibilityStack::default();

        for scope_frame in self.delta.scope.iter().rev() {
            if self.search_predecls {
                for (name, id) in scope_frame.predecls.iter() {
                    if id == &decl_id {
                        return Some(name);
                    }
                }
            }

            // check overlay in delta
            for overlay_frame in scope_frame.active_overlays(&mut removed_overlays).rev() {
                visibility.push(&overlay_frame.visibility);

                if self.search_predecls {
                    for (name, id) in overlay_frame.predecls.iter() {
                        if id == &decl_id {
                            return Some(name);
                        }
                    }
                }

                if visibility.is_decl_id_visible(&decl_id) {
                    for (name, id) in overlay_frame.decls.iter() {
                        if id == &decl_id {
                            return Some(name);
                        }
                    }
                }
            }
        }

        // check overlay in perma
        self.permanent_state
            .find_decl_name(decl_id, &removed_overlays)
    }

    /// Find the [`ModuleId`](crate::ModuleId) corresponding to `name`.
    ///
    /// Extends [`EngineState::find_module`] to also search for ,
    /// and declarations from scopes existing only in [`StateDelta`].
    pub fn find_module(&self, name: &[u8]) -> Option<ModuleId> {
        let mut removed_overlays = vec![];
        // As in `find_variable`, a module hidden in the scope frame that binds it, or in a frame
        // inside that one, isn't found.
        let unless_hidden = |module_id: ModuleId, binding_frame: usize| {
            let hidden = self.delta.scope[binding_frame..]
                .iter()
                .any(|scope_frame| scope_frame.hidden_modules.contains(&module_id));
            (!hidden).then_some(module_id)
        };

        for (frame_idx, scope_frame) in self.delta.scope.iter().enumerate().rev() {
            for overlay_frame in scope_frame.active_overlays(&mut removed_overlays).rev() {
                if let Some(module_id) = overlay_frame.modules.get(name) {
                    return unless_hidden(*module_id, frame_idx);
                }
            }
        }

        for overlay_frame in self
            .permanent_state
            .active_overlays(&removed_overlays)
            .rev()
        {
            if let Some(module_id) = overlay_frame.modules.get(name) {
                return unless_hidden(*module_id, 0);
            }
        }

        None
    }

    /// Hide `module_id` for the rest of the current scope frame, because a reload found its name
    /// gone from the file: [`find_module`](Self::find_module) no longer finds it under any name,
    /// until it's bound again. At the top level, merging the delta removes it from the overlays,
    /// so later source can't find it either. `hide <module>` doesn't do this, so that
    /// `hide spam; use spam` works.
    pub fn hide_module(&mut self, module_id: ModuleId) {
        self.delta
            .last_scope_frame_mut()
            .hidden_modules
            .push(module_id);
    }

    /// Find the [`TypeAliasId`] of the type alias `name` visible in the current scope.
    pub fn find_type_alias(&self, name: &[u8]) -> Option<TypeAliasId> {
        self.lookup_type_alias(name, self.delta.scope.iter().rev(), true)
    }

    /// Compatibility lookup for a type not defined by the module or session.
    pub fn importer_type_alias(&mut self, name: &[u8], span: Span) -> Option<TypeAliasId> {
        self.importer_scopes.last()?;
        // Signature predeclaration runs before the module's type statements, and a `type` the
        // module hides is still its own.
        if (self.delta.scope.iter()).any(|frame| frame.type_predecls.contains_key(name)) {
            return None;
        }
        let id = self.lookup_type_alias(name, self.module_and_importer_frames(), false)?;
        self.warn_importer_name(name, span);
        Some(id)
    }

    fn lookup_type_alias<'frame>(
        &self,
        name: &[u8],
        frames: impl Iterator<Item = &'frame ScopeFrame>,
        permanent: bool,
    ) -> Option<TypeAliasId> {
        let mut removed_overlays = vec![];

        let mut visibility = VisibilityStack::default();

        for scope_frame in frames {
            for overlay_frame in scope_frame.active_overlays(&mut removed_overlays).rev() {
                visibility.push(&overlay_frame.visibility);

                if let Some(type_alias_id) = overlay_frame.type_aliases.get(name)
                    && visibility.is_type_alias_id_visible(type_alias_id)
                {
                    return Some(*type_alias_id);
                }
            }
        }

        if !permanent {
            return None;
        }
        self.permanent_state
            .find_type_alias(name, &removed_overlays)
    }

    /// Whether `name` is a custom value type that a built-in or plugin command uses in its
    /// signature, e.g. `semver` from the built-in `semver` commands or `polars_dataframe` from a
    /// plugin. The name counts anywhere in the signature: as an input or output type, as a
    /// parameter's shape, or nested inside a `list`, `record`, `table` or `oneof` there.
    ///
    /// Custom value types aren't registered separately, so this collects them from the
    /// declarations' signatures, reading each declaration once per working set. The parser calls
    /// this for every name that is neither a built-in type nor a type alias, so scanning every
    /// declaration on each call would make parsing quadratic.
    ///
    /// `def`, `extern` and `alias` declarations are skipped. Their input/output types only name
    /// custom types that this lookup already found, and a parameter's shape can come from the
    /// type of its default value instead of from a type name. `parse_def` also replaces their
    /// predeclared signatures in place, which reading each declaration once would miss.
    /// Built-in and plugin signatures don't change once added.
    pub fn find_custom_type(&mut self, name: &[u8]) -> bool {
        let num_decls = self.num_decls();
        for decl_id in (self.custom_types.scanned..num_decls).map(DeclId::new) {
            let declares_types = match self.get_decl(decl_id).command_type() {
                CommandType::Builtin | CommandType::Keyword | CommandType::Plugin => true,
                CommandType::Custom | CommandType::External | CommandType::Alias => false,
            };
            if declares_types {
                let signature = self.get_decl_signature_shared(decl_id);
                self.custom_types.add_signature(&signature);
            }
        }
        self.custom_types.scanned = num_decls;
        self.custom_types.names.contains(name)
    }

    /// The type alias `type_alias_id` defined in this working set, to fill in the definition of
    /// an alias declared ahead of its statement.
    pub fn get_type_alias_mut(&mut self, type_alias_id: TypeAliasId) -> &mut TypeAlias {
        let num_permanent_type_aliases = self.permanent_state.num_type_aliases();
        if type_alias_id.get() < num_permanent_type_aliases {
            panic!("internal error: can only mutate type aliases in working set")
        }
        self.delta
            .type_aliases
            .get_mut(type_alias_id.get() - num_permanent_type_aliases)
            .expect("internal error: missing type alias")
    }

    pub fn get_type_alias(&self, type_alias_id: TypeAliasId) -> &TypeAlias {
        let num_permanent_type_aliases = self.permanent_state.num_type_aliases();
        if type_alias_id.get() < num_permanent_type_aliases {
            self.permanent_state.get_type_alias(type_alias_id)
        } else {
            self.delta
                .type_aliases
                .get(type_alias_id.get() - num_permanent_type_aliases)
                .expect("internal error: missing type alias")
        }
    }

    pub fn next_var_id(&self) -> VarId {
        let num_permanent_vars = self.permanent_state.num_vars();
        VarId::new(num_permanent_vars + self.delta.vars.len())
    }

    pub fn list_variables(&self) -> Vec<&[u8]> {
        let mut removed_overlays = vec![];
        let mut variables = HashSet::new();
        for scope_frame in self.delta.scope.iter() {
            for overlay_frame in scope_frame.active_overlays(&mut removed_overlays) {
                variables.extend(overlay_frame.vars.keys().map(|k| &k[..]));
            }
        }

        let permanent_vars = self
            .permanent_state
            .active_overlays(&removed_overlays)
            .flat_map(|overlay_frame| overlay_frame.vars.keys().map(|k| &k[..]));

        variables.extend(permanent_vars);
        // A variable that `unlet` hid is still bound in its frame, so while anything is hidden,
        // list only the names that still resolve.
        let any_hidden = self
            .delta
            .scope
            .iter()
            .any(|scope_frame| !scope_frame.hidden_vars.is_empty());
        variables
            .into_iter()
            .filter(|name| !any_hidden || self.find_variable(name).is_some())
            .collect()
    }

    pub fn find_variable(&self, name: &[u8]) -> Option<VarId> {
        self.lookup_variable(name, &self.delta.scope, true)
            .flatten()
    }

    /// Compatibility lookup for unresolved variable expressions only.
    pub fn importer_variable(&mut self, name: &[u8], span: Span) -> Option<VarId> {
        // A binding hidden by unlet still shadows outer bindings.
        if self
            .lookup_variable(name, &self.delta.scope, true)
            .is_some()
        {
            return None;
        }
        let id = self
            .importer_scopes
            .iter()
            .rev()
            .find_map(|scope| self.lookup_variable(name, &scope.frames, false))??;
        self.warn_importer_name(&[b"$", name].concat(), span);
        Some(id)
    }

    fn lookup_variable(
        &self,
        name: &[u8],
        frames: &[ScopeFrame],
        permanent: bool,
    ) -> Option<Option<VarId>> {
        let mut name = name.to_vec();
        if !name.starts_with(b"$") {
            name.insert(0, b'$');
        }
        let mut removed_overlays = vec![];
        // A variable that `unlet` hid in the scope frame that binds it, or in a frame inside that
        // one, isn't found, and the lookup doesn't go on to a variable of the same name further
        // out. A permanent variable is bound outside every frame of the delta.
        let unless_hidden = |var_id: VarId, binding_frame: usize| {
            let hidden = frames[binding_frame..]
                .iter()
                .any(|scope_frame| scope_frame.hidden_vars.contains(&var_id));
            Some((!hidden).then_some(var_id))
        };

        for (frame_idx, scope_frame) in frames.iter().enumerate().rev() {
            for overlay_frame in scope_frame.active_overlays(&mut removed_overlays).rev() {
                if let Some(var_id) = overlay_frame.vars.get(&name) {
                    return unless_hidden(*var_id, frame_idx);
                }
            }
        }
        if !permanent {
            return None;
        }

        for overlay_frame in self
            .permanent_state
            .active_overlays(&removed_overlays)
            .rev()
        {
            if let Some(var_id) = overlay_frame.vars.get(&name) {
                return unless_hidden(*var_id, 0);
            }
        }

        None
    }

    /// Hide `var_id` for the rest of the current scope frame, as `unlet` does for a constant:
    /// [`find_variable`](Self::find_variable) no longer finds it under any name, until it's bound
    /// again. At the top level, merging the delta removes the variable from the overlays, so
    /// later source can't find it either.
    pub fn hide_variable(&mut self, var_id: VarId) {
        self.delta.last_scope_frame_mut().hidden_vars.push(var_id);
    }

    pub fn find_variable_in_current_frame(&self, name: &[u8]) -> Option<VarId> {
        let mut removed_overlays = vec![];

        for scope_frame in self.delta.scope.iter().rev().take(1) {
            for overlay_frame in scope_frame.active_overlays(&mut removed_overlays).rev() {
                if let Some(var_id) = overlay_frame.vars.get(name) {
                    return Some(*var_id);
                }
            }
        }

        None
    }

    pub fn add_variable(&mut self, name: Vec<u8>, span: Span, ty: Type, mutable: bool) -> VarId {
        let var_id = self.add_variable_without_scope(span, ty, mutable);
        self.insert_variable_into_scope(name, var_id);
        var_id
    }

    /// Like [`add_variable`](Self::add_variable) but does **not** insert the
    /// name→VarId mapping into the current overlay scope. The caller must
    /// later call [`insert_variable_into_scope`](Self::insert_variable_into_scope)
    /// to make the variable visible by name.
    pub fn add_variable_without_scope(&mut self, span: Span, ty: Type, mutable: bool) -> VarId {
        let next_id = self.next_var_id();
        self.delta.vars.push(Variable::new(span, ty, mutable));
        next_id
    }

    /// Insert a previously created variable into the current overlay's scope.
    /// The `name` will have a `$` prefix prepended if it doesn't already have one.
    pub fn insert_variable_into_scope(&mut self, mut name: Vec<u8>, var_id: VarId) {
        if !name.starts_with(b"$") {
            name.insert(0, b'$');
        }
        // Record the name on delta variables so `scope variables` can list stack locals
        // that never enter permanent overlays. Permanent vars keep `name: None` here;
        // their names remain available through permanent overlay maps.
        if let Some(var) = self.get_variable_mut(var_id) {
            var.name = Some(name.clone());
        }
        // Binding a variable again, like a module constant imported a second time, undoes an
        // `unlet` of it in this frame (see `hide_variable`).
        self.delta
            .last_scope_frame_mut()
            .hidden_vars
            .retain(|hidden| *hidden != var_id);
        self.last_overlay_mut().insert_variable(name, var_id);
    }

    pub fn get_env_var(&self, name: &str) -> Option<&Value> {
        self.permanent_state.get_env_var(name)
    }

    /// Returns a reference to the config stored at permanent state
    ///
    /// At runtime, you most likely want to call [`Stack::get_config()`][super::Stack::get_config()]
    /// because this method does not capture environment updates during runtime.
    pub fn get_config(&self) -> &Arc<Config> {
        &self.permanent_state.config
    }

    pub fn set_variable_type(&mut self, var_id: VarId, ty: Type) {
        let num_permanent_vars = self.permanent_state.num_vars();
        if var_id.get() < num_permanent_vars {
            panic!("Internal error: attempted to set into permanent state from working set")
        } else {
            self.delta.vars[var_id.get() - num_permanent_vars].ty = ty;
        }
    }

    pub fn set_variable_const_val(&mut self, var_id: VarId, val: Value) {
        let num_permanent_vars = self.permanent_state.num_vars();
        if var_id.get() < num_permanent_vars {
            panic!("Internal error: attempted to set into permanent state from working set")
        } else {
            self.delta.vars[var_id.get() - num_permanent_vars].const_val = Some(val);
        }
    }

    pub fn get_variable(&self, var_id: VarId) -> &Variable {
        let num_permanent_vars = self.permanent_state.num_vars();
        if var_id.get() < num_permanent_vars {
            self.permanent_state.get_var(var_id)
        } else {
            self.delta
                .vars
                .get(var_id.get() - num_permanent_vars)
                .expect("internal error: missing variable")
        }
    }

    /// Mutable access to a variable that still lives in the working-set delta.
    ///
    /// Returns `None` for variables that already belong to the permanent engine state.
    pub fn get_variable_mut(&mut self, var_id: VarId) -> Option<&mut Variable> {
        let num_permanent_vars = self.permanent_state.num_vars();
        if var_id.get() < num_permanent_vars {
            None
        } else {
            self.delta.vars.get_mut(var_id.get() - num_permanent_vars)
        }
    }

    pub fn get_variable_if_possible(&self, var_id: VarId) -> Option<&Variable> {
        let num_permanent_vars = self.permanent_state.num_vars();
        if var_id.get() < num_permanent_vars {
            Some(self.permanent_state.get_var(var_id))
        } else {
            self.delta.vars.get(var_id.get() - num_permanent_vars)
        }
    }

    /// Snapshot command/module bindings from the **innermost** scope frame.
    ///
    /// # Invariant
    ///
    /// Must run on the scope frame that owns the block's locals, **immediately before** the
    /// matching `exit_scope` (which discards that frame). Call sites:
    /// `parse_block_expression`, `parse_closure_expression`, and scoped `parse_block`.
    /// Keep those three call sites explicit so a new scoped construct is forced to opt in.
    pub fn snapshot_scope_bindings(&self, span: Span) -> Option<Arc<ScopeBindings>> {
        let frame = self.delta.last_scope_frame();
        let mut bindings = ScopeBindings {
            span: Some(span),
            ..Default::default()
        };
        let mut removed_overlays = vec![];

        for overlay in frame.active_overlays(&mut removed_overlays) {
            bindings.extend_from_overlay(overlay);
        }

        if bindings.is_empty() {
            None
        } else {
            Some(Arc::new(bindings))
        }
    }

    /// The names the innermost scope frame bound since `before`, an earlier copy of that frame.
    ///
    /// Returns `None` if the frame changed in a way names don't describe: an overlay was activated
    /// or removed, a declaration, type alias or module was hidden, or a variable was `unlet`. The
    /// parser's block cache records this for an unscoped parse of a file (see [`BoundNames`]).
    pub fn names_bound_since(&self, before: &ScopeFrame) -> Option<BoundNames> {
        let after = self.delta.last_scope_frame();
        if after.active_overlays != before.active_overlays
            || after.removed_overlays != before.removed_overlays
            || after.hidden_vars.len() != before.hidden_vars.len()
            || after.hidden_modules.len() != before.hidden_modules.len()
        {
            return None;
        }

        let mut names = BoundNames::default();
        for overlay_id in &after.active_overlays {
            let overlay = after.get_overlay(*overlay_id);
            let (_, previous) = before.overlays.get(overlay_id.get())?;
            if overlay.visibility.hides_more_than(&previous.visibility) {
                return None;
            }
            names.decls.extend(
                overlay
                    .decls
                    .iter()
                    .filter(|(name, id)| previous.decls.get(name) != Some(id))
                    .map(|(name, id)| (name.clone(), *id)),
            );
            names.modules.extend(
                overlay
                    .modules
                    .iter()
                    .filter(|(name, id)| previous.modules.get(*name) != Some(id))
                    .map(|(name, id)| (name.clone(), *id)),
            );
            names.vars.extend(
                overlay
                    .vars
                    .iter()
                    .filter(|(name, id)| previous.vars.get(*name) != Some(id))
                    .map(|(name, id)| (name.clone(), *id)),
            );
            names.type_aliases.extend(
                overlay
                    .type_aliases
                    .iter()
                    .filter(|(name, id)| previous.type_aliases.get(*name) != Some(id))
                    .map(|(name, id)| (name.clone(), *id)),
            );
        }
        Some(names)
    }

    /// Bind each name in `names` that doesn't stand for its command, module, variable or type alias
    /// here, in the current scope frame, as the parse that recorded `names` did.
    ///
    /// The block cache calls this when it reuses an unscoped parse of a file, which declares
    /// nothing by itself: in another scope than the first parse's, or after a `hide`, the file's
    /// names would be missing otherwise.
    pub fn bind_names(&mut self, names: &BoundNames) {
        let decls = (names.decls.iter())
            .filter(|(name, id)| self.find_decl(name) != Some(*id))
            .cloned()
            .collect();
        let modules = (names.modules.iter())
            .filter(|(name, id)| self.find_module(name) != Some(*id))
            .cloned()
            .collect();
        let vars = (names.vars.iter())
            .filter(|(name, id)| self.find_variable(name) != Some(*id))
            .cloned()
            .collect();
        let type_aliases = (names.type_aliases.iter())
            .filter(|(name, id)| self.find_type_alias(name) != Some(*id))
            .cloned()
            .collect();
        self.use_decls(decls);
        self.use_modules(modules);
        self.use_variables(vars);
        self.use_type_aliases(type_aliases);
    }

    pub fn get_constant(&self, var_id: VarId) -> Result<&Value, ParseError> {
        let var = self.get_variable(var_id);

        if let Some(const_val) = &var.const_val {
            Ok(const_val)
        } else {
            Err(ParseError::InternalError(
                "constant does not have a constant value".into(),
                var.declaration_span,
            ))
        }
    }

    pub fn get_decl(&self, decl_id: DeclId) -> &dyn Command {
        let num_permanent_decls = self.permanent_state.num_decls();
        if decl_id.get() < num_permanent_decls {
            self.permanent_state.get_decl(decl_id)
        } else {
            self.delta
                .decls
                .get(decl_id.get() - num_permanent_decls)
                .expect("internal error: missing declaration")
                .as_ref()
        }
    }

    pub fn get_decl_mut(&mut self, decl_id: DeclId) -> &mut Box<dyn Command> {
        let num_permanent_decls = self.permanent_state.num_decls();
        if decl_id.get() < num_permanent_decls {
            panic!("internal error: can only mutate declarations in working set")
        } else {
            self.delta
                .decls
                .get_mut(decl_id.get() - num_permanent_decls)
                .expect("internal error: missing declaration")
        }
    }

    pub fn get_signature(&self, decl: &dyn Command) -> Signature {
        if let Some(block_id) = decl.block_id() {
            *self.get_block(block_id).signature.clone()
        } else {
            decl.signature()
        }
    }

    /// Shared version of [`StateWorkingSet::get_signature`] for the declaration `decl_id`.
    ///
    /// Permanent declarations are built once and then returned from a cache on the
    /// [`EngineState`]; declarations in the delta are rebuilt on every call, exactly like
    /// `get_signature`, because `def` replaces a predeclaration's signature in place while parsing.
    pub fn get_signature_shared(&self, decl_id: DeclId) -> Arc<Signature> {
        if decl_id.get() >= self.permanent_state.num_decls() {
            return Arc::new(self.get_signature(self.get_decl(decl_id)));
        }
        self.permanent_state.get_signature_shared(decl_id)
    }

    /// Shared version of `Command::signature()` for the declaration `decl_id`, i.e. the
    /// declaration's own signature rather than the one on its block.
    ///
    /// Cached for permanent declarations, rebuilt on every call for delta declarations. A
    /// declaration without a block has no other signature, so this shares the one
    /// [`StateWorkingSet::get_signature_shared`] returns instead of building and caching a copy.
    pub fn get_decl_signature_shared(&self, decl_id: DeclId) -> Arc<Signature> {
        if self.get_decl(decl_id).block_id().is_none() {
            return self.get_signature_shared(decl_id);
        }
        let build = || Arc::new(self.get_decl(decl_id).signature());
        if decl_id.get() >= self.permanent_state.num_decls() {
            return build();
        }
        let mut cache = SignatureCache::lock(&self.permanent_state.signature_cache.declared);
        Arc::clone(cache.entry(decl_id).or_insert_with(build))
    }

    /// The output type of a call to `decl_id` whose pipeline input is `input_type`, as the parser
    /// assigns it when it parses the call: what the effective signature of `decl_id` (see
    /// [`StateWorkingSet::get_signature_shared`]) gives for the input with `Nothing` added to it,
    /// so that commands which ignore their input still type-check.
    ///
    /// `signature` is that effective signature, which the caller already has. It is only used for
    /// delta declarations, whose output type is computed on every call. For permanent declarations
    /// the answer is remembered per input type (see [`EngineState`]'s signature cache), so it is
    /// computed from the cached effective signature of `decl_id` instead of from `signature`,
    /// because the cache is keyed by the declaration alone and must not depend on what a caller
    /// passes.
    pub fn call_output_type(
        &self,
        decl_id: DeclId,
        signature: &Signature,
        input_type: Option<&Type>,
    ) -> Option<Type> {
        let output_type = |signature: &Signature| {
            signature.get_output_type(
                input_type
                    .map(|ty| ty.clone().union(Type::Nothing))
                    .as_ref(),
            )
        };
        if decl_id.get() >= self.permanent_state.num_decls() {
            return output_type(signature);
        }
        SignatureCache::output_type(
            &self.permanent_state.signature_cache.call_outputs,
            decl_id,
            input_type,
            || output_type(&self.get_signature_shared(decl_id)),
        )
    }

    /// The output type the declaration's own signature (see
    /// [`StateWorkingSet::get_decl_signature_shared`]) gives for `input_type`, as pipeline type
    /// checking asks for it. Remembered like [`StateWorkingSet::call_output_type`].
    pub fn decl_output_type(&self, decl_id: DeclId, input_type: Option<&Type>) -> Option<Type> {
        let compute = || {
            self.get_decl_signature_shared(decl_id)
                .get_output_type(input_type)
        };
        if decl_id.get() >= self.permanent_state.num_decls() {
            return compute();
        }
        SignatureCache::output_type(
            &self.permanent_state.signature_cache.declared_outputs,
            decl_id,
            input_type,
            compute,
        )
    }

    /// Apply a function to all commands. The function accepts a command name and its DeclId
    pub fn traverse_commands(&self, mut f: impl FnMut(&[u8], DeclId)) {
        for scope_frame in self.delta.scope.iter().rev() {
            for overlay_id in scope_frame.active_overlays.iter().rev() {
                let overlay_frame = scope_frame.get_overlay(*overlay_id);

                for (name, decl_id) in &overlay_frame.decls {
                    if overlay_frame.visibility.is_decl_id_visible(decl_id) {
                        f(name, *decl_id);
                    }
                }
            }
        }

        self.permanent_state.traverse_commands(f);
    }

    /// All visible `KnownExternal` declarations in the active overlays whose family head is
    /// `head` (respecting `hide`, `overlay hide`, `use ... as`, and shadowing by a `def`, which
    /// [`Self::find_decl`] resolves), and those that the blocks being parsed have still to
    /// declare, which are no `KnownExternal`s yet.
    pub fn extern_family<'s>(&'s self, head: &[u8]) -> Vec<(&'s [u8], DeclId)> {
        let mut removed_overlays = Vec::new();
        let mut seen: HashSet<&[u8]> = HashSet::new();
        // An extern bound under two names (`git`, and `git-completions git`) is found once.
        let mut found: HashSet<DeclId> = HashSet::new();
        let mut out = Vec::new();

        let frames = (self.delta.scope.iter().rev()).chain([&*self.permanent_state.scope]);
        for scope_frame in frames {
            for overlay in scope_frame.active_overlays(&mut removed_overlays).rev() {
                for (name, _) in overlay.extern_families.get(head).into_iter().flatten() {
                    if seen.insert(name)
                        && let Some(decl_id) = self.find_decl(name)
                        && self.get_decl(decl_id).as_extern().is_some()
                        && found.insert(decl_id)
                    {
                        out.push((name.as_slice(), decl_id));
                    }
                }
            }
        }
        for (declared, _) in self.delta.scope.iter().flat_map(|frame| &frame.unread) {
            if let Declared::Extern(decl_id) = *declared
                && let name = self.get_decl(decl_id).name().as_bytes()
                && name.split(|b| *b == b' ').next() == Some(head)
                && self.find_decl(name) == Some(decl_id)
                && found.insert(decl_id)
            {
                out.push((name, decl_id));
            }
        }

        out.sort_unstable();
        out
    }

    pub fn find_commands_by_predicate(
        &self,
        mut predicate: impl FnMut(&[u8]) -> bool,
        ignore_deprecated: bool,
    ) -> Vec<(DeclId, Vec<u8>, Option<String>, CommandType)> {
        let mut output = vec![];

        self.traverse_commands(|name, decl_id| {
            if !predicate(name) {
                return;
            }
            let command = self.get_decl(decl_id);
            if ignore_deprecated && command.signature().category == Category::Removed {
                return;
            }
            output.push((
                decl_id,
                name.to_vec(),
                Some(command.description().to_string()),
                command.command_type(),
            ));
        });

        output
    }

    pub fn get_block(&self, block_id: BlockId) -> &Arc<Block> {
        let num_permanent_blocks = self.permanent_state.num_blocks();
        if block_id.get() < num_permanent_blocks {
            self.permanent_state.get_block(block_id)
        } else {
            self.delta
                .blocks
                .get(block_id.get() - num_permanent_blocks)
                .expect("internal error: missing block")
        }
    }

    pub fn get_module(&self, module_id: ModuleId) -> &Module {
        let num_permanent_modules = self.permanent_state.num_modules();
        if module_id.get() < num_permanent_modules {
            self.permanent_state.get_module(module_id)
        } else {
            self.delta
                .modules
                .get(module_id.get() - num_permanent_modules)
                .expect("internal error: missing module")
        }
    }

    pub fn get_block_mut(&mut self, block_id: BlockId) -> &mut Block {
        let num_permanent_blocks = self.permanent_state.num_blocks();
        if block_id.get() < num_permanent_blocks {
            panic!("Attempt to mutate a block that is in the permanent (immutable) state")
        } else {
            self.delta
                .blocks
                .get_mut(block_id.get() - num_permanent_blocks)
                .map(Arc::make_mut)
                .expect("internal error: missing block")
        }
    }

    /// Find the overlay corresponding to `name`.
    pub fn find_overlay(&self, name: &[u8]) -> Option<&OverlayFrame> {
        for scope_frame in self.delta.scope.iter().rev() {
            if let Some(overlay_id) = scope_frame.find_overlay(name) {
                return Some(scope_frame.get_overlay(overlay_id));
            }
        }

        self.permanent_state
            .find_overlay(name)
            .map(|id| self.permanent_state.get_overlay(id))
    }

    pub fn last_overlay_name(&self) -> &[u8] {
        let mut removed_overlays = vec![];

        for (frame_idx, scope_frame) in self.delta.scope.iter().enumerate().rev() {
            // In a block's frame the default overlay only holds the block's own names (see
            // `last_overlay_mut`), so the last overlay is further out.
            if let Some(last_name) = scope_frame
                .active_overlay_names(&mut removed_overlays)
                .into_iter()
                .rfind(|name| frame_idx == 0 || *name != DEFAULT_OVERLAY_NAME.as_bytes())
            {
                return last_name;
            }
        }

        self.permanent_state.last_overlay_name(&removed_overlays)
    }

    pub fn last_overlay(&self) -> &OverlayFrame {
        let mut removed_overlays = vec![];

        for scope_frame in self.delta.scope.iter().rev() {
            if let Some(last_overlay) = scope_frame
                .active_overlays(&mut removed_overlays)
                .next_back()
            {
                return last_overlay;
            }
        }

        self.permanent_state.last_overlay(&removed_overlays)
    }

    pub fn last_overlay_mut(&mut self) -> &mut OverlayFrame {
        if self.delta.last_overlay_mut().is_none() {
            // If there is no overlay, automatically activate the last one. A block's own names go
            // in the default overlay, which can't be hidden, so hiding an overlay keeps them.
            let default_overlay = (self.delta.scope.len() > 1)
                .then(|| self.find_overlay(DEFAULT_OVERLAY_NAME.as_bytes()))
                .flatten();
            let (name, overlay_frame) = match default_overlay {
                Some(frame) => (DEFAULT_OVERLAY_NAME.as_bytes().to_vec(), frame),
                None => (self.last_overlay_name().to_vec(), self.last_overlay()),
            };
            let origin = overlay_frame.origin;
            let prefixed = overlay_frame.prefixed;
            self.add_overlay(
                name,
                origin,
                ResolvedImportPattern::new(vec![], vec![], vec![], vec![], vec![]),
                prefixed,
            );
        }

        self.delta
            .last_overlay_mut()
            .expect("internal error: missing added overlay")
    }

    /// Every frame of the overlay `name`, from the permanent state outwards to the current scope.
    fn frames_of_overlay<'b>(&'b self, name: &'b [u8]) -> impl Iterator<Item = &'b OverlayFrame> {
        let permanent = self
            .permanent_state
            .find_overlay(name)
            .map(|overlay_id| self.permanent_state.get_overlay(overlay_id));

        let delta = self.delta.scope.iter().filter_map(move |scope_frame| {
            scope_frame
                .find_overlay(name)
                .map(|overlay_id| scope_frame.get_overlay(overlay_id))
        });

        permanent.into_iter().chain(delta)
    }

    /// Collect all decls that belong to an overlay
    pub fn decls_of_overlay(&self, name: &[u8]) -> HashMap<Vec<u8>, DeclId> {
        self.frames_of_overlay(name)
            .flat_map(|overlay_frame| &overlay_frame.decls)
            .map(|(decl_key, decl_id)| (decl_key.to_owned(), *decl_id))
            .collect()
    }

    /// Collect all type aliases that belong to an overlay
    pub fn type_aliases_of_overlay(&self, name: &[u8]) -> HashMap<Vec<u8>, TypeAliasId> {
        self.frames_of_overlay(name)
            .flat_map(|overlay_frame| &overlay_frame.type_aliases)
            .map(|(alias_name, type_alias_id)| (alias_name.to_owned(), *type_alias_id))
            .collect()
    }

    pub fn add_overlay(
        &mut self,
        name: Vec<u8>,
        origin: ModuleId,
        definitions: ResolvedImportPattern,
        prefixed: bool,
    ) {
        let last_scope_frame = self.delta.last_scope_frame_mut();

        last_scope_frame
            .removed_overlays
            .retain(|removed_name| removed_name != &name);

        let overlay_id = if let Some(overlay_id) = last_scope_frame.find_overlay(&name) {
            last_scope_frame.get_overlay_mut(overlay_id).origin = origin;

            overlay_id
        } else {
            last_scope_frame
                .overlays
                .push((name, OverlayFrame::from_origin(origin, prefixed)));
            OverlayId::new(last_scope_frame.overlays.len() - 1)
        };

        last_scope_frame
            .active_overlays
            .retain(|id| id != &overlay_id);
        last_scope_frame.active_overlays.push(overlay_id);

        self.use_decls(definitions.decls);
        self.use_modules(definitions.modules);
        self.use_type_aliases(definitions.type_aliases);

        let mut constants = vec![];

        for (name, const_vid) in definitions.constants {
            constants.push((name, const_vid));
        }

        for (name, const_val) in definitions.constant_values {
            let const_var_id =
                self.add_variable(name.clone(), Span::unknown(), const_val.get_type(), false);
            self.set_variable_const_val(const_var_id, const_val);
            constants.push((name, const_var_id));
        }
        self.use_variables(constants);
    }

    pub fn remove_overlay(&mut self, name: &[u8], keep_custom: bool) {
        let maybe_module_id = self.find_overlay(name).map(|frame| frame.origin);
        let last_scope_frame = self.delta.last_scope_frame_mut();

        if let Some(overlay_id) = last_scope_frame.find_overlay(name) {
            last_scope_frame
                .active_overlays
                .retain(|id| id != &overlay_id);
        }

        if let Some(module_id) = maybe_module_id {
            last_scope_frame.removed_overlays.push(name.to_owned());

            if keep_custom {
                let origin_module = self.get_module(module_id);

                let decls = self
                    .decls_of_overlay(name)
                    .into_iter()
                    .filter(|(n, _)| !origin_module.has_decl(n))
                    .collect();
                let type_aliases = self
                    .type_aliases_of_overlay(name)
                    .into_iter()
                    .filter(|(n, _)| !origin_module.type_aliases.contains_key(n))
                    .collect();

                self.use_decls(decls);
                self.use_type_aliases(type_aliases);
            }
        }
    }

    pub fn render(self) -> StateDelta {
        self.delta
    }

    pub fn build_desc(&self, spans: &[Span]) -> (String, String) {
        let comment_lines: Vec<&[u8]> = spans
            .iter()
            .map(|span| self.get_span_contents(*span))
            .collect();
        build_desc(&comment_lines)
    }

    pub fn find_block_by_span(&self, span: Span) -> Option<Arc<Block>> {
        for block in &self.delta.blocks {
            if Some(span) == block.span {
                return Some(block.clone());
            }
        }

        for block in self.permanent_state.blocks.iter() {
            if Some(span) == block.span {
                return Some(block.clone());
            }
        }

        None
    }

    /// Blocks covering `span`, newest first (delta before permanent).
    pub fn blocks_with_span_newest_first(&self, span: Span) -> Vec<Arc<Block>> {
        let mut blocks = Vec::new();
        for block in self.delta.blocks.iter().rev() {
            if block.span == Some(span) {
                blocks.push(block.clone());
            }
        }
        for block in self.permanent_state.blocks.iter().rev() {
            if block.span == Some(span) {
                blocks.push(block.clone());
            }
        }
        blocks
    }

    /// Identity lookup so a cache hit can keep the existing `BlockId`.
    pub fn find_block_id_of(&self, block: &Arc<Block>) -> Option<BlockId> {
        for (idx, existing) in self.delta.blocks.iter().enumerate() {
            if Arc::ptr_eq(existing, block) {
                return Some(BlockId::new(self.permanent_state.num_blocks() + idx));
            }
        }
        for (idx, existing) in self.permanent_state.blocks.iter().enumerate() {
            if Arc::ptr_eq(existing, block) {
                return Some(BlockId::new(idx));
            }
        }
        None
    }

    pub fn find_module_by_span(&self, span: Span) -> Option<ModuleId> {
        for (id, module) in self.delta.modules.iter().enumerate() {
            if Some(span) == module.span {
                return Some(ModuleId::new(self.permanent_state.num_modules() + id));
            }
        }

        for (module_id, module) in self.permanent_state.modules.iter().enumerate() {
            if Some(span) == module.span {
                return Some(ModuleId::new(module_id));
            }
        }

        None
    }

    /// Find the file which contains the given [`Span`]
    pub fn find_file_by_span(&self, span: Span) -> Option<&CachedFile> {
        self.files()
            // the span we're looking for is much more likely to be in a recently added file
            .rev()
            .find(|file| file.covered_span.contains_span(span))
    }

    pub fn find_virtual_path(&self, name: &str) -> Option<&VirtualPath> {
        // Platform appropriate virtual path (slashes or backslashes)
        let virtual_path_name = Path::new(name);

        for (virtual_name, virtual_path) in self.delta.virtual_paths.iter().rev() {
            if Path::new(virtual_name) == virtual_path_name {
                return Some(virtual_path);
            }
        }

        for (virtual_name, virtual_path) in self.permanent_state.virtual_paths.iter().rev() {
            if Path::new(virtual_name) == virtual_path_name {
                return Some(virtual_path);
            }
        }

        None
    }

    pub fn get_virtual_path(&self, virtual_path_id: VirtualPathId) -> &(String, VirtualPath) {
        let num_permanent_virtual_paths = self.permanent_state.num_virtual_paths();
        if virtual_path_id.get() < num_permanent_virtual_paths {
            self.permanent_state.get_virtual_path(virtual_path_id)
        } else {
            self.delta
                .virtual_paths
                .get(virtual_path_id.get() - num_permanent_virtual_paths)
                .expect("internal error: missing virtual path")
        }
    }

    pub fn add_span(&mut self, span: Span) -> SpanId {
        let num_permanent_spans = self.permanent_state.spans.len();
        self.delta.spans.push(span);
        SpanId::new(num_permanent_spans + self.delta.spans.len() - 1)
    }

    pub fn resolve_span<'s>(&'s self, span: Span) -> Option<ResolvedSpan<'s>> {
        let cached_file = self.find_file_by_span(span)?;
        let file = cached_file.name.as_ref().into();
        let span = span.offset(cached_file.covered_span.start);
        Some(ResolvedSpan { file, span })
    }
}

impl<'a> GetSpan for &'a StateWorkingSet<'a> {
    fn get_span(&self, span_id: SpanId) -> Span {
        let num_permanent_spans = self.permanent_state.num_spans();
        if span_id.get() < num_permanent_spans {
            self.permanent_state.get_span(span_id)
        } else {
            *self
                .delta
                .spans
                .get(span_id.get() - num_permanent_spans)
                .expect("internal error: missing span")
        }
    }
}

impl miette::SourceCode for &StateWorkingSet<'_> {
    fn read_span<'b>(
        &'b self,
        span: &miette::SourceSpan,
        context_lines_before: usize,
        context_lines_after: usize,
    ) -> Result<Box<dyn miette::SpanContents<'b> + 'b>, miette::MietteError> {
        let debugging = std::env::var("MIETTE_DEBUG").is_ok();
        if debugging {
            let finding_span = "Finding span in StateWorkingSet";
            dbg!(finding_span, span);
        }
        for cached_file in self.files() {
            let (filename, start, end) = (
                &cached_file.name,
                cached_file.covered_span.start,
                cached_file.covered_span.end,
            );
            if debugging {
                dbg!(&filename, start, end);
            }
            if span.offset() >= start && span.offset() + span.len() <= end {
                if debugging {
                    let found_file = "Found matching file";
                    dbg!(found_file);
                }
                let our_span = cached_file.covered_span;
                // We need to move to a local span because we're only reading
                // the specific file contents via self.get_span_contents.
                let local_span = (span.offset() - start, span.len()).into();
                if debugging {
                    dbg!(&local_span);
                }
                let span_contents = self.get_span_contents(our_span);
                if debugging {
                    dbg!(String::from_utf8_lossy(span_contents));
                }
                let span_contents = span_contents.read_span(
                    &local_span,
                    context_lines_before,
                    context_lines_after,
                )?;
                let content_span = span_contents.span();
                // Back to "global" indexing
                let retranslated = (content_span.offset() + start, content_span.len()).into();
                if debugging {
                    dbg!(&retranslated);
                }

                let data = span_contents.data();
                if &**filename == "<cli>" {
                    if debugging {
                        let success_cli = "Successfully read CLI span";
                        dbg!(success_cli, String::from_utf8_lossy(data));
                    }
                    return Ok(Box::new(miette::MietteSpanContents::new(
                        data,
                        retranslated,
                        span_contents.line(),
                        span_contents.column(),
                        span_contents.line_count(),
                    )));
                } else {
                    if debugging {
                        let success_file = "Successfully read file span";
                        dbg!(success_file);
                    }
                    return Ok(Box::new(miette::MietteSpanContents::new_named(
                        (**filename).to_owned(),
                        data,
                        retranslated,
                        span_contents.line(),
                        span_contents.column(),
                        span_contents.line_count(),
                    )));
                }
            }
        }
        Err(miette::MietteError::OutOfBounds)
    }
}

/// A file on the [`FileStack`].
#[derive(Debug)]
struct StackedFile {
    /// The path the file was reached by, used for error messages and to resolve the paths
    /// of the files it sources or imports.
    path: PathBuf,
    /// What the file is told apart from the other files on the stack by, or `None` for a file
    /// put there by [`FileStack::with_file`] that hasn't been compared with another one yet.
    identity: Option<FileIdentity>,
    /// Span in the importing file that pushed this entry (`Span::unknown()` for the root file).
    import_span: Span,
}

impl StackedFile {
    /// Returns whether this is the file `identity` identifies.
    fn is(&mut self, identity: &FileIdentity) -> bool {
        match (&self.identity, identity) {
            // A file that isn't identified yet is taken to be on disk, so it can't be virtual.
            (None, FileIdentity::Virtual(_)) => false,
            _ => {
                self.identity
                    .get_or_insert_with(|| FileIdentity::real(&self.path))
                    == identity
            }
        }
    }
}

/// What a file on the [`FileStack`] is told apart from the others by.
#[derive(Debug, PartialEq)]
enum FileIdentity {
    /// A file on disk, by the canonical path of the directory it was reached in, joined with its
    /// name.
    Real(PathBuf),
    /// A virtual file, such as a module of the standard library, by its path as given. These
    /// exist only in the engine state, under relative names like `std/log/mod.nu`.
    Virtual(PathBuf),
}

impl FileIdentity {
    /// Identifies a file on disk.
    ///
    /// Paths from the parser are absolute but not canonical: on unix, `..` components are a kind
    /// of link and so are kept as they are, which means one file can be reached under several
    /// spellings (`mod.nu` and `sub/../mod.nu` for instance). Canonicalizing the directory
    /// resolves those, and symlinks to a directory already on the stack, to a single path.
    ///
    /// The file name is kept as given, because a file's imports are resolved against the
    /// directory it was reached in: a symlinked file reached from another directory imports
    /// other files, and isn't a circular import. Two entries with the same identity are the same
    /// file nested inside itself, read from the same directory. Its imports could still resolve
    /// differently where `..` is collapsed textually (`path self`, and paths on Windows) after
    /// going through a symlinked directory, but stopping there is what makes every chain of
    /// `..` or symlinks end.
    ///
    /// The directory of a relative path, which the `--ide-*` flags pass as typed, is resolved
    /// against the current directory of the process, which they read the file from. Windows
    /// device paths are kept as given, as is a path whose directory can't be canonicalized,
    /// with its dots expanded textually.
    fn real(path: &Path) -> Self {
        let canonical = match (path.parent(), path.file_name()) {
            (Some(dir), Some(name)) if !nu_path::is_windows_device_path(path) => {
                nu_path::canonicalize_with(dir, ".")
                    .ok()
                    .map(|dir| dir.join(name))
            }
            _ => None,
        };

        Self::Real(canonical.unwrap_or_else(|| nu_path::expand_path(path, false)))
    }
}

/// Files being evaluated, arranged as a stack.
///
/// The current active file is on the top of the stack.
/// When a file source/import another file, the new file is pushed onto the stack.
/// Attempting to add files that are already in the stack (circular import) results in an error.
///
/// Files on disk are recognized however the path to their directory was spelled, through `..`
/// or symlinks (see `FileIdentity`). Virtual files are compared by their path as given.
#[derive(Debug, Default)]
pub struct FileStack(Vec<StackedFile>);

impl FileStack {
    /// Creates an empty stack.
    pub fn new() -> Self {
        Self(vec![])
    }

    /// Creates a stack with a single file on top.
    ///
    /// This is a convenience method that creates an empty stack, then pushes the file onto it.
    /// It skips the circular import check and always succeeds.
    ///
    /// The file is taken to be on disk, and identified only when a file on disk is pushed after
    /// it: every working set made while a script or config file runs starts its stack this way,
    /// and most never push a file.
    pub fn with_file(path: PathBuf) -> Self {
        Self(vec![StackedFile {
            path,
            identity: None,
            import_span: Span::unknown(),
        }])
    }

    /// Adds a file on disk to the stack.
    ///
    /// If the same file is already present in the stack, returns `ParseError::CircularImport`.
    pub fn push(&mut self, path: PathBuf, span: Span) -> Result<(), ParseError> {
        let identity = FileIdentity::real(&path);
        self.push_identified(path, identity, span)
    }

    /// Adds the file a parser path points to, which may be a virtual file.
    ///
    /// If the same file is already present in the stack, returns `ParseError::CircularImport`.
    pub fn push_parser_path(&mut self, path: &ParserPath, span: Span) -> Result<(), ParseError> {
        match path {
            ParserPath::RealPath(path) => self.push(path.clone(), span),
            ParserPath::VirtualFile(path, _) | ParserPath::VirtualDir(path, _) => {
                self.push_identified(path.clone(), FileIdentity::Virtual(path.clone()), span)
            }
        }
    }

    fn push_identified(
        &mut self,
        path: PathBuf,
        identity: FileIdentity,
        span: Span,
    ) -> Result<(), ParseError> {
        // Check for circular import.
        if let Some(i) = self.0.iter_mut().rposition(|f| f.is(&identity)) {
            let filenames: Vec<String> = self.0[i..]
                .iter()
                .map(|f| f.path.as_path())
                .chain(std::iter::once(path.as_path()))
                .map(|p| p.to_string_lossy().to_string())
                .collect();
            let msg = filenames.join("\nuses ");
            return Err(ParseError::CircularImport(msg, span));
        }

        self.0.push(StackedFile {
            path,
            identity: Some(identity),
            import_span: span,
        });
        Ok(())
    }

    /// Returns the span in the root file that initiated the active import chain, if any.
    fn root_import_span(&self) -> Option<Span> {
        self.0
            .iter()
            .map(|file| file.import_span)
            .find(|span| *span != Span::unknown())
    }

    /// Removes a file from the stack and returns its path, or None if the stack is empty.
    pub fn pop(&mut self) -> Option<PathBuf> {
        self.0.pop().map(|file| file.path)
    }

    /// Returns the active file (that is, the file on the top of the stack), or None if the stack is empty.
    pub fn top(&self) -> Option<&Path> {
        self.0.last().map(|file| file.path.as_path())
    }

    /// Returns the parent directory of the active file, or None if the stack is empty
    /// or the active file doesn't have a parent directory as part of its path.
    pub fn current_working_directory(&self) -> Option<&Path> {
        self.0.last().and_then(|file| file.path.parent())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A command whose output is the custom value type `matrix`.
    fn matrix_command() -> Box<dyn Command> {
        Signature::new("make-matrix")
            .input_output_type(Type::Nothing, Type::Custom("matrix".into()))
            .predeclare()
    }

    #[test]
    fn find_custom_type_sees_declarations_added_after_a_lookup() {
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);

        assert!(!working_set.find_custom_type(b"matrix"));
        working_set.add_decl(matrix_command());
        assert!(working_set.find_custom_type(b"matrix"));
        assert!(!working_set.find_custom_type(b"not-a-type"));
    }

    #[test]
    fn find_custom_type_sees_permanent_declarations() {
        let mut engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);
        working_set.add_decl(matrix_command());
        let delta = working_set.render();
        engine_state
            .merge_delta(delta)
            .expect("merging a declaration works");

        let mut working_set = StateWorkingSet::new(&engine_state);
        assert!(working_set.find_custom_type(b"matrix"));
    }

    #[test]
    fn find_custom_type_sees_nested_types_and_parameter_shapes() {
        let ty = |name: &str| Type::Custom(name.into());
        let shape = |name: &str| SyntaxShape::Custom(name.into());
        // Each custom value type is named after the one place its command uses it.
        let commands = [
            Signature::new("a")
                .input_output_type(Type::Nothing, Type::List(Box::new(ty("output-list")))),
            Signature::new("b")
                .input_output_type(Type::one_of([Type::Int, ty("input-oneof")]), Type::Nothing),
            Signature::new("c").input_output_type(
                Type::Nothing,
                Type::Table([("x", ty("table-column"))].into()),
            ),
            Signature::new("d").required("x", shape("required"), "x"),
            Signature::new("e").optional(
                "x",
                SyntaxShape::List(Box::new(shape("optional-list"))),
                "x",
            ),
            Signature::new("f").rest(
                "x",
                SyntaxShape::Record([("x", shape("rest-record"))].into()),
                "x",
            ),
            Signature::new("g").named(
                "x",
                SyntaxShape::OneOf(vec![SyntaxShape::String, shape("flag-oneof")]),
                "x",
                None,
            ),
            Signature::new("h").required(
                "x",
                SyntaxShape::Closure(Some(vec![shape("closure-parameter")])),
                "x",
            ),
        ];
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);
        for command in commands {
            working_set.add_decl(command.predeclare());
        }

        for name in [
            "output-list",
            "input-oneof",
            "table-column",
            "required",
            "optional-list",
            "rest-record",
            "flag-oneof",
            "closure-parameter",
        ] {
            assert!(working_set.find_custom_type(name.as_bytes()), "{name}");
        }
    }

    /// A `def`'s signature can name a custom value type that no lookup found (a parameter's shape
    /// can come from its default value), and `parse_def` replaces predeclared signatures in place,
    /// so the lookup only trusts built-in and plugin commands.
    #[test]
    fn find_custom_type_skips_user_defined_commands() {
        let engine_state = EngineState::new();
        for command_type in [
            CommandType::Custom,
            CommandType::External,
            CommandType::Alias,
        ] {
            let mut working_set = StateWorkingSet::new(&engine_state);
            working_set.add_decl(
                Signature::new("user-command")
                    .input_output_type(Type::Nothing, Type::Custom("matrix".into()))
                    .required("x", SyntaxShape::Custom("vector".into()), "x")
                    .predeclare_with_command_type(command_type),
            );

            assert!(!working_set.find_custom_type(b"matrix"), "{command_type}");
            assert!(!working_set.find_custom_type(b"vector"), "{command_type}");
        }
    }

    /// An extern bound under its own name, as the parser's `KnownExternal` is.
    #[derive(Clone)]
    struct Extern(Arc<crate::ExternDecl>);

    impl Command for Extern {
        fn name(&self) -> &str {
            &self.0.name
        }

        fn signature(&self) -> Signature {
            Signature::new(self.name())
        }

        fn description(&self) -> &str {
            "An extern."
        }

        fn run(
            &self,
            _: &EngineState,
            _: &mut crate::engine::Stack,
            _: &crate::engine::Call,
            _: crate::PipelineData,
        ) -> Result<crate::PipelineData, crate::ShellError> {
            unreachable!("only parsed")
        }

        fn as_extern(&self) -> Option<&Arc<crate::ExternDecl>> {
            Some(&self.0)
        }
    }

    /// An extern bound under its module's name, as `use find-completions.nu` without `*` binds
    /// `extern find`, is in the family of the program it declares as well, and is found once
    /// however many names it is bound under. A module's `main` declares no program of its own.
    #[test]
    fn an_extern_is_in_the_family_of_the_program_it_declares() {
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);
        let word = |item: &str| {
            crate::RoutePart::Word(crate::Spanned {
                item: item.into(),
                span: Span::unknown(),
            })
        };
        let declare = |bound: &str, program: &str| {
            let decl = crate::ExternDecl {
                name: bound.into(),
                route: vec![word(program)],
                ..Default::default()
            };
            Box::new(Extern(Arc::new(decl)))
        };
        let find = working_set.add_decl(declare("find-completions find", "find"));
        working_set.add_decl(declare("ps", "main"));

        let bound: &[u8] = b"find-completions find";
        assert_eq!(working_set.extern_family(b"find"), [(bound, find)]);
        assert_eq!(
            working_set.extern_family(b"find-completions"),
            [(bound, find)]
        );
        working_set.use_decls(vec![(b"find".to_vec(), find)]);
        assert_eq!(working_set.extern_family(b"find").len(), 1);
        assert_eq!(working_set.extern_family(b"main"), []);
        assert_eq!(working_set.extern_family(b"ps").len(), 1);
    }

    /// An extern that the block being parsed declares further on is in its family already, until
    /// what declares it turns out to declare none.
    #[test]
    fn an_extern_still_to_be_declared_is_in_its_family() {
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);
        working_set.add_predecl(Signature::new("git log").predeclare());
        let log = working_set.find_decl(b"git log").unwrap();
        let statement = Span::new(0, 1);
        working_set.expect(Declared::Extern(log), statement);

        let name: &[u8] = b"git log";
        assert_eq!(working_set.extern_family(b"git"), [(name, log)]);
        assert_eq!(working_set.extern_family(b"log"), []);
        working_set.finish_statement(statement);
        assert_eq!(working_set.extern_family(b"git"), []);
    }

    #[test]
    fn last_overlay_name_is_the_last_activated_overlay() {
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);
        let empty = || ResolvedImportPattern::new(vec![], vec![], vec![], vec![], vec![]);
        working_set.add_overlay(b"first-extra".to_vec(), ModuleId::new(0), empty(), false);
        working_set.add_overlay(b"second-extra".to_vec(), ModuleId::new(0), empty(), false);

        assert_eq!(working_set.last_overlay_name(), b"second-extra");
    }
}
