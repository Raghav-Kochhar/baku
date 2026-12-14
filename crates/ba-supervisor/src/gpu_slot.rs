//! Machine-wide GPU admission: a fair queue in front of a capped number of GPU slots shared by
//! every process on the machine, plus an optional free-VRAM gate.
//!
//! Slot `n` (1..=slots) is an exclusive advisory lock on the file `<prefix>-<n>.lock`. A
//! process holds one slot only while it uses the GPU and releases it right after. Locks belong to
//! the open file, so a crashed or killed process never leaks a slot, and the files are opened with
//! O_CLOEXEC, so spawned children do not inherit them.
//!
//! Waiting is a queue: [`acquire`] files a ticket in `<prefix>-queue/` and holds an exclusive
//! lock on it while it waits. Tickets are named `<rank>-<seq>.ticket`: the rank orders by
//! priority (higher first), the machine-wide sequence number by arrival, so the sorted names are
//! the admission order. A request may take a free slot only while more slots are free than live
//! tickets ahead of it, and decides that under the queue's admit lock, one request at a time;
//! admitted, it leaves the queue and the next moves up. A ticket is created and locked under the
//! admit lock too, so a scan never sees a live waiter's ticket unlocked. A ticket whose waiter
//! died is no longer locked: the kernel released it, and the next scan removes it. Only tickets
//! are ever removed; the queue directory, its `seq` and `admit.lock` and the slot files stay.
//! Nobody waits on a deadline: a request waits until it gets a slot or its caller cancels.
//!
//! An external process (a stock Blender render, a benchmark harness) takes a slot the same way,
//! with flock(2) and no PIDs: (1) create `<prefix>-queue/`; (2) lock `<prefix>-queue/seq`,
//! read its decimal number (empty is 0), write back that number plus one and use it as `seq`,
//! unlock; (3) create `.new-<pid>-<seq>` in the queue directory, lock it exclusively and keep
//! it open, then rename it to `<rank:03>-<seq:020>.ticket`, rank = 100 - priority (priority 0
//! is `100-`); (4) every 20 ms or so: lock `<prefix>-queue/admit.lock`, list `*.ticket` and
//! `.new-*` sorted, try-lock each other entry (one you can lock is a dead waiter's: delete it),
//! count the locked tickets that sort before yours as `ahead`, try-lock `<prefix>-<n>.lock` for
//! n in 1..=gpu_slots and count the free ones; when `ahead` is 0 or below that count, keep a
//! lock on one free slot file, delete and close the ticket, unlock admit.lock and render;
//! otherwise unlock admit.lock and wait. Closing the slot file releases the slot. Processes that
//! `flock` `<prefix>-<n>.lock` without queueing (a daemon from before the queue) never share a
//! slot with a queued request either, but may take one that frees before the first ticket's next
//! poll.
//!
//! A lock taken on a file that was replaced between open and lock is dropped and taken again
//! (fstat == stat by device and inode; on Windows the file ID).
//!
//! A holder writes who it is into its lock file ([`Holder`]) and clears it on release, so a
//! process that cannot get in can name the holders ([`slot_states`]) instead of sending anyone
//! looking for lock files. A wrapper's slot has no record, and neither has one whose holder was
//! killed; both are reported as taken by an unknown process.
//!
//! With `min_free_mib > 0`, admission also needs VRAM headroom that holds after admission.
//! Every admitted request reserves the VRAM it still expects to allocate
//! ([`SlotRequest::expected_mib`]): a file `<prefix>-queue/<ticket>.reserve` it keeps locked
//! while it holds its slot, holding that amount in MiB as a decimal number. Its holder lowers
//! the number as the render allocates ([`Reservation::update`]), so memory already allocated
//! counts once, in the card's free VRAM, and never again as reserved. A request at the head of
//! the queue is admitted only while
//! `free - (sum of live reservations) - expected_mib >= min_free_mib`, decided under the admit
//! lock, so two requests never spend the same headroom. A request alone (no slot taken, no
//! reservation) needs only `free >= min_free_mib`, so a peak larger than the card cannot block
//! it forever. A reservation whose holder died is no longer locked and is removed by the next
//! decision. While it waits for VRAM a request holds its ticket, not a slot, and writes what it
//! still needs next to it (`<ticket>.vram`: the MiB it would reserve and its `min_free_mib`), so
//! an idle daemon can tell, by the same test ([`vram_shortfall`], [`vram_pressure`]), that giving
//! back the render data it keeps would let it in. Readings come from
//! [`crate::vram`]; where the probe is unknown (no supported backend) the check is skipped and
//! reported as [`VramCheck::Unknown`].
//!
//! A daemon that keeps GPU render data between commands registers in `<prefix>-idle/`
//! ([`IdleHolder`]), so that under VRAM pressure the one idle longest gives its data back first.
//!
//! Unix locks with flock(2). Windows locks with `LockFileEx` on one byte at offset 1 GiB: its
//! locks are mandatory, and a lock on the whole file would hide the holder's record and the
//! reservations' numbers from the other processes that read them. Other platforms use std's
//! `File::try_lock`; the external-process recipe above is Unix's (Windows has no flock(1)).

use std::fs::{File, OpenOptions};
use std::io;
use std::io::Write;
#[cfg(unix)]
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Default poll interval while every slot is taken: short, because it is what a queued render
/// adds on top of the render it waits for (one flock attempt per slot is a syscall).
pub const SLOT_POLL: Duration = Duration::from_millis(20);

/// Default interval between VRAM readings while free VRAM is below the minimum (each
/// reading is one NVML call).
pub const VRAM_POLL: Duration = Duration::from_secs(1);

/// Highest and lowest admission priority; a request's priority is clamped into this range.
pub const PRIORITY_MAX: i32 = 100;
pub const PRIORITY_MIN: i32 = -100;

/// Reads the current (slots, min_free_mib) for a waiting request; None keeps what it has.
pub type Refresh = fn() -> Option<(usize, u64)>;

/// What to acquire.
#[derive(Debug, Clone)]
pub struct SlotRequest {
    /// Number of slots on the machine (lock files `<prefix>-1.lock` ..= `<prefix>-<slots>.lock`).
    pub slots: usize,
    /// Wait until the card has at least this much free VRAM (0 = no VRAM check).
    pub min_free_mib: u64,
    /// Lock file prefix.
    pub prefix: PathBuf,
    pub slot_poll: Duration,
    pub vram_poll: Duration,
    /// Admission priority: a waiting request is admitted before every waiting request of lower
    /// priority, and after earlier ones of its own.
    pub priority: i32,
    /// Read again while waiting: the current (slots, min_free_mib), so a changed setting applies
    /// to requests already queued (None = keep the request's).
    pub refresh: Option<Refresh>,
    /// Session id written into the slot's lock file while it is held, so waiting processes can
    /// name the holder (None = only this process's pid).
    pub holder: Option<String>,
    /// The holding daemon's life lock, written beside the session so a reader can tell whether
    /// the holder still runs.
    pub holder_lock: Option<PathBuf>,
    /// VRAM (MiB) this request still expects to allocate once admitted: reserved while it holds
    /// its slot (with `min_free_mib > 0` and a known probe; 0 = reserve nothing).
    pub expected_mib: u64,
}

impl SlotRequest {
    pub fn new(slots: usize, min_free_mib: u64, prefix: impl Into<PathBuf>) -> Self {
        Self {
            slots,
            min_free_mib,
            prefix: prefix.into(),
            slot_poll: SLOT_POLL,
            vram_poll: VRAM_POLL,
            priority: 0,
            refresh: None,
            holder: None,
            holder_lock: None,
            expected_mib: 0,
        }
    }
}

/// Lock file of slot `index` (1-based) for `prefix`.
pub fn lock_path(prefix: &Path, index: usize) -> PathBuf {
    let mut name = prefix.as_os_str().to_owned();
    name.push(format!("-{index}.lock"));
    PathBuf::from(name)
}

/// Free VRAM readings in MiB; None when they cannot be measured.
pub trait FreeVram {
    fn free_mib(&mut self) -> Option<u64>;
}

impl<F: FnMut() -> Option<u64>> FreeVram for F {
    fn free_mib(&mut self) -> Option<u64> {
        self()
    }
}

