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

#[cfg(unix)]
use nu_system::{ExitStatus, ForegroundGuard, ForegroundState};

#[cfg(unix)]
type ResumeSender = Sender<std::io::Result<(Option<ExitStatus>, Vec<JobId>)>>;

/// Only the children's original waiters can remove members from this barrier.
/// The unfreezing command owns a terminal guard, never a wait right.
#[cfg(unix)]
#[derive(Debug)]
struct Resume {
    group: i32,
    foreground: bool,
    // Held by a joining spawn or the group leader's consuming waiter.
    // Once the leader stops or exits this batch cannot admit more joins.
    anchor: Option<Arc<Mutex<bool>>>,
    // Stopping is reversible while another member still runs. Keep the
    // original membership until exit so a later CONT can rejoin the barrier.
    pending: HashSet<u32>,
    stopped: HashSet<u32>,
    observed: HashSet<u32>,
    checking_since: Option<Instant>,
    selected: u32,
    status: Option<ExitStatus>,
    owner: Option<ThreadJob>,
    // First stops registered after admission have their own announcement.
    first_new_id: usize,
    done: ResumeSender,
    failed: bool,
}

#[cfg(unix)]
impl Resume {
    fn contains(&self, pid: u32) -> bool {
        self.pending.contains(&pid) || self.stopped.contains(&pid)
    }
}

#[derive(Debug)]
pub struct Jobs {
    #[cfg(unix)]
    managed: HashMap<u32, UnfreezeHandle>,
    // Job IDs never repeat. Remember exceptional ownership losses without
    // retaining a stale PID that kill or unfreeze might later signal.
    #[cfg(unix)]
    lost_waits: HashSet<JobId>,
    #[cfg(unix)]
    resumes: Vec<Resume>,
    #[cfg(unix)]
    uncertain: HashSet<u32>,
    next_job_id: usize,

    // Frozen jobs in the order they were last frozen. Re-freezing a job keeps its
    // ID, so job IDs alone cannot determine which frozen job is most recent.
    frozen_job_ids: Vec<JobId>,
    jobs: HashMap<JobId, Job>,

    // Notified on removal or when a managed external stops or continues.
    job_removed: Arc<Condvar>,
}

impl Default for Jobs {
    fn default() -> Self {
        Self {
            #[cfg(unix)]
            managed: HashMap::new(),
            #[cfg(unix)]
            lost_waits: HashSet::new(),
            #[cfg(unix)]
            resumes: Vec::new(),
            #[cfg(unix)]
            uncertain: HashSet::new(),
            next_job_id: 1,
            frozen_job_ids: Vec::new(),
            jobs: HashMap::default(),
            job_removed: Arc::default(),
        }
    }
}

impl Jobs {
    #[cfg(unix)]
    pub(crate) fn track(&mut self, handle: UnfreezeHandle) {
        self.managed.insert(handle.pid(), handle);
    }

    #[cfg(unix)]
    pub(crate) fn leader_anchor(&self, pid: u32) -> Option<Arc<Mutex<bool>>> {
        self.resumes
            .iter()
            .find(|r| r.group as u32 == pid && r.pending.contains(&pid))
            .and_then(|r| r.anchor.clone())
    }

    /// A stopped external retains the same table entry when another process
    /// continues it. The recency list is the authoritative set of stops.
    pub fn is_frozen(&self, id: JobId) -> bool {
        self.frozen_job_ids.contains(&id)
    }

    #[cfg(unix)]
    pub(crate) fn continued(&mut self, id: JobId, pid: u32) {
        self.uncertain.remove(&pid);
        if let Some(resume) = self.resumes.iter_mut().find(|r| r.stopped.contains(&pid)) {
            resume.observed.remove(&pid);
            resume.checking_since = None;
            resume.stopped.remove(&pid);
            resume.pending.insert(pid);
        }
        self.frozen_job_ids.retain(|old| *old != id);
        self.job_removed.notify_all();
    }

    #[cfg(unix)]
    pub(crate) fn refrozen(&mut self, id: JobId) {
        self.frozen_job_ids.retain(|old| *old != id);
        self.frozen_job_ids.push(id);
        self.job_removed.notify_all();
    }

    #[cfg(unix)]
    pub fn lost_wait(&self, id: JobId) -> bool {
        self.lost_waits.contains(&id)
    }

