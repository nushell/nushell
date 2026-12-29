use crate::process::{ProcessInfo, command_line};
use crate::unix::UserNames;
use log::info;
use nu_utils::time::Instant;
use procfs::process::{Process, Stat, Status};
use procfs::{FromBufRead, ProcResult, WithCurrentSystemInfo};
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::mem::MaybeUninit;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::Path;
use std::thread;
use std::time::{Duration, SystemTime};

/// The kernel keeps at most this many bytes of a process name (`TASK_COMM_LEN - 1`).
const COMM_MAX_LEN: usize = 15;

/// One reading of the CPU time a process has used.
struct CpuSample {
    /// Process start time in clock ticks since boot, to detect a reused pid.
    starttime: u64,
    /// `utime + stime` from `/proc/<pid>/stat`, in clock ticks (usually 10ms each).
    ticks: u64,
    /// The process's CPU-time clock. `None` when the kernel can't read it.
    clock: Option<Duration>,
}

impl CpuSample {
    fn read(stat: &Stat) -> Self {
        Self {
            starttime: stat.starttime,
            ticks: stat.utime + stat.stime,
            clock: process_cpu_time(stat.pid),
        }
    }

    /// CPU time used between `prev` and `self`, or `None` if they are different processes.
    fn since(&self, prev: &CpuSample) -> Option<Duration> {
        if self.starttime != prev.starttime {
            return None;
        }
        if let (Some(curr), Some(prev)) = (self.clock, prev.clock) {
            return Some(curr.saturating_sub(prev));
        }
        let ticks = self.ticks.saturating_sub(prev.ticks);
        Some(Duration::from_secs_f64(
            ticks as f64 / procfs::ticks_per_second() as f64,
        ))
    }
}

