//! High-level, stateful GPU fluid session.
//!
//! [`FluidSession`] is the unified entry point for Baku (`bake.physics`, Psychoscript
//! `ba.fluid`, standalone CLI `ba fluid`, and Tear MBT/PBT tests):
//! - **Lazy GPU initialization:** [`FluidSession::new`] and [`FluidSession::init_domain`]
//!   never initialize `wgpu` or allocate VRAM. GPU resources are acquired only on the first
//!   call to [`FluidSession::step_frame`], [`FluidSession::extract_mesh`], or
//!   [`FluidSession::extract_gas_frame`].
//! - **Unified delegation:** delegates directly to [`GpuLiquidSolver`], [`GpuGasSolver`],
//!   [`GpuMesher`], and [`crate::vdb_writer::write_vdb_file`] with zero shader shims.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use crate::collider::Collider;
use crate::config::{DomainConfig, SolverMode};
use crate::emitter::LiquidEmitterShape;
use crate::emitter::{GasEmitter, LiquidEmitter};
use crate::error::{FluidError, FluidResult};
use crate::gas_solver::{GasVolumeFrame, GpuGasSolver};
use crate::gpu_context::{GpuAdapterSummary, GpuContext};
use crate::liquid_solver::GpuLiquidSolver;
use crate::mesher::{FluidMesh, GpuMesher};
use crate::shallow_water::{ShallowWaterConfig, ShallowWaterSolver, ShallowWaterStats};
use crate::thin_film::{ThinFilmConfig, ThinFilmSolver, ThinFilmStats};
use crate::types::{GpuParticle, GpuWhitewater};
use crate::vdb_writer;

/// Maximum number of liquid emitters a session accepts.
pub const MAX_LIQUID_EMITTERS: usize = 64;
/// Maximum number of gas/smoke emitters a session accepts.
pub const MAX_GAS_EMITTERS: usize = 64;
/// Maximum number of colliders a session accepts.
pub const MAX_COLLIDERS: usize = 64;

/// Per-frame telemetry for the liquid solver.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LiquidTelemetry {
    pub substeps: u32,
    pub particle_count: u32,
    pub whitewater_count: u32,
    pub stuck_particles: u32,
    pub max_speed: f32,
    pub step_ms: f64,
    pub overflow_flags: u32,
}

/// Per-frame telemetry for the gas/smoke/fire solver.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GasTelemetry {
    pub substeps: u32,
    pub active_bricks: u32,
    pub max_temp_k: f32,
    pub step_ms: f64,
}

/// Combined per-frame telemetry returned by [`FluidSession::step_frame`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FrameTelemetry {
    pub frame: u32,
    pub time_s: f32,
    pub liquid: Option<LiquidTelemetry>,
    pub gas: Option<GasTelemetry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thin_film: Option<ThinFilmStats>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shallow_water: Option<ShallowWaterStats>,
}

/// Structured fail-closed validation finding for emitter/collider misuse.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SceneValidationIssue {
    pub code: String,
    pub message: String,
    pub fix_hint: String,
}

/// Result of [`FluidSession::validate_scene`] (zero GPU work).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SceneValidationReport {
    pub issues: Vec<SceneValidationIssue>,
}

impl SceneValidationReport {
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.issues.is_empty()
    }
}

/// Stateful, lazily-initialized 3D GPU fluid simulation session.
pub struct FluidSession {
    domain: Option<DomainConfig>,
    liquid_emitters: Vec<LiquidEmitter>,
    gas_emitters: Vec<GasEmitter>,
    colliders: Vec<Collider>,
    colliders_dirty: bool,
    frame: u32,
    time_s: f32,
    cancelled: Arc<AtomicBool>,
    ctx: Option<Arc<GpuContext>>,
    liquid: Option<GpuLiquidSolver>,
    gas: Option<GpuGasSolver>,
    mesher: Option<GpuMesher>,
    thin_film_cfg: Option<ThinFilmConfig>,
    thin_film: Option<ThinFilmSolver>,
    shallow_water_cfg: Option<ShallowWaterConfig>,
    shallow_water: Option<ShallowWaterSolver>,
    last_telemetry: Option<FrameTelemetry>,
}

impl Default for FluidSession {
    fn default() -> Self {
        Self::new()
    }
}

