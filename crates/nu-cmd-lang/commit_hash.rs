pub(crate) fn commit_hash(
    override_hash: Option<&str>,
    git_hash: impl FnOnce() -> Option<String>,
) -> Option<String> {
    override_hash
        .filter(|hash| !hash.is_empty())
        .map(str::to_string)
        .or_else(git_hash)
}