/// Reads the CPU time a process has used from its CPU-time clock.
///
/// `/proc/<pid>/stat` counts CPU time in clock ticks, which is too coarse for a 100ms sample: a
/// process could only ever show 0%, 10%, 20%... The clock counts nanoseconds and, like `stat`,
/// includes the time of threads that have exited. Linux lets any process read the CPU-time
/// clock of any other process.
fn process_cpu_time(pid: i32) -> Option<Duration> {
    // The id `clock_getcpuclockid(3)` returns for `pid`: the kernel's
    // `MAKE_PROCESS_CPUCLOCK(pid, CPUCLOCK_SCHED)`, which glibc, musl and bionic all compute
    // this way. Calling `clock_getcpuclockid` would cost another syscall to validate the id,
    // and Android only has it from API level 23.
    let clock: libc::clockid_t = (!pid << 3) | 2;
    let mut time = MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: `time` is valid for `clock_gettime` to write a `timespec` to.
    if unsafe { libc::clock_gettime(clock, time.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: `clock_gettime` succeeded, so it filled in `time`.
    let time = unsafe { time.assume_init() };
    Some(Duration::new(
        time.tv_sec.try_into().ok()?,
        time.tv_nsec.try_into().ok()?,
    ))
}

/// Reads `/proc/<pid>/status`. The kernel writes the process name into it as raw bytes, which
/// aren't valid UTF-8 when the name was cut in the middle of a character, and procfs rejects
/// the whole file then, so decode it lossily first.
fn read_status(proc: &Process) -> ProcResult<Status> {
    let mut buf = Vec::new();
    proc.open_relative("status")?.read_to_end(&mut buf)?;
    Status::from_buf_read(String::from_utf8_lossy(&buf).as_bytes())
}

/// Reads `/proc/<pid>/environ` as `KEY=value` strings in their original order.
fn read_environ(proc: &Process) -> ProcResult<Vec<String>> {
    let mut buf = Vec::new();
    proc.open_relative("environ")?.read_to_end(&mut buf)?;
    Ok(crate::unix::split_nul(&buf))
}

/// Reads the process name from `/proc/<pid>/comm` as raw bytes. `Stat` decodes it lossily, which
/// makes any two characters the kernel cut look the same.
fn read_comm(proc: &Process) -> ProcResult<Vec<u8>> {
    let mut buf = Vec::new();
    proc.open_relative("comm")?.read_to_end(&mut buf)?;
    if buf.last() == Some(&b'\n') {
        buf.pop();
    }
    Ok(buf)
}

/// Lists every process, measuring CPU usage over `interval`. When `long` is false, the details
/// only `ps --long` shows aren't read, so they are `None`. The command line and executable are
/// still read when the name needs them.
///
/// The executable, I/O counts, working directory and environment are only readable for the
/// current user's processes (or as root).
pub fn collect_proc(interval: Duration, long: bool) -> Vec<ProcessInfo> {
    let mut base_procs = Vec::new();

    // Take an initial snapshot of CPU usage, so we can calculate changes over time. Only keep
    // the pid: holding every `Process` open across the sleep can exhaust file descriptors.
    if let Ok(all_proc) = procfs::process::all_processes() {
        for proc in all_proc.flatten() {
            let sample = proc.stat().ok().map(|stat| CpuSample::read(&stat));
            base_procs.push((proc.pid(), sample, Instant::now()));
        }
    }

    // wait a bit...
    thread::sleep(interval);

    // now get process info again, build up results
    let mut user_names = UserNames::default();
    let mut tty_names = long.then(TtyNames::load);
    base_procs
        .into_iter()
        .filter_map(|(pid, prev_sample, prev_time)| {
            let Some((proc, stat)) = Process::new(pid)
                .and_then(|proc| proc.stat().map(|stat| (proc, stat)))
                .ok()
            else {
                info!(
                    "failed to retrieve info for pid={pid}, process probably died between snapshots"
                );
                return None;
            };
            let curr_sample = CpuSample::read(&stat);
            let interval = Instant::now().saturating_duration_since(prev_time);
            let cpu_usage = prev_sample
                .and_then(|prev| curr_sample.since(&prev))
                .map(|used| used.as_secs_f64() * 100.0 / interval.as_secs_f64());

            let status = read_status(&proc).ok();
            // The name restores a name the kernel cut short from the command line or executable.
            // It can be longer than the limit: procfs decodes part of a character as U+FFFD.
            let read_paths = long || stat.comm.len() >= COMM_MAX_LEN;
            let cmdline = read_paths.then(|| proc.cmdline().ok()).flatten();
            let exe = read_paths.then(|| proc.exe().ok()).flatten();
            let argv0 = cmdline.as_ref().and_then(|cmd| cmd.first()).map(Path::new);
            let name = read_paths
                .then(|| read_comm(&proc).ok())
                .flatten()
                .map(|comm| untruncated_name(&comm, [argv0, exe.as_deref()]))
                .unwrap_or_else(|| stat.comm.clone());
            let io = long.then(|| proc.io().ok()).flatten();
            let ticks = stat.utime + stat.stime;

            Some(ProcessInfo {
                pid,
                ppid: stat.ppid,
                name,
                // Kernel threads like kworker/0:0 have an empty command line.
                command: cmdline.filter(|_| long).and_then(|cmd| command_line(&cmd)),
                exe: exe.map(|exe| exe.display().to_string()),
                user: status
                    .as_ref()
                    .and_then(|status| user_names.get(status.euid)),
                user_id: status.as_ref().map(|status| status.euid),
                status: Some(process_status(stat.state)),
                cpu_usage,
                cpu_time: Some(Duration::from_secs_f64(
                    ticks as f64 / procfs::ticks_per_second() as f64,
                )),
                mem_size: Some(stat.rss_bytes().get()),
                virtual_size: Some(stat.vsize),
                // Resident memory that isn't shared with other processes (`RssAnon`)
                private_size: status
                    .as_ref()
                    .and_then(|status| status.rssanon)
                    .map(|kib| kib.saturating_mul(1024)),
                disk_read: io.as_ref().map(|io| io.read_bytes),
                disk_written: io.as_ref().map(|io| io.write_bytes),
                start_time: stat.starttime().get().ok().map(SystemTime::from),
                process_group_id: Some(stat.pgrp),
                session_id: Some(stat.session.into()),
                tty: tty_names.as_mut().and_then(|ttys| ttys.get(stat.tty_nr)),
                // The kernel's scheduling priority
                priority: Some(stat.priority),
                nice: Some(stat.nice),
                thread_count: Some(stat.num_threads),
                cwd: long
                    .then(|| proc.cwd().ok())
                    .flatten()
                    .map(|cwd| cwd.display().to_string()),
                environ: long.then(|| read_environ(&proc).ok()).flatten(),
            })
        })
        .collect()
}

/// One entry from `/proc/tty/drivers`, mapping a major/minor range to a device path prefix.
#[derive(Debug, PartialEq, Eq)]
struct TtyDriver {
    prefix: String,
    major: u32,
    minor_start: u32,
    minor_end: u32,
}

/// Resolves `/proc/<pid>/stat` `tty_nr` values to device names (such as `pts/0` or `tty1`),
/// caching each `tty_nr` for the duration of one `collect_proc` call.
struct TtyNames {
    drivers: Vec<TtyDriver>,
    cache: HashMap<i32, Option<String>>,
}

impl TtyNames {
    fn load() -> Self {
        let drivers = fs::read_to_string("/proc/tty/drivers")
            .map(|contents| parse_tty_drivers(&contents))
            .unwrap_or_default();
        Self {
            drivers,
            cache: HashMap::new(),
        }
    }

    fn get(&mut self, tty_nr: i32) -> Option<String> {
        if tty_nr == 0 {
            return None;
        }
        self.cache
            .entry(tty_nr)
            .or_insert_with(|| {
                let (major, minor) = decode_rdev(u64::from(tty_nr as u32));
                resolve_tty_with(major, minor, &self.drivers, |path| {
                    matches_char_device(path, major, minor)
                })
            })
            .clone()
    }
}

/// Decodes a Linux `dev_t` (both 64-bit `st_rdev` and zero-extended 32-bit `tty_nr`) into
/// `(major, minor)` device numbers.
fn decode_rdev(dev: u64) -> (u32, u32) {
    let major = (((dev >> 32) & 0xffff_f000) | ((dev >> 8) & 0x0000_0fff)) as u32;
    let minor = (((dev >> 12) & 0xffff_ff00) | (dev & 0x0000_00ff)) as u32;
    (major, minor)
}

/// Parses `/proc/tty/drivers` lines of the form:
/// `<driver_name> <dev_prefix> <major> <minor[-minor]> <type>`.
fn parse_tty_drivers(contents: &str) -> Vec<TtyDriver> {
    contents
        .lines()
        .filter_map(|line| {
            // Parse from the right so driver names containing spaces still parse cleanly.
            let mut fields = line.split_whitespace().rev();
            let _kind = fields.next()?;
            let range = fields.next()?;
            let major = fields.next()?.parse::<u32>().ok()?;
            let prefix = fields.next()?;
            // Ensure there is a driver name field before the prefix.
            fields.next()?;

            let prefix = prefix.trim_end_matches("%d").trim_end_matches('/');
            if !prefix.starts_with('/') {
                return None;
            }

            let (minor_start, minor_end) = match range.split_once('-') {
                Some((start, end)) => (start.parse::<u32>().ok()?, end.parse::<u32>().ok()?),
                None => {
                    let minor = range.parse::<u32>().ok()?;
                    (minor, minor)
                }
            };

            Some(TtyDriver {
                prefix: prefix.to_string(),
                major,
                minor_start,
                minor_end,
            })
        })
        .collect()
}

/// Returns true when `path` exists as a character device with the given `(major, minor)`.
fn matches_char_device(path: &str, major: u32, minor: u32) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    meta.file_type().is_char_device() && decode_rdev(meta.rdev()) == (major, minor)
}

fn strip_dev_prefix(path: &str) -> String {
    path.strip_prefix("/dev/")
        .filter(|rest| !rest.is_empty())
        .unwrap_or(path)
        .to_string()
}

/// Fallback candidate path for standard Linux TTY major numbers when `/proc/tty/drivers` is
/// unavailable or lists a legacy devfs path (such as `/dev/vc/0` instead of `/dev/tty0`).
fn well_known_tty_path(major: u32, minor: u32) -> Option<String> {
    match major {
        4 if minor < 64 => Some(format!("/dev/tty{minor}")),
        4 => Some(format!("/dev/ttyS{}", minor - 64)),
        5 if minor == 0 => Some("/dev/tty".to_string()),
        5 if minor == 1 => Some("/dev/console".to_string()),
        136..=143 => {
            let pty = ((major - 136) * 256).checked_add(minor)?;
            Some(format!("/dev/pts/{pty}"))
        }
        _ => None,
    }
}

/// Resolves `(major, minor)` to a TTY name relative to `/dev/` using `drivers` and a device
/// verification predicate.
fn resolve_tty_with(
    major: u32,
    minor: u32,
    drivers: &[TtyDriver],
    matches_device: impl Fn(&str) -> bool,
) -> Option<String> {
    for driver in drivers {
        if driver.major != major || !(driver.minor_start..=driver.minor_end).contains(&minor) {
            continue;
        }

        let offset = minor - driver.minor_start;
        // Try `offset` first (`pts/0`, `ttyS0`, `hvc0`), then raw `minor` when they differ
        // (`tty1`..`tty63` where `minor_start` is 1), and finally the bare prefix (`console`,
        // `tty`, `vc/0`).
        let indices: &[u32] = if offset == minor {
            &[offset]
        } else {
            &[offset, minor]
        };
        for &idx in indices {
            let nested = format!("{}/{idx}", driver.prefix);
            if matches_device(&nested) {
                return Some(strip_dev_prefix(&nested));
            }
            let flat = format!("{}{idx}", driver.prefix);
            if matches_device(&flat) {
                return Some(strip_dev_prefix(&flat));
            }
        }

        if matches_device(&driver.prefix) {
            return Some(strip_dev_prefix(&driver.prefix));
        }
    }

    if let Some(candidate) = well_known_tty_path(major, minor)
        && matches_device(&candidate)
    {
        return Some(strip_dev_prefix(&candidate));
    }

    None
}

/// Returns the file name of the first path (argv[0], then the executable) whose first 15 bytes
/// match `comm`. Returns `comm` decoded lossily if there is none.
fn untruncated_name<'a>(comm: &[u8], paths: impl IntoIterator<Item = Option<&'a Path>>) -> String {
    paths
        .into_iter()
        .flatten()
        .filter_map(|path| path.file_name()?.to_str())
        .find(|name| name.as_bytes().get(..COMM_MAX_LEN) == Some(comm))
        .map(str::to_string)
        .unwrap_or_else(|| String::from_utf8_lossy(comm).into_owned())
}

