use crate::completions::{
    Candidates, Context, SemanticSuggestion, Source, to_reedline_span, usage::Used,
};
use nu_parser::parse_module_file_or_dir;
use nu_protocol::{
    DynamicCompletionCallRef, ModuleId, Span, SyntaxShape,
    ast::{Argument, Call, Expr, Expression, ListItem},
    engine::{ArgType, StateWorkingSet},
};

/// The argument of a call that is being completed.
pub(crate) struct ArgValueCompletion<'a> {
    pub call: &'a Call,
    pub arg_type: ArgType<'a>,
    /// Index into `call.arguments`, or `.len()` for a trailing slot with no argument.
    pub arg_idx: usize,
    /// The `SyntaxShape` this argument is declared with in the command's signature, if
    /// known. Used to pick a type-specific fallback (e.g. directories for `cd <tab>`) when
    /// the slot is still empty and so has no parsed expression to read the shape from.
    pub declared_shape: Option<SyntaxShape>,
    /// Cursor, in absolute working-set (span) coordinates.
    pub cursor: usize,
}

impl<'a> ArgValueCompletion<'a> {
    /// The positional words of the call before this argument, as one text, and where the first
    /// starts: `str` in `help str jo`. `None` when there are none.
    pub(crate) fn earlier_words(
        &self,
        working_set: &'a StateWorkingSet,
    ) -> Option<(&'a str, usize)> {
        let mut earlier =
            (self.call.arguments.iter().take(self.arg_idx)).filter_map(|argument| match argument {
                Argument::Positional(expr) | Argument::Unknown(expr) => Some(expr.span),
                _ => None,
            });
        let first = earlier.next()?;
        let last = earlier.next_back().unwrap_or(first);
        let text = working_set.get_span_contents(Span::new(first.start, last.end));
        Some((std::str::from_utf8(text).ok()?, first.start))
    }

    /// What a plugin offers for the argument, or `None` where the command has no completion
    /// of its own (or it failed) and the type's fallback applies.
    pub(crate) fn dynamic(&self, context: &Context) -> Option<Candidates> {
        let working_set = context.working_set;
        let declaration = working_set.get_decl(self.call.decl_id);
        let mut stack = context.stack.as_ref().clone();

        let dynamic_completion_call = DynamicCompletionCallRef {
            call: self.call,
            // No sentinel is appended to the buffer, so nothing to strip.
            strip: false,
            pos: self.cursor,
        };

        let completion_result = declaration.get_dynamic_completion(
            working_set.permanent_state,
            &mut stack,
            dynamic_completion_call,
            &self.arg_type,
            #[expect(deprecated, reason = "internal usage")]
            nu_protocol::engine::ExperimentalMarker,
        );

        match completion_result {
            Ok(Some(items)) => {
                let mut candidates = Candidates {
                    used: Some(Used::Argument),
                    ..Candidates::default()
                };
                for suggestion_item in items {
                    // The span is untrusted user/plugin input: clamp it to the buffer and
                    // floor it to a character boundary, or fall back to the argument's span.
                    let result_span = suggestion_item
                        .span
                        .filter(|span| span.start >= context.offset && span.end >= span.start)
                        .map(|span| {
                            let len = context.buffer.len();
                            let start = context
                                .buffer
                                .floor_char_boundary((span.start - context.offset).min(len));
                            let end = context
                                .buffer
                                .floor_char_boundary((span.end - context.offset).min(len));
                            nu_protocol::Span::new(
                                context.offset + start,
                                context.offset + end.max(start),
                            )
                        })
                        .unwrap_or(context.span);
                    candidates.push(SemanticSuggestion::from_dynamic_suggestion(
                        suggestion_item,
                        to_reedline_span(result_span, context.offset),
                        None,
                    ));
                }
                Some(candidates)
            }
            Ok(None) => None, // fallback to type based completion, file completion, etc.
            Err(error) => {
                log::error!(
                    "error on fetching dynamic suggestion on {} with {:?}: {error}",
                    declaration.name(),
                    self.arg_type
                );
                None
            }
        }
    }

    /// Whether the argument names columns of the rows piped in: a cell path, or a condition on a
    /// row.
    pub(crate) fn names_columns(&self) -> bool {
        fn names(shape: &SyntaxShape) -> bool {
            match shape {
                SyntaxShape::CellPath | SyntaxShape::RowCondition => true,
                SyntaxShape::OneOf(shapes) => shapes.iter().any(names),
                SyntaxShape::List(shape) | SyntaxShape::Keyword(_, shape) => names(shape),
                _ => false,
            }
        }
        self.declared_shape.as_ref().is_some_and(names)
    }