/// The machine's probe ([`crate::vram::query_gpu_memory`]).
pub fn system_free_mib() -> Option<u64> {
    crate::vram::query_gpu_memory().map(|m| m.free_mib)
}

/// One held slot. Dropping it releases the slot.
#[derive(Debug)]
pub struct GpuSlot {
    file: File,
    /// 1-based slot number.
    pub index: usize,
    pub path: PathBuf,
}

impl Drop for GpuSlot {
    fn drop(&mut self) {
        // Clear the holder record first: the next holder writes its own, and a reader must
        // never see a released slot's.
        let _ = self.file.set_len(0);
        forget_in_forked_children(&self.file);
        unlock(&self.file);
    }
}

/// Who holds a slot, as its lock file records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    /// The holding session, when it named one.
    pub session: Option<String>,
    pub pid: u32,
    /// Seconds it has held the slot (None when the clock reading failed).
    pub held_s: Option<u64>,
}

/// One slot as another process sees it from outside.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotState {
    /// 1-based slot number.
    pub index: usize,
    pub taken: bool,
    /// The holder of a taken slot, when its record is readable and its process still alive.
    pub holder: Option<Holder>,
}

/// Outcome of the free-VRAM check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VramCheck {
    /// min_free_mib is 0.
    Off,
    /// Free VRAM reached min_free_mib.
    Ok,
    /// The probe cannot measure this GPU; nothing was checked.
    Unknown,
}

impl VramCheck {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Ok => "ok",
            Self::Unknown => "unknown",
        }
    }
}

/// What a request waited for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitReason {
    /// Every slot was taken.
    Slot,
    /// A slot was free but free VRAM was below min_free_mib.
    Vram,
}

impl WaitReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Slot => "slot",
            Self::Vram => "vram",
        }
    }
}

/// A granted slot plus how it was granted.
#[derive(Debug)]
pub struct Admission {
    pub slot: GpuSlot,
    pub slots: usize,
    pub waited: Duration,
    /// The last thing it waited for (None = granted immediately).
    pub waited_for: Option<WaitReason>,
    /// Last free VRAM reading (None when not checked or unknown).
    pub free_mib: Option<u64>,
    /// What the other admitted requests had reserved when this one was admitted (MiB).
    pub others_reserved_mib: Option<u64>,
    pub vram_check: VramCheck,
    /// This request's reservation, held with the slot (None when nothing was checked).
    pub reservation: Option<std::sync::Arc<Reservation>>,
}

/// An admitted request's VRAM reservation: its locked `.reserve` file in the queue directory,
/// holding the MiB it still expects to allocate. Dropping it removes the reservation.
#[derive(Debug)]
pub struct Reservation {
    file: File,
    path: PathBuf,
}

impl Reservation {
    /// Set what this request still expects to allocate (what it reserved minus what it has
    /// allocated since): the card's free VRAM already shows the rest.
    pub fn update(&self, outstanding_mib: u64) {
        write_number(&self.file, outstanding_mib);
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        forget_in_forked_children(&self.file);
        unlock(&self.file);
    }
}

const RESERVE_SUFFIX: &str = ".reserve";

/// One fixed-width write at offset 0, so a reader never sees half a number.
fn write_number(file: &File, mib: u64) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        let _ = file.write_at(format!("{mib:020}\n").as_bytes(), 0);
    }
    #[cfg(not(unix))]
    {
        let mut file = file;
        let _ = io::Seek::seek(&mut file, io::SeekFrom::Start(0));
        let _ = file.write_all(format!("{mib:020}\n").as_bytes());
    }
}

/// Reserve `mib` for the request holding `ticket` (under the admit lock).
fn reserve(dir: &Path, ticket: &Ticket, mib: u64) -> io::Result<Reservation> {
    reserve_stem(dir, ticket.name.trim_end_matches(TICKET_SUFFIX), mib)
}

/// Reserve `mib` in the named reservation file (under the admit lock). A farm child reserves
/// under its own name because it holds no queue ticket.
fn reserve_stem(dir: &Path, stem: &str, mib: u64) -> io::Result<Reservation> {
    let path = dir.join(format!("{stem}{RESERVE_SUFFIX}"));
    let file = open_lock_file(&path)?;
    if !try_lock(&file)? {
        return Err(io::Error::other("a new reservation was already locked"));
    }
    close_in_forked_children(&file);
    write_number(&file, mib);
    Ok(Reservation { file, path })
}

/// The live reservations in `dir` (MiB in all, and how many), removing those whose holder
/// died: those are no longer locked.
fn reserved(dir: &Path) -> io::Result<(u64, usize)> {
    let (mut total, mut count) = (0u64, 0);
    for entry in std::fs::read_dir(dir)?.filter_map(Result::ok) {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some(&RESERVE_SUFFIX[1..]) {
            continue;
        }
        let Ok(file) = open_lock_file(&path) else {
            continue;
        };
        if try_lock(&file)? {
            let _ = std::fs::remove_file(&path);
            unlock(&file);
            continue;
        }
        let mib = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| text.trim().parse::<u64>().ok())
            .unwrap_or(0);
        total = total.saturating_add(mib);
        count += 1;
    }
    Ok((total, count))
}

/// Why no slot was granted.
#[derive(Debug)]
pub enum AcquireError {
    Cancelled {
        waited: Duration,
        waiting_for: WaitReason,
    },
    Io(io::Error),
}

impl std::fmt::Display for AcquireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled { waiting_for, .. } => {
                write!(
                    f,
                    "cancelled while waiting for a GPU {}",
                    waiting_for.as_str()
                )
            }
            Self::Io(error) => write!(f, "GPU slot lock failed: {error}"),
        }
    }
}

impl std::error::Error for AcquireError {}

fn open_lock_file(path: &Path) -> io::Result<File> {
    match OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
    {
        // A lock file another user created (shared prefix): a read-only descriptor locks too.
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            OpenOptions::new().read(true).open(path)
        }
        other => other,
    }
}

/// Keep this lock from a forked child: Unix closes the descriptor in every child (a process
/// forked without exec shares its flock otherwise); Windows has no fork.
fn close_in_forked_children(file: &File) {
    #[cfg(unix)]
    crate::liveness::close_in_forked_children(file.as_raw_fd());
    #[cfg(not(unix))]
    let _ = file;
}

/// [`close_in_forked_children`], before the descriptor closes.
fn forget_in_forked_children(file: &File) {
    #[cfg(unix)]
    crate::liveness::forget_in_forked_children(file.as_raw_fd());
    #[cfg(not(unix))]
    let _ = file;
}

#[cfg(unix)]
fn try_lock(file: &File) -> io::Result<bool> {
    loop {
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(true);
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(code) if code == libc::EWOULDBLOCK => return Ok(false),
            _ => return Err(error),
        }
    }
}

#[cfg(windows)]
fn try_lock(file: &File) -> io::Result<bool> {
    crate::liveness::lock_range(file, true, false)
}

#[cfg(not(any(unix, windows)))]
fn try_lock(file: &File) -> io::Result<bool> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(std::fs::TryLockError::WouldBlock) => Ok(false),
        Err(std::fs::TryLockError::Error(error)) => Err(error),
    }
}

#[cfg(unix)]
fn unlock(file: &File) {
    unsafe {
        libc::flock(file.as_raw_fd(), libc::LOCK_UN);
    }
}

#[cfg(windows)]
fn unlock(file: &File) {
    crate::liveness::unlock_range(file);
}

#[cfg(not(any(unix, windows)))]
fn unlock(file: &File) {
    let _ = file.unlock();
}

/// Lock slot file `path` if it is free, on the file at the path: a lock taken on a file that
/// was replaced between open and lock (device and inode, or its Windows file ID,
/// differ) is dropped and taken again.
fn lock_slot(path: &Path) -> io::Result<Option<File>> {
    loop {
        let file = open_lock_file(path)?;
        if !try_lock(&file)? {
            return Ok(None);
        }
        if crate::liveness::locked_at(&file, path) {
            return Ok(Some(file));
        }
        unlock(&file);
    }
}

/// Write who holds the slot into its lock file; a read-only lock file (another user's) keeps
/// no record.
fn write_holder(file: &File, session: Option<&str>, lock: Option<&Path>) {
    write_holder_for(file, session, lock, std::process::id());
}