impl FluidSession {
    /// Create a brand-new, completely lazy session (zero GPU work, zero VRAM allocated).
    pub fn new() -> Self {
        Self {
            domain: None,
            liquid_emitters: Vec::new(),
            gas_emitters: Vec::new(),
            colliders: Vec::new(),
            colliders_dirty: true,
            frame: 0,
            time_s: 0.0,
            cancelled: Arc::new(AtomicBool::new(false)),
            ctx: None,
            liquid: None,
            gas: None,
            mesher: None,
            thin_film_cfg: None,
            thin_film: None,
            shallow_water_cfg: None,
            shallow_water: None,
            last_telemetry: None,
        }
    }

    /// Validate and store the simulation domain without touching the GPU.
    /// Re-initializing a domain drops any previously allocated GPU solver buffers.
    pub fn init_domain(&mut self, config: DomainConfig) -> FluidResult<()> {
        config.validate()?;
        self.domain = Some(config);
        self.frame = 0;
        self.time_s = 0.0;
        self.cancelled.store(false, Ordering::SeqCst);
        self.liquid = None;
        self.gas = None;
        self.mesher = None;
        self.thin_film = None;
        self.shallow_water = None;
        self.colliders_dirty = true;
        self.last_telemetry = None;
        Ok(())
    }

    /// Attach a lazy 2D GPU conservative thin-film rivulet patch (vertical wall/glass/skin).
    pub fn attach_thin_film(&mut self, config: ThinFilmConfig) -> FluidResult<()> {
        config.validate()?;
        self.thin_film_cfg = Some(config);
        self.thin_film = None;
        Ok(())
    }

    /// Attach a lazy 2D GPU shallow-water wave/wake heightfield patch (lakes/swamps/pools).
    pub fn attach_shallow_water(&mut self, config: ShallowWaterConfig) -> FluidResult<()> {
        config.validate()?;
        self.shallow_water_cfg = Some(config);
        self.shallow_water = None;
        Ok(())
    }

    pub(crate) fn film_config(&self) -> Option<&ThinFilmConfig> {
        self.thin_film_cfg.as_ref()
    }

    pub(crate) fn water_config(&self) -> Option<&ShallowWaterConfig> {
        self.shallow_water_cfg.as_ref()
    }

    /// Row-major film cells: physical thickness, two tangential fluxes, persistent wet mask.
    pub fn thin_film_state(&self) -> FluidResult<Vec<[f32; 4]>> {
        self.thin_film
            .as_ref()
            .ok_or_else(|| {
                FluidError::InvalidState("thin_film requires a stepped film layer".into())
            })?
            .read_state()
    }

    /// Row-major wave cells: depth, X and Y momentum, bed elevation.
    pub fn shallow_water_state(&self) -> FluidResult<Vec<[f32; 4]>> {
        self.shallow_water
            .as_ref()
            .ok_or_else(|| {
                FluidError::InvalidState("shallow_water requires a stepped wave layer".into())
            })?
            .read_state()
    }

