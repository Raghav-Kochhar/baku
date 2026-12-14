//! The home broker is the only authority over a run. The trust record, peer
//! epochs, scheduling transitions and the final durable receipt share a fence.
//! No application-visible task or destination crosses this boundary.
use crate::{
    CancellationToken, Device, Hash, Id, Unit,
    invite::Invite,
    journal::{Journal, Receipt},
    leases::{Lease, Owner},
    manifest::Manifest,
    png, random,
    scheduler::Scheduler,
    sha256,
    transfer::{MAX_IMAGE, MAX_SCENE},
    trust::Trust,
};
use anyhow::{Context, Result, bail, ensure};
use ba_protocol::farm::RunSpec;
use iroh::{EndpointAddr, EndpointId, endpoint::Connection};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};
use tokio::sync::{Notify, Semaphore};

/// A release/build fence and a separately certified render cohort.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cohort {
    pub abi: Hash,
    pub profile: Hash,
    pub device: Device,
}

impl Cohort {
    pub fn valid(&self) -> bool {
        self.abi != [0; 32] && self.profile != [0; 32]
    }
}

const LOCAL: Owner = Owner::HOME;
const MAX_RUNS: usize = 16;
const MAX_PEERS: usize = 32;
const HISTORY: usize = 8;

pub(crate) struct Bundle {
    pub scene: Arc<dyn AsRef<[u8]> + Send + Sync>,
    pub manifest: Manifest,
    pub descriptor: Vec<u8>,
    pub digest: Hash,
}

impl Bundle {
    pub fn for_device(self: &Arc<Self>, device: Device) -> Result<Arc<Self>> {
        if device == self.manifest.recipe.device {
            return Ok(self.clone());
        }
        let mut manifest = self.manifest.clone();
        manifest.recipe.device = device;
        let descriptor = manifest.encode()?;
        Ok(Arc::new(Self {
            scene: self.scene.clone(),
            manifest,
            digest: sha256(&descriptor),
            descriptor,
        }))
    }
}

struct Probe {
    slot: u32,
    device: Device,
    scheduler: Scheduler,
    metrics: Option<png::Metrics>,
}

pub(crate) struct Run {
    pub id: Id,
    pub generation: Id,
    pub spec: RunSpec,
    pub bundle: Arc<Bundle>,
    pub scheduler: Scheduler,
    pub cancel: CancellationToken,
    pub declined: BTreeSet<Hash>,
    pub refusal: Option<Value>,
    last_committed: Option<i32>,
    pub input: u64,
    pub hits: u64,
    pub output: u64,
    pub relay: Arc<std::sync::atomic::AtomicU64>,
    journal: Journal,
    receipts: VecDeque<(u32, u64)>,
    pub local_count: u32,
    probes: BTreeMap<Owner, Probe>,
    mixed: Option<Device>,
    trace: VecDeque<Value>,
    pub started: Instant,
    pub local_frame: Option<i32>,
    contributors: BTreeMap<Hash, u32>,
}

impl Run {
    /// Each new negotiated profile first computes the *same* reference
    /// ordinal as home. Its receipt is durable but in a disjoint journal
    /// namespace. It never advances public progress or replaces home pixels.
    pub(crate) fn pull(
        &mut self,
        owner: Owner,
        device: Device,
        calibrate: bool,
        lanes: usize,
        now: Instant,
    ) -> Result<Option<Lease>> {
        if self.declined.contains(&owner.peer) || !self.scheduler.can_delegate() {
            return Ok(None);
        }
        if calibrate {
            if !self.probes.contains_key(&owner) {
                ensure!(
                    self.probes.len() < MAX_PEERS,
                    "too many calibration attempts"
                );
                let slot = u32::MAX - self.probes.len() as u32;
                self.probes.insert(
                    owner,
                    Probe {
                        slot,
                        device,
                        scheduler: Scheduler::new(&self.spec.frames[..1], 1)?,
                        metrics: None,
                    },
                );
            }
            let probe = self.probes.get_mut(&owner).context("missing calibration")?;
            match probe.metrics {
                None => return Ok(probe.scheduler.pull(owner, 1, now)),
                Some(m) if !m.acceptable() => return Ok(None),
                Some(_) => {}
            }
        }
        Ok(self.scheduler.pull_remote(owner, lanes, now))
    }

    pub(crate) fn probing(&self, owner: Owner) -> bool {
        self.probes.get(&owner).is_some_and(|p| p.metrics.is_none())
    }