/// [`write_holder`] recording `pid` as the holder: a farm child runs in its own process, and
/// the slot must name the process that actually owns the GPU.
fn write_holder_for(file: &File, session: Option<&str>, lock: Option<&Path>, pid: u32) {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut record = serde_json::json!({
        "session": session,
        "pid": pid,
        "since": since,
    });
    if let Some(lock) = lock {
        record["lock"] = serde_json::json!(lock);
    }
    let mut handle = file;
    let _ = handle.set_len(0);
    let _ = handle.write_all(record.to_string().as_bytes());
    let _ = handle.flush();
}

/// Who holds the lock file, from the record write_holder left; None when there is none, it
/// does not parse, or it names a session daemon that no longer holds its life lock (a killed
/// holder leaves its record behind, and a wrapper's flock writes none).
fn read_holder(path: &Path) -> Option<Holder> {
    let text = std::fs::read_to_string(path).ok()?;
    let record: serde_json::Value = serde_json::from_str(text.trim()).ok()?;
    let pid = u32::try_from(record.get("pid")?.as_u64()?).ok()?;
    if let Some(lock) = record.get("lock").and_then(serde_json::Value::as_str)
        && crate::liveness::probe(Path::new(lock)).pid() != Some(pid)
    {
        return None;
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    Some(Holder {
        session: record
            .get("session")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        pid,
        held_s: record
            .get("since")
            .and_then(serde_json::Value::as_u64)
            .map(|since| now.saturating_sub(since)),
    })
}

/// What each slot of `prefix` looks like right now: taken or free, and who holds a taken one.
/// Best effort, for error messages and logs: a slot an flock wrapper holds, or one whose
/// holder was killed, is taken with no holder.
pub fn slot_states(prefix: &Path, slots: usize) -> Vec<SlotState> {
    (1..=slots)
        .map(|index| {
            let path = lock_path(prefix, index);
            // Locking it ourselves would make it look taken to everyone else for an instant,
            // so probe and release at once.
            let taken = match open_lock_file(&path).map(|file| (try_lock(&file), file)) {
                Ok((Ok(true), file)) => {
                    unlock(&file);
                    false
                }
                Ok((Ok(false), _)) => true,
                Ok((Err(_), _)) | Err(_) => false,
            };
            SlotState {
                index,
                taken,
                holder: taken.then(|| read_holder(&path)).flatten(),
            }
        })
        .collect()
}

/// How many of the slots are free right now (probed and released at once).
fn free_slots(prefix: &Path, slots: usize) -> usize {
    slot_states(prefix, slots)
        .iter()
        .filter(|state| !state.taken)
        .count()
}

/// Take the first free slot of `prefix`-1..=`slots` without waiting.
pub fn try_acquire(prefix: &Path, slots: usize) -> io::Result<Option<GpuSlot>> {
    try_acquire_as(prefix, slots, None, None)
}

/// [`try_acquire`], recording `session` (and its daemon's life `lock`) as the slot's holder.
pub fn try_acquire_as(
    prefix: &Path,
    slots: usize,
    session: Option<&str>,
    lock: Option<&Path>,
) -> io::Result<Option<GpuSlot>> {
    if let Some(parent) = prefix.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    for index in 1..=slots {
        let path = lock_path(prefix, index);
        if let Some(file) = lock_slot(&path)? {
            write_holder(&file, session, lock);
            close_in_forked_children(&file);
            return Ok(Some(GpuSlot { file, index, path }));
        }
    }
    Ok(None)
}

/// Where a waiting request stands, reported to [`acquire`]'s `on_wait` whenever it changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Waiting {
    pub reason: WaitReason,
    /// 1 = first in the queue (next to be admitted).
    pub position: usize,
    /// Live requests waiting in the queue, this one included.
    pub queued: usize,
}

/// The queue directory of `prefix`: `<prefix>-queue`.
pub fn queue_dir(prefix: &Path) -> PathBuf {
    let mut name = prefix.as_os_str().to_owned();
    name.push("-queue");
    PathBuf::from(name)
}

const TICKET_SUFFIX: &str = ".ticket";
/// Admission decisions and ticket filing take this lock in the queue directory, one at a time.
const ADMIT_LOCK: &str = "admit.lock";

/// A request's place in the queue: its ticket file, locked for as long as it waits. Dropping it
/// leaves the queue.
struct Ticket {
    file: File,
    path: PathBuf,
    name: String,
}

/// Suffix of a waiting request's VRAM need next to its ticket: `<need MiB> <min_free MiB>`.
const NEED_SUFFIX: &str = ".vram";

impl Ticket {
    fn need_path(&self) -> PathBuf {
        let mut name = self.path.as_os_str().to_owned();
        name.push(NEED_SUFFIX);
        PathBuf::from(name)
    }

    /// Publish what this request needs to be admitted ([`vram_shortfall`]'s `need` and
    /// `min_free`) while it waits for VRAM. Written next to the ticket and renamed into place, so
    /// a reader sees the old or the new numbers, never half of them.
    fn publish_need(&self, need: u64, min_free: u64) {
        let path = self.need_path();
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        if std::fs::write(&tmp, format!("{need} {min_free}")).is_ok() {
            let _ = ba_protocol::platform::replace_file(&tmp, &path);
        }
    }

    /// This request no longer waits for VRAM.
    fn withdraw_need(&self) {
        let _ = std::fs::remove_file(self.need_path());
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        self.withdraw_need();
        let _ = std::fs::remove_file(&self.path);
        forget_in_forked_children(&self.file);
        unlock(&self.file);
    }
}

/// `path` opened and locked exclusively, waiting for whoever holds it (always briefly: the
/// sequence counter and admission decisions). Unlocked when the file is dropped.
fn lock_blocking(path: &Path) -> io::Result<File> {
    let file = open_lock_file(path)?;
    #[cfg(unix)]
    loop {
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
            break;
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINTR) {
            return Err(error);
        }
    }
    #[cfg(windows)]
    crate::liveness::lock_range(&file, true, true)?;
    #[cfg(not(any(unix, windows)))]
    file.lock()?;
    Ok(file)
}

/// The next machine-wide sequence number, from the counter file `seq` in the queue directory
/// (read and written under its own lock).
fn next_seq(dir: &Path) -> io::Result<u64> {
    let mut file = lock_blocking(&dir.join("seq"))?;
    let mut text = String::new();
    io::Read::read_to_string(&mut file, &mut text)?;
    let seq = text.trim().parse::<u64>().unwrap_or(0) + 1;
    file.set_len(0)?;
    io::Seek::seek(&mut file, io::SeekFrom::Start(0))?;
    file.write_all(seq.to_string().as_bytes())?;
    unlock(&file);
    Ok(seq)
}

/// The ticket rank of an admission priority: lower sorts first (higher priority).
fn priority_rank(priority: i32) -> i32 {
    PRIORITY_MAX - priority.clamp(PRIORITY_MIN, PRIORITY_MAX)
}

/// File a ticket: created and locked under the queue's admit lock, which every scan holds, so no
/// scan ever sees the ticket of a live waiter unlocked (it would take it for a dead one's and
/// remove it under its creator).
fn enqueue(request: &SlotRequest) -> io::Result<Ticket> {
    let dir = queue_dir(&request.prefix);
    std::fs::create_dir_all(&dir)?;
    let seq = next_seq(&dir)?;
    let rank = priority_rank(request.priority);
    let name = format!("{rank:03}-{seq:020}{TICKET_SUFFIX}");
    let path = dir.join(&name);
    let admit = lock_blocking(&dir.join(ADMIT_LOCK))?;
    let file = open_lock_file(&path)?;
    if !try_lock(&file)? {
        return Err(io::Error::other("a new queue ticket was already locked"));
    }
    drop(admit);
    close_in_forked_children(&file);
    write_holder(
        &file,
        request.holder.as_deref(),
        request.holder_lock.as_deref(),
    );
    Ok(Ticket { file, path, name })
}

/// An existing queue file opened for locking (read-only descriptors lock too); None when it is
/// gone. A scan must never create the file of a ticket that just left.
fn open_existing(path: &Path) -> Option<File> {
    OpenOptions::new().read(true).open(path).ok()
}