    /// Validate emitters against colliders & each other (CPU-only, zero GPU work).
    ///
    /// Detects:
    /// * `EMITTER_INSIDE_COLLIDER`: emitter center or >=15% of its volume lies inside a solid collider
    /// * `OVERLAPPING_EMITTERS`: heavy pairwise overlap (>35%) or >6 simultaneous emitters on one frame
    pub fn validate_scene(&self) -> FluidResult<SceneValidationReport> {
        let mut issues = Vec::new();
        let enabled_colliders: Vec<&Collider> =
            self.colliders.iter().filter(|c| c.enabled).collect();
        let enabled_emitters: Vec<&LiquidEmitter> =
            self.liquid_emitters.iter().filter(|e| e.enabled).collect();

        // 1. Check every liquid emitter against every solid collider
        for emitter in &enabled_emitters {
            let Some((center, radius, samples)) = emitter_probe_points(&emitter.shape) else {
                continue;
            };
            for collider in &enabled_colliders {
                let (n_center, d_center) = collider.evaluate_sdf(center);
                let mut inside = 0usize;
                let mut worst_pen = 0.0f32;
                let mut worst_n = n_center;
                for &pt in &samples {
                    let (n, d) = collider.evaluate_sdf(pt);
                    if d < 0.0 {
                        inside += 1;
                        if -d > worst_pen {
                            worst_pen = -d;
                            worst_n = n;
                        }
                    }
                }
                let frac = inside as f32 / samples.len().max(1) as f32;
                if d_center < 0.0 || frac >= 0.15 {
                    let offset = (worst_pen + 0.04).max(radius * 0.25);
                    issues.push(SceneValidationIssue {
                        code: "EMITTER_INSIDE_COLLIDER".into(),
                        message: format!(
                            "Liquid emitter '{}' overlaps solid collider '{}' ({:.0}% of emitter volume inside solid, max penetration {:.3} m).",
                            emitter.id,
                            collider.id,
                            frac * 100.0,
                            worst_pen
                        ),
                        fix_hint: format!(
                            "Move emitter '{}' by +{:.3} m along collider outward normal [{:.2}, {:.2}, {:.2}] so it starts strictly outside '{}', or use a high-level scenario preset (wall_splat_rivulets, lake_splash, swamp_plunge, blood_spray, fireball, smoke_plume).",
                            emitter.id,
                            offset,
                            worst_n[0],
                            worst_n[1],
                            worst_n[2],
                            collider.id
                        ),
                    });
                }
            }
        }

        // 2. Check simultaneous emitter stacking & pairwise volume overlap
        let mut by_start: std::collections::BTreeMap<u32, Vec<&LiquidEmitter>> =
            std::collections::BTreeMap::new();
        for &e in &enabled_emitters {
            by_start.entry(e.start_frame).or_default().push(e);
        }
        for (start_frame, group) in by_start {
            if group.len() > 6 {
                issues.push(SceneValidationIssue {
                    code: "TOO_MANY_SIMULTANEOUS_EMITTERS".into(),
                    message: format!(
                        "{} liquid emitters all launch on frame {} (stacking many spheres causes overlapping mass pile-ups and fake volume inflation).",
                        group.len(),
                        start_frame
                    ),
                    fix_hint: "Use 1 clean connected emitter (Sphere, Jet, CrownRing, or WallSplat) or a scenario preset (wall_splat_rivulets, lake_splash, swamp_plunge, blood_spray) instead of stacking many spheres.".into(),
                });
            }
            for i in 0..group.len() {
                let Some((c_a, r_a, _)) = emitter_probe_points(&group[i].shape) else {
                    continue;
                };
                for j in (i + 1)..group.len() {
                    let Some((c_b, r_b, _)) = emitter_probe_points(&group[j].shape) else {
                        continue;
                    };
                    let dx = c_a[0] - c_b[0];
                    let dy = c_a[1] - c_b[1];
                    let dz = c_a[2] - c_b[2];
                    let dist = (dx * dx + dy * dy + dz * dz).sqrt();
                    let min_r = r_a.min(r_b).max(1e-4);
                    // Overlap depth > 55% of smaller radius => heavy overlap (>~35% volume)
                    if dist < r_a + r_b - 0.55 * min_r {
                        issues.push(SceneValidationIssue {
                            code: "OVERLAPPING_EMITTERS".into(),
                            message: format!(
                                "Emitters '{}' and '{}' heavily overlap at frame {} (center distance {:.3} m vs combined radii {:.3} m).",
                                group[i].id,
                                group[j].id,
                                start_frame,
                                dist,
                                r_a + r_b
                            ),
                            fix_hint: format!(
                                "Merge '{}' and '{}' into 1 clean connected emitter (or separate them by > {:.3} m, or use a scenario preset like wall_splat_rivulets / lake_splash).",
                                group[i].id,
                                group[j].id,
                                r_a + r_b
                            ),
                        });
                    }
                }
            }
        }

        Ok(SceneValidationReport { issues })
    }

    /// Fail-closed validation: returns [`FluidError::InvalidConfig`] with exact
    /// `fix_hint` whenever any emitter starts inside a collider or heavily overlaps.
    pub fn validate_scene_strict(&self) -> FluidResult<()> {
        let report = self.validate_scene()?;
        if let Some(first) = report.issues.first() {
            return Err(FluidError::InvalidConfig(format!(
                "[{}] {} Fix: {}",
                first.code, first.message, first.fix_hint
            )));
        }
        Ok(())
    }

