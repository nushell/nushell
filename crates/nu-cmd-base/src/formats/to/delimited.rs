use indexmap::IndexSet;
use nu_protocol::Value;

pub fn merge_descriptors(values: &[Value]) -> Vec<String> {
    let mut seen: IndexSet<&str> = IndexSet::new();
    for value in values {
        if let Value::Record { val, .. } = value {
            for col in val.columns() {
                if !col.is_empty() {
                    seen.insert(col.as_str());
                }
            }
        }
    }
    seen.into_iter().map(str::to_owned).collect()
}
