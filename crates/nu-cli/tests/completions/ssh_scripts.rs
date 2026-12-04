//! The `ssh`, `scp` and `rsync` completions of the user's nu_scripts, run through the engine.
//!
//! The scripts are found in `NU_SCRIPTS_DIR`, which the tests need: they are `#[ignore]`d so a
//! clean checkout does not report a pass for tests it did not run. `ssh` here is a stub that logs
//! how it was run and answers from a directory standing in for the remote machine: nothing
//! reaches a network, and no real host is asked.
#![cfg(unix)]

use super::harness::{Candidate, Session, World, values};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};
use tempfile::TempDir;

/// The script `dir/dir-completions.nu` of the checkout, if there is one.
fn script(dir: &str) -> Option<PathBuf> {
    let root = std::env::var_os("NU_SCRIPTS_DIR").map(PathBuf::from)?;
    let script = root.join(dir).join(format!("{dir}-completions.nu"));
    script.is_file().then_some(script)
}

/// The machine the completions run on, with a stub `ssh` and the fixtures it reads.
struct Machine {
    /// Holds the stub, the remote files and the ssh configuration.
    dir: TempDir,
    world: World,
}

impl Machine {
    /// A world whose working directory holds `local-only.txt`, with the scripts loaded and an `ssh`
    /// on its `PATH` that is the stub. `None` when a script is missing.
    fn new() -> Option<Self> {
        let scripts: Vec<PathBuf> = ["ssh", "scp", "rsync"]
            .iter()
            .map(|n| script(n))
            .collect::<Option<_>>()?;
        let dir = TempDir::new().expect("a temporary directory");
        let root = dir.path().canonicalize().expect("a real path");

        // The remote machine: files, and the commands it has.
        let remote = root.join("remote");
        for file in [
            "root/remote-only.txt",
            "root/my notes.txt",
            "root/rustc-notes.md",
            "root/docs/guide.md",
            "root/etc/hosts",
        ] {
            let path = remote.join(file);
            fs::create_dir_all(path.parent().expect("a parent")).expect("a directory");
            fs::write(path, "").expect("a file");
        }
        fs::write(remote.join("commands"), "cat\ncd\nls\nlsof\ngrep\nrustc\n").expect("commands");

        // The stub: log the call, refuse the host `down`, and run the script it is given in the
        // remote's root, or list its commands.
        let bin = root.join("bin");
        fs::create_dir_all(&bin).expect("bin");
        let stub = bin.join("ssh");
        fs::write(
            &stub,
            format!(
                "#!/bin/sh\nPATH=/usr/bin:/bin\nprintf '%s\\n' \"$*\" >> '{log}'\nhost=\n\
                 while [ $# -gt 0 ]; do case \"$1\" in --) shift; break ;; -o|-p|-i|-F|-J|-l) \
                 shift 2 ;; -*) shift ;; *) host=$1; shift ;; esac; done\n\
                 [ \"$host\" = down ] && exit 255\n\
                 case \"$host\" in \
                 untrusted) echo 'Host key verification failed.' >&2; exit 255 ;; \
                 locked) echo 'locked: Permission denied (publickey,password).' >&2; exit 255 ;; \
                 slow) echo 'ssh: connect to host slow port 22: Operation timed out' >&2; \
                 exit 255 ;; esac\n\
                 case \"$1\" in *compgen*) cat '{remote}/commands' ;; \
                 *) cd '{remote}/root' && HOME='{remote}/root' exec sh -c \"$1\" ;; esac\n",
                log = root.join("ssh.log").display(),
                remote = remote.display(),
            ),
        )
        .expect("a stub");
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).expect("executable");

        // The user's ssh configuration, with a known_hosts beside it.
        fs::create_dir_all(root.join("conf.d")).expect("conf.d");
        fs::write(
            root.join("conf.d/a.conf"),
            "Host included\n  HostName inc.example.org\n",
        )
        .expect("an included file");
        fs::write(
            root.join("known_hosts"),
            "|1|abcdefg=|hijklmn= ssh-ed25519 AAAA\n\
             [bracket.example.com]:2200 ssh-ed25519 AAAA\n\
             known.example.com,10.9.8.7 ssh-rsa AAAA\n\
             [on22.example.com]:22 ssh-rsa AAAA\n\
             *.wild.example ssh-rsa AAAA\n\
             web ssh-rsa AAAA\n",
        )
        .expect("known_hosts");
        fs::write(
            root.join("config"),
            format!(
                "# comment\nInclude {root}/conf.d/*.conf\n\n\
                 Host web web-alt\n  HostName web.example.com\n  User deploy\n  Port 2222\n\n\
                 Host bare\n\n\
                 Host *.internal !secret.internal\n  User corp\n\n\
                 Host db1 db2\n  HostName %h.corp.example\n\n\
                 Match host foo\n  User nobody\n\n\
                 Host *\n  UserKnownHostsFile {root}/known_hosts\n",
                root = root.display()
            ),
        )
        .expect("a config");

