use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, hash_map::Entry},
    sync::{
        Arc, Condvar, Mutex,
        mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError},
    },
};

#[cfg(not(target_family = "wasm"))]
use nu_utils::time::Instant;
#[cfg(not(target_family = "wasm"))]
use std::time::Duration;

use nu_system::{ForegroundChild, UnfreezeHandle, kill_with_descendants};

use crate::{PipelineData, Signals, shell_error};

use crate::JobId;

#[derive(Debug)]
pub struct Jobs {
    next_job_id: usize,

    // Frozen jobs in the order they were last frozen. Re-freezing a job keeps its
    // ID, so job IDs alone cannot determine which frozen job is most recent.
    frozen_job_ids: Vec<JobId>,
    jobs: HashMap<JobId, Job>,

    // Notified whenever jobs are removed from the table.
    job_removed: Arc<Condvar>,
}

impl Default for Jobs {
    fn default() -> Self {
        Self {
            next_job_id: 1,
            frozen_job_ids: Vec::new(),
            jobs: HashMap::default(),
            job_removed: Arc::default(),
        }
    }
}

impl Jobs {
    pub fn iter(&self) -> impl Iterator<Item = (JobId, &Job)> {
        self.jobs.iter().map(|(k, v)| (*k, v))
    }

    /// The id the next job added to the table will get. Ids only grow, so a job with a lower id
    /// was started before this call.
    pub fn next_id(&self) -> JobId {
        JobId::new(self.next_job_id)
    }

    /// Whether there are no tracked jobs (running or frozen).
    pub fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }

    /// Whether any job runs on a background thread. Frozen jobs don't count: they are stopped
    /// external processes and can't run nushell code, such as `commandline set-prompt`.
    pub fn has_thread_jobs(&self) -> bool {
        self.jobs.values().any(|job| matches!(job, Job::Thread(_)))
    }

    pub fn lookup(&self, id: JobId) -> Option<&Job> {
        self.jobs.get(&id)
    }

    pub fn lookup_mut(&mut self, id: JobId) -> Option<&mut Job> {
        self.jobs.get_mut(&id)
    }

    pub fn remove_job(&mut self, id: JobId) -> Option<Job> {
        self.frozen_job_ids.retain(|frozen_id| *frozen_id != id);
        let job = self.jobs.remove(&id);
        self.job_removed.notify_all();
        job
    }

    /// Notified whenever jobs are removed from the table. Wait on it with the guard of the mutex
    /// that holds this table.
    pub fn job_removed(&self) -> Arc<Condvar> {
        self.job_removed.clone()
    }

    pub fn add_job(&mut self, job: Job) -> JobId {
        let this_id = self.next_id();

        if let Job::Frozen(_) = job {
            self.frozen_job_ids.push(this_id);
        }

        self.jobs.insert(this_id, job);
        self.next_job_id += 1;

        this_id
    }

    pub fn most_recent_frozen_job_id(&self) -> Option<JobId> {
        self.frozen_job_ids.last().copied()
    }

    // this is useful when you want to remove a job from the list and add it back later
    pub fn add_job_with_id(&mut self, id: JobId, job: Job) -> Result<(), &'static str> {
        if let Entry::Vacant(e) = self.jobs.entry(id) {
            if let Job::Frozen(_) = job {
                self.frozen_job_ids.push(id);
            }
            e.insert(job);
            Ok(())
        } else {
            Err("job already exists")
        }
    }

    /// This function tries to forcefully kill a job from this job table,
    /// removes it from the job table. It always succeeds in removing the job
    /// from the table, but may fail in killing the job's active processes.
    pub fn kill_and_remove(&mut self, id: JobId) -> shell_error::io::Result<()> {
        if let Some(job) = self.jobs.get(&id) {
            let err = job.kill();

            self.remove_job(id);

            err?
        }

        Ok(())
    }

    /// This function tries to forcefully kill all the background jobs and
    /// removes all of them from the job table.
    ///
    /// It returns an error if any of the job killing attempts fails, but always
    /// succeeds in removing the jobs from the table.
    pub fn kill_all(&mut self) -> shell_error::io::Result<()> {
        self.frozen_job_ids.clear();

        let first_err = self
            .iter()
            .map(|(_, job)| job.kill().err())
            .fold(None, |acc, x| acc.or(x));

        self.jobs.clear();
        self.job_removed.notify_all();

        if let Some(err) = first_err {
            Err(err)
        } else {
            Ok(())
        }
    }
}