    /// Add a validated liquid particle emitter.
    pub fn add_emitter(&mut self, emitter: LiquidEmitter) -> FluidResult<()> {
        emitter.validate()?;
        if self.liquid_emitters.len() >= MAX_LIQUID_EMITTERS {
            return Err(FluidError::InvalidConfig(format!(
                "liquid emitter limit ({MAX_LIQUID_EMITTERS}) reached"
            )));
        }
        self.liquid_emitters.push(emitter);
        Ok(())
    }

    /// Add a validated gas/smoke/fire emitter.
    pub fn add_gas_emitter(&mut self, emitter: GasEmitter) -> FluidResult<()> {
        emitter.validate()?;
        if self.gas_emitters.len() >= MAX_GAS_EMITTERS {
            return Err(FluidError::InvalidConfig(format!(
                "gas emitter limit ({MAX_GAS_EMITTERS}) reached"
            )));
        }
        self.gas_emitters.push(emitter);
        Ok(())
    }

    /// Add a validated analytic or triangle-mesh collider obstacle.
    pub fn add_obstacle(&mut self, collider: Collider) -> FluidResult<()> {
        collider.validate()?;
        if self.colliders.len() >= MAX_COLLIDERS {
            return Err(FluidError::InvalidConfig(format!(
                "collider limit ({MAX_COLLIDERS}) reached"
            )));
        }
        self.colliders.push(collider);
        self.colliders_dirty = true;
        Ok(())
    }

    pub fn clear_emitters(&mut self) {
        self.liquid_emitters.clear();
        self.gas_emitters.clear();
    }

    pub fn clear_obstacles(&mut self) {
        self.colliders.clear();
        self.colliders_dirty = true;
    }

