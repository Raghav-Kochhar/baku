//! GPU 2D conservative shallow-water wave & wake heightfield solver (`shaders/shallow_water.wgsl`).
//!
//! Solves conservative Saint-Venant equations with well-balanced Local Lax-Friedrichs
//! (Rusanov) fluxes for horizontal lakes, swamps, and pools so impacts and moving
//! bodies generate real traveling gravity waves (`c = sqrt(g * H)`) and wakes instead
//! of flat still planes.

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

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, Pod, Zeroable)]
struct GpuShallowWaterParams {
    dims: [u32; 4],
    origin_dx_dy: [f32; 4],
    phys: [f32; 4],
    impact_pos: [f32; 4],
    impact_mom: [f32; 4],
}

const _: () = assert!(size_of::<GpuShallowWaterParams>() == 80);

/// Configuration for a 2D GPU shallow-water wave/wake patch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ShallowWaterConfig {
    pub resolution: [u32; 2],
    pub origin_xy: [f32; 2],
    pub size_xy: [f32; 2],
    pub base_depth_m: f32,
    pub surface_z: f32,
    pub gravity: f32,
    pub drag_rate: f32,
    pub sponge_border: bool,
    pub sponge_strength: f32,
    pub substeps_per_frame: u32,
}

impl Default for ShallowWaterConfig {
    fn default() -> Self {
        Self::lake_splash()
    }
}

impl ShallowWaterConfig {
    pub fn lake_splash() -> Self {
        Self {
            resolution: [128, 128],
            origin_xy: [-4.0, -4.0],
            size_xy: [8.0, 8.0],
            base_depth_m: 0.45,
            surface_z: 0.0,
            gravity: 9.81,
            drag_rate: 0.35,
            sponge_border: true,
            sponge_strength: 6.0,
            substeps_per_frame: 8,
        }
    }

    pub fn swamp_plunge() -> Self {
        Self {
            resolution: [128, 128],
            origin_xy: [-4.0, -4.0],
            size_xy: [8.0, 8.0],
            base_depth_m: 0.35,
            surface_z: 0.0,
            gravity: 9.81,
            drag_rate: 1.4,
            sponge_border: true,
            sponge_strength: 8.0,
            substeps_per_frame: 8,
        }
    }

    #[must_use]
    pub fn cell_size(&self) -> (f32, f32) {
        (
            self.size_xy[0] / self.resolution[0].max(1) as f32,
            self.size_xy[1] / self.resolution[1].max(1) as f32,
        )
    }

    pub fn validate(&self) -> FluidResult<()> {
        for (i, &r) in self.resolution.iter().enumerate() {
            if !(8..=2048).contains(&r) {
                return Err(FluidError::InvalidConfig(format!(
                    "shallow_water.resolution[{i}]={r} must be in 8..=2048"
                )));
            }
        }
        if !self.size_xy[0].is_finite()
            || self.size_xy[0] <= 1e-3
            || !self.size_xy[1].is_finite()
            || self.size_xy[1] <= 1e-3
        {
            return Err(FluidError::InvalidConfig(
                "shallow_water.size_xy must be > 1e-3".into(),
            ));
        }
        if !self.base_depth_m.is_finite() || self.base_depth_m <= 1e-3 {
            return Err(FluidError::InvalidConfig(
                "shallow_water.base_depth_m must be > 1e-3".into(),
            ));
        }
        if !self.gravity.is_finite() || self.gravity <= 0.0 {
            return Err(FluidError::InvalidConfig(
                "shallow_water.gravity must be > 0".into(),
            ));
        }
        if self.substeps_per_frame == 0 || self.substeps_per_frame > 128 {
            return Err(FluidError::InvalidConfig(
                "shallow_water.substeps_per_frame must be in 1..=128".into(),
            ));
        }
        Ok(())
    }
}

/// Summary metrics for one shallow-water step.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct ShallowWaterStats {
    pub total_volume_m3: f64,
    pub max_wave_amplitude_m: f32,
    pub step_ms: f64,
}

/// GPU 2D shallow-water wave & wake solver.
pub struct ShallowWaterSolver {
    ctx: Arc<GpuContext>,
    config: ShallowWaterConfig,
    nx: u32,
    ny: u32,
    total_cells: u32,
    state_a: wgpu::Buffer,
    state_b: wgpu::Buffer,
    params_buf: wgpu::Buffer,
    bg_ab: wgpu::BindGroup,
    bg_ba: wgpu::BindGroup,
    step_pipe: wgpu::ComputePipeline,
    impact_pipe: wgpu::ComputePipeline,
    front_is_a: bool,
}

