//! Shared in-memory [`Catalog`] fixture and compact `nu-protocol` AST builders for unit tests.

use crate::{Asked, Atom, Catalog, Declarations, Provided, TypeDef, World};
use nu_protocol::{
    AttachedCompletion, Branch, BuiltinTable, Completion, DeclId, Element, ElementKind, ExternDecl,
    FlagSpec, FlagValue, Group, Hole, Repeat, RoutePart, Sequence, Signature, Span, Spanned,
    SpellingPart, SyntaxShape, TableRef, TableSource, TypeAliasId,
};
use nu_utils::NuCow;
use std::{collections::HashMap, sync::Arc};

/// The names a system table lists, each with its description.
type Names = Vec<(String, Option<String>)>;

#[derive(Default)]
pub(crate) struct TestCatalog {
    pub(crate) decls: HashMap<String, Vec<Arc<ExternDecl>>>,
    pub(crate) types: HashMap<TypeAliasId, (String, SyntaxShape, Option<String>)>,
    pub(crate) system_tables: Vec<(BuiltinTable, Names)>,
    pub(crate) providers: HashMap<DeclId, (Arc<Signature>, Option<Provided>)>,
}

impl TestCatalog {
    pub(crate) fn add_type(&mut self, id: usize, name: &str, shape: SyntaxShape) -> TypeAliasId {
        self.add_type_doc(id, name, shape, None)
    }

    pub(crate) fn add_type_doc(
        &mut self,
        id: usize,
        name: &str,
        shape: SyntaxShape,
        doc: Option<&str>,
    ) -> TypeAliasId {
        let tid = TypeAliasId::new(id);
        self.types
            .insert(tid, (name.to_owned(), shape, doc.map(str::to_owned)));
        tid
    }

    pub(crate) fn push_decl(&mut self, head: &str, decl: ExternDecl) {
        self.decls
            .entry(head.to_owned())
            .or_default()
            .push(Arc::new(decl));
    }

    pub(crate) fn set_system(&mut self, table: BuiltinTable, items: &[&str]) {
        self.system_tables.retain(|(t, _)| *t != table);
        self.system_tables.push((
            table,
            items.iter().map(|s| ((*s).to_owned(), None)).collect(),
        ));
    }
}

impl Declarations for TestCatalog {
    fn family(&self, head: &str) -> Vec<Arc<ExternDecl>> {
        self.decls.get(head).cloned().unwrap_or_default()
    }
    fn resolve_type(&self, id: TypeAliasId) -> Option<TypeDef<'_>> {
        let (name, shape, doc) = self.types.get(&id)?;
        Some(TypeDef {
            name,
            description: doc.as_deref().unwrap_or(""),
            shape,
        })
    }
}

impl Catalog for TestCatalog {
    fn system(&self, table: BuiltinTable, _: &World) -> Option<Names> {
        self.system_tables
            .iter()
            .find(|(t, _)| *t == table)
            .map(|(_, v)| v.clone())
    }
    fn provider_signature(&self, decl_id: DeclId) -> Option<Arc<Signature>> {
        self.providers.get(&decl_id).map(|(sig, _)| Arc::clone(sig))
    }
    fn provide_table(
        &self,
        decl_id: DeclId,
        _: &[(String, Vec<String>)],
        _: &Asked<'_>,
    ) -> Option<Provided> {
        self.providers
            .get(&decl_id)
            .and_then(|(_, provided)| provided.clone())
    }
}