#[derive(Debug)]
pub enum Job {
    Thread(ThreadJob),
    Frozen(FrozenJob),
}

// A thread job represents a job that is currently executing as a background thread in nushell.
// This is an Arc-y type, cloning it does not uniquely clone the information of this particular
// job.

// Although rust's documentation does not document the acquire-release semantics of Mutex, this
// is a direct undocumentented requirement of its soundness, and is thus assumed by this
// implementaation.
// see issue https://github.com/rust-lang/rust/issues/126239.
#[derive(Clone, Debug)]
pub struct ThreadJob {
    signals: Signals,
    pids: Arc<Mutex<HashSet<u32>>>,
    description: Option<String>,
    auto_kill: bool,
    pub sender: Sender<Mail>,
}

impl ThreadJob {
    pub fn new(
        signals: Signals,
        description: Option<String>,
        auto_kill: bool,
        sender: Sender<Mail>,
    ) -> Self {
        ThreadJob {
            signals,
            pids: Arc::new(Mutex::new(HashSet::default())),
            sender,
            description,
            auto_kill,
        }
    }

    /// Spawn and register an external process while holding the PID lock.
    ///
    /// Shutdown must not finish between spawning the process and registering its PID: the
    /// shell could exit before the job thread gets a chance to kill the unregistered child.
    /// Returns `None` without spawning if the job has already been interrupted.
    pub fn try_spawn(
        &self,
        spawn: impl FnOnce() -> std::io::Result<ForegroundChild>,
    ) -> std::io::Result<Option<ForegroundChild>> {
        let mut pids = self.pids.lock().expect("PIDs lock was poisoned");
        if self.signals.interrupted() {
            return Ok(None);
        }

        let child = spawn()?;
        pids.insert(child.pid());
        Ok(Some(child))
    }

    /// Tries to add the provided pid to the active pid set of the current job.
    ///
    /// Returns true if the pid was added successfully, or false if the
    /// current job is interrupted.
    pub fn try_add_pid(&self, pid: u32) -> bool {
        let mut pids = self.pids.lock().expect("PIDs lock was poisoned");

        // note: this signals check must occur after the pids lock has been locked.
        if self.signals.interrupted() {
            false
        } else {
            pids.insert(pid);
            true
        }
    }

    pub fn collect_pids(&self) -> Vec<u32> {
        let lock = self.pids.lock().expect("PID lock was poisoned");

        lock.iter().copied().collect()
    }

    pub fn kill(&self) -> shell_error::io::Result<()> {
        // it's okay to make this interrupt outside of the mutex, since it has acquire-release
        // semantics.

        self.signals.trigger();

        let mut pids = self.pids.lock().expect("PIDs lock was poisoned");

        kill_with_descendants(pids.iter().copied())?;

        pids.clear();

        Ok(())
    }

    pub fn remove_pid(&self, pid: u32) {
        let mut pids = self.pids.lock().expect("PID lock was poisoned");

        pids.remove(&pid);
    }
}

impl Job {
    pub fn kill(&self) -> shell_error::io::Result<()> {
        match self {
            Job::Thread(thread_job) => thread_job.kill(),
            Job::Frozen(frozen_job) => frozen_job.kill(),
        }
    }

    pub fn description(&self) -> Option<&String> {
        match self {
            Job::Thread(thread_job) => thread_job.description.as_ref(),
            Job::Frozen(frozen_job) => frozen_job.description.as_ref(),
        }
    }

    pub fn is_auto_kill(&self) -> bool {
        match self {
            Job::Thread(job) => job.auto_kill,
            Job::Frozen(_) => false,
        }
    }

    pub fn assign_description(&mut self, description: Option<String>) {
        match self {
            Job::Thread(thread_job) => thread_job.description = description,
            Job::Frozen(frozen_job) => frozen_job.description = description,
        }
    }
}

