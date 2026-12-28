mod commands;

#[path = "../commit_hash.rs"]
mod commit_hash;

#[test]
fn commit_hash_override_takes_priority() {
    assert_eq!(
        commit_hash::commit_hash(Some("package"), || Some("checkout".into())).as_deref(),
        Some("package")
    );
}

#[test]
fn missing_or_empty_commit_hash_uses_git_when_available() {
    for value in [None, Some("")] {
        assert_eq!(
            commit_hash::commit_hash(value, || Some("checkout".into())).as_deref(),
            Some("checkout")
        );
        assert_eq!(commit_hash::commit_hash(value, || None), None);
    }
}