impl ShallowWaterSolver {
    pub fn new(ctx: Arc<GpuContext>, config: ShallowWaterConfig) -> FluidResult<Self> {
        config.validate()?;
        let [nx, ny] = config.resolution;
        let total_cells = nx
            .checked_mul(ny)
            .ok_or_else(|| FluidError::InvalidConfig("shallow_water cell count overflow".into()))?;
        let device = &ctx.device;
        let storage = wgpu::BufferUsages::STORAGE
            | wgpu::BufferUsages::COPY_SRC
            | wgpu::BufferUsages::COPY_DST;
        let uniform = wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST;

        let bytes = u64::from(total_cells) * 16;
        let make = |label: &str, size: u64, usage: wgpu::BufferUsages| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: size.max(16),
                usage,
                mapped_at_creation: false,
            })
        };
        let state_a = make("sw-state-a", bytes, storage);
        let state_b = make("sw-state-b", bytes, storage);
        let params_buf = make(
            "sw-params",
            size_of::<GpuShallowWaterParams>() as u64,
            uniform,
        );

        // Initialize flat water at H = base_depth_m, bathy = surface_z - base_depth_m
        let bathy = config.surface_z - config.base_depth_m;
        let init_state = vec![[config.base_depth_m, 0.0, 0.0, bathy]; total_cells as usize];
        ctx.queue.write_buffer(&state_a, 0, cast_slice(&init_state));
        ctx.queue.write_buffer(&state_b, 0, cast_slice(&init_state));

        let rw = wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: false },
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sw-layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: rw,
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: rw,
                    count: None,
                },
            ],
        });

        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let module = ctx.create_shader("shallow_water", crate::shaders::SHALLOW_WATER);
        if let Some(err) = pollster::block_on(scope.pop()) {
            return Err(FluidError::GpuExecution(format!(
                "shallow_water.wgsl failed validation: {err}"
            )));
        }
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("sw-pl"),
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
        let step_pipe = make_pipe("sw_step_flux");
        let impact_pipe = make_pipe("sw_apply_impact");

        let make_bg = |a: &wgpu::Buffer, b: &wgpu::Buffer| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("sw-bg"),
                layout: &layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: params_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: a.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: b.as_entire_binding(),
                    },
                ],
            })
        };
        let bg_ab = make_bg(&state_a, &state_b);
        let bg_ba = make_bg(&state_b, &state_a);

        Ok(Self {
            ctx,
            config,
            nx,
            ny,
            total_cells,
            state_a,
            state_b,
            params_buf,
            bg_ab,
            bg_ba,
            step_pipe,
            impact_pipe,
            front_is_a: true,
        })
    }

    /// Inject a zero-net-volume cavity+rim splash or moving-body wake impulse.
    pub fn apply_impact(
        &mut self,
        world_x: f32,
        world_y: f32,
        radius_m: f32,
        depth_delta_m: f32,
        wake_vel_xy: [f32; 2],
        radial_speed: f32,
    ) {
        let (dx, dy) = self.config.cell_size();
        let params = GpuShallowWaterParams {
            dims: [self.nx, self.ny, u32::from(self.config.sponge_border), 0],
            origin_dx_dy: [self.config.origin_xy[0], self.config.origin_xy[1], dx, dy],
            phys: [
                self.config.gravity,
                0.0,
                self.config.drag_rate,
                self.config.sponge_strength,
            ],
            impact_pos: [world_x, world_y, radius_m.max(dx), depth_delta_m],
            impact_mom: [wake_vel_xy[0], wake_vel_xy[1], radial_speed, 1.0],
        };
        self.ctx
            .queue
            .write_buffer(&self.params_buf, 0, bytes_of(&params));

        let wg = self.total_cells.div_ceil(WORKGROUP_SIZE).max(1);
        let bg = if self.front_is_a {
            &self.bg_ab
        } else {
            &self.bg_ba
        };
        let mut enc = self.ctx.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.impact_pipe);
            pass.set_bind_group(0, bg, &[]);
            pass.dispatch_workgroups(wg, 1, 1);
        }
        self.ctx.queue.submit(Some(enc.finish()));
    }

    /// Advance the shallow-water surface by `frame_dt`.
    pub fn step_frame(&mut self, frame_dt: f32) -> FluidResult<ShallowWaterStats> {
        let started = Instant::now();
        let substeps = self.config.substeps_per_frame.max(1);
        let dt = frame_dt / substeps as f32;
        let (dx, dy) = self.config.cell_size();

        let params = GpuShallowWaterParams {
            dims: [self.nx, self.ny, u32::from(self.config.sponge_border), 0],
            origin_dx_dy: [self.config.origin_xy[0], self.config.origin_xy[1], dx, dy],
            phys: [
                self.config.gravity,
                dt,
                self.config.drag_rate,
                self.config.sponge_strength,
            ],
            impact_pos: [0.0; 4],
            impact_mom: [0.0; 4],
        };
        self.ctx
            .queue
            .write_buffer(&self.params_buf, 0, bytes_of(&params));

        let wg = self.total_cells.div_ceil(WORKGROUP_SIZE).max(1);
        let mut enc = self.ctx.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.step_pipe);
            for _ in 0..substeps {
                let bg = if self.front_is_a {
                    &self.bg_ab
                } else {
                    &self.bg_ba
                };
                pass.set_bind_group(0, bg, &[]);
                pass.dispatch_workgroups(wg, 1, 1);
                self.front_is_a = !self.front_is_a;
            }
        }
        self.ctx.queue.submit(Some(enc.finish()));

        let state = self.read_state()?;
        let area = f64::from(dx) * f64::from(dy);
        let mut total_vol = 0.0f64;
        let mut max_amp = 0.0f32;
        for s in &state {
            total_vol += f64::from(s[0].max(0.0)) * area;
            max_amp = max_amp.max((s[0] - self.config.base_depth_m).abs());
        }

        Ok(ShallowWaterStats {
            total_volume_m3: total_vol,
            max_wave_amplitude_m: max_amp,
            step_ms: started.elapsed().as_secs_f64() * 1000.0,
        })
    }

    pub fn read_state(&self) -> FluidResult<Vec<[f32; 4]>> {
        let front = if self.front_is_a {
            &self.state_a
        } else {
            &self.state_b
        };
        self.ctx
            .read_buffer_typed::<[f32; 4]>(front, self.total_cells as usize)
    }

    /// Extract a smooth displaced wave surface mesh with analytical normals and velocities.
    pub fn extract_mesh(&self) -> FluidResult<FluidMesh> {
        let state = self.read_state()?;
        Ok(self.config.surface(&state).mesh)
    }
}