#[derive(Debug)]
pub struct FrozenJob {
    pub unfreeze: UnfreezeHandle,
    pub description: Option<String>,
}

impl FrozenJob {
    pub fn kill(&self) -> shell_error::io::Result<()> {
        #[cfg(unix)]
        {
            // Each process of a frozen pipeline has its own job, but they share a process group.
            // So only kill this one. The processes it started end once the other entries are
            // gone too, since the stopped group is then orphaned and the kernel hangs it up.
            Ok(nu_system::kill_by_pid(self.unfreeze.pid() as i64)?)
        }

        // it doesn't happen outside unix.
        #[cfg(not(unix))]
        {
            Ok(())
        }
    }
}

/// Stores the information about the background job currently being executed by this thread, if any
#[derive(Clone, Debug)]
pub struct CurrentJob {
    pub id: JobId,

    /// The job the main thread spawned that this one descends from: `id` itself when the main
    /// thread spawned this job, the spawning job's `root` otherwise, and `JobId::ZERO` on the
    /// main thread.
    pub root: JobId,

    // The background thread job associated with this thread.
    // If None, it indicates this thread is currently the main job
    pub background_thread_job: Option<ThreadJob>,

    // note: although the mailbox is Mutex'd, it is only ever accessed
    // by the current job's threads
    pub mailbox: Arc<Mutex<Mailbox>>,
}

// The storage for unread messages
//
// Messages are initially sent over a mpsc channel,
// and may then be stored in a IgnoredMail struct when
// filtered out by a message tag.
#[derive(Debug)]
pub struct Mailbox {
    receiver: Receiver<Mail>,
    ignored_mail: IgnoredMail,
}

impl Mailbox {
    pub fn new(receiver: Receiver<Mail>) -> Self {
        Mailbox {
            receiver,
            ignored_mail: IgnoredMail::default(),
        }
    }

    #[cfg(not(target_family = "wasm"))]
    pub fn recv_timeout(
        &mut self,
        filter_tag: Option<FilterTag>,
        timeout: Duration,
    ) -> Result<PipelineData, RecvTimeoutError> {
        if let Some(value) = self.ignored_mail.pop(filter_tag) {
            Ok(value)
        } else {
            let mut waited_so_far = Duration::ZERO;
            let mut before = Instant::now();

            while waited_so_far < timeout {
                let (tag, value) = self
                    .receiver
                    .recv_timeout(timeout.checked_sub(waited_so_far).unwrap_or(Duration::ZERO))?;

                if filter_tag.is_none() || filter_tag == tag {
                    return Ok(value);
                } else {
                    self.ignored_mail.add((tag, value));
                    let now = Instant::now();
                    waited_so_far += now - before;
                    before = now;
                }
            }

            Err(RecvTimeoutError::Timeout)
        }
    }

    #[cfg(not(target_family = "wasm"))]
    pub fn try_recv(
        &mut self,
        filter_tag: Option<FilterTag>,
    ) -> Result<PipelineData, TryRecvError> {
        if let Some(value) = self.ignored_mail.pop(filter_tag) {
            Ok(value)
        } else {
            loop {
                let (tag, value) = self.receiver.try_recv()?;

                if filter_tag.is_none() || filter_tag == tag {
                    return Ok(value);
                } else {
                    self.ignored_mail.add((tag, value));
                }
            }
        }
    }

    pub fn clear(&mut self) {
        self.ignored_mail.clear();

        while self.receiver.try_recv().is_ok() {}
    }
}

// A data structure used to store messages which were received, but currently ignored by a tag filter
// messages are added and popped in a first-in-first-out matter.
#[derive(Default, Debug)]
struct IgnoredMail {
    next_id: usize,
    messages: BTreeMap<usize, Mail>,
    by_tag: HashMap<FilterTag, BTreeSet<usize>>,
}

pub type FilterTag = u64;
pub type Mail = (Option<FilterTag>, PipelineData);

impl IgnoredMail {
    pub fn add(&mut self, (tag, value): Mail) {
        let id = self.next_id;
        self.next_id += 1;

        self.messages.insert(id, (tag, value));

        if let Some(tag) = tag {
            self.by_tag.entry(tag).or_default().insert(id);
        }
    }

