use crate::{CompareTypes, Type, TypeRelation, TypeSet};
use nu_utils::escape_quote_string;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de, ser::SerializeSeq};
use std::{borrow::Cow, fmt::Display, marker::PhantomData};

#[allow(unused_imports)]
use crate::SyntaxShape;

/// Very basic ordered mapping, essentially a list of pairs.
///
/// Handles logic common to [`SyntaxShape::Record`], [`SyntaxShape::Table`], [`Type::Record`](crate::Type::Record),
/// [`Type::Table`](crate::Type::Table), and possibly any other ordered mapping.
///
/// A field can be optional, as in `record<a: int, b?: string>`. A value may then leave the field
/// out or have `null` in it.
///
/// Implements [`Display`] for `T: Display`:
/// ```rust
/// # use nu_protocol::{CollectionColumns, Type};
/// let cols = CollectionColumns::from(vec![
///     ("a".to_string(), 1),
///     ("b".to_string(), 2),
/// ]);
/// assert_eq!(cols.to_string(), "<a: 1, b: 2>");
/// ```
///
/// Type widening (union) for [`Type`](crate::Type):
/// ```rust
/// # use nu_protocol::{CollectionColumns, Type, TypeSet};
/// let foo = CollectionColumns::from(vec![
///     ("a".to_string(), Type::Int),
///     ("b".to_string(), Type::String),
/// ]);
/// let bar = CollectionColumns::from(vec![
///     ("a".to_string(), Type::Float),
///     ("b".to_string(), Type::Int),
///     ("c".to_string(), Type::Date),
/// ]);
/// assert_eq!(
///     foo.union(bar),
///     CollectionColumns::from(vec![
///         ("a".to_string(), Type::Number),
///         ("b".to_string(), Type::one_of([Type::String, Type::Int])),
///     ])
/// );
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash, Ord, PartialOrd)]
pub struct CollectionColumns<T> {
    fields: Box<[(String, T)]>,
    /// The names of the optional fields, in the order of `fields`. Few types have any.
    optional: Box<[String]>,
}

impl<T> CollectionColumns<T> {
    pub fn get<'s>(&'s self, key: &'_ str) -> Option<&'s T> {
        self.iter()
            .find(|(name, _)| name == key)
            .map(|(_, val)| val)
    }

    pub fn map<U>(&self, f: impl Fn(&T) -> U) -> CollectionColumns<U> {
        CollectionColumns {
            fields: self.iter().map(|(k, v)| (k.clone(), f(v))).collect(),
            optional: self.optional.clone(),
        }
    }

    /// Makes the fields that `is_optional` returns `true` for optional, and the others required.
    pub fn with_optional(mut self, is_optional: impl Fn(&str) -> bool) -> Self {
        self.optional = self
            .fields
            .iter()
            .filter(|(name, _)| is_optional(name))
            .map(|(name, _)| name.clone())
            .collect();
        self
    }

    /// Whether a value may leave out the field `key`.
    pub fn is_optional(&self, key: &str) -> bool {
        self.optional.iter().any(|name| name == key)
    }

    pub fn iter(&self) -> impl Iterator<Item = &(String, T)> {
        self.into_iter()
    }

    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    pub fn len(&self) -> usize {
        self.fields.len()
    }
}

impl<T> IntoIterator for CollectionColumns<T> {
    type Item = (String, T);
    type IntoIter = std::vec::IntoIter<Self::Item>;

    fn into_iter(self) -> Self::IntoIter {
        self.fields.into_iter()
    }
}

impl<'a, T> IntoIterator for &'a CollectionColumns<T> {
    type Item = &'a (String, T);
    type IntoIter = std::slice::Iter<'a, (String, T)>;

    fn into_iter(self) -> Self::IntoIter {
        self.fields.iter()
    }
}

impl<T> FromIterator<(String, T)> for CollectionColumns<T> {
    fn from_iter<I: IntoIterator<Item = (String, T)>>(iter: I) -> Self {
        Self {
            fields: iter.into_iter().collect(),
            optional: Default::default(),
        }
    }
}

impl<T> From<Vec<(String, T)>> for CollectionColumns<T> {
    fn from(value: Vec<(String, T)>) -> Self {
        Self {
            fields: value.into_boxed_slice(),
            optional: Default::default(),
        }
    }
}