/// Names the state letter in `/proc/<pid>/stat`.
fn process_status(state: char) -> &'static str {
    match state {
        'S' => "Sleeping",
        'R' => "Running",
        'D' => "Disk sleep",
        'Z' => "Zombie",
        'T' => "Stopped",
        't' => "Tracing",
        'X' => "Dead",
        'x' => "Dead",
        'K' => "Wakekill",
        'W' => "Waking",
        'P' => "Parked",
        'I' => "Idle",
        _ => "Unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::{
        COMM_MAX_LEN, TtyDriver, TtyNames, decode_rdev, parse_tty_drivers, resolve_tty_with,
        untruncated_name,
    };
    use std::path::Path;

    const SAMPLE_TTY_DRIVERS: &str = "\
/dev/tty             /dev/tty        5       0 system:/dev/tty
/dev/console         /dev/console    5       1 system:console
/dev/ptmx            /dev/ptmx       5       2 system
/dev/vc/0            /dev/vc/0       4       0 system:vtmaster
hvc                  /dev/hvc      229 0-7 system
serial               /dev/ttyS       4      64 serial
pty_slave            /dev/pts      136 0-1048575 pty:slave
pty_master           /dev/ptm      128 0-1048575 pty:master
unknown              /dev/tty        4 1-63 console
";

    #[test]
    fn decode_rdev_extracts_major_and_minor() {
        // 32-bit `tty_nr` values from `/proc/<pid>/stat` (Linux `new_encode_dev`).
        assert_eq!(decode_rdev(0), (0, 0));
        assert_eq!(decode_rdev(u64::from(34816_i32 as u32)), (136, 0)); // pts/0
        assert_eq!(decode_rdev(u64::from(34821_i32 as u32)), (136, 5)); // pts/5
        assert_eq!(decode_rdev(u64::from(1025_i32 as u32)), (4, 1)); // tty1
        assert_eq!(decode_rdev(u64::from(1088_i32 as u32)), (4, 64)); // ttyS0
        assert_eq!(decode_rdev(u64::from(1281_i32 as u32)), (5, 1)); // console
        assert_eq!(decode_rdev(u64::from(58624_i32 as u32)), (229, 0)); // hvc0

        // High minor numbers occupy bits 20..32 (including bit 31, so `tty_nr` is negative as i32).
        let encoded_256: u32 = (136 << 8) | (256 << 12);
        assert_eq!(decode_rdev(u64::from(encoded_256)), (136, 256));
        let encoded_high_minor: i32 = ((136_u32 << 8) | (0x80000_u32 << 12)) as i32;
        assert!(encoded_high_minor < 0);
        assert_eq!(
            decode_rdev(u64::from(encoded_high_minor as u32)),
            (136, 0x80000)
        );

        // Cross-check against libc's `major`/`minor` including 64-bit `dev_t` values.
        #[cfg(target_os = "linux")]
        for (major, minor) in [
            (0_u32, 0_u32),
            (4, 1),
            (4, 64),
            (5, 1),
            (136, 0),
            (136, 300),
            (136, 524_288),
            (4095, 1_048_575),
            (5000, 2_000_000),
        ] {
            let dev = libc::makedev(major, minor);
            assert_eq!(
                decode_rdev(dev),
                (libc::major(dev), libc::minor(dev)),
                "mismatch for ({major}, {minor})"
            );
        }
    }

    #[test]
    fn parse_tty_drivers_handles_standard_and_edge_cases() {
        let input = format!(
            "{SAMPLE_TTY_DRIVERS}\
             legacy_devfs         /dev/tts/%d     4 64-95 serial\n\
             custom tty driver    /dev/ttyX     240 0-3 serial\n\
             \n\
             malformed line\n\
             no_slash             dev/ttyY      241 0-1 serial\n\
             bad_major            /dev/ttyZ     abc 0-1 serial\n"
        );
        let drivers = parse_tty_drivers(&input);

        assert_eq!(
            drivers,
            vec![
                TtyDriver {
                    prefix: "/dev/tty".into(),
                    major: 5,
                    minor_start: 0,
                    minor_end: 0,
                },
                TtyDriver {
                    prefix: "/dev/console".into(),
                    major: 5,
                    minor_start: 1,
                    minor_end: 1,
                },
                TtyDriver {
                    prefix: "/dev/ptmx".into(),
                    major: 5,
                    minor_start: 2,
                    minor_end: 2,
                },
                TtyDriver {
                    prefix: "/dev/vc/0".into(),
                    major: 4,
                    minor_start: 0,
                    minor_end: 0,
                },
                TtyDriver {
                    prefix: "/dev/hvc".into(),
                    major: 229,
                    minor_start: 0,
                    minor_end: 7,
                },
                TtyDriver {
                    prefix: "/dev/ttyS".into(),
                    major: 4,
                    minor_start: 64,
                    minor_end: 64,
                },
                TtyDriver {
                    prefix: "/dev/pts".into(),
                    major: 136,
                    minor_start: 0,
                    minor_end: 1_048_575,
                },
                TtyDriver {
                    prefix: "/dev/ptm".into(),
                    major: 128,
                    minor_start: 0,
                    minor_end: 1_048_575,
                },
                TtyDriver {
                    prefix: "/dev/tty".into(),
                    major: 4,
                    minor_start: 1,
                    minor_end: 63,
                },
                TtyDriver {
                    prefix: "/dev/tts".into(),
                    major: 4,
                    minor_start: 64,
                    minor_end: 95,
                },
                TtyDriver {
                    prefix: "/dev/ttyX".into(),
                    major: 240,
                    minor_start: 0,
                    minor_end: 3,
                },
            ]
        );
    }

    #[test]
    fn resolve_tty_matches_drivers_and_fallbacks() {
        let drivers = parse_tty_drivers(SAMPLE_TTY_DRIVERS);

        // Simulated `/dev` device table: path -> (major, minor).
        let devices: &[(&str, (u32, u32))] = &[
            ("/dev/tty", (5, 0)),
            ("/dev/console", (5, 1)),
            ("/dev/tty0", (4, 0)),
            ("/dev/tty1", (4, 1)),
            ("/dev/tty2", (4, 2)),
            ("/dev/ttyS0", (4, 64)),
            ("/dev/hvc0", (229, 0)),
            ("/dev/pts/0", (136, 0)),
            ("/dev/pts/42", (136, 42)),
            ("/dev/pts/300", (136, 300)),
            ("/dev/pts/261", (137, 5)),
        ];
        let matcher = |major: u32, minor: u32| {
            move |path: &str| {
                devices
                    .iter()
                    .any(|(dev_path, dev_num)| *dev_path == path && *dev_num == (major, minor))
            }
        };

        // Pseudo-terminals.
        assert_eq!(
            resolve_tty_with(136, 0, &drivers, matcher(136, 0)).as_deref(),
            Some("pts/0")
        );
        assert_eq!(
            resolve_tty_with(136, 42, &drivers, matcher(136, 42)).as_deref(),
            Some("pts/42")
        );
        assert_eq!(
            resolve_tty_with(136, 300, &drivers, matcher(136, 300)).as_deref(),
            Some("pts/300")
        );

        // Virtual consoles: `unknown /dev/tty 4 1-63` must resolve (4, 1) to `tty1`, not `tty0`.
        assert_eq!(
            resolve_tty_with(4, 1, &drivers, matcher(4, 1)).as_deref(),
            Some("tty1")
        );
        assert_eq!(
            resolve_tty_with(4, 2, &drivers, matcher(4, 2)).as_deref(),
            Some("tty2")
        );

        // Single-minor serial driver `serial /dev/ttyS 4 64` still resolves to `ttyS0`.
        assert_eq!(
            resolve_tty_with(4, 64, &drivers, matcher(4, 64)).as_deref(),
            Some("ttyS0")
        );

        // Hypervisor console, system console, and /dev/tty.
        assert_eq!(
            resolve_tty_with(229, 0, &drivers, matcher(229, 0)).as_deref(),
            Some("hvc0")
        );
        assert_eq!(
            resolve_tty_with(5, 1, &drivers, matcher(5, 1)).as_deref(),
            Some("console")
        );
        assert_eq!(
            resolve_tty_with(5, 0, &drivers, matcher(5, 0)).as_deref(),
            Some("tty")
        );

        // `/dev/vc/0` doesn't exist, so well-known fallback resolves `(4, 0)` to `tty0`.
        assert_eq!(
            resolve_tty_with(4, 0, &drivers, matcher(4, 0)).as_deref(),
            Some("tty0")
        );

        // Well-known fallback also works when `/proc/tty/drivers` is unavailable.
        assert_eq!(
            resolve_tty_with(136, 0, &[], matcher(136, 0)).as_deref(),
            Some("pts/0")
        );
        assert_eq!(
            resolve_tty_with(137, 5, &[], matcher(137, 5)).as_deref(),
            Some("pts/261")
        );
        assert_eq!(
            resolve_tty_with(4, 1, &[], matcher(4, 1)).as_deref(),
            Some("tty1")
        );
        assert_eq!(
            resolve_tty_with(4, 64, &[], matcher(4, 64)).as_deref(),
            Some("ttyS0")
        );
        assert_eq!(
            resolve_tty_with(5, 1, &[], matcher(5, 1)).as_deref(),
            Some("console")
        );

        // Missing device node returns `None`.
        assert_eq!(resolve_tty_with(136, 99, &drivers, matcher(136, 99)), None);

        // `tty_nr == 0` always returns `None`.
        let mut names = TtyNames {
            drivers,
            cache: std::collections::HashMap::new(),
        };
        assert_eq!(names.get(0), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn collect_proc_reports_controlling_tty() {
        use super::collect_proc;
        use nix::{
            errno::Errno,
            fcntl::{FcntlArg::F_SETFD, FdFlag, fcntl},
            pty::openpty,
            unistd::setsid,
        };
        use std::{
            fs,
            os::{fd::AsRawFd, unix::process::CommandExt},
            process::{Command, Stdio},
            time::Duration,
        };

        let pty = openpty(None, None).expect("openpty should succeed");
        for fd in [&pty.master, &pty.slave] {
            fcntl(fd, F_SETFD(FdFlag::FD_CLOEXEC)).expect("set FD_CLOEXEC");
        }
        let slave_path = fs::read_link(format!("/proc/self/fd/{}", pty.slave.as_raw_fd()))
            .expect("readlink slave pty fd");
        let slave_path = slave_path.to_string_lossy();
        let expected_tty = slave_path.strip_prefix("/dev/").unwrap_or(&slave_path);

        let mut with_tty_cmd = Command::new("cat");
        with_tty_cmd
            .stdin(pty.slave)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: only create a new session and acquire the controlling terminal before exec.
        unsafe {
            with_tty_cmd.pre_exec(|| {
                setsid()?;
                Errno::result(libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as _, 0))?;
                Ok(())
            });
        }
        let mut with_tty = with_tty_cmd.spawn().expect("spawn cat with tty");
        drop(with_tty_cmd);

        let mut without_tty_cmd = Command::new("cat");
        without_tty_cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: only detach from any controlling terminal in a new session before exec.
        unsafe {
            without_tty_cmd.pre_exec(|| {
                setsid()?;
                Ok(())
            });
        }
        let mut without_tty = without_tty_cmd.spawn().expect("spawn cat without tty");

        let long_procs = collect_proc(Duration::ZERO, true);
        let short_procs = collect_proc(Duration::ZERO, false);

        let with_tty_pid = with_tty.id() as i32;
        let without_tty_pid = without_tty.id() as i32;

        // Clean up children and PTY before asserting so failures don't leak processes.
        let _ = with_tty.kill();
        let _ = with_tty.wait();
        let _ = without_tty.kill();
        let _ = without_tty.wait();
        drop(pty.master);

        let with_tty_long = long_procs
            .iter()
            .find(|p| p.pid() == with_tty_pid)
            .expect("child with tty should appear in long listing");
        assert_eq!(with_tty_long.tty(), Some(expected_tty));

        let with_tty_short = short_procs
            .iter()
            .find(|p| p.pid() == with_tty_pid)
            .expect("child with tty should appear in short listing");
        assert_eq!(with_tty_short.tty(), None);

        let without_tty_long = long_procs
            .iter()
            .find(|p| p.pid() == without_tty_pid)
            .expect("child without tty should appear in long listing");
        assert_eq!(without_tty_long.tty(), None);
    }

    #[test]
    fn untruncated_name_restores_cut_names() {
        let argv0 = Path::new("/usr/libexec/gnome-shell-calendar-server");
        assert_eq!(
            untruncated_name(b"gnome-shell-cal", [Some(argv0), None]),
            "gnome-shell-calendar-server"
        );
        // argv[0] rewritten by the process: fall back to the executable.
        let exe = Path::new("/usr/lib/systemd/systemd-journald");
        assert_eq!(
            untruncated_name(
                b"systemd-journal",
                [Some(Path::new("journald: main")), Some(exe)]
            ),
            "systemd-journald"
        );
    }

    #[test]
    fn untruncated_name_restores_split_utf8() {
        // The kernel keeps three, two or one byte of the last character.
        for name in [
            "abcdefghijkl😀",
            "abcdefghijklm€-extra",
            "abcdefghijklmnö-long",
        ] {
            let comm = &name.as_bytes()[..COMM_MAX_LEN];
            assert_eq!(untruncated_name(comm, [Some(Path::new(name)), None]), name);
        }
    }

    #[test]
    fn untruncated_name_compares_raw_bytes_across_split_utf8() {
        // Different trailing cut bytes must not match just because both decode to U+FFFD.
        let renamed = &"a进程管理员".as_bytes()[..COMM_MAX_LEN];
        assert_eq!(
            untruncated_name(renamed, [Some(Path::new("a进程管理器")), None]),
            String::from_utf8_lossy(renamed)
        );
    }

    #[test]
    fn untruncated_name_keeps_names_that_were_not_cut() {
        // Short names are never cut, even when argv[0] differs.
        assert_eq!(
            untruncated_name(b"bash", [Some(Path::new("-bash")), None]),
            "bash"
        );
        // A 15 byte name that no path extends stays as it is.
        assert_eq!(
            untruncated_name(b"abcdefghijklmno", [Some(Path::new("/bin/other")), None]),
            "abcdefghijklmno"
        );
    }
}