    /// A yielded probe can retry until its own budget is spent. Fence
    /// the peer for this run before it advertises credit again, even on
    /// a new connection. The main frame queue still belongs to all lanes.
    pub(crate) fn release(&mut self, owner: Owner) {
        let probing = self.probing(owner);
        let scheduler = self.authority_mut(owner);
        scheduler.release(owner);
        if probing && scheduler.failed() {
            self.declined.insert(owner.peer);
        }
    }

    pub(crate) fn authority(&self, owner: Owner) -> &Scheduler {
        match self.probes.get(&owner) {
            Some(p) if p.metrics.is_none() => &p.scheduler,
            _ => &self.scheduler,
        }
    }
    pub(crate) fn authority_mut(&mut self, owner: Owner) -> &mut Scheduler {
        match self.probes.get_mut(&owner) {
            Some(p) if p.metrics.is_none() => &mut p.scheduler,
            _ => &mut self.scheduler,
        }
    }

    fn unit(&self, ordinal: u32) -> Unit {
        Unit {
            ordinal,
            frame: self.spec.frames[ordinal as usize],
            recipe_index: 0,
        }
    }

    fn summary(&self) -> Value {
        let probes:Vec<_>=self.probes.values().filter_map(|p| p.metrics.map(|m|json!({
            "device":p.device.backend(),"frame":self.spec.frames[0],"mae_milli":m.mae_milli,"max":m.max,"accepted":m.acceptable()
        }))).collect();
        let lanes: Vec<_> = self
            .contributors
            .iter()
            .map(|(peer, count)| {
                json!({
                    "id":hex::encode(peer),"verified":count
                })
            })
            .collect();
        json!({
            "session":self.spec.session, "job":self.spec.job,
            "stage":if self.scheduler.complete() {"complete"} else if self.cancel.is_cancelled() {"cancelled"} else {"render"},
            "verified":self.scheduler.verified(), "total":self.spec.frames.len(),
            "in_flight":self.scheduler.in_flight(), "retries":self.scheduler.retries(),
            "input_bytes_sent":self.input, "cache_hit_bytes":self.hits,
            "output_bytes":self.output, "eta_s":self.scheduler.eta_s(),
            "relay_bytes":self.relay.load(std::sync::atomic::Ordering::Relaxed),
            "ineligibility":self.refusal, "last_committed_frame":self.last_committed,
            "home_frames":self.local_count,"lanes":lanes,
            "cycles":self.spec.recipe.device.backend(), "calibration":probes,
            "provenance":self.trace,
        })
    }
}

/// A live connection provides path observations and an EOF/revocation
/// fence. Only Tear can drive those events in a deterministic order.
pub(crate) enum PeerLink {
    Quic(Connection),
    #[cfg(feature = "test-hooks")]
    Controlled,
}

impl PeerLink {
    pub fn path(&self) -> (&'static str, Option<Duration>) {
        match self {
            Self::Quic(conn) => crate::endpoint::path(conn),
            #[cfg(feature = "test-hooks")]
            Self::Controlled => ("direct", Some(Duration::ZERO)),
        }
    }

    fn open(&self) -> bool {
        match self {
            Self::Quic(conn) => conn.close_reason().is_none(),
            #[cfg(feature = "test-hooks")]
            Self::Controlled => true,
        }
    }

    pub fn close(&self, code: u32, reason: &[u8]) {
        match self {
            Self::Quic(conn) => conn.close(code.into(), reason),
            #[cfg(feature = "test-hooks")]
            Self::Controlled => (),
        }
    }
}

pub(crate) struct Peer {
    pub owner: Owner,
    pub conn: PeerLink,
    pub cohort: Cohort,
    pub state: &'static str,
    pub reason: Option<&'static str>,
    pub leased: Vec<i32>,
    pub hits: u64,
    pub input: u64,
    pub last_scene: Option<Hash>,
}

pub(crate) struct State {
    pub trust: Trust,
    pub peers: BTreeMap<EndpointId, Peer>,
    pub handshakes: BTreeSet<EndpointId>,
    pub runs: BTreeMap<Id, Run>,
    pub order: VecDeque<Id>,
    pub history: VecDeque<Value>,
    pub reason: Option<&'static str>,
}

type CheckGrant = dyn Fn(&str, Id) -> bool + Send + Sync;
type Decode = dyn Fn(&[u8], [u32; 2]) -> Result<Vec<u8>> + Send + Sync;

