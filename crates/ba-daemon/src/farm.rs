//! Lazy farm entry points. A normal daemon sees only the live host-config
//! activation bit. Only the two broker modes construct an async runtime,
//! touch identity state, or open an iroh endpoint.
mod admin;
mod child;
mod ipc;
mod launcher;
#[cfg(target_os = "macos")]
mod metal;
#[cfg(all(test, target_os = "linux", feature = "script"))]
mod physical;

use admin::{Admin, Reply};
use anyhow::{Context, Result, bail, ensure};
use ba_farm::{
    Device, Hash,
    broker::Home,
    endpoint::Network,
    iroh::EndpointId,
    trust::{Role, Trust},
    worker::Worker,
};
use ba_protocol::{
    BaConfig,
    platform::{self, OwnerOnly},
    transport,
};
use ba_supervisor::farm;
use serde::Deserialize;
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::mpsc,
    task::JoinSet,
    time::{Instant, interval, sleep_until},
};

pub(crate) const WAIT_STAGE: &str = "farm_wait";
pub(crate) const RESUME_STAGE: &str = "farm_resume";

fn timestamp_us() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as u64
}

pub(crate) fn install(root: &Path, session: &str) {
    ba_commands::render_plan::install(Some(Box::new(ipc::Client {
        root: root.to_path_buf(),
        session: session.to_owned(),
    })));
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Policy {
    relay: bool,
    mdns: bool,
    mixed: bool,
    loopback: bool,
    device: Option<String>,
    max_scene_bytes: Option<u64>,
}

impl Policy {
    fn load(dir: &Path) -> Result<Self> {
        let path = dir.join("farm-policy.json");
        match fs::File::open(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            file => {
                let file = file?;
                ensure!(
                    file.metadata()?.len() <= 8192 && !path.is_symlink(),
                    "invalid farm policy"
                );
                Ok(serde_json::from_reader(file.take(8192))?)
            }
        }
    }

    fn device(&self) -> Result<Device> {
        let cfg = BaConfig::load()?;
        let can_gpu = cfg.gpu != ba_protocol::GpuMode::Off && cfg.gpu_slots > 0;
        if let Some(name) = self.device.as_deref() {
            let device = Device::from_backend(name).context("unsupported farm device")?;
            ensure!(
                device == Device::Cpu || can_gpu,
                "GPU admission is disabled"
            );
            return Ok(device);
        }
        #[cfg(target_os = "linux")]
        if can_gpu
            && matches!(cfg.cycles_device.as_str(), "AUTO" | "OPTIX")
            && Path::new("/dev/nvidia0").exists()
            && fs::read_dir("/proc/driver/nvidia/gpus")
                .is_ok_and(|mut entries| entries.nth(1).is_none())
        {
            return Ok(Device::Optix);
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if can_gpu && matches!(cfg.cycles_device.as_str(), "AUTO" | "METAL") {
            return Ok(Device::Metal);
        }
        Ok(Device::Cpu)
    }

    fn network(&self) -> Network {
        Network {
            relay: self.relay,
            mdns: self.mdns,
            loopback: self.loopback,
        }
    }
}

fn trust_dir() -> Result<PathBuf> {
    let dir = platform::config_dir();
    ensure!(
        dir.is_absolute() && dir != std::env::temp_dir().join("baku") && !dir.is_symlink(),
        "pairing requires a private local configuration directory"
    );
    Ok(dir)
}

fn state_dir() -> Result<PathBuf> {
    let parent = platform::state_dir();
    ensure!(
        parent.is_absolute() && parent != std::env::temp_dir().join("baku") && !parent.is_symlink(),
        "farm needs private local state"
    );
    Ok(farm::private_dir(&parent)?)
}

fn purge_cache() -> Result<()> {
    let dir = state_dir()?.join("cache");
    if dir.try_exists()? {
        ensure!(!dir.is_symlink(), "invalid cache directory");
        fs::remove_dir_all(dir)?;
    }
    Ok(())
}

fn respond_ready(activate: bool) -> Result<()> {
    if activate {
        let mut out = std::io::stdout().lock();
        out.write_all(&[1])?;
        out.flush()?;
    }
    Ok(())
}

fn host(
    home: &Home,
    root: &Path,
    addr: ba_farm::iroh::EndpointAddr,
    session: &str,
    worker: &str,
) -> Result<Reply> {
    let id = worker.parse::<EndpointId>()?;
    let generation = farm::grant(root, session)?;
    let ticket = home.host(id, generation, addr)?;
    admin::enabled(true)?;
    match ticket {
        Some(invite) => Ok(Reply::Ticket {
            home: home.id().to_string(),
            id: invite.id.iter().map(|b| format!("{b:02x}")).collect(),
            expires: invite.expires_at,
            text: invite.encode(),
        }),
        None => Ok(Reply::Ok),
    }
}

struct Broker {
    root: PathBuf,
    state: PathBuf,
    policy: Policy,
    activate: bool,
    requests: mpsc::Receiver<admin::Request>,
}

impl Broker {
    async fn home(mut self, trust: Trust, cap: Hash) -> Result<()> {
        let inventory_root = self.root.clone();
        let trust = trust
            .with_current_generations(move |ids| farm::current_generations(&inventory_root, ids));
        let root = self.root.clone();
        let mut cohorts = vec![launcher::cohort(Device::Cpu, self.policy.mixed)?];
        let device = self.policy.device()?;
        if device != Device::Cpu {
            cohorts.push(launcher::cohort(device, self.policy.mixed)?);
        }
        let journal = self.state.join("runs");
        fs::create_dir_all(&journal)?;
        let home=Home::new(trust,journal,cohorts)?
            .with_mixed_profiles(self.policy.mixed)
            .with_generation_check(move |name,generation|
                matches!(farm::generation(&root,name),Ok(Some(g)) if g==generation))
            .with_decoder(launcher::decode);
        let port_file = self.state.join("home.port");
        let port = match fs::read_to_string(&port_file) {
            Ok(text) => text.trim().parse::<u16>()?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
            Err(e) => return Err(e.into()),
        };
        let server = home.listen_on(self.policy.network(), port).await?;
        if port == 0 {
            ba_supervisor::durable::write_atomic(
                &port_file,
                server.port()?.to_string().as_bytes(),
            )?;
        }
        let sessions = ipc::Listener::bind(farm::session_path(&self.root), cap)?;
        sessions.sessions(self.root.clone(), home.clone());
        respond_ready(self.activate)?;
        let mut clock = interval(Duration::from_secs(1));
        let grace = Instant::now() + Duration::from_secs(30);
        loop {
            let request = tokio::select! {
                _ = clock.tick() => {
                    if !home.active() && Instant::now() >= grace { break; }
                    None
                }
                request = self.requests.recv() => {
                    let Some(request) = request else { break };
                    Some(request)
                }
            };
            let mut stopping = false;
            if let Some(mut request) = request {
                let result = match &request.action {
                    Admin::Host { session, worker } => server
                        .address()
                        .and_then(|addr| host(&home, &self.root, addr, session, worker)),
                    Admin::Revoke { id } if home.revoke(id).unwrap_or(false) => {
                        stopping = !home.active();
                        if stopping {
                            admin::enabled(false)?;
                        }
                        Ok(Reply::Ok)
                    }
                    _ => Ok(Reply::Rejected),
                };
                request.respond(result.unwrap_or(Reply::Rejected));
            }
            farm::publish(&self.root, &home.snapshot())?;
            if stopping {
                break;
            }
        }
        server.shutdown().await?;
        let _ = tokio::time::timeout(Duration::from_secs(620), home.drain()).await;
        if !home.active() {
            admin::enabled(false)?;
        }
        Ok(())
    }

    async fn worker(mut self, trust: Trust) -> Result<()> {
        let cfg = BaConfig::load()?;
        let device = self.policy.device()?;
        let contained = ba_farm::sandbox::available(device);
        // We hold both lifetime locks and bubblewrap ties its PID namespace
        // to the launcher. Only remove our abandoned one-attempt scratch.
        for entry in fs::read_dir(&self.state)? {
            let entry = entry?;
            let name = entry.file_name();
            if name
                .to_str()
                .and_then(|s| s.strip_prefix("render-"))
                .is_some_and(|suffix| {
                    suffix.len() == 6 && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
                })
                && entry.file_type()?.is_dir()
                && entry.path().join("scene.blend").is_file()
            {
                fs::remove_dir_all(entry.path())?;
            }
        }
        // An interrupted download may leave a multi-GiB private spool.
        let cache = self.state.join("cache");
        if cache.is_dir() && !cache.is_symlink() {
            for entry in fs::read_dir(&cache)? {
                let entry = entry?;
                if entry.file_type()?.is_file()
                    && entry
                        .file_name()
                        .to_str()
                        .and_then(|name| name.strip_prefix("scene-"))
                        .and_then(|name| name.strip_suffix(".blend"))
                        .is_some_and(|id| {
                            id.len() == 6 && id.bytes().all(|b| b.is_ascii_alphanumeric())
                        })
                {
                    fs::remove_file(entry.path())?;
                }
            }
        }
        let launcher = launcher::Launcher {
            #[cfg(target_os = "macos")]
            pool: Default::default(),
            exe: std::env::current_exe()?,
            ready: Default::default(),
            demand: farm::demand_file(&self.root)?,
            config: cfg,
            state: self.state.clone(),
            device,
            running: Default::default(),
            contained,
        };
        #[cfg(target_os = "macos")]
        let intervals = launcher.pool.history.clone();
        let worker = Arc::new(
            Worker::bind(
                trust,
                self.policy.network(),
                cache,
                launcher::cohort(device, self.policy.mixed)?,
                launcher,
            )
            .await?
            .with_scene_quota(self.policy.max_scene_bytes),
        );
        respond_ready(self.activate)?;
        let mut attempts = JoinSet::new();
        let mut clock = interval(Duration::from_secs(1));
        let mut backoff = 1;
        let mut next = Instant::now();
        let grace = next + Duration::from_secs(30);
        let mut revoked = false;
        let mut resume = !self.activate;
        let mut started = Instant::now();
        loop {
            let request = tokio::select! {
                _ = clock.tick() => {
                    // A failed or abandoned first pairing has no work authority.
                    if !resume && Instant::now() >= grace { break; }
                    None
                }
                _ = sleep_until(next), if resume && worker.home().is_some() && attempts.is_empty() => {
                    let peer = worker.clone();
                    started = Instant::now();
                    attempts.spawn(async move {
                        let session = peer.connect(None).await?;
                        peer.serve(session).await
                    });
                    None
                }
                _ = attempts.join_next(), if !attempts.is_empty() => {
                    if worker.home().is_none() {
                        admin::enabled(false)?;
                        revoked = true;
                        break;
                    }
                    if started.elapsed() > Duration::from_secs(60) { backoff = 1; }
                    let jitter = u16::from_be_bytes(ba_farm::random()) as u64 % 500;
                    next = Instant::now() + Duration::from_millis((1000 * backoff + jitter).min(60_000));
                    backoff = (backoff * 2).min(60);
                    None
                }
                request = self.requests.recv() => {
                    let Some(request) = request else { break };
                    Some(request)
                }
            };
            if let Some(mut request) = request {
                let reply = match &request.action {
                    Admin::Who => Reply::Who {
                        id: worker.id().to_string(),
                        paired: worker.home().is_some(),
                    },
                    Admin::Resume if worker.home().is_some() => {
                        resume = true;
                        next = Instant::now();
                        Reply::Ok
                    }
                    Admin::Join { ticket } if attempts.is_empty() => {
                        match worker.connect(Some(ticket)).await {
                            Ok(session) => {
                                admin::enabled(true)?;
                                resume = true;
                                started = Instant::now();
                                let peer = worker.clone();
                                attempts.spawn(async move { peer.serve(session).await });
                                Reply::Ok
                            }
                            Err(_) => Reply::Rejected,
                        }
                    }
                    Admin::Revoke { id } if worker.revoke(id).unwrap_or(false) => {
                        revoked = true;
                        admin::enabled(false)?;
                        Reply::Ok
                    }
                    _ => Reply::Rejected,
                };
                request.respond(reply);
                if revoked {
                    break;
                }
            }
            let mut snapshot = worker.snapshot();
            #[cfg(target_os = "macos")]
            {
                snapshot["workers"][0]["timings"] = intervals
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|r| {
                        serde_json::json!({"frame":r.unit.frame,"ordinal":r.unit.ordinal,
                        "started_us":r.started_us,"ended_us":r.ended_us})
                    })
                    .collect();
            }
            if !contained {
                snapshot["workers"][0]["reason"] = "no_sandbox".into();
                snapshot["workers"][0]["state"] = "unavailable".into();
            }
            farm::publish(&self.root, &snapshot)?;
        }
        if revoked {
            // Let the control reader fence and reap any disposable child
            // before removing the store for the revoked trust domain.
            let _ = tokio::time::timeout(Duration::from_secs(5), attempts.join_next()).await;
        }
        worker.shutdown().await?;
        if revoked {
            purge_cache()?;
        }
        Ok(())
    }
}

fn run(role: Role, activate: bool) -> Result<()> {
    // An installed login service can outlive its final revocation. In that
    // state even an explicit --resume must not open endpoints or read keys.
    if !activate && !BaConfig::load()?.farm {
        return Ok(());
    }
    let [admin_cap, session_cap] = admin::capabilities(activate)?;
    let root = platform::runtime_dir();
    let private = farm::prepare_endpoints(&root)?;
    let _lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .owner_only()
        .open(private.join("broker.lock"))?;
    _lock.try_lock().context("broker already running")?;
    let dir = trust_dir()?;
    let policy = Policy::load(&dir)?;
    let trust = Trust::open(&dir, role)?;
    if !activate && !trust.active() {
        admin::enabled(false)?;
        return Ok(());
    }
    // One key cannot acquire a second live broker by copying its files to
    // another runtime root. An abstract address disappears on process death.
    #[cfg(target_os = "linux")]
    let _identity = {
        use std::os::linux::net::SocketAddrExt;
        use std::os::unix::net::{SocketAddr, UnixDatagram};
        let key = format!(
            "baku-farm-{}-{}",
            ba_supervisor::paths::effective_uid(),
            trust.id()
        );
        UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(key.as_bytes())?)
            .context("farm identity already active")?
    };
    let state = state_dir()?;
    let admin = ipc::Listener::bind(farm::admin_path(&root), admin_cap)?;
    let broker = Broker {
        root: root.clone(),
        state,
        policy,
        activate,
        requests: admin::accept(admin),
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(3)
        .max_blocking_threads(16)
        .enable_all()
        .build()?;
    let result = match role {
        Role::Home => rt.block_on(broker.home(trust, session_cap)),
        Role::Worker => rt.block_on(broker.worker(trust)),
    };
    for path in [farm::admin_path(&root), farm::session_path(&root)] {
        let _ = transport::remove_endpoint(&path);
        let _ = fs::remove_file(ipc::cap_path(&path));
    }
    result
}

#[cold]
#[inline(never)]
pub fn entry() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [mode] if mode == "--render-child" => child::serve(),
        [mode] if mode == "--farm-verify" => launcher::verify(),
        [mode, rest @ ..] if mode == "--farm-admin" => admin::run(rest),
        [mode, rest @ ..] if mode == "--farm-home" || mode == "--farm-worker" => {
            let activate = match rest {
                [resume, flag] if resume == "--resume" && flag == "--activate" => true,
                [resume] if resume == "--resume" => false,
                [] => false,
                _ => bail!("invalid broker arguments"),
            };
            run(
                if mode == "--farm-home" {
                    Role::Home
                } else {
                    Role::Worker
                },
                activate,
            )
        }
        _ => bail!("invalid farm mode"),
    }
}
