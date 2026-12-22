use nu_protocol::{
    CustomValue, ShellError, Span, Value,
    ast::{Comparison, Operator},
};
use serde::{Deserialize, Serialize};
use std::any::Any;
use std::cmp::Ordering;
use std::hash::{Hash, Hasher};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SemverRangeValue {
    pub requirement: semver::VersionReq,
}

#[typetag::serde]
impl nu_protocol::CustomValue for SemverRangeValue {
    fn clone_value(&self, span: Span) -> Value {
        Value::custom(Box::new(self.clone()), span)
    }

    fn type_name(&self) -> String {
        "semver-range".to_string()
    }

    fn to_base_value(&self, span: Span) -> Result<Value, ShellError> {
        Ok(Value::string(self.requirement.to_string(), span))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_mut_any(&mut self) -> &mut dyn Any {
        self
    }

    /// Requirements have no order, so only equal requirements compare, as `Equal`.
    fn partial_cmp(&self, other: &Value) -> Option<Ordering> {
        let other = other
            .as_custom_value()
            .ok()?
            .as_any()
            .downcast_ref::<Self>()?;
        (self.requirement == other.requirement).then_some(Ordering::Equal)
    }

    fn hash_value(&self, mut state: &mut dyn Hasher) {
        self.requirement.hash(&mut state);
    }

    /// Requirements have no order, so only `==` and `!=` are supported.
    fn operation(
        &self,
        lhs_span: Span,
        operator: Operator,
        op: Span,
        right: &Value,
    ) -> Result<Value, ShellError> {
        let equal = || match right {
            // Like `semver == '1.2.3'`, a string is parsed before comparing.
            Value::String { val, .. } => super::parse::parse_version_req(val, true)
                .is_ok_and(|requirement| requirement == self.requirement),
            _ => CustomValue::partial_cmp(self, right) == Some(Ordering::Equal),
        };
        match operator {
            Operator::Comparison(Comparison::Equal) => Ok(Value::bool(equal(), op)),
            Operator::Comparison(Comparison::NotEqual) => Ok(Value::bool(!equal(), op)),
            _ => Err(ShellError::OperatorUnsupportedType {
                op: operator,
                unsupported: nu_protocol::Type::Custom(self.type_name().into()),
                op_span: op,
                unsupported_span: lhs_span,
                help: None,
            }),
        }
    }
}

impl SemverRangeValue {
    pub fn new(requirement: semver::VersionReq) -> Self {
        Self { requirement }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::CustomValue;

    #[test]
    fn test_new() {
        let req = semver::VersionReq::parse(">=1.0.0").unwrap();
        let range = SemverRangeValue::new(req.clone());
        assert_eq!(range.requirement.to_string(), ">=1.0.0");
    }

    #[test]
    fn test_custom_value_trait() {
        let req = semver::VersionReq::parse("^1.2.3").unwrap();
        let range = SemverRangeValue::new(req);

        // Test type_name
        assert_eq!(range.type_name(), "semver-range");

        // Test to_base_value
        let base = range.to_base_value(Span::test_data()).unwrap();
        assert!(matches!(base, Value::String { val, .. } if val == "^1.2.3"));

        // Test clone_value
        let cloned = range.clone_value(Span::test_data());
        assert!(matches!(cloned, Value::Custom { .. }));

        // Test as_any
        let any = range.as_any();
        assert!(any.downcast_ref::<SemverRangeValue>().is_some());
    }

    #[test]
    fn test_various_requirements() {
        let test_cases = vec![
            ">=1.0.0",
            "<2.0.0",
            ">=1.0.0, <2.0.0",
            "^1.2.3",
            "~1.2",
            "1.2.3",
            "*",
        ];

        for req_str in test_cases {
            let req = semver::VersionReq::parse(req_str).unwrap();
            let range = SemverRangeValue::new(req);
            assert_eq!(range.type_name(), "semver-range");
        }
    }

    #[test]
    fn equal_requirements_are_strict_eq_and_hash_equal() {
        use std::collections::hash_map::DefaultHasher;

        let range = |req| {
            Value::custom(
                Box::new(SemverRangeValue::new(
                    semver::VersionReq::parse(req).unwrap(),
                )),
                Span::test_data(),
            )
        };
        let hash = |val: &Value| {
            let mut hasher = DefaultHasher::new();
            val.hash(&mut hasher);
            hasher.finish()
        };

        let a = range("^1.2");
        let b = range("^1.2");
        assert!(a.strict_eq(&a));
        assert!(a.strict_eq(&b));
        assert_eq!(hash(&a), hash(&b));
        assert!(!a.strict_eq(&range("~1.2")));
    }

    #[test]
    fn equal_requirements_compare_with_eq_and_ne() {
        let range = |req| {
            Value::custom(
                Box::new(SemverRangeValue::new(
                    semver::VersionReq::parse(req).unwrap(),
                )),
                Span::test_data(),
            )
        };
        let op = Span::test_data();

        let a = range("^1.2");
        let b = range("^1.2");
        let c = range("~1.2");
        let same_str = Value::string("^1.2", op);
        let diff_str = Value::string("~1.2", op);
        let invalid_str = Value::string("garbage", op);
        let loose_range = Value::custom(
            Box::new(SemverRangeValue::new(
                crate::semver::parse::parse_version_req(">=v1.0", true).unwrap(),
            )),
            op,
        );
        let loose_str = Value::string(">=1.0", op);
        let non_range = Value::int(1, op);

        assert_eq!(a.eq(op, &b, op).unwrap(), Value::bool(true, op));
        assert_eq!(a.ne(op, &b, op).unwrap(), Value::bool(false, op));
        assert_eq!(a.eq(op, &c, op).unwrap(), Value::bool(false, op));
        assert_eq!(a.ne(op, &c, op).unwrap(), Value::bool(true, op));
        assert_eq!(a.eq(op, &same_str, op).unwrap(), Value::bool(true, op));
        assert_eq!(a.ne(op, &same_str, op).unwrap(), Value::bool(false, op));
        assert_eq!(a.eq(op, &diff_str, op).unwrap(), Value::bool(false, op));
        assert_eq!(a.ne(op, &diff_str, op).unwrap(), Value::bool(true, op));
        assert_eq!(a.eq(op, &invalid_str, op).unwrap(), Value::bool(false, op));
        assert_eq!(a.ne(op, &invalid_str, op).unwrap(), Value::bool(true, op));
        assert_eq!(
            loose_range.eq(op, &loose_str, op).unwrap(),
            Value::bool(true, op)
        );
        assert_eq!(
            loose_range.ne(op, &loose_str, op).unwrap(),
            Value::bool(false, op)
        );
        assert_eq!(a.eq(op, &non_range, op).unwrap(), Value::bool(false, op));
        assert_eq!(a.ne(op, &non_range, op).unwrap(), Value::bool(true, op));
    }
}