impl<'a, T, const N: usize> From<[(&'a str, T); N]> for CollectionColumns<T> {
    fn from(value: [(&'a str, T); N]) -> Self {
        value
            .into_iter()
            .map(|(k, v)| (String::from(k), v))
            .collect()
    }
}

impl CollectionColumns<Type> {
    /// The type of the field `key` including the `null` that an optional field allows.
    pub fn field_type(&self, key: &str) -> Option<Cow<'_, Type>> {
        let ty = self.get(key)?;
        Some(match self.is_optional(key) {
            true => Cow::Owned(ty.clone().union(Type::Nothing)),
            false => Cow::Borrowed(ty),
        })
    }
}

impl<T> CollectionColumns<T>
where
    T: TypeSet + Clone,
{
    fn widen_fields(lhs: Box<[(String, T)]>, rhs: Box<[(String, T)]>) -> Box<[(String, T)]> {
        if lhs.is_empty() || rhs.is_empty() {
            return [].into();
        }

        // iterate the shorter list to reduce quadratic behaviour
        let (small, big) = if lhs.len() <= rhs.len() {
            (lhs, rhs)
        } else {
            (rhs, lhs)
        };

        const MAP_THRESH: usize = 16;
        if big.len() > MAP_THRESH {
            use std::collections::HashMap;
            let mut big_map: HashMap<String, T> = big.into_iter().collect();
            small
                .into_iter()
                .filter_map(|(col, typ)| big_map.remove(&col).map(|b_typ| (col, typ.union(b_typ))))
                .collect()
        } else {
            small
                .into_iter()
                .filter_map(|(col, typ)| {
                    big.iter()
                        .find_map(|(b_col, b_typ)| (&col == b_col).then(|| b_typ.clone()))
                        .map(|b_typ| (col, typ.union(b_typ)))
                })
                .collect()
        }
    }
}

impl CompareTypes for CollectionColumns<Type> {
    fn compare_types(&self, other: &Self) -> Option<TypeRelation> {
        // for structural subtyping, each field in a type is a "requirement". less
        // fields in the type => less requirements => is supertype of more types
        // e.g.: `{a: any, b: any}` is a supertype of `{a: any, b: any, c: any}`
        //
        // for `self` to be a subtype of `other`:
        // - `self` must have all fields required by `other`. extra fields in `self` are irrelevant
        // - for field `a` in `other`, `self.a` must be a subtype of `other.a`
        // - a field that is optional in `self` must be optional in `other`
        //
        // `{a: int}` isn't a subtype of `{a: int, b?: int}`: a value of that type can have a `b`
        // of another type. `is_assignable_to` allows it.

        match (self.is_empty(), other.is_empty()) {
            (true, true) => return Some(TypeRelation::Equal),
            (true, false) => return Some(TypeRelation::Supertype),
            (false, true) => return Some(TypeRelation::Subtype),
            (false, false) => (),
        }

        // NOTE[1]: with regards to number of columns `lhs` <= `rhs`
        let (flipped, eq, (lhs, rhs)) = match self.fields.len().cmp(&other.fields.len()) {
            std::cmp::Ordering::Less => (false, false, (self, other)),
            std::cmp::Ordering::Equal => (false, true, (self, other)),
            std::cmp::Ordering::Greater => (true, false, (other, self)),
        };

        let start = match eq {
            true => TypeRelation::Equal,
            false => TypeRelation::Supertype,
        };

        let out = lhs
            .iter()
            .map(|(name, _)| {
                // if `lhs` has a field `rhs` doesn't despite having at most the same number of
                // columns as `rhs` (see NOTE[1]) then neither has all fields of the other. they
                // can't have a subtyping relation
                let (lhs_ty, rhs_ty) = (lhs.field_type(name)?, rhs.field_type(name)?);
                let types = if [&lhs_ty, &rhs_ty].iter().any(|ty| ***ty == Type::Any) {
                    // Not really" equal", just used to continue without affecting the outcome.
                    TypeRelation::Equal
                } else {
                    lhs_ty.compare_types(rhs_ty.as_ref())?
                };
                types.combine(match (lhs.is_optional(name), rhs.is_optional(name)) {
                    (false, true) => TypeRelation::Subtype,
                    (true, false) => TypeRelation::Supertype,
                    _ => TypeRelation::Equal,
                })
            })
            .try_fold(start, |acc, e| acc.combine(e?))?;

        Some(match flipped {
            true => out.reverse(),
            false => out,
        })
    }