    pub fn pop(&mut self, tag: Option<FilterTag>) -> Option<PipelineData> {
        if let Some(tag) = tag {
            self.pop_oldest_with_tag(tag)
        } else {
            self.pop_oldest()
        }
    }

    pub fn clear(&mut self) {
        self.messages.clear();
        self.by_tag.clear();
    }

    fn pop_oldest(&mut self) -> Option<PipelineData> {
        let (id, (tag, value)) = self.messages.pop_first()?;

        if let Some(tag) = tag
            && let Entry::Occupied(mut occupied_entry) = self.by_tag.entry(tag)
        {
            occupied_entry.get_mut().remove(&id);
            if occupied_entry.get().is_empty() {
                occupied_entry.remove();
            }
        }

        Some(value)
    }

    fn pop_oldest_with_tag(&mut self, tag: FilterTag) -> Option<PipelineData> {
        let ids = self.by_tag.get_mut(&tag)?;

        let id = ids.pop_first()?;

        if ids.is_empty() {
            self.by_tag.remove(&tag);
        }

        Some(self.messages.remove(&id)?.1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{atomic::AtomicBool, mpsc};

    #[test]
    fn has_thread_jobs_tracks_thread_jobs() {
        let (sender, _) = mpsc::channel();
        let signals = Signals::new(Arc::new(AtomicBool::new(false)));
        let mut jobs = Jobs::default();
        assert!(!jobs.has_thread_jobs());

        let id = jobs.add_job(Job::Thread(ThreadJob::new(signals, None, false, sender)));
        assert!(jobs.has_thread_jobs());

        jobs.remove_job(id);
        assert!(!jobs.has_thread_jobs());
    }

    #[test]
    fn interrupted_job_does_not_spawn() {
        let (sender, _) = mpsc::channel();
        let signals = Signals::new(Arc::new(AtomicBool::new(false)));
        let job = ThreadJob::new(signals.clone(), None, false, sender);
        signals.trigger();

        let child = job.try_spawn(|| panic!("interrupted job must not spawn"));
        assert!(child.unwrap().is_none());
    }

    #[test]
    fn spawned_process_is_registered_before_returning() {
        let (sender, _) = mpsc::channel();
        let signals = Signals::new(Arc::new(AtomicBool::new(false)));
        let job = ThreadJob::new(signals, None, false, sender);
        // Listing this test binary's tests needs no platform-specific executable, and the
        // child terminates by itself if an assertion fails.
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .arg("--list")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let mut child = job
            .try_spawn(|| {
                #[cfg(unix)]
                {
                    ForegroundChild::spawn(command, false, true, &Arc::default())
                }
                #[cfg(not(unix))]
                {
                    ForegroundChild::spawn(command)
                }
            })
            .unwrap()
            .unwrap();

        assert!(job.collect_pids().contains(&child.pid()));
        child.wait().unwrap();
        job.remove_pid(child.pid());
        assert!(job.collect_pids().is_empty());
    }

    #[test]
    fn spawn_holds_pid_lock_until_registration() {
        let (sender, _) = mpsc::channel();
        let signals = Signals::new(Arc::new(AtomicBool::new(false)));
        let job = ThreadJob::new(signals, None, false, sender);
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();

        std::thread::scope(|scope| {
            let job = &job;
            let spawning = scope.spawn(move || {
                job.try_spawn(|| {
                    started_tx.send(()).unwrap();
                    release_rx.recv_timeout(Duration::from_secs(30)).unwrap();
                    Err(std::io::Error::other("test spawn failure"))
                })
            });

            started_rx.recv_timeout(Duration::from_secs(30)).unwrap();
            // kill() takes this same lock after triggering the signals, so it cannot finish
            // while an external is being spawned but has not yet registered its PID.
            let locked = job.pids.try_lock().is_err();
            release_tx.send(()).unwrap();
            assert!(spawning.join().unwrap().is_err());
            assert!(locked, "shutdown can race with process creation");
        });

        job.kill().unwrap();
        assert!(job.collect_pids().is_empty());
    }
}