    /// ECHILD means we can no longer claim this PID. Invalidate it, but do
    /// not tell a concurrent or later `job wait` that the process exited.
    #[cfg(unix)]
    pub(crate) fn lose_wait(&mut self, id: Option<JobId>, pid: u32) {
        if let Some(id) = id {
            self.lost_waits.insert(id);
            self.remove_job(id);
        }
        self.managed.remove(&pid);
        self.finish_resume_member(pid, None, true);
    }

    #[cfg(unix)]
    pub(crate) fn reaped(&mut self, id: Option<JobId>, pid: u32, status: ExitStatus) {
        if let Some(id) = id {
            self.remove_job(id);
        }
        self.managed.remove(&pid);
        self.finish_resume_member(pid, Some(status), false);
    }

    #[cfg(unix)]
    pub(crate) fn stopped(&mut self, pid: u32) {
        self.finish_resume_member(pid, None, false);
    }

    #[cfg(unix)]
    fn finish_resume_member(&mut self, pid: u32, status: Option<ExitStatus>, failed: bool) {
        self.uncertain.remove(&pid);
        // A PID may already be reaped or have changed PGID. Route by the
        // original claim, never by looking up its current process group.
        let Some(index) = self.resumes.iter().position(|r| r.contains(pid)) else {
            return;
        };
        let resume = &mut self.resumes[index];
        resume.observed.remove(&pid);
        if status.is_none() && !failed {
            // A second STOP can supersede a CONT before it is consumed.
            resume.pending.remove(&pid);
            resume.stopped.insert(pid);
        } else {
            resume.pending.remove(&pid);
            resume.stopped.remove(&pid);
            if let Some(owner) = &resume.owner {
                owner.remove_pid(pid);
            }
        }
        if pid == resume.selected {
            resume.status = status;
        }
        resume.failed |= failed;
        self.check_completion(index, Instant::now());
    }

    /// Retry even if every original waiter is asleep in waitid.
    #[cfg(unix)]
    pub fn retry_resume_checks(&mut self) {
        for index in (0..self.resumes.len()).rev() {
            if self.resumes[index].checking_since.is_some() {
                self.check_completion(index, Instant::now());
            }
        }
    }

    #[cfg(unix)]
    fn check_completion(&mut self, index: usize, now: Instant) {
        let resume = &mut self.resumes[index];
        if resume.pending.is_empty() {
            // Individual observation boundaries, not an atomic group snapshot.
            // Only a waiter publishing under Jobs can clear an observed event.
            let mut errors = Vec::new();
            for &pid in &resume.stopped {
                match self.managed.get(&pid).map(UnfreezeHandle::change_pending) {
                    Some(Ok(false)) => {}
                    Some(Ok(true)) => {
                        resume.observed.insert(pid);
                    }
                    _ => errors.push(pid),
                }
            }
            let cancelled = !errors.is_empty() || !resume.observed.is_empty();
            if cancelled {
                let start = resume.checking_since.get_or_insert(now);
                if now.duration_since(*start) < Duration::from_secs(2) {
                    return;
                }
                // Keep independent job entries and managed waiters. Do not
                // accept a new resume until a waiter publishes fresh state.
                self.uncertain.extend(resume.observed.iter().copied());
                self.uncertain.extend(errors);
            }
            // Until this point the same thread job must also be able to
            // interrupt a member that was continued by an external sender.
            if let Some(owner) = &resume.owner {
                for &pid in &resume.stopped {
                    owner.remove_pid(pid);
                }
            }
            let result = if cancelled {
                Err(std::io::Error::other(
                    "cannot confirm stopped processes; resume cancelled, jobs remain managed",
                ))
            } else if resume.failed {
                Err(std::io::Error::other("lost child wait status"))
            } else {
                // Snapshot this batch's actual stops before another resume
                // can claim them. The selected member may already be gone.
                let refrozen = self
                    .frozen_job_ids
                    .iter()
                    .copied()
                    .filter(|id| id.get() < resume.first_new_id)
                    .filter(|id| {
                        matches!(self.jobs.get(id), Some(Job::Frozen(job))
                            if resume.stopped.contains(&job.unfreeze.pid()))
                    })
                    .collect();
                Ok((resume.status, refrozen))
            };
            let _ = resume.done.send(result);
            self.resumes.swap_remove(index);
        }
    }

