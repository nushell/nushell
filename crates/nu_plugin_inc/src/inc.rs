use nu_protocol::{LabeledError, Span, Value, ast::CellPath};
use semver::{BuildMetadata, Prerelease, Version};

#[derive(Debug, Eq, PartialEq, Clone, Copy)]
pub enum Action {
    SemVerAction(SemVerAction),
    Default,
}

#[derive(Debug, Eq, PartialEq, Clone, Copy)]
pub enum SemVerAction {
    Major,
    Minor,
    Patch,
}

#[derive(Default, Clone)]
pub struct Inc {
    pub error: Option<String>,
    pub cell_path: Option<CellPath>,
    pub action: Option<Action>,
}

impl Inc {
    pub fn new() -> Self {
        Default::default()
    }

    fn overflow_error(label: &str, head: Span) -> LabeledError {
        LabeledError::new("Integer overflow").with_label(label, head)
    }

    fn apply(&self, input: &str, head: Span) -> Result<Value, LabeledError> {
        match &self.action {
            Some(Action::SemVerAction(act_on)) => {
                let mut ver = match semver::Version::parse(input) {
                    Ok(parsed_ver) => parsed_ver,
                    Err(_) => return Ok(Value::string(input, head)),
                };

                Self::increment_semver(&mut ver, *act_on)
                    .map_err(|label| Self::overflow_error(label, head))?;

                Ok(Value::string(ver.to_string(), head))
            }
            Some(Action::Default) | None => {
                if let Ok(v) = input.parse::<u64>() {
                    let next = v.checked_add(1).ok_or_else(|| {
                        Self::overflow_error("incrementing this number would overflow an int", head)
                    })?;
                    Ok(Value::string(next.to_string(), head))
                } else {
                    Ok(Value::string(input, head))
                }
            }
        }
    }

