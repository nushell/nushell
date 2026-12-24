//! Conversions between [`DateTime`] and `jiff::ZonedDateTime`
//!
//! For use with plugin functions like `get_flag()`

use jiff::ZonedDateTime;

use crate::{DateParseError, DateTime, FromValue, IntoValue, ShellError, Span, Type, Value};

impl TryFrom<ZonedDateTime> for DateTime {
    type Error = DateParseError;

    fn try_from(value: ZonedDateTime) -> Result<Self, Self::Error> {
        Ok(DateTime::from_zoned(&value))
    }
}

impl From<DateTime> for ZonedDateTime {
    fn from(value: DateTime) -> Self {
        value.to_zoned()
    }
}

impl FromValue for ZonedDateTime {
    fn from_value(v: Value) -> Result<Self, ShellError> {
        DateTime::from_value(v).map(Into::into)
    }

    fn expected_type() -> Type {
        Type::Date
    }
}

impl IntoValue for ZonedDateTime {
    fn into_value(self, span: Span) -> Value {
        Value::date(DateTime::from_zoned_keep_zone(&self), span)
    }
}