pub(crate) struct Shared {
    state: Mutex<State>,
    dir: PathBuf,
    pub cohorts: Vec<Cohort>,
    mixed: bool,
    pub changed: Notify,
    pub handshakes: Semaphore,
    pub check: Box<CheckGrant>,
    decode: Box<Decode>,
    #[cfg(feature = "test-hooks")]
    pub clock: Option<Mutex<Instant>>,
}

#[derive(Clone)]
pub struct Home(pub(crate) Arc<Shared>);

impl Home {
    pub fn new(trust: Trust, dir: PathBuf, cohorts: Vec<Cohort>) -> Result<Self> {
        ensure!(
            !cohorts.is_empty() && cohorts.iter().all(Cohort::valid),
            "unknown build"
        );
        Ok(Self(Arc::new(Shared {
            state: Mutex::new(State {
                trust,
                peers: BTreeMap::new(),
                handshakes: BTreeSet::new(),
                runs: BTreeMap::new(),
                order: VecDeque::new(),
                history: VecDeque::new(),
                reason: None,
            }),
            dir,
            cohorts,
            mixed: false,
            changed: Notify::new(),
            handshakes: Semaphore::new(MAX_PEERS),
            check: Box::new(|_, _| true),
            decode: Box::new(png::canonical),
            #[cfg(feature = "test-hooks")]
            clock: None,
        })))
    }

    pub(crate) fn now(&self) -> Instant {
        #[cfg(feature = "test-hooks")]
        if let Some(clock) = &self.0.clock {
            return *clock.lock().unwrap();
        }
        Instant::now()
    }

    /// Heterogeneous preview rendering is an explicit local policy. It
    /// never admits a CPU/GPU conversion or a different release ABI.
    pub fn with_mixed_profiles(mut self, enabled: bool) -> Self {
        Arc::get_mut(&mut self.0)
            .expect("configure before sharing")
            .mixed = enabled;
        self
    }

    pub(crate) fn matches(&self, peer: Cohort, requested: Device) -> bool {
        self.0.cohorts.iter().any(|home| {
            home.device == requested
                && (*home == peer
                    || (self.0.mixed
                        && peer.valid()
                        && home.abi == peer.abi
                        && matches!(
                            (home.device, peer.device),
                            (Device::Optix, Device::Metal)
                                | (Device::Metal, Device::Optix)
                                | (Device::Cpu, Device::Cpu)
                                | (Device::Metal, Device::Metal)
                        )))
        })
    }

    /// Install the supervisor's generation lookup before registering the endpoint.
    pub fn with_generation_check(
        mut self,
        check: impl Fn(&str, Id) -> bool + Send + Sync + 'static,
    ) -> Self {
        Arc::get_mut(&mut self.0)
            .expect("configure before sharing")
            .check = Box::new(check);
        self
    }

    /// The installed daemon uses a disposable decoder, separate from Blender.
    pub fn with_decoder(
        mut self,
        decode: impl Fn(&[u8], [u32; 2]) -> Result<Vec<u8>> + Send + Sync + 'static,
    ) -> Self {
        Arc::get_mut(&mut self.0)
            .expect("configure before sharing")
            .decode = Box::new(decode);
        self
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().expect("farm authority poisoned")
    }

    pub fn active(&self) -> bool {
        self.lock().trust.active()
    }

    /// Removing the last grant closes the endpoint immediately, but the
    /// owning actor can still finish reissued frames on its local lane.
    pub async fn drain(&self) {
        loop {
            let changed = self.0.changed.notified();
            if self.lock().runs.is_empty() {
                break;
            }
            changed.await;
        }
    }
    pub fn id(&self) -> EndpointId {
        self.lock().trust.id()
    }

    pub fn host(
        &self,
        worker: EndpointId,
        generation: Id,
        addr: EndpointAddr,
    ) -> Result<Option<Invite>> {
        let mut s = self.lock();
        ensure!(
            addr.id == s.trust.id() && worker != addr.id,
            "invalid endpoint"
        );
        let invite = s.trust.host(worker, generation, addr)?;
        self.0.changed.notify_waiters();
        Ok(invite)
    }