/// Best-effort read-only view of the same priority/FIFO queue as admission.
/// Dead waiters leave unlocked files until the next scan; never count those.
pub fn queue_holders(prefix: &Path) -> io::Result<Vec<Option<Holder>>> {
    let dir = queue_dir(prefix);
    let entries = match std::fs::read_dir(&dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        other => other?,
    };
    let mut paths = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(TICKET_SUFFIX))
        .map(|entry| entry.path())
        .collect::<Vec<_>>();
    paths.sort();
    let mut holders = Vec::new();
    for path in paths {
        if let Some(file) = open_existing(&path) {
            if try_lock(&file)? {
                unlock(&file);
            } else {
                holders.push(read_holder(&path));
            }
        }
    }
    Ok(holders)
}

/// Live tickets ahead of `ticket` and live tickets in all, removing the tickets whose waiter
/// died: those are no longer locked. Call it under the admit lock.
fn scan(dir: &Path, ticket: &Ticket) -> io::Result<(usize, usize)> {
    let mut names: Vec<String> = std::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.ends_with(TICKET_SUFFIX))
        .collect();
    names.sort();
    let (mut ahead, mut queued) = (0, 0);
    for name in names {
        if name == ticket.name {
            queued += 1;
            continue;
        }
        let path = dir.join(&name);
        // Gone since the listing: its waiter left the queue.
        let Some(file) = open_existing(&path) else {
            continue;
        };
        if try_lock(&file)? {
            // Its waiter is gone: the kernel released the lock with it.
            let _ = std::fs::remove_file(&path);
            unlock(&file);
            continue;
        }
        queued += 1;
        if name < ticket.name {
            ahead += 1;
        }
    }
    Ok((ahead, queued))
}

/// Sleep for `limit`, checking `stop` every `step`. Returns true when stopped.
fn nap(limit: Duration, step: Duration, stop: &mut impl FnMut() -> bool) -> bool {
    let until = Instant::now() + limit;
    loop {
        if stop() {
            return true;
        }
        let now = Instant::now();
        if now >= until {
            return false;
        }
        std::thread::sleep(step.min(until - now).max(Duration::from_millis(1)));
    }
}

/// The VRAM admission test: with `others_reserved` MiB reserved by admitted renders, a request
/// that would reserve `need` MiB is admitted while `free - others_reserved - need >= min_free`.
/// Returns the MiB it misses (0: admitted). The one definition of "not enough VRAM", for
/// [`acquire`] and for [`vram_pressure`].
pub fn vram_shortfall(free: u64, others_reserved: u64, need: u64, min_free: u64) -> u64 {
    min_free
        .saturating_add(others_reserved)
        .saturating_add(need)
        .saturating_sub(free)
}

/// Queue for a slot (and, with `min_free_mib`, for VRAM headroom beyond the live reservations),
/// checking `cancelled` at least every `slot_poll`. There is no deadline: the request waits until it is
/// admitted or cancelled. `on_wait` runs whenever what it waits for or its queue position
/// changes, for logs and progress.
pub fn acquire(
    request: &SlotRequest,
    probe: &mut dyn FreeVram,
    mut cancelled: impl FnMut() -> bool,
    mut on_wait: impl FnMut(Waiting),
) -> Result<Admission, AcquireError> {
    let started = Instant::now();
    let mut waiting_for: Option<WaitReason> = None;
    let mut last: Option<Waiting> = None;
    let mut note = |waiting: Waiting, waiting_for: &mut Option<WaitReason>| {
        *waiting_for = Some(waiting.reason);
        if last != Some(waiting) {
            last = Some(waiting);
            on_wait(waiting);
        }
    };
    let cancel = |waiting_for: Option<WaitReason>| AcquireError::Cancelled {
        waited: started.elapsed(),
        waiting_for: waiting_for.unwrap_or(WaitReason::Slot),
    };

    if let Some(parent) = request
        .prefix
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).map_err(AcquireError::Io)?;
    }
    let ticket = enqueue(request).map_err(AcquireError::Io)?;
    let dir = queue_dir(&request.prefix);
    let (mut slots, mut min_free_mib) = (request.slots, request.min_free_mib);
    let refresh = |slots: &mut usize, min_free_mib: &mut u64| {
        if let Some((s, m)) = request.refresh.and_then(|f| f()) {
            (*slots, *min_free_mib) = (s.max(1), m);
        }
    };
    loop {
        refresh(&mut slots, &mut min_free_mib);
        // Admission decisions are made one at a time (the queue's admit lock), so the free slots
        // and the VRAM headroom a request counts are not being taken by another queued request
        // meanwhile.
        let admit = lock_blocking(&dir.join(ADMIT_LOCK)).map_err(AcquireError::Io)?;
        let (ahead, queued) = scan(&dir, &ticket).map_err(AcquireError::Io)?;
        let free_slots = free_slots(&request.prefix, slots);
        // Every request ahead gets a free slot first: with `ahead` of them waiting, this one may
        // take one only while more than `ahead` are free.
        let reason = if ahead == 0 || ahead < free_slots {
            let vram = if min_free_mib == 0 {
                Ok((VramCheck::Off, None, None))
            } else if let Some(free) = probe.free_mib() {
                let (others, holders) = reserved(&dir).map_err(AcquireError::Io)?;
                let alone = holders == 0 && free_slots == slots;
                let need = if alone { 0 } else { request.expected_mib };
                if vram_shortfall(free, others, need, min_free_mib) == 0 {
                    Ok((VramCheck::Ok, Some(free), Some(others)))
                } else {
                    ticket.publish_need(need, min_free_mib);
                    Err(WaitReason::Vram)
                }
            } else {
                Ok((VramCheck::Unknown, None, None))
            };
            match vram {
                Ok((vram_check, free_mib, others_reserved_mib)) => {
                    if let Some(slot) = try_acquire_as(
                        &request.prefix,
                        slots,
                        request.holder.as_deref(),
                        request.holder_lock.as_deref(),
                    )
                    .map_err(AcquireError::Io)?
                    {
                        let reservation = match vram_check {
                            VramCheck::Ok => Some(std::sync::Arc::new(
                                reserve(&dir, &ticket, request.expected_mib)
                                    .map_err(AcquireError::Io)?,
                            )),
                            _ => None,
                        };
                        // Leave the queue before the next decision is made.
                        drop(ticket);
                        drop(admit);
                        return Ok(Admission {
                            slot,
                            slots,
                            waited: started.elapsed(),
                            waited_for: waiting_for,
                            free_mib,
                            others_reserved_mib,
                            vram_check,
                            reservation,
                        });
                    }
                    WaitReason::Slot
                }
                Err(reason) => reason,
            }
        } else {
            WaitReason::Slot
        };
        if reason != WaitReason::Vram {
            ticket.withdraw_need();
        }
        drop(admit);
        note(
            Waiting {
                reason,
                position: ahead + 1,
                queued,
            },
            &mut waiting_for,
        );
        // VRAM is read at most every vram_poll (each reading is an NVML call).
        let limit = match reason {
            WaitReason::Slot => request.slot_poll,
            WaitReason::Vram => request.vram_poll,
        };
        if cancelled() || nap(limit, request.slot_poll, &mut cancelled) {
            return Err(cancel(waiting_for));
        }
    }
}

/// VRAM pressure in `prefix`'s queue: the most a request waiting there for VRAM still misses by
/// [`vram_shortfall`], against the card's free VRAM now and the live reservations, the same test
/// that keeps it waiting. None when no request waits for VRAM, or the probe cannot read the card.
pub fn vram_pressure(prefix: &Path, probe: &mut dyn FreeVram) -> io::Result<Option<u64>> {
    let dir = queue_dir(prefix);
    if !dir.is_dir() {
        return Ok(None);
    }
    let _admit = lock_blocking(&dir.join(ADMIT_LOCK))?;
    let mut needs = Vec::new();
    for entry in std::fs::read_dir(&dir)?.filter_map(Result::ok) {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(ticket) = name.strip_suffix(NEED_SUFFIX) else {
            continue;
        };
        // A waiter that died left its need behind: not pressure, and removed.
        let Some(file) = open_existing(&dir.join(ticket)) else {
            let _ = std::fs::remove_file(entry.path());
            continue;
        };
        if try_lock(&file)? {
            unlock(&file);
            let _ = std::fs::remove_file(entry.path());
            continue;
        }
        let text = std::fs::read_to_string(entry.path()).unwrap_or_default();
        let mut numbers = text.split_whitespace().map(str::parse::<u64>);
        if let (Some(Ok(need)), Some(Ok(min_free))) = (numbers.next(), numbers.next()) {
            needs.push((need, min_free));
        }
    }
    if needs.is_empty() {
        return Ok(None);
    }
    let Some(free) = probe.free_mib() else {
        return Ok(None);
    };
    let (others, _) = reserved(&dir)?;
    let missing = needs
        .into_iter()
        .map(|(need, min_free)| vram_shortfall(free, others, need, min_free))
        .max()
        .unwrap_or(0);
    Ok((missing > 0).then_some(missing))
}

