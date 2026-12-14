//! Real iroh endpoints, signed tickets, QUIC streams, FsStore and a durable
//! home journal. The only stand-in is the bounded, deterministic CPU pixel lane.
use anyhow::{Context, Result, ensure};
use ba_farm::{
    CancellationToken, Device, Id, Product, Recipe, Unit,
    broker::{Cohort, Event, Home, RunHandle},
    endpoint::Network,
    home::Server,
    invite::Invite,
    trust::{Role, Trust},
    wire::Reason,
    worker::{Renderer, Worker},
};
use ba_protocol::farm::RunSpec;
use std::{
    collections::BTreeSet,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};
use tempfile::TempDir;
use tokio::{
    task::JoinHandle,
    time::{sleep, timeout},
};

const LAN: Network = Network {
    relay: false,
    mdns: false,
    loopback: true,
};
const CPU: Cohort = Cohort {
    abi: [4; 32],
    profile: [6; 32],
    device: Device::Cpu,
};
const GENERATION: Id = [9; 16];
const WAIT: Duration = Duration::from_secs(20);

fn spec() -> RunSpec {
    RunSpec {
        session: "film".into(),
        job: Some("job-1-3".into()),
        recipe: Recipe {
            device: Device::Cpu,
            product: Product::Sequence,
            width: 16,
            height: 16,
            percentage: 100,
            samples: 8,
        },
        frames: (-3..45).step_by(2).collect(),
        chunk_size: 2,
    }
}

fn scene() -> Vec<u8> {
    // Independently verified leaves, including a short tail.
    let mut data = vec![57; 98_321];
    data[32_768] = 43;
    data[65_536] = 31;
    data[0..7].copy_from_slice(b"BLENDER");
    data
}

fn pixels(n: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut e = png::Encoder::new(&mut bytes, 16, 16);
        e.set_color(png::ColorType::Rgba);
        e.set_depth(png::BitDepth::Eight);
        e.write_header()
            .unwrap()
            .write_image_data(&[n as u8, 31, 37, 255].repeat(256))
            .unwrap();
    }
    bytes
}

#[derive(Default)]
struct Lane {
    calls: AtomicUsize,
    active: AtomicUsize,
    stopped: AtomicUsize,
    busy: AtomicBool,
    hold: AtomicBool,
    corrupt: AtomicBool,
}

struct Cpu(Arc<Lane>);
impl Renderer for Cpu {
    fn busy(&self) -> bool {
        self.0.busy.load(SeqCst)
    }

    async fn render(
        &self,
        scene: Arc<tempfile::TempPath>,
        recipe: Recipe,
        unit: Unit,
        stop: CancellationToken,
    ) -> Result<Vec<u8>, Reason> {
        let mut magic = [0; 7];
        std::io::Read::read_exact(&mut std::fs::File::open(&*scene).unwrap(), &mut magic).unwrap();
        assert_eq!(&magic, b"BLENDER");
        assert_eq!(recipe, spec().recipe);
        self.0.calls.fetch_add(1, SeqCst);
        self.0.active.fetch_add(1, SeqCst);
        let delay = if self.0.hold.load(SeqCst) {
            WAIT
        } else {
            Duration::from_millis(8)
        };
        let result = tokio::select! {
            _=stop.cancelled()=>{
                self.0.stopped.fetch_add(1,SeqCst);
                Err(Reason::Cancelled)
            }
            _=sleep(delay)=>{
                let mut bytes=pixels(unit.ordinal);
                if self.0.corrupt.load(SeqCst) {bytes.truncate(19);}
                Ok(bytes)
            }
        };
        self.0.active.fetch_sub(1, SeqCst);
        result
    }
}

struct Rig {
    home: Home,
    server: Server,
    dir: TempDir,
}
struct Client {
    worker: Arc<Worker<Cpu>>,
    lane: Arc<Lane>,
    task: JoinHandle<Result<()>>,
}

impl Client {
    async fn stop(self) -> Result<()> {
        self.task.abort();
        let _ = self.task.await;
        self.worker.shutdown().await
    }
}

fn trust(dir: &Path, name: &str, role: Role) -> Result<Trust> {
    Trust::open(&dir.join(name), role)
}

