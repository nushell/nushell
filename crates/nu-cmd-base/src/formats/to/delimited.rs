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

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::{Record, Span};

    #[test]
    fn merges_unique_non_empty_columns_in_order() {
        let mut r1 = Record::new();
        r1.push("b", Value::int(1, Span::test_data()));
        r1.push("", Value::int(2, Span::test_data()));
        r1.push("a", Value::int(3, Span::test_data()));

        let mut r2 = Record::new();
        r2.push("a", Value::int(4, Span::test_data()));
        r2.push("c", Value::int(5, Span::test_data()));

        let values = vec![
            Value::record(r1, Span::test_data()),
            Value::int(42, Span::test_data()),
            Value::record(r2, Span::test_data()),
        ];

        assert_eq!(merge_descriptors(&values), vec!["b", "a", "c"]);
    }
}