    /// The launch token can outlive its PID. Use a current managed member
    /// for the ioctl, never a reconstructed handle for a recycled leader.
    #[cfg(unix)]
    pub fn return_cancelled_terminal(&self, selected: &UnfreezeHandle) -> std::io::Result<()> {
        let member = self
            .managed
            .values()
            .filter(|h| h.same_origin(selected))
            .find(|h| {
                // A leader cannot leave its group. For a nonleader require
                // a published stop, not a running or uncertain member.
                h.original_group().is_ok_and(|group| {
                    group as u32 == h.pid()
                        || (!self.uncertain.contains(&h.pid())
                            && self.frozen_job_ids.iter().any(|id| {
                                matches!(self.lookup(*id), Some(Job::Frozen(job))
                                    if job.unfreeze.pid() == h.pid() && h.same_origin(&job.unfreeze))
                            })
                            && matches!(h.change_pending(), Ok(false)))
                })
            })
            .ok_or_else(|| std::io::Error::other("no verified resume member"))?;
        member.return_cancelled_terminal()
    }

    // Darwin can hide a zombie from getpgid before its waiter reaps it.
    // Only discount a lookup failure if the kernel confirms a terminal event
    // under the jobs lock. A pending stop or continuation isn't sufficient.
    #[cfg(unix)]
    fn live_group(
        handle: &UnfreezeHandle,
        group: std::io::Result<i32>,
    ) -> std::io::Result<Option<i32>> {
        use nix::libc;
        match group {
            Err(err) if err.raw_os_error() == Some(libc::ESRCH) => {
                let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
                // SAFETY: waitid receives writable storage. WNOWAIT leaves
                // consumption to the original waiter; no event leaves signo zero.
                let exited = unsafe {
                    libc::waitid(
                        libc::P_PID,
                        handle.pid() as _,
                        info.as_mut_ptr(),
                        libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                    ) == 0
                        && (*info.as_ptr()).si_signo == libc::SIGCHLD
                        && matches!(
                            (*info.as_ptr()).si_code,
                            libc::CLD_EXITED | libc::CLD_KILLED | libc::CLD_DUMPED
                        )
                };
                if exited { Ok(None) } else { Err(err) }
            }
            result => result.map(Some),
        }
    }

    /// Hold the table across selection, SIGCONT and publication, never while
    /// waiting for a child. A failed resume leaves the recency list untouched.
    #[cfg(unix)]
    pub fn resume_group(
        &mut self,
        id: JobId,
        state: Option<&Arc<ForegroundState>>,
        owner: Option<ThreadJob>,
        done: ResumeSender,
    ) -> std::io::Result<Option<ForegroundGuard>> {
        use std::io::Error;
        let Some(Job::Frozen(job)) = self.lookup(id) else {
            return Err(Error::other("not frozen"));
        };
        let selected = job.unfreeze.pid();
        if !self.frozen_job_ids.contains(&id) || !self.managed.contains_key(&selected) {
            return Err(Error::other("no available stopped process"));
        }
        // An exec'd, stopped member cannot move itself, and its parent can
        // no longer move it. Jobs excludes reaping, not an external CONT.
        let member = self
            .managed
            .get(&selected)
            .filter(|h| h.same_origin(&job.unfreeze))
            .ok_or_else(|| Error::other("unverified launch group"))?;
        let group = member.original_group()?;
        if member.change_pending()? {
            return Err(Error::other("selected process has a pending state change"));
        }
        let mut pending = HashSet::new();
        let mut can_join = false;
        for handle in self.managed.values() {
            if member.same_origin(handle) {
                if self.uncertain.contains(&handle.pid()) {
                    return Err(Error::other(
                        "waiting for a new process state after cancellation",
                    ));
                }
                // Even a confirmed zombie stays in the barrier until its
                // original waiter publishes exit. It cannot anchor new joins.
                if Self::live_group(handle, handle.original_group())?.is_some()
                    && handle.pid() == group as u32
                {
                    can_join = true;
                }
                pending.insert(handle.pid());
            } else if Self::live_group(handle, handle.group())? == Some(group) {
                return Err(Error::other("foreign process joined launch group"));
            }
        }
        if !pending.contains(&selected) {
            return Err(Error::other("selected process changed group"));
        }
        // Background resumes have no terminal claim. Even if a process
        // changed groups, never put its waiter in two active barriers.
        if self.resumes.iter().any(|r| {
            r.group == group
                || (state.is_some() && r.foreground)
                || pending.iter().any(|&pid| r.contains(pid))
        }) {
            return Err(Error::other("process group or terminal already in use"));
        }
        // PID lock precedes the foreground state lock, as in try_spawn.
        let mut pids = owner
            .as_ref()
            .map(|o| o.pids.lock().expect("PID lock poisoned"));
        if owner.as_ref().is_some_and(|o| o.signals.interrupted()) {
            return Err(Error::other("job interrupted"));
        }
        // Only an unreaped, managed leader can pin the numeric PGID.
        // Keep admission closed until SIGCONT has actually succeeded.
        let anchor = (state.is_some() && can_join).then(|| Arc::new(Mutex::new(false)));
        let guard = member.resume_group(group, state, anchor.clone())?;
        if let Some(anchor) = &anchor {
            *anchor.lock().unwrap_or_else(|e| e.into_inner()) = true;
        }
        if let Some(pids) = &mut pids {
            pids.extend(pending.iter().copied());
        }
        drop(pids);
        self.frozen_job_ids.retain(|id| {
            !matches!(self.jobs.get(id), Some(Job::Frozen(j)) if pending.contains(&j.unfreeze.pid()))
        });
        self.job_removed.notify_all();
        self.resumes.push(Resume {
            group,
            foreground: state.is_some(),
            anchor,
            pending,
            stopped: HashSet::new(),
            observed: HashSet::new(),
            checking_since: None,
            selected,
            owner,
            first_new_id: self.next_job_id,
            done,
            status: None,
            failed: false,
        });
        Ok(guard)
    }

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