    pub fn revoke(&self, id: &str) -> Result<bool> {
        let mut s = self.lock();
        if !s.trust.revoke(id)? {
            return Ok(false);
        }
        let removed: Vec<_> = s
            .peers
            .keys()
            .copied()
            .filter(|id| !s.trust.admitted(*id))
            .collect();
        for id in removed {
            if let Some(p) = s.peers.remove(&id) {
                for run in s.runs.values_mut() {
                    run.release(p.owner);
                }
                p.conn.close(2, b"revoked");
            }
        }
        self.0.changed.notify_waiters();
        Ok(true)
    }

    pub fn local_only(&self, reason: &str) {
        // Never copy arbitrary caller text (e.g. a local asset path) into status.
        const REASONS: &[&str] = &[
            "asset_outside_root",
            "abi_mismatch",
            "local_priority",
            "no_sandbox",
            "cache_full",
            "relay_budget",
            "unsupported_driver",
            "external_osl",
            "compositor_output",
            "simulation",
            "cache",
            "edit_buffers",
            "library_override",
            "missing_data",
            "dirty_image",
            "live_result",
            "media",
            "vse",
            "engine",
            "process_state",
            "render_running",
            "too_large",
            "empty_export",
            "scene_changed",
            "exact_save_failed",
            "export_open_failed",
            "export_map_failed",
            "scene_action",
            "unverified_digest",
            "single_frame",
            "not_cycles",
            "unknown_device",
            "settings",
            "small",
            "preview",
            "warmup",
            "cameras",
            "border",
            "multiview",
            "session_not_granted",
            "worker_offline",
            "worker_busy",
            "no_compatible_worker",
            "broker_offline",
            "stale_broker",
            "broker_unavailable",
            "worker_unavailable",
        ];
        self.lock().reason = Some(
            REASONS
                .iter()
                .copied()
                .find(|r| *r == reason)
                .unwrap_or("local_only"),
        );
    }

    pub fn snapshot(&self) -> Value {
        let s = self.lock();
        let frames: Vec<_> = s.runs.values().filter_map(|r| r.local_frame).collect();
        let backend = s
            .runs
            .values()
            .next()
            .map(|r| r.spec.recipe.device)
            .or_else(|| self.0.cohorts.last().map(|c| c.device));
        let mut workers = vec![
            json!({"id":"home","state":if frames.is_empty(){"idle"}else{"rendering"},
            "leased":frames,"cycles":backend.map(Device::backend)}),
        ];
        for (id, p) in &s.peers {
            let (path, rtt) = p.conn.path();
            workers.push(json!({
                "id":id.to_string(), "state":p.state, "cycles":p.cohort.device.backend(),
                "path":path,"rtt_ms":rtt.map(|d|d.as_millis()),"rtt_us":rtt.map(|d|d.as_micros()),
                "reason":p.reason, "leased":p.leased,
                "cache_hit_bytes":p.hits, "input_bytes_sent":p.input
            }));
        }
        for id in s.trust.peers() {
            if !s.peers.contains_key(&id) {
                workers
                    .push(json!({"id":id.to_string(),"state":"offline","reason":"worker_offline"}));
            }
        }
        let jobs: Vec<_> = s
            .runs
            .values()
            .map(Run::summary)
            .chain(s.history.iter().cloned())
            .take(MAX_RUNS)
            .enumerate()
            .map(|(index, mut job)| {
                if index != 0
                    && let Some(row) = job.as_object_mut()
                {
                    row.remove("provenance");
                }
                job
            })
            .collect();
        json!({"role":"home","epoch":s.trust.epoch(),"workers":workers,"jobs":jobs,"reason":s.reason})
    }

    /// The supervisor rechecks the persisted logical ID even for an existing
    /// connection. A destroyed session name never reactivates its old grant.
    pub(crate) fn allowed(&self, s: &State, id: EndpointId, owner: Owner, run: &Run) -> bool {
        !run.cancel.is_cancelled()
            && s.peers.get(&id).is_some_and(|p| {
                p.owner == owner
                    && self.matches(p.cohort, run.spec.recipe.device)
                    && (self.0.cohorts.contains(&p.cohort)
                        || run.spec.recipe.product == crate::Product::Sequence)
                    && p.conn.open()
            })
            && s.trust.allowed(id, run.generation)
            && (self.0.check)(&run.spec.session, run.generation)
    }

    pub fn ready(&self, generation: Id, device: Device) -> bool {
        self.can_offer(generation, device, true)
    }

