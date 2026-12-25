//! Helpers for the `scope` family of commands (`scope variables`, `scope commands`, …).
//!
//! # How “what’s in scope” is collected
//!
//! Permanent (global) bindings live on [`EngineState`] overlays. Nested parse scopes throw
//! away their name maps on `exit_scope`, so two additional mechanisms recover locals:
//!
//! 1. **Variables** — each [`Variable`](nu_protocol::engine::Variable) may store its `name`.
//!    [`ScopeData::collect_vars`] builds a name→id map from permanent overlays, then overwrites
//!    with stack-resident VarIds (outer→inner so the live binding wins). Non-const entries
//!    without a stack value are skipped (supports `unlet`). Permanent names without
//!    `Variable.name` still appear via overlays.
//!
//! 2. **Commands / aliases / externs / modules** — parse snapshots
//!    [`ScopeBindings`] onto [`Block`](nu_protocol::ast::Block).
//!    At runtime:
//!    - Whole blocks (closures, custom commands) push bindings on
//!      [`Stack::active_scope_bindings`] in `eval_ir_block`.
//!    - Keyword bodies inlined into parent IR record
//!      [`ScopeRegion`](nu_protocol::ir::ScopeRegion)s; `scope` includes regions that contain
//!      the current instruction index.
//!
//!    [`ScopeData::populate_decls`] / [`ScopeData::populate_modules`] merge permanent overlays,
//!    then active whole-block bindings, then matching IR regions.
//!
//!    [`ScopeData::find_decl`] / [`ScopeData::find_module`] (used by `view source`) read the
//!    same bindings without merging them: they walk the frames innermost first, skip frames from
//!    blocks that don't contain the lookup, and need no `populate_*` call.
//!
//! [`scope engine-stats`](crate) intentionally reports only engine-wide counts and ignores locals.

use nu_protocol::{
    CommandWideCompleter, DeclId, ModuleId, Signature, Span, Type, Value, VarId,
    ast::Expr,
    engine::{
        Command, CommandType, EngineState, ScopeBindings, Stack, Visibility, VisibilityStack,
    },
    record,
};
use std::{cmp::Ordering, collections::HashMap};

/// Collects name→id maps for the `scope` subcommands.
///
/// Call `populate_*` before the matching `collect_*` (except variables: collection is
/// self-contained; `populate_vars` is a no-op retained only for call-site uniformity).
pub struct ScopeData<'e, 's> {
    engine_state: &'e EngineState,
    stack: &'s Stack,
    decls_map: HashMap<Vec<u8>, DeclId>,
    modules_map: HashMap<Vec<u8>, ModuleId>,
    visibility: Visibility,
}

impl<'e, 's> ScopeData<'e, 's> {
    pub fn new(engine_state: &'e EngineState, stack: &'s Stack) -> Self {
        Self {
            engine_state,
            stack,
            decls_map: HashMap::new(),
            modules_map: HashMap::new(),
            visibility: Visibility::new(),
        }
    }

    /// No-op retained so all `scope` commands share the same populate-then-collect pattern.
    /// Variable listing is implemented entirely in [`Self::collect_vars`].
    pub fn populate_vars(&mut self) {}

    // decls include all commands, i.e., normal commands, aliases, and externals
    pub fn populate_decls(&mut self) {
        let bindings = self.collect_local_and_global_bindings();
        self.decls_map = bindings.decls;
        self.visibility = bindings.visibility;
    }

    pub fn populate_modules(&mut self) {
        let bindings = self.collect_local_and_global_bindings();
        self.modules_map = bindings.modules;
    }

    /// Find a command by name as seen from the running block, so that commands and aliases
    /// defined inside it (e.g. in a closure) are found too. `at` is where the lookup happens:
    /// names from a block that doesn't contain it are skipped, since code there can't call them.
    pub fn find_decl(&self, name: &[u8], at: Span) -> Option<DeclId> {
        let mut visibility = VisibilityStack::default();
        for frame in self.local_frames(at) {
            visibility.push(&frame.visibility);
            if let Some(decl_id) = frame.decls.get(name)
                && visibility.is_decl_id_visible(decl_id)
                && !self.alias_defined_after(*decl_id, frame, at)
            {
                return Some(*decl_id);
            }
        }
        for overlay_frame in self.engine_state.active_overlays(&[]).rev() {
            visibility.push(&overlay_frame.visibility);
            if let Some(decl_id) = overlay_frame.get_decl(name)
                && visibility.is_decl_id_visible(&decl_id)
            {
                return Some(decl_id);
            }
        }
        None
    }