        let mut world = World::new(&["local-only.txt"]).expect("a world");
        world
            .run(&format!("$env.PATH = [{:?}]", bin.to_string_lossy()))
            .expect("the PATH is set");
        for script in scripts {
            world
                .run(&format!("use '{}' *", script.to_string_lossy()))
                .expect("the script loads");
        }
        Some(Self { dir, world })
    }

    /// The ssh configuration to name with `-F`.
    fn config(&self) -> String {
        format!(
            "-F {}",
            self.dir
                .path()
                .join("config")
                .canonicalize()
                .expect("config")
                .display()
        )
    }

    /// The arguments the stub was run with, one string per run.
    fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.dir.path().join("ssh.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// The runs of the stub that listed a directory.
    fn listings(&self) -> usize {
        self.calls()
            .iter()
            .filter(|call| call.contains("for f in"))
            .count()
    }
}

/// What `line` completes to, at its end, in a session that remembers between calls.
fn complete(session: &mut Session, line: &str) -> Vec<Candidate> {
    session.complete(line, line.len())
}

fn sorted(candidates: &[Candidate]) -> Vec<&str> {
    let mut found = values(candidates);
    found.sort_unstable();
    found
}

fn description<'a>(candidates: &'a [Candidate], value: &str) -> Option<&'a str> {
    candidates
        .iter()
        .find(|candidate| candidate.value == value)?
        .description
        .as_deref()
}

#[test]
#[ignore = "needs a nu_scripts checkout in NU_SCRIPTS_DIR"]
fn hosts_come_from_the_config_and_known_hosts_one_row_each() {
    let machine = Machine::new().expect("NU_SCRIPTS_DIR names a nu_scripts checkout");
    let mut session = machine.world.session();
    let hosts = complete(&mut session, &format!("ssh {} ", machine.config()));

    // Every name of a `Host` line, an include's hosts, those without a `HostName`, and known_hosts'.
    for wanted in [
        "web",
        "web-alt",
        "bare",
        "db1",
        "db2",
        "included",
        "bracket.example.com",
        "known.example.com",
        "10.9.8.7",
        "on22.example.com",
    ] {
        assert!(
            hosts.iter().any(|h| h.value == wanted),
            "{wanted} is missing: {:?}",
            values(&hosts)
        );
    }
    // Patterns, `Match` blocks and hashed entries name no one.
    for unwanted in [
        "*.internal",
        "secret.internal",
        "foo",
        "nobody",
        "*.wild.example",
    ] {
        assert!(
            hosts.iter().all(|h| h.value != unwanted),
            "{unwanted} is offered"
        );
    }
    let mut names = values(&hosts);
    names.sort_unstable();
    let before = names.len();
    names.dedup();
    assert_eq!(
        before,
        names.len(),
        "a host is offered twice: {:?}",
        values(&hosts)
    );

    // The description says what the name does not: user, real host and port.
    assert_eq!(
        description(&hosts, "web"),
        Some("deploy@web.example.com:2222")
    );
    assert_eq!(
        description(&hosts, "web-alt"),
        Some("deploy@web.example.com:2222")
    );
    assert_eq!(description(&hosts, "db1"), Some("db1.corp.example"));
    assert_eq!(description(&hosts, "included"), Some("inc.example.org"));
    assert_eq!(
        description(&hosts, "bracket.example.com"),
        Some("port 2200")
    );
    assert_eq!(description(&hosts, "bare"), None);
    assert_eq!(description(&hosts, "known.example.com"), None);
    assert_eq!(description(&hosts, "on22.example.com"), None);
    for host in &hosts {
        assert_ne!(
            host.description.as_deref(),
            Some(host.value.as_str()),
            "{host:?}"
        );
    }
}