    fn can_offer(&self, generation: Id, device: Device, sequence: bool) -> bool {
        let s = self.lock();
        s.peers.iter().any(|(id, p)| {
            p.state == "idle"
                && (sequence || self.0.cohorts.contains(&p.cohort))
                && self.matches(p.cohort, device)
                && s.trust.allowed(*id, generation)
                && p.conn.open()
        })
    }

    /// Space on the filesystem where the broker stages actor uploads.
    pub fn available_bytes(&self) -> std::io::Result<u64> {
        fs2::available_space(&self.0.dir)
    }

    /// None is the sole pre-dispatch fallback. Once a run exists, a failure
    /// cannot be hidden by retrying an entire public invocation locally.
    pub fn start_stream(
        &self,
        spec: RunSpec,
        generation: Id,
        size: u64,
        source: impl std::io::Read,
    ) -> Result<Option<RunHandle>> {
        anyhow::ensure!(
            (1..=crate::manifest::MAX_DATA).contains(&size),
            "invalid scene size: {size}"
        );
        std::fs::create_dir_all(&self.0.dir)?;
        let mut file = tempfile::tempfile_in(&self.0.dir)?;
        let copied = std::io::copy(&mut std::io::Read::take(source, size), &mut file)?;
        anyhow::ensure!(
            copied == size,
            "incomplete scene: expected {size} bytes, received {copied}"
        );
        // SAFETY: anonymous private file, never shared or modified after upload.
        let scene = unsafe { memmap2::Mmap::map(&file)? };
        self.start(spec, generation, scene)
    }

    pub fn start(
        &self,
        spec: RunSpec,
        generation: Id,
        scene: impl AsRef<[u8]> + Send + Sync + 'static,
    ) -> Result<Option<RunHandle>> {
        ensure!(
            spec.recipe.dimensions().is_some()
                && (1..=100_000).contains(&spec.frames.len())
                && spec
                    .frames
                    .iter()
                    .all(|frame| frame.unsigned_abs() <= 1_048_574)
                && (1..=MAX_SCENE).contains(&scene.as_ref().len()),
            "invalid run"
        );
        if !(self.0.check)(&spec.session, generation)
            || !self.can_offer(
                generation,
                spec.recipe.device,
                spec.recipe.product == crate::Product::Sequence,
            )
        {
            return Ok(None);
        }
        let manifest = Manifest::from_bytes(scene.as_ref(), spec.recipe)?;
        let descriptor = manifest.encode()?;
        let digest = sha256(&descriptor);
        let id = random();
        let mut scheduler = Scheduler::new(&spec.frames, spec.chunk_size)?;
        let mut s = self.lock();
        ensure!(
            s.runs.len() < MAX_RUNS && !s.runs.contains_key(&id),
            "farm saturated"
        );
        let ready = s.peers.len() + 1;
        let first = scheduler
            .pull(LOCAL, ready, self.now())
            .context("empty run")?;
        let journal = Journal::create(&self.0.dir, id, generation, digest, manifest.recipe_hash())?;
        s.runs.insert(
            id,
            Run {
                id,
                generation,
                spec,
                scheduler,
                journal,
                receipts: VecDeque::new(),
                bundle: Arc::new(Bundle {
                    scene: Arc::new(scene),
                    manifest,
                    descriptor,
                    digest,
                }),
                cancel: CancellationToken::new(),
                declined: BTreeSet::new(),
                refusal: None,
                last_committed: None,
                input: 0,
                hits: 0,
                output: 0,
                contributors: BTreeMap::new(),
                relay: Default::default(),
                local_count: 0,
                probes: Default::default(),
                mixed: None,
                trace: Default::default(),
                started: self.now(),
                local_frame: None,
            },
        );
        s.order.push_back(id);
        s.reason = None;
        self.0.changed.notify_waiters();
        Ok(Some(RunHandle {
            home: self.clone(),
            id,
            local: queue(first),
            delivered: 0,
        }))
    }

    pub(crate) fn disconnect(&self, id: EndpointId, owner: Owner) {
        let mut s = self.lock();
        if s.peers.get(&id).is_some_and(|p| p.owner == owner) {
            s.peers.remove(&id);
            for run in s.runs.values_mut() {
                if !run.scheduler.complete() && !run.declined.contains(&owner.peer) {
                    run.refusal.get_or_insert_with(
                        || json!({"reason":"worker_offline","worker":id.to_string()}),
                    );
                }
                run.release(owner);
            }
        }
        self.0.changed.notify_waiters();
    }

