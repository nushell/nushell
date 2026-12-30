mod commit_hash;

use commit_hash::commit_hash;
use std::process::Command;

fn main() {
    // Look up the current Git commit ourselves instead of relying on shadow_rs,
    // because shadow_rs does it in a really slow-to-compile way (it builds libgit2)
    // Allow overriding it with `NU_COMMIT_HASH` from outside, such as with nix.
    if let Some(hash) = commit_hash(option_env!("NU_COMMIT_HASH"), get_git_hash) {
        println!("cargo:rustc-env=NU_COMMIT_HASH={hash}");
    }
    shadow_rs::ShadowBuilder::builder()
        .build()
        .expect("shadow builder build should success");
}

fn get_git_hash() -> Option<String> {
    Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|hash| hash.trim().to_string())
}