#[test]
#[ignore = "needs a nu_scripts checkout in NU_SCRIPTS_DIR"]
fn a_user_is_kept_before_the_host_and_offered_before_the_at() {
    let machine = Machine::new().expect("NU_SCRIPTS_DIR names a nu_scripts checkout");
    let mut session = machine.world.session();
    let config = machine.config();

    // After the `@`, the hosts, put in place of what is typed of the host.
    let line = format!("ssh {config} deploy@web");
    let hosts = complete(&mut session, &line);
    assert_eq!(sorted(&hosts), ["web", "web-alt"]);
    let at = line.find("web").expect("the host typed");
    assert!(hosts.iter().all(|host| host.span.start == at), "{hosts:?}");

    // Before the `@`, the users the configuration names, with no space after.
    let users = complete(&mut session, &format!("ssh {config} dep"));
    let user = users
        .iter()
        .find(|u| u.value == "deploy@")
        .expect("the user");
    assert!(!user.append_whitespace);
    // A jump host list completes its last host, in its place.
    let line = format!("ssh {config} -J web,incl");
    let jumps = complete(&mut session, &line);
    assert_eq!(values(&jumps), ["included"]);
    assert_eq!(
        jumps[0].span.start,
        line.find("incl").expect("the host typed")
    );
}

#[test]
#[ignore = "needs a nu_scripts checkout in NU_SCRIPTS_DIR"]
fn options_offer_their_values_and_never_the_local_files() {
    let machine = Machine::new().expect("NU_SCRIPTS_DIR names a nu_scripts checkout");
    let mut session = machine.world.session();

    let keywords = complete(&mut session, "ssh -o StrictHostK");
    assert_eq!(values(&keywords), ["StrictHostKeyChecking="]);
    assert!(!keywords[0].append_whitespace);
    let values_of = complete(&mut session, "ssh -o StrictHostKeyChecking=");
    assert_eq!(
        sorted(&values_of),
        [
            "StrictHostKeyChecking=accept-new",
            "StrictHostKeyChecking=ask",
            "StrictHostKeyChecking=no",
            "StrictHostKeyChecking=off",
            "StrictHostKeyChecking=yes"
        ]
    );
    // Whatever these take, a file of the working directory is not it.
    for flag in ["-p", "-L", "-R", "-D", "-c", "-m", "-b", "-W", "-w"] {
        let offered = complete(&mut session, &format!("ssh {flag} "));
        assert!(
            offered.iter().all(|c| c.value != "local-only.txt"),
            "ssh {flag} offers files: {:?}",
            values(&offered)
        );
    }
    // The files they are.
    for flag in ["-F", "-i", "-S", "-E"] {
        let offered = complete(&mut session, &format!("ssh {flag} "));
        assert!(
            offered.iter().any(|c| c.value == "local-only.txt"),
            "ssh {flag}"
        );
    }
}

#[test]
#[ignore = "needs a nu_scripts checkout in NU_SCRIPTS_DIR"]
fn the_remote_command_completes_on_the_remote_and_never_from_the_local_machine() {
    let machine = Machine::new().expect("NU_SCRIPTS_DIR names a nu_scripts checkout");
    let mut session = machine.world.session();
    let config = machine.config();

    // In a quote not yet closed, the remote's files; the local `local-only.txt` is not among them.
    let files = complete(&mut session, &format!("ssh {config} web 'cat r"));
    assert_eq!(sorted(&files), ["remote-only.txt", "rustc-notes.md"]);
    let all = complete(&mut session, &format!("ssh {config} web 'cat "));
    assert_eq!(
        sorted(&all),
        [
            "docs/",
            "etc/",
            "my\\ notes.txt",
            "remote-only.txt",
            "rustc-notes.md"
        ]
    );
    // Without a quote, the same, and the remote's commands for the first word.
    let unquoted = complete(&mut session, &format!("ssh {config} web cat docs/"));
    assert_eq!(values(&unquoted), ["docs/guide.md"]);
    let commands = complete(&mut session, &format!("ssh {config} web ls"));
    assert_eq!(sorted(&commands), ["ls", "lsof"]);
    let wrapped = complete(&mut session, &format!("ssh {config} web sudo gr"));
    assert_eq!(sorted(&wrapped), ["grep"]);
    // The completion replaces the typed word.
    let line = format!("ssh {config} web 'cat my");
    let mine = complete(&mut session, &line);
    let notes = mine
        .iter()
        .find(|c| c.value == "my\\ notes.txt")
        .expect("the name with a space");
    assert_eq!(&line[notes.span.clone()], "my");
}

