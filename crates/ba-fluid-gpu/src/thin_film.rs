//! GPU 2D conservative lubrication / thin-film rivulet solver (`shaders/thin_film.wgsl`).
//!
//! Designed for vertical or sloped walls, glass, parchment, and skin where a
//! sub-millimetre attached liquid film (blood wall-splats, rain streaks) cannot be
//! resolved by 3D Marching Cubes voxels without severe voxel popcorn.
//!
//! Every shared cell face computes one identical donor-limited flux, giving:
//! * strict finite-volume mass conservation (`< 1e-5` drift on closed patches),
//! * exact Newtonian cubic lubrication scaling (`q = (rho * g_t / 3 mu) * h^3`,
//!   so doubling `h` gives 4× mean speed and 8× flux — thick heads naturally
//!   outrun thin glistening tails to form organic gravity rivulets),
//! * contact-angle pinning hysteresis + wall-fixed surface heterogeneity, and
//! * conservative 3D-particle -> 2D-film handoff (`couple_and_step`).

use std::mem::size_of;
use std::sync::Arc;
use std::time::Instant;

use bytemuck::{Pod, Zeroable, bytes_of, cast_slice};
use serde::{Deserialize, Serialize};

use crate::error::{FluidError, FluidResult};
use crate::gpu_context::GpuContext;
use crate::mesher::FluidMesh;
use crate::sequence::Surface;

const WORKGROUP_SIZE: u32 = 128;

/// Uniform block mirroring `ThinFilmParams` in `shaders/thin_film.wgsl` (128 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, Pod, Zeroable)]
struct GpuThinFilmParams {
    dims: [u32; 4],
    origin_du: [f32; 4],
    tangent_u_dv: [f32; 4],
    tangent_v_dt: [f32; 4],
    normal_band: [f32; 4],
    phys_a: [f32; 4],
    phys_b: [f32; 4],
    wet_cfg: [f32; 4],
}

const _: () = assert!(size_of::<GpuThinFilmParams>() == 128);

/// Configuration for a 2D GPU thin-film rivulet patch on a planar wall.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ThinFilmConfig {
    /// Grid resolution `[nu, nv]` along `(tangent_u, tangent_v)`.
    pub resolution: [u32; 2],
    /// World-space bottom-left corner `(u = 0, v = 0)` of the patch (m).
    pub origin: [f32; 3],
    /// Unit vector along local horizontal wall axis U.
    pub tangent_u: [f32; 3],
    /// Unit vector along local vertical wall axis V (typically `[0, 0, 1]`).
    pub tangent_v: [f32; 3],
    /// Physical patch width along U in meters.
    pub width_m: f32,
    /// Physical patch height along V in meters.
    pub height_m: f32,
    /// Fluid density `rho` in kg/m^3 (arterial blood: 1060).
    pub density: f32,
    /// Dynamic viscosity `mu` in Pa.s (arterial blood: 0.035..0.08).
    pub viscosity: f32,
    /// Surface tension `sigma` in N/m (blood: 0.058, water: 0.072).
    pub surface_tension: f32,
    /// Navier slip length `b` in meters (typically `2e-5..1e-4`).
    pub slip_length: f32,
    /// Equilibrium contact angle in degrees (`0..180`).
    pub contact_angle_deg: f32,
    /// Contact-line pinning hysteresis stress in Pa (pins thin tails, forms teardrop beads).
    pub hysteresis_pa: f32,
    /// Bingham wall yield stress in Pa.
    pub yield_stress: f32,
    /// Wall-fixed spatial micro-roughness heterogeneity amplitude `[0..0.95]` (nucleates organic rivulets).
    pub heterogeneity: f32,
    /// Gravity vector in world space (m/s^2).
    pub gravity: [f32; 3],
    /// Optional porous absorption rate (1/s; `0.0` for glass -> strict mass conservation).
    pub absorption_rate: f32,
    /// Capture distance (m) from wall for conservative 3D-particle -> 2D-film handoff.
    pub capture_band_m: f32,
    /// Allow liquid to drain off the bottom edge (`v = 0`); `false` closes all 4 edges.
    pub open_bottom: bool,
    /// Explicit substeps per `step_frame` call (lubrication CFL).
    pub substeps_per_frame: u32,
}