    /// Whether `decl_id` is an alias written in `frame`'s block after `at`. Aliases aren't
    /// hoisted, so code before the `alias` line can't call it yet.
    fn alias_defined_after(&self, decl_id: DeclId, frame: &ScopeBindings, at: Span) -> bool {
        self.engine_state
            .get_decl(decl_id)
            .as_alias()
            .is_some_and(|alias| {
                let def = alias.wrapped_call.span;
                def.start > at.start && frame.span.is_some_and(|block| block.contains_span(def))
            })
    }

    /// Find a module by name as seen from the running block, including modules defined or
    /// imported inside it. `at` works as in [`Self::find_decl`].
    pub fn find_module(&self, name: &[u8], at: Span) -> Option<ModuleId> {
        self.local_frames(at)
            .find_map(|frame| frame.modules.get(name).copied())
            .or_else(|| self.engine_state.find_module(name, &[]))
    }

    /// The local bindings a lookup at `at` walks, innermost first: the IR regions covering the
    /// current instruction and the whole-block bindings. Frames from a block that doesn't
    /// contain `at` are skipped.
    fn local_frames(&self, at: Span) -> impl Iterator<Item = &'s ScopeBindings> {
        let stack = self.stack;
        let regions = stack.ir_instruction_index.into_iter().flat_map(move |pc| {
            stack
                .ir_scope_regions
                .iter()
                .filter(move |region| region.contains(pc))
                .map(|region| &*region.bindings)
        });
        let blocks = stack
            .active_scope_bindings
            .iter()
            .map(|bindings| &**bindings);
        let mut frames: Vec<_> = regions
            .chain(blocks)
            .filter(|frame| frame.span.is_some_and(|span| span.contains_span(at)))
            .collect();
        // Why: neither the order regions are recorded in nor stack order is lexical order (an
        // inner keyword body's region is pushed before the outer one, and a recursive command
        // stacks blocks out of order). The blocks around `at` always nest, so the smaller the
        // span, the closer the block.
        frames.sort_by_key(|frame| frame.span.map(|span| span.len()));
        frames.into_iter()
    }

    /// Permanent overlays, then whole-block active bindings, then IR regions covering the PC.
    fn collect_local_and_global_bindings(&self) -> ScopeBindings {
        let mut bindings = ScopeBindings::default();
        for overlay_frame in self.engine_state.active_overlays(&[]) {
            bindings.extend_from_overlay(overlay_frame);
        }
        for local in &self.stack.active_scope_bindings {
            bindings.extend_from_bindings(local);
        }
        if let Some(pc) = self.stack.ir_instruction_index {
            // Regions are recorded outer→inner by construction; later extends win on name clash.
            for region in &self.stack.ir_scope_regions {
                if region.contains(pc) {
                    bindings.extend_from_bindings(&region.bindings);
                }
            }
        }
        bindings
    }

    /// List variables currently nameable at this stack depth (local ∪ global).
    ///
    /// Permanent overlay names are the baseline (global scope). Stack VarIds with
    /// [`Variable::name`](nu_protocol::engine::Variable::name) overwrite so locals and shadowed `let` bindings report the live
    /// binding. Values are read through the stack parent chain (capture stacks keep the caller
    /// as parent) so outer/`let` globals remain visible inside `do`/closures. Entries removed
    /// with `unlet` are omitted.
    pub fn collect_vars(&self, span: Span) -> Vec<Value> {
        let mut name_to_id: HashMap<Vec<u8>, VarId> = HashMap::new();

        for overlay_frame in self.engine_state.active_overlays(&[]) {
            for (name, var_id) in &overlay_frame.vars {
                name_to_id.insert(name.clone(), *var_id);
            }
        }

        // Outer → inner so innermost same-name binding wins.
        for var_id in stack_var_ids(self.stack) {
            if let Some(name) = &self.engine_state.get_var(var_id).name {
                name_to_id.insert(name.clone(), var_id);
            }
        }

        let mut vars = vec![];

        for (var_name, var_id) in &name_to_id {
            if is_unlet(self.stack, *var_id) {
                continue;
            }

            let var = self.engine_state.get_var(*var_id);
            let var_type = Value::string(var.ty.to_string(), span);
            let is_const = Value::bool(var.const_val.is_some(), span);

            let var_value_result = self.stack.get_var(*var_id, span);

            // Prefer stack (including parent chain) value, then const, else nothing so global
            // names still appear when not captured into the current closure frame.
            if var_value_result.is_err() && var.const_val.is_none() {
                // Name is in permanent overlays (global) or only on stack with no value yet.
                // Keep listing overlay globals; skip pure stack placeholders without a value.
                let in_permanent_overlay = self
                    .engine_state
                    .active_overlays(&[])
                    .any(|overlay| overlay.vars.values().any(|id| *id == *var_id));
                if !in_permanent_overlay {
                    continue;
                }
            }

            let var_value = var_value_result
                .ok()
                .or(var.const_val.clone())
                .unwrap_or(Value::nothing(span));

            let var_id_val = Value::int(var_id.get() as i64, span);
            let memory_size = Value::int(var_value.memory_size() as i64, span);

            vars.push(Value::record(
                record! {
                    "name" => Value::string(String::from_utf8_lossy(var_name).to_string(), span),
                    "type" => var_type,
                    "value" => var_value,
                    "is_const" => is_const,
                    "var_id" => var_id_val,
                    "mem_size" => memory_size,
                },
                span,
            ));
        }

        sort_rows(&mut vars);
        vars
    }

    pub fn collect_commands(&self, span: Span) -> Vec<Value> {
        let mut commands = vec![];

        for (command_name, decl_id) in &self.decls_map {
            if self.visibility.is_decl_id_visible(decl_id)
                && !self.engine_state.get_decl(*decl_id).is_alias()
            {
                let command_name = String::from_utf8_lossy(command_name);
                let decl = self.engine_state.get_decl(*decl_id);
                let signature = decl.signature();

                let examples = decl
                    .examples()
                    .into_iter()
                    .map(|x| {
                        Value::record(
                            record! {
                                "description" => Value::string(x.description, span),
                                "example" => Value::string(x.example, span),
                                "result" => x.result.unwrap_or(Value::nothing(span)).with_span(span),
                            },
                            span,
                        )
                    })
                    .collect();

                let attributes = decl
                    .attributes()
                    .into_iter()
                    .map(|(name, value)| {
                        Value::record(
                            record! {
                                "name" => Value::string(name, span),
                                "value" => value,
                            },
                            span,
                        )
                    })
                    .collect();

                let deprecations = decl
                    .deprecation_info()
                    .into_iter()
                    .map(|entry| entry.into_value(&command_name, span))
                    .collect();

                let record = record! {
                    "name" => Value::string(command_name, span),
                    "category" => Value::string(signature.category.to_string(), span),
                    "signatures" => self.collect_signatures(&signature, span),
                    "description" => Value::string(decl.description(), span),
                    "examples" => Value::list(examples, span),
                    "attributes" => Value::list(attributes, span),
                    "type" => Value::string(decl.command_type().to_string(), span),
                    "is_sub" => Value::bool(decl.is_sub(), span),
                    "is_const" => Value::bool(decl.is_const(), span),
                    "creates_scope" => Value::bool(signature.creates_scope, span),
                    "extra_description" => Value::string(decl.extra_description(), span),
                    "search_terms" => Value::string(decl.search_terms().join(", "), span),
                    "complete" => match signature.complete {
                        Some(CommandWideCompleter::Command(decl_id)) => Value::int(decl_id.get() as i64, span),
                        Some(CommandWideCompleter::External) => Value::string("external", span),
                        None => Value::nothing(span),
                    },
                    "deprecation_info" => Value::list(deprecations, span),
                    "decl_id" => Value::int(decl_id.get() as i64, span),
                };

                commands.push(Value::record(record, span))
            }
        }

        sort_rows(&mut commands);

        commands
    }

    fn collect_signatures(&self, signature: &Signature, span: Span) -> Value {
        let mut sigs = signature
            .input_output_types
            .iter()
            .map(|(input_type, output_type)| {
                (
                    input_type.to_shape().to_string(),
                    Value::list(
                        self.collect_signature_entries(input_type, output_type, signature, span),
                        span,
                    ),
                )
            })
            .collect::<Vec<(String, Value)>>();

        // Until we allow custom commands to have input and output types, let's just
        // make them Type::Any Type::Any so they can show up in our `scope commands`
        // a little bit better. If sigs is empty, we're pretty sure that we're dealing
        // with a custom command.
        if sigs.is_empty() {
            let any_type = &Type::Any;
            sigs.push((
                any_type.to_shape().to_string(),
                Value::list(
                    self.collect_signature_entries(any_type, any_type, signature, span),
                    span,
                ),
            ));
        }
        sigs.sort_unstable_by(|(k1, _), (k2, _)| k1.cmp(k2));
        // For most commands, input types are not repeated in
        // `input_output_types`, i.e. each input type has only one associated
        // output type. Furthermore, we want this to always be true. However,
        // there are currently some exceptions, such as `hash sha256` which
        // takes in string but may output string or binary depending on the
        // presence of the --binary flag. In such cases, the "special case"
        // signature usually comes later in the input_output_types, so this will
        // remove them from the record.
        sigs.dedup_by(|(k1, _), (k2, _)| k1 == k2);
        Value::record(sigs.into_iter().collect(), span)
    }

    fn collect_signature_entries(
        &self,
        input_type: &Type,
        output_type: &Type,
        signature: &Signature,
        span: Span,
    ) -> Vec<Value> {
        let mut sig_records = vec![];

        // input
        sig_records.push(Value::record(
            record! {
                "parameter_name" => Value::nothing(span),
                "parameter_type" => Value::string("input", span),
                "syntax_shape" => Value::string(input_type.to_shape().to_string(), span),
                "is_optional" => Value::bool(false, span),
                "short_flag" => Value::nothing(span),
                "description" => Value::nothing(span),
                "completion" => Value::nothing(span),
                "parameter_default" => Value::nothing(span),
            },
            span,
        ));

        // required_positional
        for req in &signature.required_positional {
            let completion = req
                .completion
                .as_ref()
                .map(|compl| compl.to_value(self.engine_state, span))
                .unwrap_or(Value::nothing(span));

            sig_records.push(Value::record(
                record! {
                    "parameter_name" => Value::string(&req.name, span),
                    "parameter_type" => Value::string("positional", span),
                    "syntax_shape" => Value::string(req.shape.to_string(), span),
                    "is_optional" => Value::bool(false, span),
                    "short_flag" => Value::nothing(span),
                    "description" => Value::string(&req.desc, span),
                    "completion" => completion,
                    "parameter_default" => Value::nothing(span),
                },
                span,
            ));
        }

        // optional_positional
        for opt in &signature.optional_positional {
            let completion = opt
                .completion
                .as_ref()
                .map(|compl| compl.to_value(self.engine_state, span))
                .unwrap_or(Value::nothing(span));

            let default = if let Some(val) = &opt.default_value {
                val.clone()
            } else {
                Value::nothing(span)
            };

            sig_records.push(Value::record(
                record! {
                    "parameter_name" => Value::string(&opt.name, span),
                    "parameter_type" => Value::string("positional", span),
                    "syntax_shape" => Value::string(opt.shape.to_string(), span),
                    "is_optional" => Value::bool(true, span),
                    "short_flag" => Value::nothing(span),
                    "description" => Value::string(&opt.desc, span),
                    "completion" => completion,
                    "parameter_default" => default,
                },
                span,
            ));
        }

        // rest_positional
        if let Some(rest) = &signature.rest_positional {
            let name = if rest.name == "rest" { "" } else { &rest.name };
            let completion = rest
                .completion
                .as_ref()
                .map(|compl| compl.to_value(self.engine_state, span))
                .unwrap_or(Value::nothing(span));

            sig_records.push(Value::record(
                record! {
                    "parameter_name" => Value::string(name, span),
                    "parameter_type" => Value::string("rest", span),
                    "syntax_shape" => Value::string(rest.shape.to_string(), span),
                    "is_optional" => Value::bool(true, span),
                    "short_flag" => Value::nothing(span),
                    "description" => Value::string(&rest.desc, span),
                    "completion" => completion,
                    // rest_positional does have default, but parser prohibits specifying it?!
                    "parameter_default" => Value::nothing(span),
                },
                span,
            ));
        }

        // named flags
        for named in &signature.named {
            let flag_type;

            // Skip the help flag
            if named.long == "help" {
                continue;
            }

            let completion = named
                .completion
                .as_ref()
                .map(|compl| compl.to_value(self.engine_state, span))
                .unwrap_or(Value::nothing(span));

            let shape = if let Some(arg) = &named.arg {
                flag_type = Value::string("named", span);
                Value::string(arg.to_string(), span)
            } else {
                flag_type = Value::string("switch", span);
                Value::nothing(span)
            };

            let short_flag = if let Some(c) = named.short {
                Value::string(c, span)
            } else {
                Value::nothing(span)
            };

            let default = if let Some(val) = &named.default_value {
                val.clone()
            } else {
                Value::nothing(span)
            };

            sig_records.push(Value::record(
                record! {
                    "parameter_name" => Value::string(&named.long, span),
                    "parameter_type" => flag_type,
                    "syntax_shape" => shape,
                    "is_optional" => Value::bool(!named.required, span),
                    "short_flag" => short_flag,
                    "description" => Value::string(&named.desc, span),
                    "completion" => completion,
                    "parameter_default" => default,
                },
                span,
            ));
        }

        // output
        sig_records.push(Value::record(
            record! {
                "parameter_name" => Value::nothing(span),
                "parameter_type" => Value::string("output", span),
                "syntax_shape" => Value::string(output_type.to_shape().to_string(), span),
                "is_optional" => Value::bool(false, span),
                "short_flag" => Value::nothing(span),
                "description" => Value::nothing(span),
                "completion" => Value::nothing(span),
                "parameter_default" => Value::nothing(span),
            },
            span,
        ));

        sig_records
    }

    pub fn collect_externs(&self, span: Span) -> Vec<Value> {
        let mut externals = vec![];

        for (command_name, decl_id) in &self.decls_map {
            let decl = self.engine_state.get_decl(*decl_id);

            if decl.is_known_external() {
                let record = record! {
                    "name" => Value::string(String::from_utf8_lossy(command_name), span),
                    "description" => Value::string(decl.description(), span),
                    "decl_id" => Value::int(decl_id.get() as i64, span),
                };

                externals.push(Value::record(record, span))
            }
        }

        sort_rows(&mut externals);
        externals
    }

    pub fn collect_aliases(&self, span: Span) -> Vec<Value> {
        let mut aliases = vec![];

        for (decl_name, decl_id) in &self.decls_map {
            if self.visibility.is_decl_id_visible(decl_id) {
                let decl = self.engine_state.get_decl(*decl_id);
                if let Some(alias) = decl.as_alias() {
                    let aliased_decl_id = if let Expr::Call(wrapped_call) = &alias.wrapped_call.expr
                    {
                        Value::int(wrapped_call.decl_id.get() as i64, span)
                    } else {
                        Value::nothing(span)
                    };

                    let expansion = String::from_utf8_lossy(
                        self.engine_state.get_span_contents(alias.wrapped_call.span),
                    );

                    aliases.push(Value::record(
                        record! {
                            "name" => Value::string(String::from_utf8_lossy(decl_name), span),
                            "expansion" => Value::string(expansion, span),
                            "description" => Value::string(alias.description(), span),
                            "decl_id" => Value::int(decl_id.get() as i64, span),
                            "aliased_decl_id" => aliased_decl_id,
                        },
                        span,
                    ));
                }
            }
        }

        sort_rows(&mut aliases);
        aliases
    }

    fn collect_module(&self, module_name: &[u8], module_id: &ModuleId, span: Span) -> Value {
        let module = self.engine_state.get_module(*module_id);

        let all_decls = module.decls();

        let mut export_commands: Vec<Value> = all_decls
            .iter()
            .filter_map(|(name_bytes, decl_id)| {
                let decl = self.engine_state.get_decl(*decl_id);

                if !decl.is_alias() && !decl.is_known_external() {
                    Some(Value::record(
                        record! {
                            "name" => Value::string(String::from_utf8_lossy(name_bytes), span),
                            "decl_id" => Value::int(decl_id.get() as i64, span),
                        },
                        span,
                    ))
                } else {
                    None
                }
            })
            .collect();

        let mut export_aliases: Vec<Value> = all_decls
            .iter()
            .filter_map(|(name_bytes, decl_id)| {
                let decl = self.engine_state.get_decl(*decl_id);

                if decl.is_alias() {
                    Some(Value::record(
                        record! {
                            "name" => Value::string(String::from_utf8_lossy(name_bytes), span),
                            "decl_id" => Value::int(decl_id.get() as i64, span),
                        },
                        span,
                    ))
                } else {
                    None
                }
            })
            .collect();

        let mut export_externs: Vec<Value> = all_decls
            .iter()
            .filter_map(|(name_bytes, decl_id)| {
                let decl = self.engine_state.get_decl(*decl_id);

                if decl.is_known_external() {
                    Some(Value::record(
                        record! {
                            "name" => Value::string(String::from_utf8_lossy(name_bytes), span),
                            "decl_id" => Value::int(decl_id.get() as i64, span),
                        },
                        span,
                    ))
                } else {
                    None
                }
            })
            .collect();

        let mut export_submodules: Vec<Value> = module
            .submodules()
            .iter()
            .map(|(name_bytes, submodule_id)| self.collect_module(name_bytes, submodule_id, span))
            .collect();

        let mut export_consts: Vec<Value> = module
            .consts()
            .iter()
            .map(|(name_bytes, var_id)| {
                Value::record(
                    record! {
                        "name" => Value::string(String::from_utf8_lossy(name_bytes), span),
                        "type" => Value::string(self.engine_state.get_var(*var_id).ty.to_string(), span),
                        "var_id" => Value::int(var_id.get() as i64, span),
                    },
                    span,
                )
            })
            .collect();

        let mut export_type_aliases: Vec<Value> = module
            .type_aliases
            .iter()
            .map(|(name_bytes, type_alias_id)| {
                Value::record(
                    record! {
                        "name" => Value::string(String::from_utf8_lossy(name_bytes), span),
                        "type" => Value::string(self.engine_state.get_type_alias(*type_alias_id).shape.to_string(), span),
                        "type_alias_id" => Value::int(type_alias_id.get() as i64, span),
                    },
                    span,
                )
            })
            .collect();

        sort_rows(&mut export_commands);
        sort_rows(&mut export_aliases);
        sort_rows(&mut export_externs);
        sort_rows(&mut export_submodules);
        sort_rows(&mut export_consts);
        sort_rows(&mut export_type_aliases);

        let (module_desc, module_extra_desc) = self
            .engine_state
            .build_module_desc(*module_id)
            .unwrap_or_default();

        Value::record(
            record! {
                "name" => Value::string(String::from_utf8_lossy(module_name), span),
                "commands" => Value::list(export_commands, span),
                "aliases" => Value::list(export_aliases, span),
                "externs" => Value::list(export_externs, span),
                "submodules" => Value::list(export_submodules, span),
                "constants" => Value::list(export_consts, span),
                "type_aliases" => Value::list(export_type_aliases, span),
                "has_env_block" => Value::bool(!module.env_blocks.is_empty(), span),
                "description" => Value::string(module_desc, span),
                "extra_description" => Value::string(module_extra_desc, span),
                "module_id" => Value::int(module_id.get() as i64, span),
                "file" => Value::string(module.file.clone().map_or("unknown".to_string(), |(p, _)| p.path().to_string_lossy().to_string()), span),
            },
            span,
        )
    }

    pub fn collect_modules(&self, span: Span) -> Vec<Value> {
        let mut modules = vec![];

        for (module_name, module_id) in &self.modules_map {
            modules.push(self.collect_module(module_name, module_id, span));
        }

        modules.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
        modules
    }

    pub fn collect_engine_state(&self, span: Span) -> Value {
        let num_env_vars = self
            .engine_state
            .env_vars
            .values()
            .map(|overlay| overlay.len() as i64)
            .sum();

        let config = self.stack.get_config(self.engine_state);
        let last_result = Value::record(
            record! {
                "name" => Value::string(
                    format!("${}", nu_protocol::LAST_RESULT_VAR_NAME),
                    span,
                ),
                "size_limit" => Value::filesize(config.max_last_result_size, span),
                "memory_size" => Value::filesize(
                    nu_protocol::Filesize::new(self.stack.last_result_memory_size() as i64),
                    span,
                ),
                "truncated" => Value::bool(self.stack.last_result_was_truncated(), span),
                "has_metadata" => Value::bool(
                    self.stack.last_result_metadata().is_some(),
                    span,
                ),
            },
            span,
        );

        Value::record(
            record! {
                "source_bytes" => Value::int(self.engine_state.next_span_start() as i64, span),
                "num_vars" => Value::int(self.engine_state.num_vars() as i64, span),
                "num_decls" => Value::int(self.engine_state.num_decls() as i64, span),
                "num_blocks" => Value::int(self.engine_state.num_blocks() as i64, span),
                "num_modules" => Value::int(self.engine_state.num_modules() as i64, span),
                "num_env_vars" => Value::int(num_env_vars, span),
                "last_result" => last_result,
            },
            span,
        )
    }
}