async fn wait(f: impl Fn() -> bool) -> Result<()> {
    timeout(WAIT, async {
        while !f() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .context("timed out waiting for farm transition")
}

impl Rig {
    async fn new() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let home = Home::new(
            trust(dir.path(), "home", Role::Home)?,
            dir.path().join("jobs"),
            vec![CPU],
        )?;
        let server = home.listen(LAN).await?;
        Ok(Self { home, server, dir })
    }

    async fn prepare(
        &self,
        name: &str,
        cohort: Cohort,
    ) -> Result<(Arc<Worker<Cpu>>, Arc<Lane>, Invite)> {
        let lane = Arc::new(Lane::default());
        let worker = Arc::new(
            Worker::bind(
                trust(self.dir.path(), name, Role::Worker)?,
                LAN,
                self.dir.path().join(format!("{name}-cas")),
                cohort,
                Cpu(lane.clone()),
            )
            .await?,
        );
        let ticket = self
            .home
            .host(worker.id(), GENERATION, self.server.address()?)?
            .context("invite")?;
        Ok((worker, lane, ticket))
    }

    async fn pair(&self, name: &str) -> Result<Client> {
        self.pair_with_limit(name, None).await
    }

    async fn pair_with_limit(&self, name: &str, limit: Option<u64>) -> Result<Client> {
        let (worker, lane, invite) = self.prepare(name, CPU).await?;
        let worker = Arc::new(Arc::into_inner(worker).unwrap().with_scene_quota(limit));
        let session = worker.connect(Some(&invite.encode())).await?;
        let peer = worker.clone();
        let task = tokio::spawn(async move { peer.serve(session).await });
        wait(|| {
            self.home.snapshot()["workers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["id"] == worker.id().to_string() && p["state"] == "idle")
        })
        .await?;
        Ok(Client { worker, lane, task })
    }

    fn run(&self) -> Result<RunHandle> {
        self.home
            .start(spec(), GENERATION, scene())?
            .context("no eligible peers")
    }
}

async fn finish(mut run: RunHandle) -> Result<()> {
    let spec = spec();
    let mut verified = BTreeSet::new();
    timeout(WAIT, async {
        loop {
            match run.next().await? {
                Event::Render { attempt, unit } => {
                    sleep(Duration::from_millis(14)).await;
                    run.rendered(attempt, unit, pixels(unit.ordinal), 14)
                        .await?;
                }
                Event::Verified {
                    unit, png, done, ..
                } => {
                    ensure!(verified.insert(unit.ordinal), "double commit");
                    assert_eq!(done as usize, verified.len());
                    assert_eq!(unit.frame, spec.frames[unit.ordinal as usize]);
                    let mut reader = png::Decoder::new(std::io::Cursor::new(png)).read_info()?;
                    let mut image = vec![0; reader.output_buffer_size().unwrap()];
                    reader.next_frame(&mut image)?;
                    assert_eq!(image[0], unit.ordinal as u8);
                }
                Event::Complete => break,
            }
        }
        ensure!(verified.len() == spec.frames.len(), "lost units");
        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn quota_decline_has_byte_counts_on_both_ends() -> Result<()> {
    let rig = Rig::new().await?;
    let client = rig.pair_with_limit("limited", Some(1024)).await?;
    let bytes = scene();
    let len = bytes.len() as u64;
    let run = rig
        .home
        .start_stream(spec(), GENERATION, len, &bytes[..])?
        .unwrap();
    wait(|| rig.home.snapshot()["jobs"][0]["ineligibility"]["reason"] == "worker_quota").await?;
    for detail in [
        &rig.home.snapshot()["jobs"][0]["ineligibility"],
        &client.worker.snapshot()["workers"][0]["ineligibility"],
    ] {
        assert_eq!(detail["reason"], "worker_quota");
        assert_eq!(detail["required_bytes"], len);
        assert_eq!(detail["available_bytes"], 1024);
    }
    finish(run).await?;
    let status = rig.home.snapshot();
    assert_eq!(
        status["jobs"][0]["last_committed_frame"],
        spec().frames.last().copied().unwrap()
    );
    assert_eq!(status["jobs"][0]["ineligibility"]["reason"], "worker_quota");
    client.stop().await?;
    rig.server.shutdown().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_workers_and_home_share_a_stepped_sequence_and_warm_cas() -> Result<()> {
    let rig = Rig::new().await?;
    let a = rig.pair("a").await?;
    let b = rig.pair("b").await?;
    for warm in [false, true] {
        finish(rig.run()?).await?;
        let status = rig.home.snapshot();
        let job = &status["jobs"][0];
        assert!(job["home_frames"].as_u64().unwrap() > 0, "{status}");
        assert_eq!(job["lanes"].as_array().unwrap().len(), 2, "{status}");
        assert_eq!(job["verified"], 24, "{status}");
        assert_eq!(job["retries"], 0, "{status}");
        if warm {
            assert_eq!(
                job["cache_hit_bytes"],
                (scene().len() * 2) as u64,
                "{status}"
            );
            assert!(
                job["input_bytes_sent"].as_u64().unwrap() < 65536,
                "{status}"
            );
        }
        wait(|| {
            rig.home.snapshot()["workers"]
                .as_array()
                .unwrap()
                .iter()
                .all(|p| p["state"] == "idle")
        })
        .await?;
        for peer in [&a, &b] {
            let status = peer.worker.snapshot();
            let lane = &status["workers"][0];
            assert_eq!(lane["path"], "direct");
            assert_eq!(lane["rtt_us"].as_u64().unwrap() / 1000, lane["rtt_ms"]);
            assert_eq!(lane["leased"], serde_json::json!([]));
        }
    }
    a.stop().await?;
    b.stop().await?;
    rig.server.shutdown().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn disconnect_mid_lease_only_reissues_unfinished_frames() -> Result<()> {
    let rig = Rig::new().await?;
    let a = rig.pair("a").await?;
    let b = rig.pair("b").await?;
    a.lane.hold.store(true, SeqCst);
    let run = rig.run()?;
    wait(|| a.lane.active.load(SeqCst) > 0).await?;
    a.stop().await?;
    finish(run).await?;
    assert!(rig.home.snapshot()["jobs"][0]["retries"].as_u64().unwrap() >= 1);
    b.stop().await?;
    rig.server.shutdown().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_stops_both_workers_and_fences_publication() -> Result<()> {
    let rig = Rig::new().await?;
    let a = rig.pair("a").await?;
    let b = rig.pair("b").await?;
    a.lane.hold.store(true, SeqCst);
    b.lane.hold.store(true, SeqCst);
    let mut run = rig.run()?;
    wait(|| a.lane.active.load(SeqCst) > 0 && b.lane.active.load(SeqCst) > 0).await?;
    run.cancel();
    assert!(run.next().await.is_err());
    wait(|| a.lane.stopped.load(SeqCst) == 1 && b.lane.stopped.load(SeqCst) == 1).await?;
    assert_eq!(rig.home.snapshot()["jobs"][0]["verified"], 0);
    drop(run);
    a.stop().await?;
    b.stop().await?;
    rig.server.shutdown().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_priority_interrupts_a_lease_and_returns_credit_only_when_idle() -> Result<()> {
    let rig = Rig::new().await?;
    let a = rig.pair("a").await?;
    a.lane.hold.store(true, SeqCst);
    let run = rig.run()?;
    wait(|| a.lane.active.load(SeqCst) > 0).await?;
    a.lane.busy.store(true, SeqCst);
    wait(|| rig.home.snapshot()["workers"][1]["reason"] == "local_priority").await?;
    assert_eq!(a.lane.stopped.load(SeqCst), 1);
    finish(run).await?;
    assert_eq!(a.lane.calls.load(SeqCst), 1);
    a.lane.busy.store(false, SeqCst);
    wait(|| rig.home.ready(GENERATION, Device::Cpu)).await?;
    a.stop().await?;
    rig.server.shutdown().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn binding_replay_revocation_and_generation_fences_precede_scene_access() -> Result<()> {
    let rig = Rig::new().await?;
    let (worker, lane, ticket) = rig.prepare("a", CPU).await?;
    let (wrong, _, wrong_ticket) = rig.prepare("b", CPU).await?;
    assert!(wrong.connect(Some(&ticket.encode())).await.is_err());
    assert!(rig.home.revoke(&hex::encode(wrong_ticket.id))?);
    assert!(wrong.connect(Some(&wrong_ticket.encode())).await.is_err());
    let text = ticket.encode();
    let session = worker.connect(Some(&text)).await?;
    let w = worker.clone();
    let task = tokio::spawn(async move { w.serve(session).await });
    wait(|| rig.home.ready(GENERATION, Device::Cpu)).await?;
    assert!(worker.connect(Some(&text)).await.is_err());
    assert!(rig.home.start(spec(), [8; 16], scene())?.is_none());
    assert!(rig.home.revoke(&worker.id().to_string())?);
    assert!(rig.home.start(spec(), GENERATION, scene())?.is_none());
    assert!(worker.connect(None).await.is_err());
    assert_eq!(lane.calls.load(SeqCst), 0);
    assert_eq!(worker.snapshot()["workers"][0]["input_bytes_sent"], 0);
    task.abort();
    worker.shutdown().await?;
    wrong.shutdown().await?;
    rig.server.shutdown().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn incompatible_build_receives_no_offer() -> Result<()> {
    let rig = Rig::new().await?;
    let (worker, lane, ticket) = rig
        .prepare(
            "stale",
            Cohort {
                abi: [2; 32],
                ..CPU
            },
        )
        .await?;
    let session = worker.connect(Some(&ticket.encode())).await?;
    assert!(timeout(WAIT, worker.serve(session)).await?.is_err());
    assert_eq!(rig.home.snapshot()["reason"], "abi_mismatch");
    assert!(!rig.home.ready(GENERATION, Device::Cpu));
    assert_eq!(lane.calls.load(SeqCst), 0);
    assert_eq!(worker.snapshot()["workers"][0]["input_bytes_sent"], 0);
    worker.shutdown().await?;
    rig.server.shutdown().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn corrupt_but_correctly_hashed_png_never_wins() -> Result<()> {
    let rig = Rig::new().await?;
    let a = rig.pair("a").await?;
    a.lane.corrupt.store(true, SeqCst);
    finish(rig.run()?).await?;
    let snapshot = rig.home.snapshot();
    assert_eq!(snapshot["jobs"][0]["home_frames"], 24, "{snapshot}");
    assert_eq!(snapshot["jobs"][0]["retries"], 1, "{snapshot}");
    a.stop().await?;
    rig.server.shutdown().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stolen_ticket_cannot_authorize_a_different_tls_identity() -> Result<()> {
    use ba_farm::{
        endpoint::ALPN,
        iroh::SecretKey,
        wire::{Message, Reader, Writer},
    };
    let rig = Rig::new().await?;
    let (intended, _, invite) = rig.prepare("intended", CPU).await?;
    // Bypass the well-behaved worker's local binder: present the actual secret
    // to the home over an unrelated, fully authenticated QUIC connection.
    let stranger = LAN.bind(SecretKey::generate()).await?;
    assert!(
        timeout(
            WAIT,
            stranger.connect(rig.server.address()?, b"baku/render/2")
        )
        .await?
        .is_err()
    );
    let conn = stranger.connect(rig.server.address()?, ALPN).await?;
    let received = timeout(WAIT, async {
        let (mut tx, mut rx) = conn.open_bi().await?;
        Writer::new()
            .send(
                &mut tx,
                &Message::Pair {
                    invite_id: invite.id,
                    token: invite.token,
                },
            )
            .await?;
        Reader::new().recv(&mut rx).await
    })
    .await?;
    assert!(received.is_err());
    assert!(timeout(WAIT, conn.accept_uni()).await?.is_err());
    assert!(!rig.home.ready(GENERATION, Device::Cpu));
    stranger.close().await;
    // The wrong ID cannot burn the legitimate worker's ticket either.
    let text = invite.encode();
    let (a, b) = tokio::join!(intended.connect(Some(&text)), intended.connect(Some(&text)));
    assert_ne!(a.is_ok(), b.is_ok(), "one redemption must win");
    drop((a, b));
    intended.shutdown().await?;
    rig.server.shutdown().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn revoke_kills_an_active_attempt_and_fences_the_old_epoch() -> Result<()> {
    let rig = Rig::new().await?;
    let a = rig.pair("a").await?;
    a.lane.hold.store(true, SeqCst);
    let run = rig.run()?;
    wait(|| a.lane.active.load(SeqCst) == 1).await?;
    assert!(rig.home.revoke(&a.worker.id().to_string())?);
    wait(|| a.lane.stopped.load(SeqCst) == 1)
        .await
        .context("revoke did not stop compute")?;
    wait(|| a.task.is_finished())
        .await
        .context("revoked worker did not close")?;
    assert!(
        a.worker.home().is_none(),
        "revoked connection retained a grant"
    );
    assert!(a.worker.connect(None).await.is_err());
    finish(run).await?;
    let snapshot = rig.home.snapshot();
    assert_eq!(snapshot["jobs"][0]["home_frames"], 24);
    assert_eq!(snapshot["jobs"][0]["retries"], 1);
    a.stop().await?;
    rig.server.shutdown().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_reopens_the_store_but_never_reuses_an_attempt() -> Result<()> {
    let rig = Rig::new().await?;
    let a = rig.pair("persistent").await?;
    finish(rig.run()?).await?;
    let id = a.worker.id();
    a.stop().await?;
    wait(|| !rig.home.ready(GENERATION, Device::Cpu)).await?;
    let dir = rig.dir.path();
    let w = Arc::new(
        Worker::bind(
            trust(dir, "persistent", Role::Worker)?,
            LAN,
            dir.join("persistent-cas"),
            CPU,
            Cpu(Default::default()),
        )
        .await?,
    );
    assert_eq!(w.id(), id);
    let session = w.connect(None).await?;
    let peer = w.clone();
    let server = tokio::spawn(async move { peer.serve(session).await });
    wait(|| rig.home.ready(GENERATION, Device::Cpu)).await?;
    finish(rig.run()?).await?;
    assert_eq!(
        rig.home.snapshot()["jobs"][0]["cache_hit_bytes"],
        scene().len() as u64
    );
    server.abort();
    let _ = server.await;
    w.shutdown().await?;
    rig.server.shutdown().await
}

/// Replay a heterogeneous preview without touching a GPU. The physical
/// certification uses the same code with installed Cycles render children.
struct Candidate {
    drift: bool,
    calls: AtomicUsize,
}

struct Metal(Arc<Candidate>);
impl Renderer for Metal {
    fn busy(&self) -> bool {
        false
    }
    async fn render(
        &self,
        _: Arc<tempfile::TempPath>,
        recipe: Recipe,
        unit: Unit,
        _: CancellationToken,
    ) -> Result<Vec<u8>, Reason> {
        assert_eq!(recipe.device, Device::Metal);
        self.0.calls.fetch_add(1, SeqCst);
        sleep(Duration::from_millis(8)).await;
        Ok(pixels(if self.0.drift { 240 } else { unit.ordinal }))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn mixed_gpu_needs_a_matching_abi_and_an_accepted_real_frame() -> Result<()> {
    for drift in [false, true] {
        let dir = tempfile::tempdir()?;
        let home = Home::new(
            trust(dir.path(), "host", Role::Home)?,
            dir.path().join("journal"),
            vec![Cohort {
                device: Device::Optix,
                ..CPU
            }],
        )?
        .with_mixed_profiles(true);
        let server = home.listen(LAN).await?;
        let candidate = Arc::new(Candidate {
            drift,
            calls: AtomicUsize::new(0),
        });
        let worker = Arc::new(
            Worker::bind(
                trust(dir.path(), "worker", Role::Worker)?,
                LAN,
                dir.path().join("cache"),
                Cohort {
                    device: Device::Metal,
                    profile: [7; 32],
                    ..CPU
                },
                Metal(candidate.clone()),
            )
            .await?,
        );
        let invite = home
            .host(worker.id(), GENERATION, server.address()?)?
            .unwrap();
        let session = worker.connect(Some(&invite.encode())).await?;
        let w = worker.clone();
        let task = tokio::spawn(async move { w.serve(session).await });
        wait(|| home.ready(GENERATION, Device::Optix)).await?;
        assert!(!home.ready(GENERATION, Device::Cpu));
        let mut run = spec();
        run.recipe.device = Device::Optix;
        finish(home.start(run, GENERATION, scene())?.unwrap()).await?;
        let status = home.snapshot();
        let job = &status["jobs"][0];
        assert_eq!(job["calibration"][0]["accepted"], !drift, "{job}");
        assert_eq!(job["verified"], 24, "probe counted as public frame");
        assert_eq!(job["provenance"].as_array().unwrap().len(), 24);
        if drift {
            assert_eq!(candidate.calls.load(SeqCst), 1);
            assert_eq!(job["home_frames"], 24);
        } else {
            assert!(candidate.calls.load(SeqCst) > 1);
            assert!(job["home_frames"].as_u64().unwrap() < 24);
            assert!(
                job["provenance"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|f| f["cycles"] == "METAL")
            );
        }
        task.abort();
        let _ = task.await;
        worker.shutdown().await?;
        server.shutdown().await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn cross_platform_cpu_profiles_are_opt_in_and_never_change_compute_class() -> Result<()> {
    for mixed in [false, true] {
        let dir = tempfile::tempdir()?;
        let home = Home::new(
            trust(dir.path(), "host", Role::Home)?,
            dir.path().join("journal"),
            vec![CPU],
        )?
        .with_mixed_profiles(mixed);
        let server = home.listen(LAN).await?;
        let worker = Arc::new(
            Worker::bind(
                trust(dir.path(), "worker", Role::Worker)?,
                LAN,
                dir.path().join("cache"),
                Cohort {
                    profile: [19; 32],
                    ..CPU
                },
                Cpu(Default::default()),
            )
            .await?,
        );
        let ticket = home
            .host(worker.id(), GENERATION, server.address()?)?
            .unwrap();
        let session = worker.connect(Some(&ticket.encode())).await?;
        let w = worker.clone();
        let task = tokio::spawn(async move { w.serve(session).await });
        if mixed {
            wait(|| home.ready(GENERATION, Device::Cpu)).await?;
            assert!(!home.ready(GENERATION, Device::Optix));
            finish(home.start(spec(), GENERATION, scene())?.unwrap()).await?;
            let snapshot = home.snapshot();
            assert_eq!(snapshot["jobs"][0]["calibration"][0]["accepted"], true);
            assert!(snapshot["jobs"][0]["home_frames"].as_u64().unwrap() < 24);
        } else {
            wait(|| home.snapshot()["reason"] == "abi_mismatch").await?;
            assert!(!home.ready(GENERATION, Device::Cpu));
            assert_eq!(worker.snapshot()["workers"][0]["input_bytes_sent"], 0);
        }
        task.abort();
        let _ = task.await;
        worker.shutdown().await?;
        server.shutdown().await?;
    }
    Ok(())
}

/// Optional full-size transport proof. The fast manifest test exercises the
/// same byte and leaf boundaries in CI without writing production-sized files.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "streams 601 MiB of unique leaves via real QUIC and iroh-blobs"]
async fn large_scene_streams_to_a_verified_worker_spool() -> Result<()> {
    use std::io::Read;
    let rig = Rig::new().await?;
    let client = rig.pair("large").await?;
    let len = (601u64 << 20) + 7;
    // Unique leaf prefixes force a cold transfer of every byte.
    struct Source(u64);
    impl Read for Source {
        fn read(&mut self, dst: &mut [u8]) -> std::io::Result<usize> {
            let pos = self.0;
            dst.fill(0);
            if pos == 0 {
                dst[..7].copy_from_slice(b"BLENDER");
            }
            if dst.len() >= 16 {
                dst[8..16].copy_from_slice(&pos.to_le_bytes());
            }
            self.0 += dst.len() as u64;
            Ok(dst.len())
        }
    }
    let run = rig
        .home
        .start_stream(spec(), GENERATION, len, Source(0))?
        .unwrap();
    timeout(Duration::from_secs(180), async {
        while client.lane.calls.load(SeqCst) == 0 {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await?;
    let job = &rig.home.snapshot()["jobs"][0];
    assert!(job["input_bytes_sent"].as_u64().unwrap() >= len, "{job}");
    assert_eq!(job["cache_hit_bytes"], 0);
    drop(run);
    client.stop().await?;
    rig.server.shutdown().await
}