    // Check the increment before resetting lower components or metadata.
    fn increment_semver(v: &mut Version, act_on: SemVerAction) -> Result<(), &'static str> {
        match act_on {
            SemVerAction::Major => {
                v.major = v
                    .major
                    .checked_add(1)
                    .ok_or("incrementing the major version would overflow an int")?;
                v.minor = 0;
                v.patch = 0;
            }
            SemVerAction::Minor => {
                v.minor = v
                    .minor
                    .checked_add(1)
                    .ok_or("incrementing the minor version would overflow an int")?;
                v.patch = 0;
            }
            SemVerAction::Patch => {
                v.patch = v
                    .patch
                    .checked_add(1)
                    .ok_or("incrementing the patch version would overflow an int")?;
            }
        }
        v.pre = Prerelease::EMPTY;
        v.build = BuildMetadata::EMPTY;
        Ok(())
    }

    /// Increment the patch component, leaving the version unchanged on overflow.
    pub fn increment_patch(v: &mut Version) {
        let _ = Self::increment_semver(v, SemVerAction::Patch);
    }

    /// Increment the minor component, leaving the version unchanged on overflow.
    pub fn increment_minor(v: &mut Version) {
        let _ = Self::increment_semver(v, SemVerAction::Minor);
    }

    /// Increment the major component, leaving the version unchanged on overflow.
    pub fn increment_major(v: &mut Version) {
        let _ = Self::increment_semver(v, SemVerAction::Major);
    }

    pub fn for_semver(&mut self, part: SemVerAction) {
        if self.permit() {
            self.action = Some(Action::SemVerAction(part));
        } else {
            self.log_error("can only apply one");
        }
    }

    fn permit(&mut self) -> bool {
        self.action.is_none()
    }

    fn log_error(&mut self, message: &str) {
        self.error = Some(message.to_string());
    }

    pub fn inc(&self, head: Span, value: &Value) -> Result<Value, LabeledError> {
        if let Some(cell_path) = &self.cell_path {
            let cell_value = value.follow_cell_path(&cell_path.members)?;

            let cell_value = self.inc_value(head, &cell_value)?;

            let mut value = value.clone();
            value.update_data_at_cell_path(&cell_path.members, cell_value)?;
            Ok(value)
        } else {
            self.inc_value(head, value)
        }
    }

    pub fn inc_value(&self, head: Span, value: &Value) -> Result<Value, LabeledError> {
        match value {
            Value::Int { val, .. } => {
                let next = val.checked_add(1).ok_or_else(|| {
                    Self::overflow_error("incrementing this value would overflow an int", head)
                })?;
                Ok(Value::int(next, head))
            }
            Value::String { val, .. } => self.apply(val, head),
            x => {
                let msg = x.coerce_string().map_err(|e| {
                    LabeledError::new("Unable to extract string").with_label(
                        format!("value cannot be converted to string {x:?} - {e}"),
                        head,
                    )
                })?;

                Err(LabeledError::new("Incorrect value").with_label(msg, head))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SemVerAction::*;
    use nu_protocol::{Record, ast::PathMember, casing::Casing};

    const HEAD: Span = Span { start: 7, end: 19 };

    fn assert_overflow(result: Result<Value, LabeledError>, label: &str) {
        let err = result.unwrap_err();
        assert_eq!(err.msg, "Integer overflow");
        assert_eq!(err.labels.len(), 1);
        assert_eq!(err.labels[0].text, label);
        assert_eq!(err.labels[0].span, HEAD);
    }

    #[test]
    fn integer_boundaries() {
        let inc = Inc::new();
        assert_overflow(
            inc.inc(HEAD, &Value::test_int(i64::MAX)),
            "incrementing this value would overflow an int",
        );
        assert_eq!(
            inc.inc(HEAD, &Value::test_int(i64::MAX - 1)).unwrap(),
            Value::test_int(i64::MAX)
        );
    }

    #[test]
    fn numeric_string_boundaries() {
        let inc = Inc::new();
        assert_overflow(
            inc.inc(HEAD, &Value::test_string(u64::MAX.to_string())),
            "incrementing this number would overflow an int",
        );
        for (input, expected) in [
            ("18446744073709551614", "18446744073709551615"),
            ("not-a-number", "not-a-number"),
            ("-1", "-1"),
        ] {
            assert_eq!(
                inc.inc(HEAD, &Value::test_string(input)).unwrap(),
                Value::test_string(expected)
            );
        }
    }

    #[test]
    fn semver_overflow() {
        for (part, input, component) in [
            (Major, "18446744073709551615.2.3", "major"),
            (Minor, "1.18446744073709551615.3", "minor"),
            (Patch, "1.2.18446744073709551615", "patch"),
        ] {
            let mut inc = Inc::new();
            inc.for_semver(part);
            assert_overflow(
                inc.inc(HEAD, &Value::test_string(input)),
                &format!("incrementing the {component} version would overflow an int"),
            );
            let original = Version::parse(&format!("{input}-alpha+build")).unwrap();
            let mut version = original.clone();
            match part {
                Major => Inc::increment_major(&mut version),
                Minor => Inc::increment_minor(&mut version),
                Patch => Inc::increment_patch(&mut version),
            }
            assert_eq!(version, original);
        }
    }

    #[test]
    fn semver_increments() {
        for (part, input, expected) in [
            (Major, "0.1.3", "1.0.0"),
            (Minor, "0.1.3", "0.2.0"),
            (Patch, "0.1.3", "0.1.4"),
            (
                Major,
                "18446744073709551614.2.3",
                "18446744073709551615.0.0",
            ),
            (
                Minor,
                "1.18446744073709551614.3",
                "1.18446744073709551615.0",
            ),
            (
                Patch,
                "1.2.18446744073709551614",
                "1.2.18446744073709551615",
            ),
            (Major, "1.2.3-alpha.1+build", "2.0.0"),
            (Minor, "0.1.3-alpha.1+build", "0.2.0"),
            (Patch, "0.1.3-alpha.1+build", "0.1.4"),
            (Patch, "1.2", "1.2"),
        ] {
            let mut inc = Inc::new();
            inc.for_semver(part);
            assert_eq!(
                inc.inc(HEAD, &Value::test_string(input)).unwrap(),
                Value::test_string(expected)
            );
        }
    }

    #[test]
    fn cell_path_overflow() {
        let members = vec![PathMember::string(
            "a".into(),
            false,
            Casing::Sensitive,
            HEAD,
        )];
        let inc = Inc {
            cell_path: Some(CellPath {
                members: members.clone(),
            }),
            ..Inc::new()
        };
        let mut record = Record::new();
        record.push("a", Value::test_int(i64::MAX - 1));
        let updated = inc.inc(HEAD, &Value::record(record, HEAD)).unwrap();
        assert_eq!(
            updated.follow_cell_path(&members).unwrap().into_owned(),
            Value::test_int(i64::MAX)
        );
        assert_overflow(
            inc.inc(HEAD, &updated),
            "incrementing this value would overflow an int",
        );
    }
}