/// The directory where daemons keeping GPU render data register: `<prefix>-idle`.
pub fn idle_dir(prefix: &Path) -> PathBuf {
    let mut name = prefix.as_os_str().to_owned();
    name.push("-idle");
    PathBuf::from(name)
}

/// A daemon that keeps GPU render data between commands: `<prefix>-idle/<pid>`, locked while
/// the daemon keeps the data, holding when its last command ended (ms since the Unix epoch).
/// Under VRAM pressure the holder idle longest gives its data back first ([`Self::longest_idle`]).
/// Dropping it unregisters.
pub struct IdleHolder {
    file: File,
    path: PathBuf,
    last_work_ms: std::cell::Cell<u64>,
}

impl IdleHolder {
    pub fn register(prefix: &Path, last_work_ms: u64) -> io::Result<Self> {
        let dir = idle_dir(prefix);
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(std::process::id().to_string());
        let file = open_lock_file(&path)?;
        if !try_lock(&file)? {
            return Err(io::Error::other(
                "this process's idle record is already locked",
            ));
        }
        close_in_forked_children(&file);
        let holder = Self {
            file,
            path,
            last_work_ms: std::cell::Cell::new(u64::MAX),
        };
        holder.set_last_work(last_work_ms);
        Ok(holder)
    }

    /// Record when the daemon's last command ended (written only when it changed).
    pub fn set_last_work(&self, ms: u64) {
        if self.last_work_ms.replace(ms) != ms {
            write_number(&self.file, ms);
        }
    }