impl ShallowWaterConfig {
    /// Keep the exact same displacement, normals and point attributes when
    /// loading the regular grid on a machine without a GPU.
    pub(crate) fn surface(&self, state: &[[f32; 4]]) -> Surface {
        let started = Instant::now();
        let (dx, dy) = self.cell_size();
        let [nx, ny] = self.resolution.map(|n| n as usize);
        let mut heights = Vec::with_capacity(nx * ny);
        let mut foam = Vec::with_capacity(nx * ny);

        let eta = |x: isize, y: isize| -> f32 {
            let cx = x.clamp(0, nx as isize - 1) as usize;
            let cy = y.clamp(0, ny as isize - 1) as usize;
            let s = state[cx + cy * nx];
            s[0] + s[3]
        };

        let mut positions = Vec::with_capacity(nx * ny);
        let mut normals = Vec::with_capacity(nx * ny);
        let mut velocities = Vec::with_capacity(nx * ny);
        for y in 0..ny {
            let wy = self.origin_xy[1] + (y as f32 + 0.5) * dy;
            for x in 0..nx {
                let wx = self.origin_xy[0] + (x as f32 + 0.5) * dx;
                let s = state[x + y * nx];
                let z = s[0] + s[3];
                positions.push([wx, wy, z]);
                // Positive free-surface elevation relative to undisturbed
                // water. A crest 10% of the local rest depth is full white.
                let height = z - self.surface_z;
                heights.push(height);
                foam.push((height / (0.1 * self.base_depth_m)).clamp(0.0, 1.0));

                let dz_dx = (eta(x as isize + 1, y as isize) - eta(x as isize - 1, y as isize))
                    / (2.0 * dx);
                let dz_dy = (eta(x as isize, y as isize + 1) - eta(x as isize, y as isize - 1))
                    / (2.0 * dy);
                let inv = (dz_dx * dz_dx + dz_dy * dz_dy + 1.0).sqrt().recip();
                normals.push([-dz_dx * inv, -dz_dy * inv, inv]);

                let inv_h = if s[0] > 1e-4 { 1.0 / s[0] } else { 0.0 };
                velocities.push([s[1] * inv_h, s[2] * inv_h, 0.0]);
            }
        }

        let mut indices = Vec::with_capacity((nx - 1) * (ny - 1) * 6);
        for y in 0..ny - 1 {
            for x in 0..nx - 1 {
                let v00 = (x + y * nx) as u32;
                let v10 = (x + 1 + y * nx) as u32;
                let v11 = (x + 1 + (y + 1) * nx) as u32;
                let v01 = (x + (y + 1) * nx) as u32;
                indices.extend_from_slice(&[v00, v10, v11, v00, v11, v01]);
            }
        }

        let mesh = FluidMesh {
            positions,
            normals,
            velocities,
            indices,
            active_cells: ((nx - 1) * (ny - 1)) as u32,
            vertex_overflow: false,
            triangle_overflow: false,
            extract_ms: started.elapsed().as_secs_f64() * 1000.0,
        };
        Surface {
            mesh,
            scalars: vec![("height", heights), ("foam", foam)],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_shallow_water_presets_validate() {
        assert!(ShallowWaterConfig::lake_splash().validate().is_ok());
        assert!(ShallowWaterConfig::swamp_plunge().validate().is_ok());
    }
}