    /// Our type system uses the empty record as both the bottom and the top type of records
    fn is_any(&self) -> bool {
        self.fields.is_empty()
    }

    fn is_assignable_to(&self, dst: &Self) -> bool {
        let src = self;

        (src.is_any() || dst.is_any())
            || dst.iter().all(
                |(name, _)| match (src.field_type(name), dst.field_type(name)) {
                    (Some(src_ty), Some(dst_ty)) => src_ty.is_assignable_to(dst_ty.as_ref()),
                    _ => dst.is_optional(name),
                },
            )
    }
}

impl<T> TypeSet for CollectionColumns<T>
where
    T: TypeSet + Clone,
{
    fn union(self, other: Self) -> Self {
        // A field that may be missing on either side may be missing in the union.
        let optional = [self.optional, other.optional].concat();

        Self::from(Self::widen_fields(self.fields, other.fields).into_vec())
            .with_optional(|name| optional.iter().any(|field| field == name))
    }
}

impl<T> Default for CollectionColumns<T> {
    fn default() -> Self {
        Self {
            fields: Default::default(),
            optional: Default::default(),
        }
    }
}

impl<T> Display for CollectionColumns<T>
where
    T: Display,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (idx, (name, shape)) in self.iter().enumerate() {
            f.write_str(if idx == 0 { "<" } else { ", " })?;
            match (self.is_optional(name), name.ends_with('?')) {
                (true, _) => write!(f, "{name}?: {shape}")?,
                // `b?` would read as the optional field `b`
                (false, true) => write!(f, "{}: {shape}", escape_quote_string(name))?,
                (false, false) => write!(f, "{name}: {shape}")?,
            }
        }
        match self.is_empty() {
            true => Ok(()),
            false => f.write_str(">"),
        }
    }
}

/// A field is `[name, type]`, and `[name, type, true]` if it is optional. Plugins that don't know
/// about optional fields can still read all other types.
impl<T: Serialize> Serialize for CollectionColumns<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.len()))?;
        for (name, ty) in self {
            match self.is_optional(name) {
                true => seq.serialize_element(&(name, ty, true))?,
                false => seq.serialize_element(&(name, ty))?,
            }
        }
        seq.end()
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for CollectionColumns<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let fields = Vec::<Field<T>>::deserialize(deserializer)?;
        let optional = fields
            .iter()
            .filter(|field| field.optional)
            .map(|field| field.name.clone())
            .collect();
        Ok(Self {
            fields: fields.into_iter().map(|f| (f.name, f.ty)).collect(),
            optional,
        })
    }
}

