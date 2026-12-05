//! The `git` completions of the user's nu_scripts, run through the engine on a real repository.
//!
//! The script is found in `NU_SCRIPTS_DIR`, which the test needs: it is `#[ignore]`d so a clean
//! checkout does not report a pass for a test it did not run.

use super::harness::{World, values};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

/// The script `git/git-completions.nu` of the checkout, in either layout of it.
fn git_completions_script() -> Option<PathBuf> {
    let root = std::env::var_os("NU_SCRIPTS_DIR").map(PathBuf::from)?;
    ["", "custom-completions"]
        .iter()
        .map(|dir| root.join(dir).join("git/git-completions.nu"))
        .find(|script| script.is_file())
}

/// Run `git args` in `dir`, as a user with a name and no hooks or signing. A failure is returned
/// only for the caller to look at: a merge that conflicts is what is wanted.
fn git(dir: &Path, args: &[&str]) -> Result<(), String> {
    let output = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args([
            "-c",
            "init.defaultBranch=main",
            "-c",
            "protocol.file.allow=always",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|error| format!("cannot run git: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        ))
    }
}

/// A repository in `work` with:
/// - local branches `main`, `feature-a`, `feature-b` and `side`;
/// - a remote `origin` with `main` and `remote-only`;
/// - a tag `v1.0`;
/// - `conflict.txt` conflicted, `tracked.txt` modified, `staged.txt` staged, `untracked.txt` not
///   known to git.
fn make_repository(work: &Path) -> Result<(), String> {
    let remote = work.with_file_name("remote.git");
    fs::create_dir_all(&remote).map_err(|error| error.to_string())?;
    git(&remote, &["init", "--bare", "-q"])?;

    let write =
        |name: &str, text: &str| fs::write(work.join(name), text).map_err(|e| e.to_string());
    git(work, &["init", "-q"])?;
    for name in ["conflict.txt", "tracked.txt"] {
        write(name, "base")?;
    }
    git(work, &["add", "-A"])?;
    git(work, &["commit", "-q", "-m", "base"])?;
    git(work, &["tag", "v1.0"])?;
    git(work, &["branch", "feature-a"])?;
    git(work, &["branch", "feature-b"])?;

    git(work, &["checkout", "-q", "-b", "side"])?;
    write("conflict.txt", "side")?;
    git(work, &["commit", "-q", "-a", "-m", "side"])?;
    git(work, &["checkout", "-q", "main"])?;
    write("conflict.txt", "main")?;
    git(work, &["commit", "-q", "-a", "-m", "main"])?;

    git(
        work,
        &["remote", "add", "origin", &remote.to_string_lossy()],
    )?;
    git(work, &["push", "-q", "origin", "main", "main:remote-only"])?;
    git(work, &["fetch", "-q", "origin"])?;

    // Conflicts, so the merge is expected to fail.
    let _ = git(work, &["merge", "side"]);
    write("tracked.txt", "changed")?;
    write("staged.txt", "staged")?;
    git(work, &["add", "staged.txt"])?;
    write("untracked.txt", "untracked")
}

/// The sorted values completed at the end of `line`, unique.
fn offered(world: &mut World, line: &str) -> Vec<String> {
    let candidates = world.complete_at_end(line);
    let mut offered: Vec<String> = values(&candidates)
        .iter()
        .map(|v| (*v).to_owned())
        .collect();
    offered.sort();
    offered.dedup();
    offered
}

#[test]
#[ignore = "needs a nu_scripts checkout in NU_SCRIPTS_DIR"]
fn git_completions_offer_the_right_refs_and_files_in_a_real_repository() {
    let script = git_completions_script()
        .expect("NU_SCRIPTS_DIR names a checkout holding git/git-completions.nu");
    assert!(
        Command::new("git").arg("--version").output().is_ok(),
        "the test runs the real git"
    );
    let mut world = World::new(&[]).expect("a world");
    make_repository(world.cwd()).expect("a repository");
    // The world has a made-up `PATH`; the script runs the real `git`.
    let path: Vec<String> = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| format!("{:?}", dir.to_string_lossy()))
        .collect();
    let path_variable = if cfg!(windows) { "Path" } else { "PATH" };
    world
        .run(&format!("$env.{path_variable} = [{}]", path.join(" ")))
        .expect("the PATH is set");
    let script = script.to_string_lossy().replace('\\', "/");
    world
        .run(&format!("use '{script}' *"))
        .expect("the script loads");

    let locals = ["feature-a", "feature-b", "main", "side"];
    let remotes = ["origin/main", "origin/remote-only"];
    let changed = ["conflict.txt", "tracked.txt"];
    // Whether each of `wanted` is offered and none of `unwanted` is.
    let mut check = |line: &str, wanted: &[&str], unwanted: &[&str]| {
        let got = offered(&mut world, line);
        for value in wanted {
            assert!(
                got.iter().any(|g| g == value),
                "`{line}` lacks {value}: {got:?}"
            );
        }
        for value in unwanted {
            assert!(
                !got.iter().any(|g| g == value),
                "`{line}` offers {value}: {got:?}"
            );
        }
    };

    // The first target may be a ref or a changed file: never an untracked or staged one.
    check(
        "git checkout ",
        &[&locals[..], &remotes, &["v1.0"], &changed].concat(),
        &["untracked.txt", "staged.txt"],
    );
    // A start point after `-b`.
    check(
        "git checkout -b new ",
        &[&locals[..], &remotes, &["v1.0"]].concat(),
        &[],
    );
    // After `--` only the files that can be restored.
    check(
        "git checkout main -- ",
        &changed,
        &[&locals[..], &remotes, &["v1.0", "untracked.txt"]].concat(),
    );
    // Right after it, a conflicted file is not restorable.
    check(
        "git checkout -- ",
        &["tracked.txt"],
        &["conflict.txt", "main", "v1.0"],
    );

    for line in ["git switch ", "git merge ", "git rebase -i "] {
        check(
            line,
            &[&locals[..], &remotes].concat(),
            &["tracked.txt", "untracked.txt"],
        );
    }
    check(
        "git branch -d ",
        &locals,
        &[&remotes[..], &["v1.0", "tracked.txt"]].concat(),
    );
    // Local branches to push, and the remote's to push over.
    check(
        "git push origin ",
        &[&locals[..], &[":main", ":remote-only"]].concat(),
        &["origin/main"],
    );
    // Deleting names the remote's own branches.
    check(
        "git push origin --delete ",
        &["main", "remote-only"],
        &["feature-a", ":main", "side"],
    );

    check(
        "git add ",
        &["untracked.txt", "tracked.txt", "conflict.txt"],
        &["staged.txt", "main"],
    );
    check(
        "git restore --staged ",
        &["staged.txt"],
        &["tracked.txt", "untracked.txt", "main"],
    );
    check(
        "git restore ",
        &["tracked.txt", "untracked.txt"],
        &["staged.txt"],
    );
}