impl Default for ThinFilmConfig {
    fn default() -> Self {
        Self::arterial_blood_wall()
    }
}

impl ThinFilmConfig {
    /// Calibrated preset for arterial blood splattering and running in rivulets down a
    /// vertical glass wall at `x = 0.55` (matching `blood_wall_splat_and_crown_splash`).
    pub fn arterial_blood_wall() -> Self {
        Self {
            resolution: [256, 256],
            origin: [0.55, 0.95, 0.0],
            tangent_u: [0.0, -1.0, 0.0],
            tangent_v: [0.0, 0.0, 1.0],
            width_m: 1.9,
            height_m: 2.0,
            density: 1060.0,
            viscosity: 0.045,
            surface_tension: 0.058,
            slip_length: 4.0e-5,
            contact_angle_deg: 28.0,
            hysteresis_pa: 2.2,
            yield_stress: 1.2,
            heterogeneity: 0.45,
            gravity: [0.0, 0.0, -9.81],
            absorption_rate: 0.0,
            capture_band_m: 0.045,
            open_bottom: false,
            substeps_per_frame: 16,
        }
    }

    /// Outward unit wall normal `normalize(tangent_u x tangent_v)`.
    #[must_use]
    pub fn normal(&self) -> [f32; 3] {
        let u = normalize3(self.tangent_u, [1.0, 0.0, 0.0]);
        let v = normalize3(self.tangent_v, [0.0, 0.0, 1.0]);
        let n = [
            u[1] * v[2] - u[2] * v[1],
            u[2] * v[0] - u[0] * v[2],
            u[0] * v[1] - u[1] * v[0],
        ];
        normalize3(n, [-1.0, 0.0, 0.0])
    }

    /// Cell pitch `(du, dv)` in meters.
    #[must_use]
    pub fn cell_size(&self) -> (f32, f32) {
        (
            self.width_m / self.resolution[0].max(1) as f32,
            self.height_m / self.resolution[1].max(1) as f32,
        )
    }

    pub fn validate(&self) -> FluidResult<()> {
        for (i, &r) in self.resolution.iter().enumerate() {
            if !(8..=4096).contains(&r) {
                return Err(FluidError::InvalidConfig(format!(
                    "thin_film.resolution[{i}]={r} must be in 8..=4096"
                )));
            }
        }
        if !self.width_m.is_finite() || self.width_m <= 1e-4 {
            return Err(FluidError::InvalidConfig(
                "thin_film.width_m must be > 1e-4".into(),
            ));
        }
        if !self.height_m.is_finite() || self.height_m <= 1e-4 {
            return Err(FluidError::InvalidConfig(
                "thin_film.height_m must be > 1e-4".into(),
            ));
        }
        if !self.density.is_finite() || self.density <= 0.0 {
            return Err(FluidError::InvalidConfig(
                "thin_film.density must be > 0".into(),
            ));
        }
        if !self.viscosity.is_finite() || self.viscosity <= 1e-6 {
            return Err(FluidError::InvalidConfig(
                "thin_film.viscosity must be > 1e-6".into(),
            ));
        }
        if !self.surface_tension.is_finite() || self.surface_tension < 0.0 {
            return Err(FluidError::InvalidConfig(
                "thin_film.surface_tension must be >= 0".into(),
            ));
        }
        if !self.heterogeneity.is_finite() || !(0.0..=0.95).contains(&self.heterogeneity) {
            return Err(FluidError::InvalidConfig(
                "thin_film.heterogeneity must be in [0, 0.95]".into(),
            ));
        }
        if self.substeps_per_frame == 0 || self.substeps_per_frame > 256 {
            return Err(FluidError::InvalidConfig(
                "thin_film.substeps_per_frame must be in 1..=256".into(),
            ));
        }
        Ok(())
    }
}