    /// The words the argument may begin with when its type is a keyword and what follows it, as
    /// `else` begins what follows the block of an `if`. None once the argument has its word or
    /// the argument before it still waits for what follows its own, and never a word that an
    /// earlier argument of the call has: `try {} catch {} ` is left `finally`.
    pub(crate) fn keywords(&self) -> Vec<String> {
        fn words<'s>(shape: &'s SyntaxShape, found: &mut Vec<&'s [u8]>) {
            match shape {
                SyntaxShape::Keyword(word, _) => found.push(word),
                SyntaxShape::OneOf(shapes) => shapes.iter().for_each(|shape| words(shape, found)),
                _ => {}
            }
        }
        let keyword = |argument: &'a Argument| match argument.expr() {
            Some(Expression {
                expr: Expr::Keyword(keyword),
                ..
            }) => Some(&**keyword),
            _ => None,
        };
        let earlier = || {
            self.call
                .arguments
                .iter()
                .take(self.arg_idx)
                .filter_map(keyword)
        };
        let has_its_word = (self.call.arguments.get(self.arg_idx).and_then(keyword))
            .is_some_and(|written| written.span.end < self.cursor);
        // The parser gives a keyword that nothing follows the keyword itself as its value.
        let follows_a_word = (earlier().next_back())
            .is_some_and(|last| last.expr.span == last.span && last.span.end < self.cursor);
        if has_its_word || follows_a_word {
            return Vec::new();
        }
        let mut found = Vec::new();
        if let Some(shape) = &self.declared_shape {
            words(shape, &mut found);
        }
        found.retain(|word| !earlier().any(|written| &*written.keyword == *word));
        (found.into_iter())
            .filter_map(|word| String::from_utf8(word.to_vec()).ok())
            .collect()
    }

    /// The parsed expression of the argument being completed, if any.
    fn arg_expr(&self) -> Option<&Expr> {
        self.call
            .arguments
            .get(self.arg_idx)
            .and_then(|argument| argument.expr())
            .map(|expression_wrapper| &expression_wrapper.expr)
    }

    /// The files or directories that the argument's type calls for, which follow what the
    /// command offers. A parsed path or glob decides at once. Otherwise the declared type does,
    /// even once the slot holds text (issue #18862): a path, directory or glob type, or a
    /// `oneof` holding one, wants paths. So does an untyped argument when `untyped_may_be_path`,
    /// since it may be one. Any other type, `string` included, never lists the directory.
    pub(crate) fn path_source(&self, untyped_may_be_path: bool) -> Option<Source<'static>> {
        match self.arg_expr() {
            Some(Expr::Directory(_, _)) => return Some(Source::Paths { directories: true }),
            Some(Expr::Filepath(_, _) | Expr::GlobPattern(_, _)) => {
                return Some(Source::Paths { directories: false });
            }
            _ => {}
        }
        match self.declared_shape.as_ref() {
            None | Some(SyntaxShape::Any) => {
                untyped_may_be_path.then_some(Source::Paths { directories: false })
            }
            Some(shape) => paths_for(shape),
        }
    }

    /// The exports of the module the call imports from, for the item the cursor is in.
    pub(crate) fn module_exports(&self, context: &Context<'a>) -> Source<'a> {
        let working_set = context.working_set;
        let Some((module_name, span)) = self.find_module_name_and_span() else {
            return Source::Nothing;
        };
        let Some((module, module_set)) = Self::resolve_module(working_set, module_name, span)
        else {
            return Source::Nothing;
        };

        let at = match self.arg_expr() {
            // `[a, b<tab>]`: complete against the bracketed import list.
            Some(Expr::FullCellPath(full_cell_path)) => match &full_cell_path.head.expr {
                Expr::List(items) => Some(self.list_item(items, context)),
                _ => return Source::Nothing,
            },
            // No expression at all or any other scalar shape (`Expr::String`, plus `Expr::Nothing`
            // for the `null` keyword): search exports by the raw prefix text.
            _ => None,
        };

        Source::Exports {
            module,
            module_set: module_set.map(Box::new),
            at,
        }
    }

    fn find_module_name_and_span(&self) -> Option<(&[u8], Span)> {
        // Only the first positional is the module path, not later import names.
        let first = self.call.arguments.iter().find_map(|a| {
            if let Argument::Positional(e) = a {
                Some(e)
            } else {
                None
            }
        })?;

        if let Expression {
            expr: Expr::String(name),
            span,
            ..
        } = first
        {
            Some((name.as_bytes(), *span))
        } else {
            None
        }
    }

    /// The module, and the working set that holds it when it is a file the line does not load.
    fn resolve_module<'set>(
        working_set: &'set StateWorkingSet,
        module_name: &[u8],
        span: Span,
    ) -> Option<(ModuleId, Option<StateWorkingSet<'set>>)> {
        if let Some(module_id) = working_set.find_module(module_name) {
            return Some((module_id, None));
        }

        let mut temp_working_set = StateWorkingSet::for_editing(working_set.permanent_state);
        let module_id = parse_module_file_or_dir(&mut temp_working_set, module_name, span, None)?;

        Some((module_id, Some(temp_working_set)))
    }

    /// The span and typed text of the item of `items` the cursor is in.
    fn list_item(&self, items: &[ListItem], context: &Context<'a>) -> (Span, &'a [u8]) {
        let item_span = items
            .iter()
            .map(|item| item.expr().span)
            .find(|item_span| item_span.touches(self.cursor))
            .unwrap_or(Span::point(self.cursor));

        // The member's typed text is the tail of `context.prefix`, from the member's start
        // onward; the cursor-sliced buffer already ends it.
        let relative_offset = item_span.start.saturating_sub(context.span.start);
        (
            Span::new(item_span.start, context.span.end.min(item_span.end)),
            context.prefix.get(relative_offset..).unwrap_or_default(),
        )
    }
}

/// The paths a value of `shape` may name: directories for a directory, any path for a file
/// path, a glob or an argument of an external program, and the widest of those a `oneof` allows.
fn paths_for(shape: &SyntaxShape) -> Option<Source<'static>> {
    match shape {
        SyntaxShape::Directory => Some(Source::Paths { directories: true }),
        // What a `def --wrapped` passes on to the program it wraps is anything a program takes.
        SyntaxShape::Filepath | SyntaxShape::GlobPattern | SyntaxShape::ExternalArgument => {
            Some(Source::Paths { directories: false })
        }
        SyntaxShape::OneOf(shapes) => shapes
            .iter()
            .filter_map(paths_for)
            .min_by_key(|source| matches!(source, Source::Paths { directories: true })),
        _ => None,
    }
}
