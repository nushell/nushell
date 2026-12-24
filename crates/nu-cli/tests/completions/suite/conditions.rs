//! A condition on a row, word by word: a column, an operator its type takes, a value of the
//! type with its unit, and a word that joins the next condition.

use super::shell::{Asked, Shell};
use rstest::rstest;

/// What is offered for a condition on a table with a size, a name and a time, written to `rest`.
fn condition(rest: &str) -> Asked {
    Shell::new().at(&format!(
        "[[size name modified]; [1kb a 2020-01-01]] | where {rest}"
    ))
}

/// Each word of a condition is offered in its turn, for a column named by itself and for one
/// read from `$in`, however many conditions came before.
#[rstest]
#[case::a_joining_word("size > 1b ⌶", &["and", "or", "xor"])]
#[case::a_joining_word_after_in("$in.size > 1kb ⌶", &["and", "or", "xor"])]
#[case::what_is_typed_of_a_joining_word("size > 1b a⌶", &["and"])]
#[case::a_column_after_a_joining_word("size > 1b or size < 2b and ⌶", &["size", "name", "modified"])]
#[case::a_column_after_in("$in.size > 1kb or ⌶", &["size", "name", "modified"])]
#[case::a_value("$in.name == ⌶", &["a"])]
#[case::a_value_of_a_later_condition("size > 1b and name == ⌶", &["a"])]
#[case::a_value_of_a_later_condition_on_in("$in.size > 1kb and $in.name == ⌶", &["a"])]
#[case::the_units_of_a_size("size > 1k⌶", &["1kb", "1kib"])]
#[case::the_units_of_a_duration("modified > (date now) - 1d⌶", &["1day"])]
fn each_word_of_a_condition_is_offered_in_its_turn(#[case] rest: &str, #[case] words: &[&str]) {
    condition(rest).lists(words);
}

/// A number that is compared to a size or a time is offered with the unit that is most likely
/// meant, and a time is compared to one counted back from now.
#[rstest]
#[case::a_size("size > 1⌶", "1kb")]
#[case::a_size_of_in("$in.size > 1⌶", "1kb")]
#[case::a_time("modified > ⌶", "(date now) - 1hr")]
#[case::how_long_before_now("modified > (date now) - ⌶", "1hr")]
#[case::an_age("modified older-than ⌶", "1hr")]
fn a_value_is_offered_with_its_unit(#[case] rest: &str, #[case] best: &str) {
    condition(rest).ranks(&[best]);
}

/// The operators offered after a column are those its type takes.
#[rstest]
#[case::text("$in.name ⌶", &["==", "=~"])]
#[case::text_of_a_later_condition("size > 1b and name ⌶", &["==", "=~"])]
#[case::a_size_of_a_later_condition("$in.name == a or $in.size ⌶", &["==", "<"])]
fn a_column_is_followed_by_the_operators_of_its_type(#[case] rest: &str, #[case] some: &[&str]) {
    condition(rest).includes(some);
}

/// A `=` that is typed is the start of `==`, and of the other operators that have one.
#[test]
fn an_operator_is_completed_from_what_is_typed_of_it() {
    let asked = condition("name =⌶");
    asked.ranks(&["=="]);
    assert!(asked.offers.len() > 1, "{:?}", asked.values());
}