/// Summary metrics for one thin-film step or state snapshot.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct ThinFilmStats {
    pub total_volume_m3: f64,
    pub max_thickness_m: f32,
    pub wetted_area_m2: f64,
    pub center_of_mass_v: f64,
    pub transferred_particles: u32,
    pub step_ms: f64,
}

/// GPU 2D conservative thin-film lubrication & rivulet solver.
pub struct ThinFilmSolver {
    ctx: Arc<GpuContext>,
    config: ThinFilmConfig,
    nu: u32,
    nv: u32,
    total_cells: u32,
    state_a: wgpu::Buffer,
    state_b: wgpu::Buffer,
    aux: wgpu::Buffer,
    deposit_fixed: wgpu::Buffer,
    dummy_particles: wgpu::Buffer,
    counters: wgpu::Buffer,
    params_buf: wgpu::Buffer,
    layout: wgpu::BindGroupLayout,
    clear_pipe: wgpu::ComputePipeline,
    deposit_pipe: wgpu::ComputePipeline,
    pressure_pipe: wgpu::ComputePipeline,
    step_pipe: wgpu::ComputePipeline,
    front_is_a: bool,
    pin_initialized: bool,
}

impl ThinFilmSolver {
    pub fn new(ctx: Arc<GpuContext>, config: ThinFilmConfig) -> FluidResult<Self> {
        config.validate()?;
        let [nu, nv] = config.resolution;
        let total_cells = nu
            .checked_mul(nv)
            .ok_or_else(|| FluidError::InvalidConfig("thin_film cell count overflow".into()))?;
        let device = &ctx.device;
        let storage = wgpu::BufferUsages::STORAGE
            | wgpu::BufferUsages::COPY_SRC
            | wgpu::BufferUsages::COPY_DST;
        let uniform = wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST;

        let vec4_bytes = u64::from(total_cells) * 16;
        let make = |label: &str, size: u64, usage: wgpu::BufferUsages| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: size.max(16),
                usage,
                mapped_at_creation: false,
            })
        };

        let state_a = make("thin-film-state-a", vec4_bytes, storage);
        let state_b = make("thin-film-state-b", vec4_bytes, storage);
        let aux = make("thin-film-aux", vec4_bytes, storage);
        let deposit_fixed = make("thin-film-deposit", vec4_bytes, storage);
        let dummy_particles = make("thin-film-dummy-particles", 80, storage);
        let counters = make("thin-film-counters", 32, storage);
        let params_buf = make(
            "thin-film-params",
            size_of::<GpuThinFilmParams>() as u64,
            uniform,
        );

        let entry = |binding: u32, ty: wgpu::BindingType| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty,
            count: None,
        };
        let rw = wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: false },
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("thin-film-layout"),
            entries: &[
                entry(
                    0,
                    wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                ),
                entry(1, rw),
                entry(2, rw),
                entry(3, rw),
                entry(4, rw),
                entry(5, rw),
                entry(6, rw),
            ],
        });

        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let module = ctx.create_shader("thin_film", crate::shaders::THIN_FILM);
        if let Some(err) = pollster::block_on(scope.pop()) {
            return Err(FluidError::GpuExecution(format!(
                "thin_film.wgsl failed validation: {err}"
            )));
        }
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("thin-film-pl"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let make_pipe = |name: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(name),
                layout: Some(&pl),
                module: &module,
                entry_point: Some(name),
                compilation_options: Default::default(),
                cache: None,
            })
        };

        let clear_pipe = make_pipe("film_clear_deposit");
        let deposit_pipe = make_pipe("film_deposit_particles");
        let pressure_pipe = make_pipe("film_apply_deposit_and_pressure");
        let step_pipe = make_pipe("film_step_conservative");

        Ok(Self {
            ctx,
            config,
            nu,
            nv,
            total_cells,
            state_a,
            state_b,
            aux,
            deposit_fixed,
            dummy_particles,
            counters,
            params_buf,
            layout,
            clear_pipe,
            deposit_pipe,
            pressure_pipe,
            step_pipe,
            front_is_a: true,
            pin_initialized: false,
        })
    }

    #[must_use]
    pub fn config(&self) -> &ThinFilmConfig {
        &self.config
    }

    /// Seed a smooth Gaussian blood/liquid splat directly onto the 2D wall film
    /// with exact total volume `volume_m3` centered at `(u_center_m, v_center_m)`.
    pub fn deposit_splat(
        &mut self,
        u_center_m: f32,
        v_center_m: f32,
        radius_m: f32,
        volume_m3: f32,
    ) -> FluidResult<()> {
        if !(volume_m3 > 0.0 && radius_m > 1e-4) {
            return Ok(());
        }
        let (du, dv) = self.config.cell_size();
        let mut state = self.read_state()?;
        let mut weights = vec![0.0f64; state.len()];
        let mut w_sum = 0.0f64;
        let inv_r2 = 1.0 / f64::from(radius_m * radius_m);

        for v in 0..self.nv {
            let vm = (v as f64 + 0.5) * f64::from(dv);
            let dy = vm - f64::from(v_center_m);
            for u in 0..self.nu {
                let um = (u as f64 + 0.5) * f64::from(du);
                let dx = um - f64::from(u_center_m);
                let d2 = (dx * dx + dy * dy) * inv_r2;
                if d2 < 6.0 {
                    let w = (-d2).exp();
                    weights[(u + v * self.nu) as usize] = w;
                    w_sum += w;
                }
            }
        }
        if w_sum <= 1e-12 {
            return Ok(());
        }
        let area = f64::from(du) * f64::from(dv);
        for (cell, &w) in state.iter_mut().zip(&weights) {
            if w > 0.0 {
                let dh = (f64::from(volume_m3) * (w / w_sum) / area) as f32;
                cell[0] += dh;
                cell[3] = (cell[3] + (dh * 2500.0).min(1.0)).min(1.0);
            }
        }
        let front = if self.front_is_a {
            &self.state_a
        } else {
            &self.state_b
        };
        self.ctx.queue.write_buffer(front, 0, cast_slice(&state));
        Ok(())
    }

    /// Seed an explicit per-cell `[h, q_u, q_v, wet]` field (useful for analytical scaling tests).
    pub fn write_state(&mut self, state: &[[f32; 4]]) -> FluidResult<()> {
        if state.len() != self.total_cells as usize {
            return Err(FluidError::InvalidConfig(format!(
                "thin_film state len {} != expected {}",
                state.len(),
                self.total_cells
            )));
        }
        let front = if self.front_is_a {
            &self.state_a
        } else {
            &self.state_b
        };
        self.ctx.queue.write_buffer(front, 0, cast_slice(state));
        Ok(())
    }

    /// Read the active per-cell `[h, q_u, q_v, wet]` state from GPU.
    pub fn read_state(&self) -> FluidResult<Vec<[f32; 4]>> {
        let front = if self.front_is_a {
            &self.state_a
        } else {
            &self.state_b
        };
        self.ctx
            .read_buffer_typed::<[f32; 4]>(front, self.total_cells as usize)
    }

    /// Step the 2D thin film forward by `frame_dt`, optionally coupling conservatively
    /// with a 3D `GpuParticle` buffer (debiting transferred particles so mass has one owner).
    pub fn step_frame(
        &mut self,
        frame_dt: f32,
        particles: Option<(&wgpu::Buffer, u32)>,
    ) -> FluidResult<ThinFilmStats> {
        let started = Instant::now();
        let substeps = self.config.substeps_per_frame.max(1);
        let dt = frame_dt / substeps as f32;

        let (part_buf, part_count) = match particles {
            Some((buf, n)) => (buf, n),
            None => (&self.dummy_particles, 0),
        };

        let init_pin = !self.pin_initialized;
        let params = self.build_params(dt, part_count, init_pin);
        self.ctx
            .queue
            .write_buffer(&self.params_buf, 0, bytes_of(&params));

        let cell_wg = self.total_cells.div_ceil(WORKGROUP_SIZE).max(1);
        let part_wg = part_count.div_ceil(WORKGROUP_SIZE).max(1);

        let bg_ab = self.make_bind_group(&self.state_a, &self.state_b, part_buf);
        let bg_ba = self.make_bind_group(&self.state_b, &self.state_a, part_buf);

        let mut encoder = self
            .ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("thin-film-step"),
            });
        encoder.clear_buffer(&self.counters, 0, Some(32));

        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("thin-film-compute"),
                timestamp_writes: None,
            });

            // Clear deposit & initialize wall-fixed pin heterogeneity once
            let init_bg = if self.front_is_a { &bg_ab } else { &bg_ba };
            pass.set_pipeline(&self.clear_pipe);
            pass.set_bind_group(0, init_bg, &[]);
            pass.dispatch_workgroups(cell_wg, 1, 1);

            // Conservative 3D -> 2D particle capture on substep 0
            if part_count > 0 {
                pass.set_pipeline(&self.deposit_pipe);
                pass.set_bind_group(0, init_bg, &[]);
                pass.dispatch_workgroups(part_wg, 1, 1);
            }

            for s in 0..substeps {
                let bg = if self.front_is_a { &bg_ab } else { &bg_ba };
                if s > 0 {
                    // Clear deposit accumulator after substep 0 applied it
                    pass.set_pipeline(&self.clear_pipe);
                    pass.set_bind_group(0, bg, &[]);
                    pass.dispatch_workgroups(cell_wg, 1, 1);
                }
                pass.set_pipeline(&self.pressure_pipe);
                pass.set_bind_group(0, bg, &[]);
                pass.dispatch_workgroups(cell_wg, 1, 1);

                pass.set_pipeline(&self.step_pipe);
                pass.set_bind_group(0, bg, &[]);
                pass.dispatch_workgroups(cell_wg, 1, 1);

                self.front_is_a = !self.front_is_a;
            }
        }
        self.ctx.queue.submit(Some(encoder.finish()));
        self.pin_initialized = true;

        let counters = self.ctx.read_buffer_typed::<u32>(&self.counters, 8)?;
        let state = self.read_state()?;
        let (du, dv) = self.config.cell_size();
        let area = f64::from(du) * f64::from(dv);

        let mut total_vol = 0.0f64;
        let mut max_h = 0.0f32;
        let mut wetted = 0.0f64;
        let mut v_moment = 0.0f64;
        for v in 0..self.nv {
            let vm = (v as f64 + 0.5) * f64::from(dv);
            for u in 0..self.nu {
                let h = state[(u + v * self.nu) as usize][0].max(0.0);
                if h > 0.0 {
                    let vol = f64::from(h) * area;
                    total_vol += vol;
                    v_moment += vol * vm;
                    max_h = max_h.max(h);
                    if h > 2e-5 {
                        wetted += area;
                    }
                }
            }
        }

        Ok(ThinFilmStats {
            total_volume_m3: total_vol,
            max_thickness_m: max_h,
            wetted_area_m2: wetted,
            center_of_mass_v: if total_vol > 1e-12 {
                v_moment / total_vol
            } else {
                0.0
            },
            transferred_particles: counters[0],
            step_ms: started.elapsed().as_secs_f64() * 1000.0,
        })
    }

    /// Extract a clean, smooth, watertight displaced film surface mesh with
    /// analytical normals `N = normalize(n_w - dh/du * t_u - dh/dv * t_v)`.
    ///
    /// `visual_thickness_scale` multiplies film thickness along the outward normal
    /// for optical relief (use `1.0` for physical thickness or `2.0..4.0` for hero
    /// close-up refraction relief). Emits a smooth front shell + flat wall back cap
    /// with 0 open boundary edges.
    pub fn extract_mesh(
        &self,
        min_thickness_m: f32,
        visual_thickness_scale: f32,
    ) -> FluidResult<FluidMesh> {
        let state = self.read_state()?;
        Ok(self
            .config
            .surface(&state, min_thickness_m, visual_thickness_scale)
            .mesh)
    }
}

