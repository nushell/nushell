use super::prelude::*;
use crate as nu_protocol;

/// Which groups of startup scripts to load after the configuration files.
#[derive(Clone, Copy, Debug, IntoValue, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoloadConfig {
    pub vendor: bool,
    pub user: bool,
}

impl Default for AutoloadConfig {
    fn default() -> Self {
        Self {
            vendor: true,
            user: true,
        }
    }
}

impl UpdateFromValue for AutoloadConfig {
    fn update<'a>(
        &mut self,
        value: &'a Value,
        path: &mut ConfigPath<'a>,
        errors: &mut ConfigErrors,
    ) {
        let Value::Record { val: record, .. } = value else {
            errors.type_mismatch(path, Type::record(), value);
            return;
        };

        for (col, val) in record.iter() {
            let path = &mut path.push(col);
            match col.as_str() {
                "vendor" => self.vendor.update(val, path, errors),
                "user" => self.user.update(val, path, errors),
                _ => errors.unknown_option(path, val),
            }
        }
    }
}