    /// The CPU decoder and disk sync run outside the QUIC reader. Recheck
    /// authority *after* decoding under the same lock used for revoke/cancel.
    pub(crate) async fn commit(
        &self,
        run: Id,
        owner: Owner,
        attempt: Id,
        unit: Unit,
        bytes: Vec<u8>,
        elapsed_ms: u64,
    ) -> Result<Hash> {
        ensure!(
            (1..=MAX_IMAGE).contains(&bytes.len()),
            "invalid image length"
        );
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            let received = this.now();
            let (dimensions, reference) = {
                let s = this.lock();
                let r = s.runs.get(&run).context("run closed")?;
                ensure!(
                    r.authority(owner)
                        .current(owner, attempt, unit.ordinal, received)
                        && unit == r.unit(unit.ordinal),
                    "stale result"
                );
                let reference = if r.probing(owner) {
                    Some(r.journal.read(0)?)
                } else {
                    None
                };
                (
                    r.spec
                        .recipe
                        .dimensions()
                        .context("invalid image dimensions")?,
                    reference,
                )
            };
            let digest = sha256(&bytes);
            let image = (this.0.decode)(&bytes, dimensions)?;
            let stored = sha256(&image);
            let metrics = reference
                .map(|reference| png::compare(&reference, &image, dimensions))
                .transpose()?;
            let mut s = this.lock();
            let r = s.runs.get(&run).context("run closed")?;
            let device = if owner != LOCAL {
                let id = EndpointId::from_bytes(&owner.peer)?;
                ensure!(this.allowed(&s, id, owner, r), "grant closed");
                s.peers[&id].cohort.device
            } else {
                r.spec.recipe.device
            };
            let r = s.runs.get_mut(&run).context("run closed")?;
            let now = this.now();
            ensure!(
                !r.cancel.is_cancelled()
                    && (this.0.check)(&r.spec.session, r.generation)
                    && r.authority(owner)
                        .current(owner, attempt, unit.ordinal, now),
                "stale receipt"
            );
            r.journal.commit(
                Receipt {
                    peer: owner.peer,
                    epoch: owner.epoch,
                    attempt,
                    ordinal: if metrics.is_some() {
                        r.probes[&owner].slot
                    } else {
                        unit.ordinal
                    },
                    frame: unit.frame,
                    sha256: stored,
                },
                &image,
            )?;
            let committed = r.authority_mut(owner).commit(
                owner,
                attempt,
                unit.ordinal,
                digest,
                elapsed_ms,
                now,
            )?;
            if let Some(metrics) = metrics {
                let probe = r.probes.get_mut(&owner).context("unknown calibration")?;
                probe.metrics = Some(metrics);
                if !metrics.acceptable() {
                    r.declined.insert(owner.peer);
                    r.refusal = Some(
                        json!({"reason":"calibration_failed","worker":hex::encode(owner.peer),
                        "mae_milli":metrics.mae_milli,"max":metrics.max}),
                    );
                }
            } else if committed {
                r.last_committed = Some(unit.frame);
                // A later same-backend contributor must not mask an earlier
                // cross-backend contribution in the public device report.
                if r.probes.contains_key(&owner)
                    && (r.mixed.is_none() || device != r.spec.recipe.device)
                {
                    r.mixed = Some(device);
                }
                let end_ms = received.duration_since(r.started).as_millis() as u64;
                r.trace
                    .push_back(json!({"frame":unit.frame,"cycles":device.backend(),
                    "sha256":hex::encode(stored),"elapsed_ms":elapsed_ms,
                    "received_ms":end_ms}));
                if r.trace.len() > 48 {
                    r.trace.pop_front();
                }
                r.receipts.push_back((unit.ordinal, elapsed_ms));
                if owner == LOCAL {
                    r.local_frame = None;
                    r.local_count += 1;
                } else {
                    *r.contributors.entry(owner.peer).or_default() += 1;
                }
            }
            this.0.changed.notify_waiters();
            Ok(digest)
        })
        .await?
    }
}

fn queue(lease: Lease) -> VecDeque<(Id, Unit)> {
    lease
        .units
        .into_iter()
        .map(|u| (lease.attempt, u))
        .collect()
}

pub enum Event {
    Render {
        attempt: Id,
        unit: Unit,
    },
    Verified {
        unit: Unit,
        png: Vec<u8>,
        elapsed_ms: u64,
        done: u32,
    },
    Complete,
}