/// Collect VarIds present on the stack (parents first, then current frame).
///
/// Mirrors [`Stack`] lookup: walk parents first (skipping `parent_deletions`), then append
/// current-frame vars. Same-name shadowing is resolved later when building the name→id map
/// in [`ScopeData::collect_vars`].
fn stack_var_ids(stack: &Stack) -> Vec<VarId> {
    let mut ids = Vec::new();
    collect_stack_var_ids(stack, &mut ids);
    ids
}

fn collect_stack_var_ids(stack: &Stack, ids: &mut Vec<VarId>) {
    if let Some(parent) = &stack.parent_stack {
        collect_stack_var_ids(parent, ids);
        ids.retain(|id| !stack.parent_deletions.contains(id));
    }
    // `remove_var` already drops entries from `vars`; no need to consult `deletions`.
    for (var_id, _) in &stack.vars {
        ids.push(*var_id);
    }
}

/// True if `unlet` removed this variable on this stack or any parent.
fn is_unlet(stack: &Stack, var_id: VarId) -> bool {
    let mut current = Some(stack);
    while let Some(s) = current {
        if s.deletions.contains(&var_id) || s.parent_deletions.contains(&var_id) {
            return true;
        }
        current = s.parent_stack.as_deref();
    }
    false
}

fn sort_rows(decls: &mut [Value]) {
    decls.sort_by(|a, b| match (a, b) {
        (Value::Record { val: rec_a, .. }, Value::Record { val: rec_b, .. }) => {
            // Comparing the first value from the record
            // It is expected that the first value is the name of the entry (command, module, alias, etc.)
            match (rec_a.values().next(), rec_b.values().next()) {
                (Some(val_a), Some(val_b)) => match (val_a, val_b) {
                    (Value::String { val: str_a, .. }, Value::String { val: str_b, .. }) => {
                        str_a.cmp(str_b)
                    }
                    _ => Ordering::Equal,
                },
                _ => Ordering::Equal,
            }
        }
        _ => Ordering::Equal,
    });
}

/// Find the first declaration with `CommandType::Builtin` whose name matches `name`,
/// scanning from the most-recently registered declaration backwards.
///
/// This mirrors the static `%name` parser behavior: `%` always resolves to a built-in,
/// even when a custom declaration shadows the same name in the current scope.
pub fn find_builtin_decl(engine_state: &EngineState, name: &str) -> Option<DeclId> {
    for idx in (0..engine_state.num_decls()).rev() {
        let decl_id = DeclId::new(idx);
        let decl = engine_state.get_decl(decl_id);
        if decl.command_type() == CommandType::Builtin && decl.name() == name {
            return Some(decl_id);
        }
    }
    None
}