#[test]
#[ignore = "needs a nu_scripts checkout in NU_SCRIPTS_DIR"]
fn a_second_keystroke_does_not_ask_the_host_again() {
    let machine = Machine::new().expect("NU_SCRIPTS_DIR names a nu_scripts checkout");
    let mut session = machine.world.session();
    let config = machine.config();

    for typed in ["", "r", "ru", "rus"] {
        complete(&mut session, &format!("ssh {config} web 'cat {typed}"));
    }
    assert_eq!(machine.listings(), 1, "{:?}", machine.calls());

    // Another directory is asked, once.
    complete(&mut session, &format!("ssh {config} web 'cat docs/"));
    complete(&mut session, &format!("ssh {config} web 'cat docs/g"));
    assert_eq!(machine.listings(), 2);

    // The commands too; and the connection never asks anything, for any call.
    for typed in ["l", "ls"] {
        complete(&mut session, &format!("ssh {config} web {typed}"));
    }
    let calls = machine.calls();
    assert_eq!(
        calls.iter().filter(|call| call.contains("compgen")).count(),
        1
    );
    assert!(
        calls
            .iter()
            .all(|call| call.starts_with("-n -o BatchMode=yes -o ConnectTimeout=3 "))
    );
}

#[test]
#[ignore = "needs a nu_scripts checkout in NU_SCRIPTS_DIR"]
fn an_unreachable_host_offers_nothing_at_all() {
    let machine = Machine::new().expect("NU_SCRIPTS_DIR names a nu_scripts checkout");
    let mut session = machine.world.session();

    for line in [
        "ssh down 'cat ",
        "ssh down cat l",
        "ssh down l",
        "scp down:",
        "scp down:l",
    ] {
        assert!(complete(&mut session, line).is_empty(), "{line:?}");
    }
}

#[test]
#[ignore = "needs a nu_scripts checkout in NU_SCRIPTS_DIR"]
fn a_host_that_cannot_be_asked_says_why() {
    let machine = Machine::new().expect("NU_SCRIPTS_DIR names a nu_scripts checkout");
    let mut session = machine.world.session();

    for (line, message) in [
        (
            "ssh untrusted 'cat ",
            "untrusted's host key isn't trusted yet: connect once with ssh untrusted",
        ),
        (
            "ssh locked cat l",
            "locked needs a password or key that isn't loaded",
        ),
        ("scp slow:", "slow didn't answer"),
        // A host that says nothing has nothing to explain it by.
        ("ssh down 'cat ", "ssh to down failed"),
    ] {
        assert!(complete(&mut session, line).is_empty(), "{line:?}");
        assert_eq!(session.message(line).as_deref(), Some(message), "{line:?}");
    }
    // A host that answers has nothing to say.
    let line = format!("ssh {} web 'cat r", machine.config());
    assert!(!complete(&mut session, &line).is_empty());
    assert_eq!(session.message(&line), None);
}

#[test]
#[ignore = "needs a nu_scripts checkout in NU_SCRIPTS_DIR"]
fn scp_completes_host_paths_remotely_and_other_words_locally() {
    let machine = Machine::new().expect("NU_SCRIPTS_DIR names a nu_scripts checkout");
    let mut session = machine.world.session();
    let config = machine.config();

    let remote = complete(&mut session, &format!("scp {config} web:"));
    assert_eq!(
        sorted(&remote),
        [
            "`my notes.txt`",
            "docs/",
            "etc/",
            "remote-only.txt",
            "rustc-notes.md"
        ]
    );
    let deeper = complete(&mut session, &format!("scp {config} web:docs/"));
    assert_eq!(values(&deeper), ["docs/guide.md"]);

    // A host gets its colon, and no space after it.
    let hosts = complete(&mut session, &format!("scp {config} web"));
    let host = hosts.iter().find(|h| h.value == "web:").expect("the host");
    assert!(!host.append_whitespace);

    // A word that is a path is a local one.
    let local = complete(&mut session, "scp ./");
    assert!(
        local.iter().any(|c| c.value == "./local-only.txt"),
        "{:?}",
        values(&local)
    );
    let local = complete(&mut session, "rsync -a loc");
    assert!(
        local.iter().any(|c| c.value == "local-only.txt"),
        "{:?}",
        values(&local)
    );
    // rsync completes the same, over the remote shell it is told to use.
    let remote = complete(&mut session, "rsync -a -e 'ssh -p 22' web:et");
    assert_eq!(values(&remote).first(), Some(&"etc/"));
    assert!(remote.iter().all(|c| c.value != "local-only.txt"));
}