    /// Notified on removal or when a managed external stops or continues. Wait on it with the guard of the mutex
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

    /// Kill a job. A managed external remains in the table until its waiter
    /// reaps it; thread jobs are removed even when signaling fails.
    pub fn kill_and_remove(&mut self, id: JobId) -> shell_error::io::Result<()> {
        if let Some(job) = self.jobs.get(&id) {
            // Keep managed children visible until their waiter reaps them.
            #[cfg(unix)]
            if let Job::Frozen(child) = job
                && self.managed.contains_key(&child.unfreeze.pid())
            {
                job.kill()?;
                self.frozen_job_ids.retain(|old| *old != id);
                self.job_removed.notify_all();
                return Ok(());
            }
            let err = job.kill();

            self.remove_job(id);

            err?
        }

        Ok(())
    }

    /// Stop background jobs. Managed externals keep their waiters and IDs
    /// until reaped. Failed requests retain their entries for retry. Report
    /// the first error after attempting all jobs.
    pub fn kill_all(&mut self) -> shell_error::io::Result<()> {
        self.kill_all_with(Job::kill)
    }

    fn kill_all_with<E>(&mut self, mut kill: impl FnMut(&Job) -> Result<(), E>) -> Result<(), E> {
        let mut first_err = None;
        let mut failed = HashSet::new();
        self.jobs.retain(|&id, job| {
            if let Err(err) = kill(job) {
                first_err.get_or_insert(err);
                failed.insert(id);
                return true;
            }
            #[cfg(unix)]
            if let Job::Frozen(child) = job {
                return self.managed.contains_key(&child.unfreeze.pid());
            }
            false
        });
        // Filter the existing order, not the arbitrary order of HashMap.
        self.frozen_job_ids.retain(|id| failed.contains(id));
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

    #[cfg(unix)]
    #[test]
    fn group_lookup_requires_an_unconsumed_exit_to_ignore_esrch() -> std::io::Result<()> {
        use nix::libc;
        use std::process::Command;

        let mut child = ForegroundChild::spawn(Command::new("true"), false, true, &Arc::default())?;
        let handle = child.wait_handle();
        child.await_change()?;
        // Inject Darwin's lookup result, but use the real pending exit.
        let lookup = |code| Jobs::live_group(&handle, Err(std::io::Error::from_raw_os_error(code)));
        let gone = lookup(libc::ESRCH);
        let denied = lookup(libc::EPERM);
        assert!(child.as_mut().wait()?.success());
        assert_eq!(gone?, None);
        assert_eq!(denied.unwrap_err().raw_os_error(), Some(libc::EPERM));
        assert_eq!(
            lookup(libc::ESRCH).unwrap_err().raw_os_error(),
            Some(libc::ESRCH)
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn exited_leader_stays_in_barrier_until_reaped() -> std::io::Result<()> {
        use nu_system::ForegroundWaitStatus;
        use std::process::{Command, Stdio};

        let state = Arc::default();
        let mut producer = Command::new("sh");
        producer
            .stdin(Stdio::piped())
            .args(["-c", "read line; exit 0"]);
        let mut leader = ForegroundChild::spawn(producer, false, true, &state)?;
        let mut consumer = Command::new("sh");
        consumer.args(["-c", "kill -STOP $$; exit 7"]);
        let mut member = ForegroundChild::spawn(consumer, false, true, &state)?;
        let mut jobs = Jobs::default();
        jobs.track(leader.wait_handle());
        jobs.track(member.wait_handle());
        member.await_change()?;
        assert!(matches!(
            member.consume_change()?,
            Some(Some(ForegroundWaitStatus::Frozen(_)))
        ));
        let id = jobs.add_job(Job::Frozen(FrozenJob {
            unfreeze: member.wait_handle(),
            description: None,
        }));
        drop(leader.as_mut().stdin.take());
        leader.await_change()?;
        let (tx, rx) = mpsc::channel();
        if let Err(err) = jobs.resume_group(id, None, None, tx) {
            member.abort_start()?;
            leader.as_mut().wait()?;
            return Err(err);
        }
        assert_eq!(member.as_mut().wait()?.code(), Some(7));
        jobs.reaped(Some(id), member.pid(), ExitStatus::Exited(7));
        assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        assert!(leader.as_mut().wait()?.success());
        jobs.reaped(None, leader.pid(), ExitStatus::Exited(0));
        assert!(matches!(
            rx.try_recv(),
            Ok(Ok((Some(ExitStatus::Exited(7)), _)))
        ));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn mixed_kill_results_preserve_failed_freeze_order() -> std::io::Result<()> {
        use std::process::Command;
        // Use distinct, unreaped children for the handles, but inject the
        // signal results so the test never depends on OS permissions.
        let mut jobs = Jobs::default();
        let mut children = Vec::new();
        let mut ids = Vec::new();
        for _ in 0..3 {
            let child = ForegroundChild::spawn(Command::new("true"), false, true, &Arc::default())?;
            jobs.track(child.wait_handle());
            ids.push(jobs.add_job(Job::Frozen(FrozenJob {
                unfreeze: child.wait_handle(),
                description: None,
            })));
            children.push(child);
        }
        let success = children[1].pid();
        jobs.refrozen(ids[0]);
        jobs.refrozen(ids[1]);
        let mut attempts = 0;
        let result = jobs.kill_all_with(|job| {
            attempts += 1;
            match job {
                Job::Frozen(j) if j.unfreeze.pid() == success => Ok(()),
                _ => Err("denied"),
            }
        });
        assert_eq!(result, Err("denied"));
        assert_eq!(attempts, 3);
        assert_eq!(jobs.frozen_job_ids, [ids[2], ids[0]]);
        assert_eq!(jobs.most_recent_frozen_job_id(), Some(ids[0]));
        assert!(ids.iter().all(|&id| jobs.lookup(id).is_some()));
        assert!(!jobs.is_frozen(ids[1]));
        children[1].as_mut().wait()?;
        jobs.reaped(Some(ids[1]), success, ExitStatus::Exited(0));
        assert_eq!(jobs.most_recent_frozen_job_id(), Some(ids[0]));
        let mut retried = 0;
        jobs.kill_all_with(|_| {
            retried += 1;
            Ok::<_, ()>(())
        })
        .unwrap();
        assert_eq!(retried, 2);
        assert_eq!(jobs.most_recent_frozen_job_id(), None);
        for i in [0, 2] {
            children[i].as_mut().wait()?;
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn last_exit_checks_unpublished_continue() -> std::io::Result<()> {
        use nu_system::ForegroundWaitStatus;
        use std::process::{Command, Stdio};
        for (next, rapid) in [
            ("exit 7", false),
            ("exit 7", true),
            ("kill -STOP $$; exit 7", true),
        ] {
            let mut command = Command::new("sh");
            command
                .stdin(Stdio::piped())
                .args(["-c", &format!("kill -STOP $$; read line; {next}")]);
            let mut child = ForegroundChild::spawn(command, false, true, &Arc::default())?;
            let pid = child.pid();
            let mut jobs = Jobs::default();
            jobs.track(child.wait_handle());
            child.await_change()?;
            assert!(matches!(
                child.consume_change()?,
                Some(Some(ForegroundWaitStatus::Frozen(_)))
            ));
            let id = jobs.add_job(Job::Frozen(FrozenJob {
                unfreeze: child.wait_handle(),
                description: None,
            }));
            let owner = ThreadJob::new(
                Signals::new(Arc::new(AtomicBool::new(false))),
                None,
                false,
                mpsc::channel().0,
            );
            assert!(owner.try_add_pid(pid));
            let (done, rx) = mpsc::channel();
            // Synthetic B has no kernel operations. A is a real child; this
            // thread is its only waiter, paused after the nonconsuming wake.
            jobs.resumes.push(Resume {
                group: pid as i32,
                foreground: false,
                anchor: None,
                pending: HashSet::from([0]),
                stopped: HashSet::from([pid]),
                observed: HashSet::new(),
                checking_since: None,
                selected: pid,
                status: None,
                owner: Some(owner.clone()),
                first_new_id: jobs.next_job_id,
                done,
                failed: false,
            });
            assert!(
                Command::new("kill")
                    .args(["-CONT", &pid.to_string()])
                    .status()?
                    .success()
            );
            child.await_change()?;
            jobs.reaped(None, 0, ExitStatus::Exited(0));
            assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
            assert_eq!(owner.collect_pids(), [pid]);
            if !rapid {
                assert!(matches!(child.consume_change()?, Some(None)));
                jobs.continued(id, pid);
                assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
            }
            // In rapid cases allow exit or a new STOP to supersede CONT.
            drop(child.as_mut().stdin.take());
            let event = loop {
                child.await_change()?;
                match child.consume_change()? {
                    Some(None) => jobs.continued(id, pid),
                    None => continue,
                    event => break event,
                }
            };
            match event {
                Some(Some(ForegroundWaitStatus::Finished(status))) => {
                    assert_eq!(next, "exit 7");
                    jobs.reaped(Some(id), pid, status);
                    let (status, refrozen) = rx.try_recv().unwrap()?;
                    assert!(matches!(status, Some(ExitStatus::Exited(7))));
                    assert!(refrozen.is_empty());
                }
                Some(Some(ForegroundWaitStatus::Frozen(_))) => {
                    assert_ne!(next, "exit 7");
                    jobs.refrozen(id);
                    jobs.stopped(pid);
                    let (status, refrozen) = rx.try_recv().unwrap()?;
                    assert!(status.is_none());
                    assert_eq!(refrozen, [id]);
                    assert!(jobs.is_frozen(id));
                    child.abort_start()?;
                }
                _ => panic!("missing stop or exit"),
            }
            assert!(owner.collect_pids().is_empty());
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn unavailable_probe_cancels_without_reporting_exit() {
        let mut jobs = Jobs::default();
        let (done, rx) = mpsc::channel();
        // No managed handle: exercise the same unavailable-probe path as
        // persistent waitid errors without relying on scheduler delays.
        jobs.resumes.push(Resume {
            group: 42,
            foreground: false,
            anchor: None,
            pending: HashSet::from([42]),
            stopped: HashSet::new(),
            observed: HashSet::new(),
            checking_since: None,
            selected: 42,
            status: None,
            owner: None,
            first_new_id: jobs.next_job_id,
            done,
            failed: false,
        });
        jobs.stopped(42);
        let start = jobs.resumes[0].checking_since.unwrap();
        jobs.check_completion(0, start + Duration::from_secs(2));
        assert!(rx.try_recv().unwrap().is_err());
        assert!(jobs.resumes.is_empty());
        assert!(jobs.uncertain.contains(&42));
        jobs.stopped(42);
        assert!(!jobs.uncertain.contains(&42));
    }

    #[cfg(unix)]
    #[test]
    fn lost_wait_clears_signal_target_and_fails_resume() -> std::io::Result<()> {
        use std::process::Command;
        let mut command = Command::new("sh");
        command.args(["-c", "exit 0"]);
        let mut child = ForegroundChild::spawn(command, false, true, &Arc::default())?;
        let pid = child.pid();
        let mut jobs = Jobs::default();
        jobs.track(child.wait_handle());
        let id = jobs.add_job(Job::Frozen(FrozenJob {
            unfreeze: child.wait_handle(),
            description: None,
        }));
        let (done, result) = mpsc::channel();
        jobs.resumes.push(Resume {
            group: pid as i32,
            foreground: false,
            anchor: None,
            pending: HashSet::from([pid]),
            stopped: HashSet::new(),
            observed: HashSet::new(),
            checking_since: None,
            selected: pid,
            status: None,
            owner: None,
            first_new_id: jobs.next_job_id,
            done,
            failed: false,
        });
        // Simulate a status already consumed outside this managed waiter.
        child.as_mut().wait()?;
        jobs.lose_wait(Some(id), pid);
        assert!(jobs.lost_wait(id));
        assert!(jobs.lookup(id).is_none());
        assert!(jobs.most_recent_frozen_job_id().is_none());
        assert!(!jobs.managed.contains_key(&pid));
        assert!(result.try_recv().unwrap().is_err());
        Ok(())
    }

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