impl ThinFilmConfig {
    /// Tessellation shared by the solver and offline playback. A sample is a pair
    /// of front/back vertices. Adjacent quads share the pair; diagonal-only
    /// contact must not share a rim edge (that would make it non-manifold).
    pub(crate) fn surface(
        &self,
        state: &[[f32; 4]],
        min_thickness_m: f32,
        visual_thickness_scale: f32,
    ) -> Surface {
        let started = Instant::now();
        let [nu, nv] = self.resolution.map(|n| n as usize);
        let (du, dv) = self.cell_size();
        let tu = normalize3(self.tangent_u, [1.0, 0.0, 0.0]);
        let tv = normalize3(self.tangent_v, [0.0, 0.0, 1.0]);
        let nw = self.normal();
        let scale = visual_thickness_scale.max(0.1);
        let mut active = vec![false; nu * nv];
        let mut count = 0;
        for v in 0..nv - 1 {
            for u in 0..nu - 1 {
                let i = u + v * nu;
                if [i, i + 1, i + nu, i + nu + 1]
                    .iter()
                    .any(|&j| state[j][0] > min_thickness_m)
                {
                    active[i] = true;
                    count += 1;
                }
            }
        }
        if count == 0 {
            return Surface {
                mesh: FluidMesh::default(),
                scalars: vec![("thickness", vec![]), ("wet_mask", vec![])],
            };
        }
        // Allow for the outer row and column, so even a solid rectangle
        // needs no reallocations when its boundary is closed.
        let capacity = 2 * (count + nu + nv);
        let mut mesh = FluidMesh {
            positions: Vec::with_capacity(capacity),
            normals: Vec::with_capacity(capacity),
            velocities: Vec::with_capacity(capacity),
            indices: Vec::with_capacity(6 * capacity),
            active_cells: count as u32,
            ..FluidMesh::default()
        };
        let mut thickness = Vec::with_capacity(capacity);
        let mut wet = Vec::with_capacity(capacity);
        let mut front = vec![u32::MAX; nu * nv];
        // Keep a micron of relief even on dry rim vertices: coincident pairs
        // would produce zero-area side faces. The attribute is always physical.
        let height = |i: usize| (state[i][0] * scale).max(1e-6);
        let mut vertex = |u: usize, v: usize, isolated: bool| {
            let i = u + v * nu;
            if !isolated && front[i] != u32::MAX {
                return front[i];
            }
            let id = mesh.positions.len() as u32;
            front[i] = id;
            let um = (u as f32 + 0.5) * du;
            let vm = (v as f32 + 0.5) * dv;
            let wall: [f32; 3] = std::array::from_fn(|k| self.origin[k] + tu[k] * um + tv[k] * vm);
            let dh_du =
                (height(i + usize::from(u + 1 < nu)) - height(i - usize::from(u > 0))) / (2.0 * du);
            let dh_dv = (height(i + nu * usize::from(v + 1 < nv))
                - height(i - nu * usize::from(v > 0)))
                / (2.0 * dv);
            let normal = std::array::from_fn(|k| nw[k] - dh_du * tu[k] - dh_dv * tv[k]);
            let [h, qu, qv, mask] = state[i];
            let velocity = std::array::from_fn(|k| (tu[k] * qu + tv[k] * qv) / h.max(1e-5));
            mesh.positions
                .extend([std::array::from_fn(|k| wall[k] + nw[k] * height(i)), wall]);
            mesh.normals
                .extend([normalize3(normal, nw), nw.map(|n| -n)]);
            mesh.velocities.extend([velocity, [0.0; 3]]);
            thickness.extend([h; 2]);
            wet.extend([mask; 2]);
            id
        };
        for v in 0..nv - 1 {
            for u in 0..nu - 1 {
                let i = u + v * nu;
                if !active[i] {
                    continue;
                }
                let west = u > 0 && active[i - 1];
                let south = v > 0 && active[i - nu];
                let east = active[i + 1];
                let north = active[i + nu];
                let a = vertex(u, v, !west && !south);
                let b = vertex(u + 1, v, !south && !east);
                let c = vertex(u + 1, v + 1, !east && !north);
                let d = vertex(u, v + 1, !north && !west);
                mesh.indices
                    .extend([a, b, c, a, c, d, a + 1, c + 1, b + 1, a + 1, d + 1, c + 1]);
                for (p, q, shared) in [(a, b, south), (b, c, east), (c, d, north), (d, a, west)] {
                    if !shared {
                        mesh.indices.extend([q, p, p + 1, q, p + 1, q + 1]);
                    }
                }
            }
        }
        mesh.extract_ms = started.elapsed().as_secs_f64() * 1000.0;
        Surface {
            mesh,
            scalars: vec![("thickness", thickness), ("wet_mask", wet)],
        }
    }
}