    /// Request cooperative cancellation of the session.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn cancel_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancelled)
    }

    pub fn current_frame(&self) -> u32 {
        self.frame
    }

    pub fn current_time_s(&self) -> f32 {
        self.time_s
    }

    pub fn domain(&self) -> Option<&DomainConfig> {
        self.domain.as_ref()
    }

    pub fn is_initialized(&self) -> bool {
        self.domain.is_some()
    }

    pub fn liquid_emitters(&self) -> &[LiquidEmitter] {
        &self.liquid_emitters
    }

    pub fn gas_emitters(&self) -> &[GasEmitter] {
        &self.gas_emitters
    }

    pub fn obstacles(&self) -> &[Collider] {
        &self.colliders
    }

    pub fn last_telemetry(&self) -> Option<&FrameTelemetry> {
        self.last_telemetry.as_ref()
    }

    pub fn adapter_summary(&self) -> Option<GpuAdapterSummary> {
        self.ctx.as_ref().map(|c| c.summary.clone())
    }

    fn require_domain(&self) -> FluidResult<&DomainConfig> {
        self.domain
            .as_ref()
            .ok_or_else(|| FluidError::InvalidState("domain is not initialized".into()))
    }

    fn ensure_gpu(&mut self) -> FluidResult<Arc<GpuContext>> {
        if let Some(ctx) = &self.ctx {
            return Ok(Arc::clone(ctx));
        }
        let ctx = GpuContext::acquire()?;
        self.ctx = Some(Arc::clone(&ctx));
        Ok(ctx)
    }

    fn ensure_solvers(&mut self) -> FluidResult<()> {
        let domain = self.require_domain()?.clone();
        let ctx = self.ensure_gpu()?;

        if matches!(domain.mode, SolverMode::Liquid | SolverMode::Coupled) && self.liquid.is_none()
        {
            let solver = GpuLiquidSolver::new(Arc::clone(&ctx), domain.clone())?;
            self.liquid = Some(solver);
            self.colliders_dirty = true;
        }
        if matches!(domain.mode, SolverMode::Gas | SolverMode::Coupled) && self.gas.is_none() {
            let solver = GpuGasSolver::new(Arc::clone(&ctx), domain)?;
            self.gas = Some(solver);
            self.colliders_dirty = true;
        }
        Ok(())
    }

    fn sync_colliders_if_needed(&mut self) -> FluidResult<()> {
        let has_moving = self.colliders.iter().any(Collider::is_moving);
        if !self.colliders_dirty && !has_moving {
            return Ok(());
        }
        if let Some(liquid) = self.liquid.as_mut() {
            liquid.upload_colliders(&self.colliders)?;
        }
        if let Some(gas) = self.gas.as_mut() {
            gas.upload_colliders(&self.colliders)?;
        }
        self.colliders_dirty = false;
        Ok(())
    }

    /// Advance the simulation by one frame (`frame_dt = time_scale / fps`).
    ///
    /// A frame is committed all-or-nothing: cancellation is only observed at the top of
    /// the call, before any particle or grid buffer is mutated. Once emission has begun
    /// the liquid and gas phases always run to completion, so a cancelled session never
    /// leaves partial particles behind or a desynced `Coupled` liquid/gas frame.
    pub fn step_frame(&mut self) -> FluidResult<FrameTelemetry> {
        if self.is_cancelled() {
            return Err(FluidError::Cancelled);
        }
        let domain = self.require_domain()?.clone();
        self.ensure_solvers()?;
        self.sync_colliders_if_needed()?;

        let frame_idx = self.frame;
        let time_s = self.time_s;
        let mut liquid_tel = None;
        let mut gas_tel = None;

        if matches!(domain.mode, SolverMode::Liquid | SolverMode::Coupled) {
            if self.is_cancelled() {
                return Err(FluidError::Cancelled);
            }
            let solver = self
                .liquid
                .as_mut()
                .ok_or_else(|| FluidError::InvalidState("liquid solver missing".into()))?;
            let current_count = solver.particle_count() as usize;
            let max_particles = domain.liquid.max_particles as usize;
            let mut remaining = max_particles.saturating_sub(current_count);
            let dx = domain.voxel_size();
            let skin = 0.15 * dx;
            let active_colliders: Vec<&Collider> =
                self.colliders.iter().filter(|c| c.enabled).collect();
            for (ei, emitter) in self.liquid_emitters.iter().enumerate() {
                if remaining == 0 {
                    break;
                }
                // Mix frame_idx for continuous emitters so nozzles never repeat static bands
                let frame_mix = if emitter.continuous {
                    (u64::from(frame_idx)).wrapping_mul(0xBF58_476D_1CE4_E5B9)
                } else {
                    0
                };
                let seed = domain
                    .seed
                    .wrapping_add((ei as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15))
                    .wrapping_add(frame_mix);
                let mut batch = emitter.emit_particles(&domain, frame_idx, seed, remaining)?;
                // Never spawn liquid particles inside solid colliders!
                if !active_colliders.is_empty() && !batch.is_empty() {
                    batch.retain(|p| {
                        let pos = [p.pos_mass[0], p.pos_mass[1], p.pos_mass[2]];
                        active_colliders
                            .iter()
                            .all(|c| c.evaluate_sdf(pos).1 >= skin)
                    });
                }
                if !batch.is_empty() {
                    let new_total = solver.append_particles(&batch)?;
                    remaining = max_particles.saturating_sub(new_total as usize);
                }
            }
            // No cancellation check between the emitter append above and the liquid
            // step below: a frame is all-or-nothing, so once particles have been
            // appended the step must run to completion to avoid committing a partial
            // particle set (and desyncing a Coupled liquid/gas frame).
            let stats = solver.step_frame(frame_idx, time_s, &self.colliders)?;
            liquid_tel = Some(LiquidTelemetry {
                substeps: stats.substeps,
                particle_count: stats.particle_count,
                whitewater_count: stats.whitewater_count,
                stuck_particles: stats.stuck_particles,
                max_speed: stats.max_speed,
                step_ms: stats.step_ms,
                overflow_flags: stats.overflow_flags,
            });
        }

        if matches!(domain.mode, SolverMode::Gas | SolverMode::Coupled) {
            // Likewise, the gas phase always completes once the liquid phase has
            // advanced: bailing out here would advance liquid without gas and
            // desync the coupled frame.
            let solver = self
                .gas
                .as_mut()
                .ok_or_else(|| FluidError::InvalidState("gas solver missing".into()))?;
            let stats =
                solver.step_frame(frame_idx, time_s, &self.gas_emitters, &self.colliders)?;
            gas_tel = Some(GasTelemetry {
                substeps: stats.substeps,
                active_bricks: stats.active_bricks,
                max_temp_k: stats.max_temp_k,
                step_ms: stats.step_ms,
            });
        }

        let mut thin_film_tel = None;
        if let Some(cfg) = self.thin_film_cfg.clone() {
            if self.thin_film.is_none() {
                let ctx = self.ensure_gpu()?;
                self.thin_film = Some(ThinFilmSolver::new(ctx, cfg)?);
            }
            let part_view = self
                .liquid
                .as_ref()
                .map(|l| (l.particle_buffer(), l.particle_count()));
            if let Some(film) = self.thin_film.as_mut() {
                thin_film_tel = Some(film.step_frame(domain.frame_dt(), part_view)?);
            }
        }

        let mut shallow_water_tel = None;
        if let Some(cfg) = self.shallow_water_cfg.clone() {
            if self.shallow_water.is_none() {
                let ctx = self.ensure_gpu()?;
                let mut sw = ShallowWaterSolver::new(ctx, cfg)?;
                // Seed initial wave impulse on frame 0 from the first liquid emitter center
                if let Some(first) = self.liquid_emitters.first()
                    && let Some((c, r, _)) = emitter_probe_points(&first.shape)
                {
                    sw.apply_impact(c[0], c[1], r.max(0.25), 0.14, [0.0, 0.0], 1.6);
                }
                self.shallow_water = Some(sw);
            }
            if let Some(sw) = self.shallow_water.as_mut() {
                shallow_water_tel = Some(sw.step_frame(domain.frame_dt())?);
            }
        }

        self.frame = self.frame.saturating_add(1);
        self.time_s += domain.frame_dt();
        let telemetry = FrameTelemetry {
            frame: self.frame,
            time_s: self.time_s,
            liquid: liquid_tel,
            gas: gas_tel,
            thin_film: thin_film_tel,
            shallow_water: shallow_water_tel,
        };
        self.last_telemetry = Some(telemetry.clone());
        Ok(telemetry)
    }

    /// Extract the 2D GPU thin-film rivulet displaced mesh (if a thin film is attached).
    pub fn extract_thin_film_mesh(
        &self,
        min_thickness_m: f32,
        visual_thickness_scale: f32,
    ) -> FluidResult<Option<FluidMesh>> {
        match self.thin_film.as_ref() {
            Some(film) => Ok(Some(
                film.extract_mesh(min_thickness_m, visual_thickness_scale)?,
            )),
            None => Ok(None),
        }
    }

    /// Extract the 2D GPU shallow-water wave/wake mesh (if shallow water is attached).
    pub fn extract_shallow_water_mesh(&self) -> FluidResult<Option<FluidMesh>> {
        match self.shallow_water.as_ref() {
            Some(sw) => Ok(Some(sw.extract_mesh()?)),
            None => Ok(None),
        }
    }

    /// Extract a smooth liquid surface mesh via GPU anisotropic SDF + Marching Cubes.
    pub fn extract_mesh(&mut self) -> FluidResult<FluidMesh> {
        if self.is_cancelled() {
            return Err(FluidError::Cancelled);
        }
        let domain = self.require_domain()?.clone();
        if !matches!(domain.mode, SolverMode::Liquid | SolverMode::Coupled) {
            return Err(FluidError::InvalidState(
                "extract_mesh requires Liquid or Coupled solver mode".into(),
            ));
        }
        if !domain.meshing.enabled {
            return Ok(FluidMesh::default());
        }
        let Some(liquid) = self.liquid.as_ref() else {
            return Ok(FluidMesh::default());
        };
        let count = liquid.particle_count();
        if count == 0 {
            return Ok(FluidMesh::default());
        }
        if self.mesher.is_none() {
            let ctx = self.ensure_gpu()?;
            self.mesher = Some(GpuMesher::new(ctx, domain)?);
        }
        let liquid = self.liquid.as_ref().expect("liquid checked above");
        let mesher = self.mesher.as_mut().expect("mesher initialized above");
        mesher.extract(liquid.particle_buffer(), count)
    }

    /// Read active 8^3 sparse gas/smoke/fire bricks from GPU.
    pub fn extract_gas_frame(&mut self, threshold: f32) -> FluidResult<GasVolumeFrame> {
        if self.is_cancelled() {
            return Err(FluidError::Cancelled);
        }
        let domain = self.require_domain()?.clone();
        if !matches!(domain.mode, SolverMode::Gas | SolverMode::Coupled) {
            return Err(FluidError::InvalidState(
                "extract_gas_frame requires Gas or Coupled solver mode".into(),
            ));
        }
        self.ensure_solvers()?;
        let gas = self
            .gas
            .as_ref()
            .ok_or_else(|| FluidError::InvalidState("gas solver missing".into()))?;
        gas.extract_volume_frame(self.frame, threshold)
    }

    /// Export the current gas/smoke/fire frame directly as an OpenVDB 224 `.vdb` file
    /// readable natively by Blender 5.3 `Volume` objects.
    pub fn export_vdb(&mut self, path: &Path, include_velocity: bool) -> FluidResult<usize> {
        let frame = self.extract_gas_frame(1e-3)?;
        vdb_writer::write_vdb_file(path, &frame, include_velocity)
    }

    /// Read current liquid particles back to host memory.
    pub fn read_particles(&self) -> FluidResult<Vec<GpuParticle>> {
        let domain = self.require_domain()?;
        if !matches!(domain.mode, SolverMode::Liquid | SolverMode::Coupled) {
            return Err(FluidError::InvalidState(
                "read_particles requires Liquid or Coupled mode".into(),
            ));
        }
        match self.liquid.as_ref() {
            Some(solver) => solver.read_particles(),
            None => Ok(Vec::new()),
        }
    }

    /// Read current secondary whitewater (spray/foam/bubble) particles back to host memory.
    pub fn read_whitewater(&self) -> FluidResult<Vec<GpuWhitewater>> {
        let domain = self.require_domain()?;
        if !matches!(domain.mode, SolverMode::Liquid | SolverMode::Coupled) {
            return Err(FluidError::InvalidState(
                "read_whitewater requires Liquid or Coupled mode".into(),
            ));
        }
        match self.liquid.as_ref() {
            Some(solver) => solver.read_whitewater(),
            None => Ok(Vec::new()),
        }
    }

    /// Reset simulation state (frame=0, time=0, clear cancellation, clear GPU particle & grid buffers).
    pub fn reset(&mut self) -> FluidResult<()> {
        let _ = self.require_domain()?;
        self.frame = 0;
        self.time_s = 0.0;
        self.cancelled.store(false, Ordering::SeqCst);
        self.last_telemetry = None;
        if let Some(liquid) = self.liquid.as_mut() {
            liquid.reset()?;
        }
        if let Some(gas) = self.gas.as_mut() {
            gas.reset()?;
        }
        self.colliders_dirty = true;
        Ok(())
    }
}