/// One field of [`CollectionColumns`] as it is deserialized.
struct Field<T> {
    name: String,
    ty: T,
    optional: bool,
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Field<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> de::Visitor<'de> for Visitor<T> {
            type Value = Field<T>;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a field name, its type and whether it is optional")
            }

            fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Field<T>, A::Error> {
                Ok(Field {
                    name: seq
                        .next_element()?
                        .ok_or_else(|| de::Error::invalid_length(0, &self))?,
                    ty: seq
                        .next_element()?
                        .ok_or_else(|| de::Error::invalid_length(1, &self))?,
                    optional: seq.next_element()?.unwrap_or(false),
                })
            }
        }

        deserializer.deserialize_seq(Visitor(PhantomData))
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::*;
    use crate::Type;

    #[rstest]
    #[case(Some(TypeRelation::Equal), [], [])]
    #[case(Some(TypeRelation::Equal),
        [("a", Type::Int)],
        [("a", Type::Int)],
    )]
    #[case(None,
        [("a", Type::Int)],
        [("b", Type::Int)],
    )]
    #[case(Some(TypeRelation::Supertype),
        [("a", Type::Int), ("b", Type::Int)],
        [("a", Type::Int), ("b", Type::Int), ("c", Type::Int)],
    )]
    #[case(None,
        [("name", Type::String), ("attrs", Type::list(Type::Any)), ("desc", Type::String)],
        [("attrs", Type::list(Type::String)), ("desc", Type::String)],
    )]
    fn relations(
        #[case] expected: Option<TypeRelation>,
        #[case] lhs: impl IntoIterator<Item = (&'static str, Type)>,
        #[case] rhs: impl IntoIterator<Item = (&'static str, Type)>,
    ) {
        let lhs = lhs
            .into_iter()
            .map(|(k, ty)| (k.to_owned(), ty))
            .collect::<CollectionColumns<Type>>();
        let rhs = rhs
            .into_iter()
            .map(|(k, ty)| (k.to_owned(), ty))
            .collect::<CollectionColumns<Type>>();

        assert_eq!(lhs.compare_types(&rhs), expected);
        assert_eq!(rhs.compare_types(&lhs), expected.map(TypeRelation::reverse));
    }

    #[rstest]
    #[case(true,
        [("name", Type::String), ("attrs", Type::list(Type::Any)), ("desc", Type::String)],
        [("attrs", Type::list(Type::String)), ("desc", Type::String)],
    )]
    fn is_assignable_to(
        #[case] expected: bool,
        #[case] src: impl IntoIterator<Item = (&'static str, Type)>,
        #[case] dst: impl IntoIterator<Item = (&'static str, Type)>,
    ) {
        let src = src
            .into_iter()
            .map(|(k, ty)| (k.to_owned(), ty))
            .collect::<CollectionColumns<Type>>();
        let dst = dst
            .into_iter()
            .map(|(k, ty)| (k.to_owned(), ty))
            .collect::<CollectionColumns<Type>>();

        assert_eq!(src.is_assignable_to(&dst), expected)
    }

    /// Columns from their names, where `b?` stands for the optional column `b`.
    fn columns<const N: usize>(cols: [(&str, Type); N]) -> CollectionColumns<Type> {
        let optional = cols.clone().map(|(name, _)| name);
        cols.into_iter()
            .map(|(name, ty)| (name.trim_end_matches('?').to_owned(), ty))
            .collect::<CollectionColumns<_>>()
            .with_optional(|name| optional.contains(&format!("{name}?").as_str()))
    }

    #[rstest]
    #[case(columns([("a", Type::Int)]), columns([("a?", Type::Int)]), Some(TypeRelation::Subtype))]
    #[case(columns([("a?", Type::Int)]), columns([("a?", Type::Int)]), Some(TypeRelation::Equal))]
    #[case(columns([("a", Type::Nothing)]), columns([("a?", Type::Int)]), Some(TypeRelation::Subtype))]
    #[case(columns([("a", Type::String)]), columns([("a?", Type::Int)]), None)]
    // `a` is narrower on the left, but only the right one requires it.
    #[case(columns([("a?", Type::Int)]), columns([("a", Type::Number)]), None)]
    fn optional_relations(
        #[case] lhs: CollectionColumns<Type>,
        #[case] rhs: CollectionColumns<Type>,
        #[case] expected: Option<TypeRelation>,
    ) {
        assert_eq!(lhs.compare_types(&rhs), expected);
        assert_eq!(rhs.compare_types(&lhs), expected.map(TypeRelation::reverse));
    }

    #[test]
    fn missing_optional_field_is_assignable() {
        let dst = columns([("a", Type::Int), ("b?", Type::String)]);
        assert!(columns([("a", Type::Int)]).is_assignable_to(&dst));
        assert!(columns([("a", Type::Int), ("b", Type::Nothing)]).is_assignable_to(&dst));
        assert!(!columns([("a", Type::Int), ("b", Type::Int)]).is_assignable_to(&dst));
        assert!(!columns([("b", Type::String)]).is_assignable_to(&dst));
    }

    #[test]
    fn union_keeps_optional_fields() {
        let lhs = columns([("a", Type::Int), ("b", Type::Int), ("c?", Type::Int)]);
        let rhs = columns([("a", Type::Int), ("b?", Type::String)]);
        assert_eq!(
            lhs.union(rhs),
            columns([
                ("a", Type::Int),
                ("b?", Type::one_of([Type::String, Type::Int]))
            ])
        );
    }

    #[test]
    fn optional_fields_are_serialized() -> Result<(), serde_json::Error> {
        // The format of required fields is the one that plugins already know.
        let json = r#"[["a","Int"],["b","String",true]]"#;
        let cols = columns([("a", Type::Int), ("b?", Type::String)]);
        assert_eq!(serde_json::to_string(&cols)?, json);
        assert_eq!(serde_json::from_str::<CollectionColumns<Type>>(json)?, cols);
        Ok(())
    }
}