pub(crate) fn sp<T>(item: T) -> Spanned<T> {
    Spanned {
        item,
        span: Span::unknown(),
    }
}
pub(crate) fn el(kind: ElementKind) -> Element {
    Element {
        kind,
        span: Span::unknown(),
        description: String::new(),
    }
}
pub(crate) fn lit_el(s: &str) -> Element {
    el(ElementKind::Literal(s.to_owned()))
}
pub(crate) fn str_hole(name: &str) -> Element {
    hole_el(Some(name), SyntaxShape::String)
}
pub(crate) fn tref_el(id: TypeAliasId) -> Element {
    hole_el(None, SyntaxShape::TypeRef(id))
}
pub(crate) fn spread_el(id: TypeAliasId) -> Element {
    el(ElementKind::Spread(sp(id)))
}
pub(crate) fn switch_el(long: &str, short: Option<char>) -> Element {
    flag_el(long, short, false, FlagValue::Switch)
}
pub(crate) fn opt_el(long: &str, short: Option<char>, shape: SyntaxShape) -> Element {
    flag_el(long, short, false, FlagValue::Value(sp(shape)))
}
pub(crate) fn seq_shape(elements: Vec<Element>) -> SyntaxShape {
    alt_shape(vec![elements])
}
/// `shape`, a sequence, as a list of parameters, `( … )`, which reads whole words.
pub(crate) fn params(mut shape: SyntaxShape) -> SyntaxShape {
    if let SyntaxShape::Sequence(sequence) = &mut shape {
        sequence.words = true;
    }
    shape
}
pub(crate) fn opt_grp(elements: Vec<Element>) -> Element {
    grp_el(Repeat::Optional, vec![elements])
}
pub(crate) fn star_grp(branches: Vec<Vec<Element>>) -> Element {
    grp_el(Repeat::ZeroOrMore, branches)
}
pub(crate) fn prefix_fits(typed: &str, candidate: &str) -> bool {
    candidate.starts_with(typed)
}

pub(crate) fn hole_el(name: Option<&str>, shape: SyntaxShape) -> Element {
    el(ElementKind::Hole(Hole {
        name: name.map(|n| sp(n.to_owned())),
        optional: false,
        rest: false,
        shape,
        shape_span: Span::unknown(),
    }))
}

pub(crate) fn rest_hole(name: &str, shape: SyntaxShape) -> Hole {
    Hole {
        name: Some(sp(name.to_owned())),
        optional: false,
        rest: true,
        shape,
        shape_span: Span::unknown(),
    }
}

pub(crate) fn flag_el(
    long: &str,
    short: Option<char>,
    repeatable: bool,
    value: FlagValue,
) -> Element {
    el(ElementKind::Flag(Box::new(FlagSpec {
        spelling: vec![SpellingPart::Text(sp(long.to_owned()))],
        span: Span::unknown(),
        quoted: false,
        short: short.map(sp),
        aliases: Vec::new(),
        negation: None,
        optional: None,
        repeatable: repeatable.then(Span::unknown),
        value,
        ends_options: None,
    })))
}

pub(crate) fn alt_shape(branches: Vec<Vec<Element>>) -> SyntaxShape {
    let branches = branches
        .into_iter()
        .map(|elements| Branch {
            elements,
            span: Span::unknown(),
        })
        .collect();
    SyntaxShape::Sequence(Box::new(Sequence {
        branches,
        pipes: Vec::new(),
        span: Span::unknown(),
        words: false,
    }))
}

pub(crate) fn grp_el(repeat: Repeat, branches: Vec<Vec<Element>>) -> Element {
    let SyntaxShape::Sequence(body) = alt_shape(branches) else {
        unreachable!()
    };
    el(ElementKind::Group(Box::new(Group {
        body: *body,
        repeat,
        repeat_span: None,
    })))
}

pub(crate) fn with_comp(base: SyntaxShape, item: Completion) -> SyntaxShape {
    SyntaxShape::WithCompletion(
        Box::new(base),
        Box::new(AttachedCompletion {
            item,
            span: Span::unknown(),
            tokens: Vec::new(),
        }),
    )
}

pub(crate) fn list_shape(items: &[&str]) -> SyntaxShape {
    with_comp(
        SyntaxShape::String,
        Completion::List(NuCow::Owned(
            items.iter().map(|s| (*s).to_owned()).collect(),
        )),
    )
}

pub(crate) fn table_shape(table: TableRef) -> SyntaxShape {
    let src = TableSource {
        table,
        table_span: Span::unknown(),
        var_id: None,
        column: None,
        fixed: Vec::new(),
    };
    with_comp(SyntaxShape::String, Completion::Table(Box::new(src)))
}

pub(crate) fn extern_decl(name: &str, route_words: &[&str], elements: Vec<Element>) -> ExternDecl {
    let route = route_words
        .iter()
        .map(|w| RoutePart::Word(sp((*w).to_owned())))
        .collect();
    ExternDecl::new(name.to_owned(), route, elements)
}

pub(crate) fn bare_atoms<'a>(words: &[&'a str]) -> Vec<Atom<'a>> {
    let mut at = 0usize;
    words
        .iter()
        .map(|&w| {
            let span = at..at + w.len();
            at += w.len() + 1;
            Atom::bare(w, span)
        })
        .collect()
}