/// RAII run authority, owned only by the originating process's local channel.
pub struct RunHandle {
    home: Home,
    id: Id,
    local: VecDeque<(Id, Unit)>,
    delivered: u32,
}

impl RunHandle {
    /// Measured by the local actor around its native call. Advisory only:
    /// wall-clock adjustments must never influence a lease or a commit.
    pub fn local_interval(&self, unit: Unit, started: u64, ended: u64) {
        if let Some(r) = self.home.lock().runs.get_mut(&self.id)
            && let Some(row) = r.trace.iter_mut().rev().find(|row| {
                row["frame"] == unit.frame
                    && row["cycles"] == r.spec.recipe.device.backend()
                    && row["started_us"].is_null()
            })
        {
            row["started_us"] = started.into();
            row["ended_us"] = ended.into();
        }
    }

    /// A completed broker run with no remote contributor is still valid.
    /// Explain why it stayed local, without authorizing a second render.
    pub fn home_only(&self) -> Option<Value> {
        let state = self.home.lock();
        let run = state.runs.get(&self.id)?;
        run.contributors.is_empty().then(|| {
            run.refusal
                .clone()
                .unwrap_or_else(|| json!({"reason":"home_finished_before_delegation"}))
        })
    }

    pub fn mixed(&self) -> Option<Device> {
        self.home.lock().runs.get(&self.id).and_then(|r| r.mixed)
    }
    pub fn id(&self) -> Id {
        self.id
    }

    pub fn cancel(&self) {
        self.home.cancel(self.id);
    }

    pub fn renew(&self, attempt: Id) -> bool {
        self.home
            .lock()
            .runs
            .get_mut(&self.id)
            .is_some_and(|r| r.scheduler.renew(LOCAL, attempt, self.home.now()))
    }

    pub async fn rendered(
        &self,
        attempt: Id,
        unit: Unit,
        png: Vec<u8>,
        elapsed_ms: u64,
    ) -> Result<()> {
        self.home
            .commit(self.id, LOCAL, attempt, unit, png, elapsed_ms)
            .await?;
        Ok(())
    }

    pub async fn next(&mut self) -> Result<Event> {
        loop {
            let changed = self.home.0.changed.notified();
            {
                let mut s = self.home.lock();
                let ready = s.peers.len() + 1;
                let r = s.runs.get_mut(&self.id).context("run closed")?;
                ensure!(!r.cancel.is_cancelled(), "cancelled");
                ensure!(
                    (self.home.0.check)(&r.spec.session, r.generation),
                    "generation closed"
                );
                let now = self.home.now();
                r.scheduler.expire(now);
                if let Some((n, elapsed_ms)) = r.receipts.pop_front() {
                    let png = r.journal.read(n)?;
                    self.delivered += 1;
                    return Ok(Event::Verified {
                        unit: r.unit(n),
                        png,
                        elapsed_ms,
                        done: self.delivered,
                    });
                }
                if r.scheduler.complete() {
                    return Ok(Event::Complete);
                }
                if r.scheduler.failed() {
                    bail!("attempt limit exceeded");
                }
                if self.local.is_empty()
                    && let Some(lease) = r.scheduler.pull(LOCAL, ready, now)
                {
                    self.local = queue(lease);
                }
                if let Some((attempt, unit)) = self.local.pop_front() {
                    ensure!(
                        r.scheduler.current(LOCAL, attempt, unit.ordinal, now),
                        "expired local attempt"
                    );
                    r.local_frame = Some(unit.frame);
                    return Ok(Event::Render { attempt, unit });
                }
            }
            let _ = tokio::time::timeout(Duration::from_secs(1), changed).await;
        }
    }
}

impl Home {
    pub fn cancel(&self, id: Id) {
        if let Some(r) = self.lock().runs.get_mut(&id) {
            r.cancel.cancel();
            r.scheduler.cancel();
            for probe in r.probes.values_mut() {
                probe.scheduler.cancel();
            }
        }
        self.0.changed.notify_waiters();
    }
}

impl Drop for RunHandle {
    fn drop(&mut self) {
        let mut s = self.home.lock();
        if let Some(r) = s.runs.remove(&self.id) {
            s.order.retain(|id| id != &self.id);
            if !r.scheduler.complete() {
                r.cancel.cancel();
            }
            s.history.push_front(r.summary());
            s.history.truncate(HISTORY);
            drop(s);
            self.home.0.changed.notify_waiters();
            let _ = r.journal.cleanup();
        }
    }
}