impl ThinFilmSolver {
    fn build_params(&self, dt: f32, particle_count: u32, init_pin: bool) -> GpuThinFilmParams {
        let (du, dv) = self.config.cell_size();
        let tu = normalize3(self.config.tangent_u, [1.0, 0.0, 0.0]);
        let tv = normalize3(self.config.tangent_v, [0.0, 0.0, 1.0]);
        let nw = self.config.normal();
        let g = self.config.gravity;
        let gu = dot3(g, tu);
        let gv = dot3(g, tv);
        let gn = dot3(g, nw);
        let mut flags = 3u32; // closed u & v sides
        if self.config.open_bottom {
            flags |= 4u32;
        }
        if init_pin {
            flags |= 8u32;
        }
        GpuThinFilmParams {
            dims: [self.nu, self.nv, particle_count, flags],
            origin_du: [
                self.config.origin[0],
                self.config.origin[1],
                self.config.origin[2],
                du,
            ],
            tangent_u_dv: [tu[0], tu[1], tu[2], dv],
            tangent_v_dt: [tv[0], tv[1], tv[2], dt],
            normal_band: [nw[0], nw[1], nw[2], self.config.capture_band_m],
            phys_a: [
                self.config.density,
                self.config.viscosity,
                self.config.surface_tension,
                self.config.slip_length,
            ],
            phys_b: [gu, gv, gn, self.config.yield_stress],
            wet_cfg: [
                self.config.contact_angle_deg.to_radians().cos(),
                self.config.hysteresis_pa,
                self.config.heterogeneity,
                self.config.absorption_rate,
            ],
        }
    }

    fn make_bind_group(
        &self,
        a: &wgpu::Buffer,
        b: &wgpu::Buffer,
        particles: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        self.ctx
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("thin-film-bg"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.params_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: a.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: b.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: self.aux.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: self.deposit_fixed.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: particles.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 6,
                        resource: self.counters.as_entire_binding(),
                    },
                ],
            })
    }
}

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn normalize3(v: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    let l2 = dot3(v, v);
    if l2 > 1e-12 && l2.is_finite() {
        let inv = l2.sqrt().recip();
        [v[0] * inv, v[1] * inv, v[2] * inv]
    } else {
        fallback
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_thin_film_config_validates() {
        let cfg = ThinFilmConfig::arterial_blood_wall();
        assert!(cfg.validate().is_ok());
        let n = cfg.normal();
        assert!((n[0] - 1.0).abs() < 1e-5 || (n[0] + 1.0).abs() < 1e-5);
    }
}