    /// Whether no other live holder has been idle longer than this one (an earlier last
    /// command; the lower pid on a tie). Records whose daemon died are removed.
    pub fn longest_idle(&self) -> io::Result<bool> {
        let me = (self.last_work_ms.get(), std::process::id());
        for entry in std::fs::read_dir(idle_dir_of(&self.path))?.filter_map(Result::ok) {
            let path = entry.path();
            if path == self.path {
                continue;
            }
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.parse::<u32>().ok())
            else {
                continue;
            };
            let Some(file) = open_existing(&path) else {
                continue;
            };
            if try_lock(&file)? {
                let _ = std::fs::remove_file(&path);
                unlock(&file);
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            if let Ok(ms) = text.trim().parse::<u64>()
                && (ms, pid) < me
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

fn idle_dir_of(record: &Path) -> &Path {
    record.parent().unwrap_or(Path::new("."))
}

impl Drop for IdleHolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        forget_in_forked_children(&self.file);
        unlock(&self.file);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, mpsc};

    /// A slot prefix in its own temporary directory, removed when the test ends (also on
    /// panic), so the suite leaves nothing behind in the temp directory.
    struct Prefix {
        dir: PathBuf,
        path: PathBuf,
    }

    impl Prefix {
        fn new(tag: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("ba-gpu-slot-unit-{}-{tag}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let path = dir.join("slot");
            Self { dir, path }
        }
    }

    impl std::ops::Deref for Prefix {
        type Target = Path;

        fn deref(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for Prefix {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn prefix(tag: &str) -> Prefix {
        Prefix::new(tag)
    }

    fn fast(slots: usize, min_free_mib: u64, prefix: &Path) -> SlotRequest {
        SlotRequest {
            slot_poll: Duration::from_millis(5),
            vram_poll: Duration::from_millis(10),
            ..SlotRequest::new(slots, min_free_mib, prefix)
        }
    }

    fn no_vram() -> impl FnMut() -> Option<u64> {
        || None
    }

    /// Many requests filing tickets, waiting, being admitted and leaving at once, over and over,
    /// with the queue emptying again and again: no request fails because a queue
    /// file vanished under it.
    #[test]
    fn concurrent_requests_never_lose_a_queue_file() {
        let prefix = prefix("churn");
        let until = Instant::now() + Duration::from_secs(8);
        let errors = Arc::new(std::sync::Mutex::new(Vec::new()));
        let cycles = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let threads: Vec<_> = (0..16)
            .map(|_| {
                let (p, errors, cycles) = (prefix.to_path_buf(), errors.clone(), cycles.clone());
                std::thread::spawn(move || {
                    let request = SlotRequest {
                        slot_poll: Duration::from_millis(1),
                        ..fast(2, 0, &p)
                    };
                    while Instant::now() < until && errors.lock().unwrap().is_empty() {
                        match acquire(&request, &mut no_vram(), || false, |_| {}) {
                            Ok(admission) => drop(admission),
                            Err(e) => errors.lock().unwrap().push(e.to_string()),
                        }
                        cycles.fetch_add(1, Ordering::SeqCst);
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        let errors = errors.lock().unwrap();
        assert!(
            errors.is_empty(),
            "after {} cycles: {errors:?}",
            cycles.load(Ordering::SeqCst)
        );
    }

    /// Every test's slot prefix goes with the test, so repeated runs of the suite leave
    /// nothing behind in the temp directory (640 stale directories had accumulated).
    #[test]
    fn slot_prefix_directories_do_not_outlive_the_test() {
        let dir = {
            let prefix = prefix("cleanup");
            let _slot = try_acquire(&prefix, 1).unwrap().expect("slot 1");
            assert!(lock_path(&prefix, 1).is_file());
            prefix.dir.clone()
        };
        assert!(!dir.exists(), "{} outlived its test", dir.display());
    }

    #[test]
    fn slot_states_name_the_holder_and_clear_on_release() {
        let prefix = prefix("states");
        let free = slot_states(&prefix, 2);
        assert!(
            free.iter().all(|s| !s.taken && s.holder.is_none()),
            "{free:?}"
        );
        let held = try_acquire_as(&prefix, 2, Some("shots"), None)
            .unwrap()
            .expect("slot 1");
        let anon = try_acquire(&prefix, 2).unwrap().expect("slot 2");
        let states = slot_states(&prefix, 2);
        assert!(states[0].taken && states[1].taken, "{states:?}");
        let holder = states[0].holder.clone().expect("holder of slot 1");
        assert_eq!(holder.session.as_deref(), Some("shots"));
        assert_eq!(holder.pid, std::process::id());
        assert!(holder.held_s.unwrap() < 60, "{holder:?}");
        // A wrapper's flock leaves no session, only the pid of whoever locked it.
        let anon_holder = states[1].holder.clone().expect("holder of slot 2");
        assert_eq!(anon_holder.session, None);
        assert_eq!(anon_holder.pid, std::process::id());
        drop(held);
        drop(anon);
        let after = slot_states(&prefix, 2);
        assert!(
            after.iter().all(|s| !s.taken && s.holder.is_none()),
            "a released slot keeps no holder record: {after:?}"
        );
    }

    /// A daemon killed while holding a slot leaves its record behind; a later holder that writes
    /// none (a wrapper's flock) must not be reported as that daemon.
    #[test]
    fn a_holder_whose_daemon_released_its_life_lock_is_not_named() {
        let prefix = prefix("gone-holder");
        let life_path = prefix.dir.join("daemon.lock");
        let life = crate::LifeLock::acquire(&life_path).unwrap();
        let held = try_acquire_as(&prefix, 1, Some("gone"), Some(&life_path))
            .unwrap()
            .expect("slot 1");
        let named = slot_states(&prefix, 1)[0].holder.clone().expect("holder");
        assert_eq!(named.session.as_deref(), Some("gone"));
        drop(life);
        // Released once no other reference remains (a process another test thread is spawning
        // shares it until its exec).
        assert!(crate::liveness::wait_gone(
            &life_path,
            Instant::now() + Duration::from_secs(5)
        ));
        let states = slot_states(&prefix, 1);
        assert!(states[0].taken && states[0].holder.is_none(), "{states:?}");
        drop(held);
    }

    #[test]
    fn lock_paths_match_flock_wrappers() {
        assert_eq!(
            lock_path(Path::new("/tmp/csk-gpu-slot"), 2),
            PathBuf::from("/tmp/csk-gpu-slot-2.lock")
        );
    }

    #[test]
    fn slots_are_exclusive_and_released_on_drop() {
        let prefix = prefix("exclusive");
        let first = try_acquire(&prefix, 2).unwrap().expect("slot 1");
        let second = try_acquire(&prefix, 2).unwrap().expect("slot 2");
        assert_eq!((first.index, second.index), (1, 2));
        assert!(
            try_acquire(&prefix, 2).unwrap().is_none(),
            "both slots are taken"
        );
        drop(first);
        let again = try_acquire(&prefix, 2)
            .unwrap()
            .expect("slot 1 is free again");
        assert_eq!(again.index, 1);
        assert!(again.path.ends_with("slot-1.lock"));
    }

    #[test]
    fn uncontended_acquire_skips_vram_when_off() {
        let prefix = prefix("off");
        let mut probe = || -> Option<u64> { panic!("min_free_mib 0 must not probe") };
        let admission = acquire(&fast(1, 0, &prefix), &mut probe, || false, |_| {}).unwrap();
        assert_eq!(admission.vram_check, VramCheck::Off);
        assert_eq!(admission.waited_for, None);
        assert_eq!(admission.slot.index, 1);
    }

    #[test]
    fn unknown_probe_grants_without_check() {
        let prefix = prefix("unknown");
        let admission = acquire(&fast(1, 4000, &prefix), &mut no_vram(), || false, |_| {}).unwrap();
        assert_eq!(admission.vram_check, VramCheck::Unknown);
        assert_eq!(admission.free_mib, None);
    }

    /// Waiting for VRAM holds the request's ticket, not a slot: the slot stays free meanwhile.
    #[test]
    fn waits_for_free_vram_without_holding_a_slot() {
        let prefix = prefix("vram");
        let readings = std::cell::Cell::new(0u32);
        let mut probe = || {
            readings.set(readings.get() + 1);
            Some(if readings.get() < 3 { 1000 } else { 6000 })
        };
        let mut reasons = Vec::new();
        let mut slot_free = Vec::new();
        let admission = acquire(
            &fast(1, 4000, &prefix),
            &mut probe,
            || false,
            |w| {
                reasons.push(w.reason);
                slot_free.push(!slot_states(&prefix, 1)[0].taken);
            },
        )
        .unwrap();
        assert_eq!(admission.vram_check, VramCheck::Ok);
        assert_eq!(admission.free_mib, Some(6000));
        assert_eq!(admission.waited_for, Some(WaitReason::Vram));
        assert_eq!(reasons, vec![WaitReason::Vram]);
        assert_eq!(slot_free, vec![true]);
        assert_eq!(readings.get(), 3);
    }

    /// With 10000 MiB free and nothing allocated yet, two requests expecting 3000 MiB each fit
    /// above a 4000 MiB headroom; a third waits for VRAM until one of them ends.
    #[test]
    fn concurrent_admissions_keep_free_minus_reservations_above_the_headroom() {
        let prefix = prefix("reserve");
        let request = SlotRequest {
            expected_mib: 3000,
            ..fast(4, 4000, &prefix)
        };
        let a = acquire(&request, &mut || Some(10_000), || false, |_| {}).unwrap();
        let b = acquire(&request, &mut || Some(10_000), || false, |_| {}).unwrap();
        assert_eq!(a.others_reserved_mib, Some(0));
        assert_eq!(b.others_reserved_mib, Some(3000));
        assert_eq!(reserved(&queue_dir(&prefix)).unwrap(), (6000, 2));
        let (tx, rx) = mpsc::channel();
        let third_request = request.clone();
        let third = std::thread::spawn(move || {
            acquire(
                &third_request,
                &mut || Some(10_000),
                || false,
                |w| {
                    let _ = tx.send(w.reason);
                },
            )
            .unwrap()
            .others_reserved_mib
        });
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            WaitReason::Vram
        );
        std::thread::sleep(Duration::from_millis(50));
        assert!(!third.is_finished(), "10000 - 6000 - 3000 < 4000 admitted");
        drop(a);
        assert_eq!(third.join().unwrap(), Some(3000));
        drop(b);
        assert_eq!(reserved(&queue_dir(&prefix)).unwrap(), (0, 0));
    }

    /// Memory a holder has allocated counts once: it lowers its reservation by as much as the
    /// card's free VRAM drops, so the next request sees the same headroom as before.
    #[test]
    fn allocated_memory_is_not_counted_twice() {
        let prefix = prefix("once");
        let free = Arc::new(AtomicU64::new(10_000));
        let probe = |free: Arc<AtomicU64>| move || Some(free.load(Ordering::SeqCst));
        let request = SlotRequest {
            expected_mib: 3000,
            ..fast(2, 4000, &prefix)
        };
        let a = acquire(&request, &mut probe(free.clone()), || false, |_| {}).unwrap();
        // a allocates 2000 of its 3000.
        free.store(8000, Ordering::SeqCst);
        a.reservation.as_ref().expect("reserved").update(1000);
        // 8000 - 1000 - 3000 = 4000: admitted at once. Counting a's 2000 both as used and as
        // reserved would leave 2000.
        let b = acquire(
            &request,
            &mut probe(free.clone()),
            || false,
            |w| panic!("waited: {w:?}"),
        )
        .unwrap();
        assert_eq!(b.others_reserved_mib, Some(1000));
    }

    /// The holder process of [`a_dead_holders_reservation_vanishes`]: it locks the reservation
    /// named by BA_TEST_RESERVATION as a daemon does and keeps it until it is killed.
    #[cfg(unix)]
    #[test]
    #[ignore = "the reservation holder a_dead_holders_reservation_vanishes spawns and kills"]
    fn reservation_holder() {
        let path = std::env::var_os("BA_TEST_RESERVATION")
            .expect("run by a_dead_holders_reservation_vanishes");
        let file = open_lock_file(Path::new(&path)).unwrap();
        assert!(try_lock(&file).unwrap(), "the reservation is free");
        std::thread::sleep(Duration::from_secs(60));
    }

    /// A reservation whose holder died is no longer locked: the next decision removes it and
    /// admits the request it held back.
    #[cfg(unix)]
    #[test]
    fn a_dead_holders_reservation_vanishes() {
        let prefix = prefix("dead-reserve");
        let dir = queue_dir(&prefix);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(format!("{:03}-{:020}{RESERVE_SUFFIX}", PRIORITY_MAX, 0));
        std::fs::write(&file, format!("{:020}\n", 9000)).unwrap();
        // This test binary, not flock(1): the holder exists on every Unix this runs on.
        let mut holder = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "gpu_slot::tests::reservation_holder",
                "--ignored",
            ])
            .env("BA_TEST_RESERVATION", &file)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // Probe without removing: `reserved` would delete the file before the holder locks it.
        let locked = |path: &Path| {
            let file = open_lock_file(path).unwrap();
            let free = try_lock(&file).unwrap();
            if free {
                unlock(&file);
            }
            !free
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while !locked(&file) {
            assert!(
                Instant::now() < deadline,
                "the holder never locked its reservation"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(reserved(&dir).unwrap(), (9000, 1));
        // Another slot holder, so the request is not alone on the card.
        let _other = try_acquire(&prefix, 2).unwrap().unwrap();
        let (tx, rx) = mpsc::channel();
        let request = SlotRequest {
            expected_mib: 3000,
            ..fast(2, 4000, &prefix)
        };
        let waiter = std::thread::spawn(move || {
            acquire(
                &request,
                &mut || Some(10_000),
                || false,
                |w| {
                    let _ = tx.send(w.reason);
                },
            )
            .map(|a| a.others_reserved_mib)
        });
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            WaitReason::Vram
        );
        holder.kill().unwrap();
        holder.wait().unwrap();
        assert_eq!(waiter.join().unwrap().unwrap(), Some(0));
        assert!(!file.exists(), "the dead reservation was removed");
    }

    /// Alone on the card (no slot taken, no reservation), a request needs only the headroom: a
    /// peak larger than the card does not hold it back forever.
    #[test]
    fn a_request_alone_needs_only_the_headroom() {
        let prefix = prefix("alone");
        let request = SlotRequest {
            expected_mib: 50_000,
            ..fast(2, 4000, &prefix)
        };
        let admission = acquire(
            &request,
            &mut || Some(10_000),
            || false,
            |w| panic!("waited: {w:?}"),
        )
        .unwrap();
        assert_eq!(admission.vram_check, VramCheck::Ok);
    }

    #[test]
    fn queued_request_gets_the_slot_when_it_frees() {
        let prefix = prefix("queue");
        let held = try_acquire(&prefix, 1).unwrap().unwrap();
        let (tx, rx) = mpsc::channel();
        let p = prefix.to_path_buf();
        let waiter = std::thread::spawn(move || {
            let mut reasons = Vec::new();
            let admission = acquire(
                &fast(1, 0, &p),
                &mut no_vram(),
                || false,
                |w| {
                    reasons.push(w.reason);
                    let _ = tx.send(());
                },
            )
            .unwrap();
            (
                admission.slot.index,
                admission.waited,
                admission.waited_for,
                reasons,
            )
        });
        rx.recv_timeout(Duration::from_secs(5))
            .expect("waiter queued");
        std::thread::sleep(Duration::from_millis(50));
        drop(held);
        let (index, waited, waited_for, reasons) = waiter.join().unwrap();
        assert_eq!(index, 1);
        assert!(waited >= Duration::from_millis(50), "{waited:?}");
        assert_eq!(waited_for, Some(WaitReason::Slot));
        assert_eq!(reasons, vec![WaitReason::Slot]);
    }

    #[test]
    fn queued_request_is_cancellable() {
        let prefix = prefix("cancel");
        let _held = try_acquire(&prefix, 1).unwrap().unwrap();
        let flag = Arc::new(AtomicBool::new(false));
        let f = Arc::clone(&flag);
        let p = prefix.to_path_buf();
        let waiter = std::thread::spawn(move || {
            acquire(
                &fast(1, 0, &p),
                &mut no_vram(),
                || f.load(Ordering::SeqCst),
                |_| {},
            )
        });
        std::thread::sleep(Duration::from_millis(30));
        flag.store(true, Ordering::SeqCst);
        match waiter.join().unwrap() {
            Err(AcquireError::Cancelled { waiting_for, .. }) => {
                assert_eq!(waiting_for, WaitReason::Slot)
            }
            other => panic!("expected Cancelled, got {other:?}"),
        }
    }

    /// A waiter's reported place, once it is in the queue.
    fn queued_at(waiting: &Waiting) -> Option<usize> {
        (waiting.reason == WaitReason::Slot).then_some(waiting.position)
    }

    /// Start a waiter on `prefix` (cap `slots`, `priority`) that reports its admission order on
    /// `admitted` and holds the slot for `hold`; returns once it is queued.
    fn spawn_waiter(
        prefix: &Path,
        slots: usize,
        priority: i32,
        label: usize,
        hold: Duration,
        admitted: mpsc::Sender<usize>,
    ) -> std::thread::JoinHandle<()> {
        let (queued_tx, queued_rx) = mpsc::channel();
        let p = prefix.to_path_buf();
        let handle = std::thread::spawn(move || {
            let mut request = fast(slots, 0, &p);
            request.priority = priority;
            let admission = acquire(
                &request,
                &mut no_vram(),
                || false,
                |w| {
                    if queued_at(&w).is_some() {
                        let _ = queued_tx.send(());
                    }
                },
            )
            .unwrap();
            admitted.send(label).unwrap();
            std::thread::sleep(hold);
            drop(admission);
        });
        queued_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("waiter queued");
        handle
    }

    /// Many waiters behind a full GPU are admitted one at a time in the order they arrived,
    /// and every one of them gets in: nobody gives up while it waits, however long that is.
    #[test]
    fn many_waiters_are_admitted_in_arrival_order() {
        let prefix = prefix("fifo");
        let held = try_acquire(&prefix, 1).unwrap().unwrap();
        let (tx, rx) = mpsc::channel();
        let waiters: Vec<_> = (0..8)
            .map(|i| spawn_waiter(&prefix, 1, 0, i, Duration::from_millis(20), tx.clone()))
            .collect();
        // Far longer than any single poll: the queue holds them all.
        std::thread::sleep(Duration::from_millis(500));
        assert!(
            rx.try_recv().is_err(),
            "nobody is admitted while the slot is held"
        );
        drop(held);
        let order: Vec<usize> = (0..8)
            .map(|_| rx.recv_timeout(Duration::from_secs(10)).expect("admitted"))
            .collect();
        assert_eq!(order, (0..8).collect::<Vec<_>>());
        for waiter in waiters {
            waiter.join().unwrap();
        }
        assert!(
            std::fs::read_dir(queue_dir(&prefix))
                .unwrap()
                .filter_map(Result::ok)
                .all(|e| !e.file_name().to_string_lossy().ends_with(TICKET_SUFFIX)),
            "every ticket left the queue"
        );
    }

    /// With two slots, two of the queue are admitted together, still in order.
    #[test]
    fn the_cap_admits_that_many_at_once() {
        let prefix = prefix("cap");
        let (a, b) = (
            try_acquire(&prefix, 2).unwrap().unwrap(),
            try_acquire(&prefix, 2).unwrap().unwrap(),
        );
        let (tx, rx) = mpsc::channel();
        let waiters: Vec<_> = (0..4)
            .map(|i| spawn_waiter(&prefix, 2, 0, i, Duration::from_millis(300), tx.clone()))
            .collect();
        drop(a);
        drop(b);
        // The first two of the queue are admitted together (in either order).
        let mut first = [
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        ];
        first.sort();
        assert_eq!(first, [0, 1]);
        assert!(
            rx.try_recv().is_err(),
            "a third waits while two hold the cap"
        );
        let mut rest = [
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        ];
        rest.sort();
        assert_eq!(rest, [2, 3]);
        for waiter in waiters {
            waiter.join().unwrap();
        }
    }

    /// A higher priority is admitted before every lower one that waits, in arrival order within
    /// its level; the lower ones follow.
    #[test]
    fn higher_priority_goes_first_and_lower_ones_follow() {
        let prefix = prefix("priority");
        let held = try_acquire(&prefix, 1).unwrap().unwrap();
        let (tx, rx) = mpsc::channel();
        let short = Duration::from_millis(10);
        let waiters = vec![
            spawn_waiter(&prefix, 1, 0, 0, short, tx.clone()),
            spawn_waiter(&prefix, 1, 0, 1, short, tx.clone()),
            spawn_waiter(&prefix, 1, 10, 2, short, tx.clone()),
            spawn_waiter(&prefix, 1, 10, 3, short, tx.clone()),
            spawn_waiter(&prefix, 1, -5, 4, short, tx.clone()),
        ];
        drop(held);
        let order: Vec<usize> = (0..5)
            .map(|_| rx.recv_timeout(Duration::from_secs(10)).expect("admitted"))
            .collect();
        assert_eq!(order, vec![2, 3, 0, 1, 4]);
        for waiter in waiters {
            waiter.join().unwrap();
        }
    }

    /// A waiter reports its place in the queue as it moves up.
    #[test]
    fn a_waiter_reports_its_queue_position() {
        let prefix = prefix("position");
        let held = try_acquire(&prefix, 1).unwrap().unwrap();
        let (tx, rx) = mpsc::channel();
        let first = spawn_waiter(&prefix, 1, 0, 0, Duration::from_millis(200), tx.clone());
        let (seen_tx, seen_rx) = mpsc::channel();
        let p = prefix.to_path_buf();
        let second = std::thread::spawn(move || {
            acquire(
                &fast(1, 0, &p),
                &mut no_vram(),
                || false,
                |w| {
                    let _ = seen_tx.send(w);
                },
            )
            .unwrap()
        });
        let at = seen_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!((at.position, at.queued), (2, 2), "{at:?}");
        drop(held);
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), 0);
        let next = seen_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!((next.position, next.queued), (1, 1), "{next:?}");
        first.join().unwrap();
        second.join().unwrap();
    }

    /// A waiter killed in the queue holds nobody up: the kernel released its ticket's lock, and
    /// the next request removes the ticket and goes ahead.
    #[test]
    fn a_dead_waiter_holds_nobody_up() {
        let available = std::process::Command::new("flock")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
        if !available {
            return; // util-linux flock(1) not installed
        }
        let prefix = prefix("dead");
        let dir = queue_dir(&prefix);
        std::fs::create_dir_all(&dir).unwrap();
        // A waiter that arrived first (lowest sequence number) holds its ticket, then dies.
        let ticket = dir.join(format!("{:03}-{:020}{TICKET_SUFFIX}", PRIORITY_MAX, 0));
        let mut waiter = std::process::Command::new("flock")
            .args(["-F", ticket.to_str().unwrap(), "sleep", "60"])
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let free = |path: &Path| {
            let Ok(file) = open_lock_file(path) else {
                return true;
            };
            let free = try_lock(&file).unwrap_or(true);
            if free {
                unlock(&file);
            }
            free
        };
        while free(&ticket) {
            assert!(Instant::now() < deadline, "flock(1) never took the ticket");
            std::thread::sleep(Duration::from_millis(10));
        }
        let (tx, rx) = mpsc::channel();
        let p = prefix.to_path_buf();
        let behind = std::thread::spawn(move || {
            let admission = acquire(
                &fast(1, 0, &p),
                &mut no_vram(),
                || false,
                |w| {
                    let _ = tx.send(w);
                },
            )
            .unwrap();
            admission.slot.index
        });
        let at = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(at.position, 2, "behind the live waiter: {at:?}");
        let _ = waiter.kill();
        let _ = waiter.wait();
        assert_eq!(behind.join().unwrap(), 1);
        assert!(!ticket.exists(), "the dead waiter's ticket was removed");
    }

    /// A process that takes slot files by plain flock (a daemon from before the queue) never
    /// shares a slot with a queued request: the queue's first request waits until it lets go.
    #[test]
    fn a_plain_flock_holder_keeps_its_slot() {
        let prefix = prefix("old-holder");
        let old = try_acquire(&prefix, 1).unwrap().unwrap();
        let (tx, rx) = mpsc::channel();
        let waiter = spawn_waiter(&prefix, 1, 0, 0, Duration::ZERO, tx);
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            rx.try_recv().is_err(),
            "admitted while the old holder had the slot"
        );
        drop(old);
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), 0);
        waiter.join().unwrap();
    }

    #[test]
    fn interoperates_with_the_flock_command() {
        let available = std::process::Command::new("flock")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
        if !available {
            return; // util-linux flock(1) not installed
        }
        let prefix = prefix("flock-cli");
        let held = try_acquire(&prefix, 1).unwrap().unwrap();
        let busy = std::process::Command::new("flock")
            .args(["-n", held.path.to_str().unwrap(), "true"])
            .status()
            .unwrap();
        assert!(!busy.success(), "flock(1) must see our slot as taken");
        drop(held);
        let free = std::process::Command::new("flock")
            .args(["-n", lock_path(&prefix, 1).to_str().unwrap(), "true"])
            .status()
            .unwrap();
        assert!(free.success(), "flock(1) must get the released slot");
        // And the other way round: a slot flock(1) holds is taken for us.
        let mut child = std::process::Command::new("flock")
            .args([lock_path(&prefix, 1).to_str().unwrap(), "sleep", "5"])
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while try_acquire(&prefix, 1).unwrap().is_some() {
            assert!(Instant::now() < deadline, "flock(1) never took the slot");
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    /// "Pressure" is the admission test itself, read from outside: with a render admitted and
    /// reserving 300 MiB, a second one (not alone, so its own 800 MiB reservation counts) waits
    /// while 1000 MiB are free and 100 must stay free; an idle daemon reading the queue sees the
    /// same 200 MiB missing, and no pressure once the waiter is in.
    #[test]
    fn pressure_is_the_admission_test_read_from_outside() {
        let prefix = prefix("pressure");
        let free = Arc::new(AtomicU64::new(1000));
        let probe = |free: &Arc<AtomicU64>| {
            let free = free.clone();
            move || Some(free.load(Ordering::SeqCst))
        };
        let first = acquire(
            &SlotRequest {
                expected_mib: 300,
                ..fast(2, 100, &prefix)
            },
            &mut probe(&free),
            || false,
            |_| {},
        )
        .expect("the first render is admitted");
        assert_eq!(first.vram_check, VramCheck::Ok);
        assert_eq!(vram_pressure(&prefix, &mut probe(&free)).unwrap(), None);

        let (p, f) = (prefix.to_path_buf(), free.clone());
        let waiter = std::thread::spawn(move || {
            let mut reasons = Vec::new();
            let admission = acquire(
                &SlotRequest {
                    expected_mib: 800,
                    ..fast(2, 100, &p)
                },
                &mut move || Some(f.load(Ordering::SeqCst)),
                || false,
                |waiting| reasons.push(waiting.reason),
            );
            (admission, reasons)
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        let missing = loop {
            if let Some(missing) = vram_pressure(&prefix, &mut probe(&free)).unwrap() {
                break missing;
            }
            assert!(
                Instant::now() < deadline,
                "the waiter never showed as pressure"
            );
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(missing, vram_shortfall(1000, 300, 800, 100));
        assert_eq!(missing, 200);

        free.store(1199, Ordering::SeqCst);
        assert_eq!(vram_pressure(&prefix, &mut probe(&free)).unwrap(), Some(1));
        free.store(1200, Ordering::SeqCst);
        let (admission, reasons) = waiter.join().unwrap();
        let admission = admission.expect("admitted once 200 MiB more are free");
        assert_eq!(admission.waited_for, Some(WaitReason::Vram));
        assert_eq!(reasons, vec![WaitReason::Vram]);
        assert_eq!(vram_pressure(&prefix, &mut probe(&free)).unwrap(), None);
        drop((first, admission));
    }

    /// A waiter that died leaves its need with an unlocked ticket: that is no pressure, and the
    /// leftover is removed.
    #[test]
    fn a_dead_waiters_need_is_no_pressure() {
        let prefix = prefix("deadneed");
        let dir = queue_dir(&prefix);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("100-00000000000000000001.ticket"), "").unwrap();
        std::fs::write(dir.join("100-00000000000000000001.ticket.vram"), "500 9000").unwrap();
        std::fs::write(dir.join("100-00000000000000000002.ticket.vram"), "500 9000").unwrap();
        assert_eq!(vram_pressure(&prefix, &mut || Some(100)).unwrap(), None);
        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(NEED_SUFFIX))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    /// Among the daemons keeping render data, the one whose last command ended first gives its
    /// data back first; a record whose daemon died is removed.
    #[test]
    fn the_holder_idle_longest_goes_first() {
        let prefix = prefix("idle");
        let me = IdleHolder::register(&prefix, 5000).unwrap();
        assert!(me.longest_idle().unwrap(), "alone");

        let other = idle_dir(&prefix).join((std::process::id() + 1).to_string());
        let file = open_lock_file(&other).unwrap();
        assert!(try_lock(&file).unwrap());
        write_number(&file, 4000);
        assert!(
            !me.longest_idle().unwrap(),
            "the other has been idle longer"
        );
        write_number(&file, 6000);
        assert!(me.longest_idle().unwrap(), "this one has been idle longer");
        me.set_last_work(7000);
        assert!(!me.longest_idle().unwrap(), "this one worked since");

        unlock(&file);
        drop(file);
        assert!(me.longest_idle().unwrap(), "the other daemon died");
        assert!(!other.exists(), "its record is removed");
        drop(me);
        assert_eq!(std::fs::read_dir(idle_dir(&prefix)).unwrap().count(), 0);
    }
}

#[cfg(feature = "farm")]
mod farm;
#[cfg(feature = "farm")]
pub use farm::{
    FARM_PRIORITY, FARM_SESSION_PREFIX, FarmSlot, farm_busy, farm_pressure, farm_priority,
    farm_try_acquire,
};