/// Returns `(center, bounding_radius, 7_sample_points)` for emitter/collider validation.
fn emitter_probe_points(shape: &LiquidEmitterShape) -> Option<([f32; 3], f32, [[f32; 3]; 7])> {
    let (c, r) = match shape {
        LiquidEmitterShape::Sphere { center, radius } => (*center, *radius),
        LiquidEmitterShape::Box { min, max } => {
            let c = [
                0.5 * (min[0] + max[0]),
                0.5 * (min[1] + max[1]),
                0.5 * (min[2] + max[2]),
            ];
            let hx = 0.5 * (max[0] - min[0]);
            let hy = 0.5 * (max[1] - min[1]);
            let hz = 0.5 * (max[2] - min[2]);
            let r = (hx * hx + hy * hy + hz * hz).sqrt();
            return Some((
                c,
                r,
                [
                    c,
                    [min[0], c[1], c[2]],
                    [max[0], c[1], c[2]],
                    [c[0], min[1], c[2]],
                    [c[0], max[1], c[2]],
                    [c[0], c[1], min[2]],
                    [c[0], c[1], max[2]],
                ],
            ));
        }
        LiquidEmitterShape::Cylinder {
            center,
            radius,
            height,
        } => (*center, radius.max(0.5 * height)),
        LiquidEmitterShape::Jet { origin, radius, .. } => (*origin, *radius),
        LiquidEmitterShape::CrownRing {
            center,
            major_radius,
            tube_radius,
            ..
        } => (*center, major_radius + tube_radius),
        LiquidEmitterShape::WallSplat { origin, radius, .. } => (*origin, *radius),
        LiquidEmitterShape::MeshSurface { .. } => return None,
    };
    let s = r * 0.7;
    Some((
        c,
        r,
        [
            c,
            [c[0] + s, c[1], c[2]],
            [c[0] - s, c[1], c[2]],
            [c[0], c[1] + s, c[2]],
            [c[0], c[1] - s, c[2]],
            [c[0], c[1], c[2] + s],
            [c[0], c[1], c[2] - s],
        ],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collider::ColliderShape;
    use crate::emitter::{GasEmitterShape, LiquidEmitterShape};

    #[test]
    fn new_session_is_lazy_and_uninitialized() {
        let s = FluidSession::new();
        assert!(!s.is_initialized());
        assert_eq!(s.current_frame(), 0);
        assert!(s.adapter_summary().is_none());
    }

    #[test]
    fn step_and_extract_before_init_fail_cleanly() {
        let mut s = FluidSession::new();
        assert!(matches!(s.step_frame(), Err(FluidError::InvalidState(_))));
        assert!(matches!(s.extract_mesh(), Err(FluidError::InvalidState(_))));
        assert!(matches!(
            s.extract_gas_frame(1e-3),
            Err(FluidError::InvalidState(_))
        ));
        assert!(matches!(s.reset(), Err(FluidError::InvalidState(_))));
    }

    #[test]
    fn init_domain_rejects_invalid_config_without_gpu() {
        let mut s = FluidSession::new();
        let mut bad = DomainConfig::default();
        bad.gravity[2] = f32::NAN;
        assert!(matches!(
            s.init_domain(bad),
            Err(FluidError::InvalidConfig(_))
        ));
        assert!(!s.is_initialized());
    }

    #[test]
    fn cancel_short_circuits_and_reset_clears_cancel() {
        let mut s = FluidSession::new();
        s.init_domain(DomainConfig {
            resolution: [16, 16, 16],
            ..DomainConfig::default()
        })
        .unwrap();
        let handle = s.cancel_handle();
        handle.store(true, Ordering::SeqCst);
        assert!(s.is_cancelled());
        assert!(matches!(s.step_frame(), Err(FluidError::Cancelled)));
        assert!(matches!(s.extract_mesh(), Err(FluidError::Cancelled)));
        s.reset().unwrap();
        assert!(!s.is_cancelled());
    }

    #[test]
    fn mode_guards_reject_wrong_extract() {
        let mut s = FluidSession::new();
        s.init_domain(DomainConfig {
            mode: SolverMode::Gas,
            resolution: [16, 16, 16],
            ..DomainConfig::default()
        })
        .unwrap();
        assert!(matches!(s.extract_mesh(), Err(FluidError::InvalidState(_))));
        assert!(matches!(
            s.read_particles(),
            Err(FluidError::InvalidState(_))
        ));
    }

    #[test]
    fn emitters_and_obstacles_register_and_clear() {
        let mut s = FluidSession::new();
        s.init_domain(DomainConfig {
            resolution: [16, 16, 16],
            ..DomainConfig::default()
        })
        .unwrap();
        s.add_emitter(LiquidEmitter {
            id: "drop".into(),
            shape: LiquidEmitterShape::Sphere {
                center: [0.0, 0.0, 1.0],
                radius: 0.2,
            },
            initial_velocity: [0.0, 0.0, 0.0],
            continuous: false,
            particles_per_cell: 2,
            start_frame: 0,
            end_frame: Some(0),
            jitter: 0.25,
            enabled: true,
        })
        .unwrap();
        s.add_gas_emitter(GasEmitter {
            id: "fire".into(),
            shape: GasEmitterShape::Sphere {
                center: [0.0, 0.0, 0.3],
                radius: 0.2,
            },
            density: 1.0,
            temperature_k: 1800.0,
            fuel: 1.0,
            speed: 2.0,
            emission_rate: 1.0,
            start_frame: 0,
            end_frame: None,
            enabled: true,
        })
        .unwrap();
        s.add_obstacle(Collider {
            id: "wall".into(),
            shape: ColliderShape::Plane {
                normal: [-1.0, 0.0, 0.0],
                offset: -0.5,
            },
            linear_velocity: [0.0; 3],
            angular_velocity: [0.0; 3],
            sticky: true,
            friction_override: None,
            adhesion_override: None,
            enabled: true,
        })
        .unwrap();
        assert_eq!(s.liquid_emitters().len(), 1);
        assert_eq!(s.gas_emitters().len(), 1);
        assert_eq!(s.obstacles().len(), 1);
        s.clear_emitters();
        s.clear_obstacles();
        assert!(s.liquid_emitters().is_empty());
        assert!(s.gas_emitters().is_empty());
        assert!(s.obstacles().is_empty());
    }
}
