//! Production farm integration of render.sequence and render.contact_sheet (PLAN §§6–8).
//!
//! The handlers keep planning, frame order, output names, statistics, MP4 encoding and sheet
//! composition. Only the pixels of individually renderable Cycles frames are distributed, and
//! every lane renders one *indivisible* unit through [`render_farm_unit`] — the same primitive
//! the sandboxed child calls — so the home lane and a worker produce the same bytes for one unit.
//!
//! Nothing here runs unless `config.farm` is on *and* a client is installed on this thread; the
//! feature being compiled in costs nothing else. A run that the farm declines, or a scene that
//! cannot be sealed exactly, stays on the ordinary local path with an actionable warning.

use super::super::{gpu, jobs};
use super::{
    RgbaImage, TempDir, cancelled_render, find_anim_file, frame_png_path, invalid, io_err,
    render_sequence_run, render_tiles_cb, rna_bool, rna_i32, rna_str, unique_path, write_bytes,
};
use crate::CommandContext;
use crate::render_plan;
use ba_protocol::farm::{Device, Outcome, Product, Recipe, RenderLane, RunSpec, Unit};
use ba_protocol::{CommandError, ErrorCode};
use blender_sys::BlenderEngine;
use serde_json::json;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Smallest unit (in pixels) worth distributing: below it, staging and transfer cost more than
/// the render.
const MIN_FARM_UNIT_PIXELS: u64 = 16_384;
/// Upper bound on one returned image, as the worker side allows.
const MAX_RETURNED_BYTES: usize = 256 * 1024 * 1024;
/// Native name of a sequence frame: render.sequence's `frame_####`.
const FRAME_STEM: &str = "frame_";
/// Upper bound on the units one sheet lease asks for (the scheduler caps leases too).
const TILE_CHUNK: u32 = 10;

// --------------------------------------------------------------------------- //
// The unit primitive (shared by the home lane and the child)
// --------------------------------------------------------------------------- //

/// The Cycles backend the next render runs on, as the result reports it: the compute device the
/// session resolved when the scene asks for the GPU and a device is switched on, else the CPU.
fn effective_device(eng: &BlenderEngine) -> Option<Device> {
    if !super::cycles_uses_gpu(eng) {
        return Some(Device::Cpu);
    }
    Device::from_backend(&super::cycles_device_state(eng).compute_type)
}

/// Frame callback of a farm unit: keeps the native frame timing and Blender's break check wired
/// to cancellation, and publishes no progress. Aggregate progress comes from verified commits.
///
/// SAFETY: installed by `ba_render_anim`/`ba_render_frames` on the render thread; `user_data`
/// is null. It calls only thread-local state and the job scope.
unsafe extern "C" fn on_farm_frame(
    _frame: i32,
    _frames_done: i32,
    _total_frames: i32,
    _progress: f32,
    _user_data: *mut c_void,
) {
    super::FRAME_MARKS.with(|marks| marks.borrow_mut().push(Instant::now()));
    if jobs::is_cancelled() {
        jobs::render_cancel_if_ready();
        jobs::stage("cancelling");
    }
}

/// Render settings whose output is not one plain image at the recipe's size, or more than one
/// file per frame: they stay on the ordinary local path, where Blender writes them as it does.
fn unsupported_scene(eng: &BlenderEngine) -> Option<&'static str> {
    if rna_bool(eng, "scene.render.use_multiview") == Some(true) {
        return Some("multiview");
    }
    if rna_bool(eng, "scene.render.use_border") == Some(true) {
        return Some("border");
    }
    None
}

/// Render one indivisible farm unit and return its PNG bytes.
///
/// A [`Product::Sequence`] frame is written by Blender's own native writer through
/// `ba_render_frames` into the fresh, private `dir` (never a user path) and read back as the exact
/// PNG the local sequence path would write, so `frame_####` names, colour modes, frame-dependent
/// settings and negative frames need no re-encoding. A [`Product::Tile`] renders through the
/// pixel path and is encoded as a lossless RGBA PNG.
///
/// This is the primitive the daemon's render child calls: no session state, no user output path,
/// no camera override and no format written to the scene beyond the shim's own guard.
pub fn render_farm_unit(
    eng: &BlenderEngine,
    recipe: Recipe,
    unit: Unit,
    dir: &Path,
) -> Result<Vec<u8>, CommandError> {
    let Some(dims) = recipe.dimensions() else {
        return Err(invalid(
            "The farm recipe is not renderable",
            "Width, height, percentage and samples must all be inside Blender's range.",
        ));
    };
    let engine = rna_str(eng, "scene.render.engine").unwrap_or_default();
    if engine != "CYCLES" {
        return Err(CommandError::new(
            ErrorCode::InvalidState,
            format!(
                "A farm unit renders Cycles frames, but this scene's engine is {}",
                if engine.is_empty() {
                    "unknown"
                } else {
                    engine.as_str()
                }
            ),
        )
        .with_hint("Farm rendering handles Cycles only; render other engines locally."));
    }
    if jobs::is_cancelled() {
        return Err(cancelled_render());
    }
    std::fs::create_dir_all(dir).map_err(|e| {
        io_err(
            format!(
                "Could not create the farm scratch directory {}: {}",
                dir.display(),
                e
            ),
            "Check free space and permissions in the session scratch directory.",
        )
    })?;
    let rendered = match recipe.product {
        Product::Sequence => render_sequence_unit(eng, recipe, unit.frame, dir),
        Product::Tile => render_tile_unit(eng, recipe, dims, unit.frame),
    };
    // One slot per unit: give it back before the next unit queues, never across transfer.
    gpu::release_slot();
    let png = rendered?;
    let Some(used) = effective_device(eng) else {
        return Err(CommandError::new(
            ErrorCode::InvalidState,
            "The farm rendered on a Cycles backend ba does not recognise",
        )
        .with_hint("Render with device CPU or a supported Cycles GPU backend."));
    };
    if recipe.device == Device::Cpu {
        // A CPU recipe may run in a session that has a GPU resolved; it must not have opened it.
        if super::cycles_uses_gpu(eng) {
            return Err(CommandError::new(
                ErrorCode::InvalidState,
                "The farm unit's recipe is CPU, but this render used the GPU: one job never \
                 mixes Cycles backends",
            )
            .with_hint(
                "Render with device CPU, or with the device the farm matched the scene to.",
            ));
        }
    } else if used != recipe.device {
        return Err(CommandError::new(
            ErrorCode::InvalidState,
            format!(
                "The farm unit rendered on {}, but its recipe is {}: one job never mixes Cycles \
                 backends",
                used.backend(),
                recipe.device.backend()
            ),
        )
        .with_hint("Render with device CPU, or with the device the farm matched the scene to."));
    }
    Ok(png)
}

/// One sequence frame through Blender's native writer into `dir`.
///
/// The recipe's width and height are pre-scale and go with its percentage, exactly as the local
/// chunked path passes them; [`Recipe::dimensions`] is only the resulting pixel size.
fn render_sequence_unit(
    eng: &BlenderEngine,
    recipe: Recipe,
    frame: i32,
    dir: &Path,
) -> Result<Vec<u8>, CommandError> {
    render_sequence_run(
        eng,
        &[frame],
        1,
        [
            recipe.width as i32,
            recipe.height as i32,
            recipe.percentage as i32,
            recipe.samples as i32,
        ],
        dir,
        on_farm_frame,
    )?;
    let path = frame_png_path(dir, frame);
    let path = if path.is_file() {
        path
    } else {
        find_anim_file(dir, FRAME_STEM, frame).ok_or_else(|| {
            CommandError::new(
                ErrorCode::BlenderError,
                format!("The farm render wrote no frame file for frame {frame}"),
            )
        })?
    };
    std::fs::read(&path).map_err(|e| {
        io_err(
            format!(
                "Could not read the rendered frame {}: {}",
                path.display(),
                e
            ),
            "Check free space in the session scratch directory.",
        )
    })
}

/// One contact-sheet tile through the pixel path, encoded as a lossless RGBA PNG.
fn render_tile_unit(
    eng: &BlenderEngine,
    recipe: Recipe,
    [width, height]: [u32; 2],
    frame: i32,
) -> Result<Vec<u8>, CommandError> {
    if recipe.percentage != 100 || [recipe.width, recipe.height] != [width, height] {
        return Err(CommandError::new(
            ErrorCode::InvalidState,
            "A farm tile recipe must render at 100% of its pixel size",
        )
        .with_hint("This is a farm protocol mismatch; the unit stayed uncommitted."));
    }
    let (mut images, _) = render_tiles_cb(
        eng,
        None,
        std::slice::from_ref(&frame),
        recipe.width as i32,
        recipe.height as i32,
        recipe.samples as i32,
        -1,
        on_farm_frame,
    )?;
    let Some(image) = images.pop() else {
        return Err(CommandError::new(
            ErrorCode::BlenderError,
            format!("The farm render returned no tile for frame {frame}"),
        )
        .with_hint("Check the Blender console for render errors and retry the unit."));
    };
    if (image.width, image.height) != (width, height) {
        return Err(CommandError::new(
            ErrorCode::BlenderError,
            format!(
                "The rendered tile is {}x{}, expected {}x{}",
                image.width, image.height, width, height
            ),
        )
        .with_hint("Keep the tile size fixed for every unit of one sheet."));
    }
    ba_imaging::encode_png_rgba8(
        image.width,
        image.height,
        &image.data,
        ba_imaging::PngChannels::Rgba,
    )
    .map_err(|e| {
        CommandError::new(
            ErrorCode::InternalError,
            format!("Could not encode the farm tile PNG: {e}"),
        )
    })
}

// --------------------------------------------------------------------------- //
// The home lane: this actor renders local slices of the same run
// --------------------------------------------------------------------------- //

/// This thread as a render lane. `render` produces one indivisible unit through
/// [`render_farm_unit`]; `verified` accepts a unit's checked PNG (local or remote). A unit is
/// staged by ordinal in a fresh private directory, so no pre-existing file can satisfy it.
pub(crate) struct FarmLane<'a> {
    eng: &'a BlenderEngine,
    recipe: Recipe,
    dims: [u32; 2],
    frames: Vec<i32>,
    dir: PathBuf,
    elapsed_ms: Vec<u64>,
    staged: Vec<bool>,
    committed: i32,
    /// Whether this actor's lane rendered at least one unit here (the home GPU is only "warm"
    /// if it did).
    rendered_here: bool,
}

impl<'a> FarmLane<'a> {
    fn new(
        eng: &'a BlenderEngine,
        recipe: Recipe,
        frames: Vec<i32>,
        dir: PathBuf,
    ) -> Result<Self, CommandError> {
        let Some(dims) = recipe.dimensions() else {
            return Err(invalid(
                "The farm recipe is not renderable",
                "Width, height, percentage and samples must all be inside Blender's range.",
            ));
        };
        std::fs::create_dir_all(&dir).map_err(|e| {
            io_err(
                format!(
                    "Could not create the farm staging directory {}: {}",
                    dir.display(),
                    e
                ),
                "Check free space in the session scratch directory.",
            )
        })?;
        let count = frames.len();
        Ok(Self {
            eng,
            recipe,
            dims,
            frames,
            dir,
            elapsed_ms: vec![0; count],
            staged: vec![false; count],
            committed: 0,
            rendered_here: false,
        })
    }

    /// The ordinal this run holds for `unit`, refusing anything it does not expect.
    fn index(&self, unit: &Unit) -> Result<usize, CommandError> {
        let ordinal = unit.ordinal as usize;
        if unit.recipe_index != 0
            || ordinal >= self.frames.len()
            || self.frames[ordinal] != unit.frame
        {
            return Err(CommandError::new(
                ErrorCode::InternalError,
                format!(
                    "The farm asked for unit {} (frame {}, recipe {}), which this run does not \
                     hold",
                    unit.ordinal, unit.frame, unit.recipe_index
                ),
            )
            .with_hint("This is a farm protocol mismatch; the unit stayed uncommitted."));
        }
        Ok(ordinal)
    }

    /// Check `png` and stage it as the unit's image. Only checked bytes are staged.
    fn stage(&mut self, ordinal: usize, png: &[u8]) -> Result<(), CommandError> {
        if png.len() > MAX_RETURNED_BYTES {
            return Err(CommandError::new(
                ErrorCode::ValidationError,
                format!(
                    "A farm result is {} bytes, above the {} byte cap",
                    png.len(),
                    MAX_RETURNED_BYTES
                ),
            )
            .with_hint("Lower the resolution or render the frames locally."));
        }
        render_plan::checked_png(png, self.dims).map_err(|e| {
            CommandError::new(
                ErrorCode::ValidationError,
                format!(
                    "A farm result for frame {} is not a valid image: {e}",
                    self.frames[ordinal]
                ),
            )
            .with_hint("The unit was not committed; the farm retries it or fails the run.")
        })?;
        write_bytes(&self.dir.join(format!("{ordinal:010}.png")), png)?;
        self.staged[ordinal] = true;
        Ok(())
    }

    fn read(&self, ordinal: usize) -> Result<Vec<u8>, CommandError> {
        let path = self.dir.join(format!("{ordinal:010}.png"));
        std::fs::read(&path).map_err(|e| {
            io_err(
                format!(
                    "Could not read the staged farm frame {}: {}",
                    path.display(),
                    e
                ),
                "Check free space in the session scratch directory.",
            )
        })
    }

    fn elapsed(&self) -> &[u64] {
        &self.elapsed_ms
    }

    /// Every unit of the run was staged and checked; nothing else may be published.
    fn verify_all(&self) -> Result<(), CommandError> {
        let missing: Vec<i32> = self
            .frames
            .iter()
            .enumerate()
            .filter(|(ordinal, _)| !self.staged[*ordinal])
            .map(|(_, frame)| *frame)
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        Err(CommandError::new(
            ErrorCode::BlenderError,
            format!(
                "The farm run finished with {} uncommitted frame(s)",
                missing.len()
            ),
        )
        .with_hint("Only verified frames are published; retry the render.")
        .with_details(json!({"missing": missing})))
    }
}

impl RenderLane for FarmLane<'_> {
    /// Render one unit here. The unit's scratch directory is freshly created under the run's
    /// private staging directory, so a stale file can never count as this unit's output.
    fn render(&mut self, unit: Unit) -> Result<Vec<u8>, CommandError> {
        let ordinal = self.index(&unit)?;
        if jobs::is_cancelled() {
            return Err(cancelled_render());
        }
        let dir = unique_path(&self.dir, &format!("unit-{ordinal:010}"));
        std::fs::create_dir(&dir).map_err(|e| {
            io_err(
                format!(
                    "Could not create the farm unit directory {}: {}",
                    dir.display(),
                    e
                ),
                "Check free space in the session scratch directory.",
            )
        })?;
        let started = Instant::now();
        let rendered = render_farm_unit(self.eng, self.recipe, unit, &dir);
        let _ = std::fs::remove_dir_all(&dir);
        let png = rendered?;
        self.rendered_here = true;
        self.elapsed_ms[ordinal] = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        Ok(png)
    }

    /// A committed unit's checked PNG: stage exactly the bytes that were verified.
    fn verified(&mut self, unit: Unit, png: &[u8], elapsed_ms: u64) -> Result<(), CommandError> {
        let ordinal = self.index(&unit)?;
        if self.staged[ordinal] {
            return Err(CommandError::new(
                ErrorCode::InvalidState,
                "Duplicate farm receipt",
            ));
        }
        self.stage(ordinal, png)?;
        self.committed += 1;
        if let Some(scope) = jobs::current_scope() {
            // The span includes verified cache hits and earlier repair passes.
            let (base, total) = super::PROGRESS_SPAN.get();
            if self.recipe.product == Product::Sequence && total > 0 {
                let done = (base + self.committed).min(total);
                scope.record_frame(unit.frame, done, total, done as f32 / total as f32);
            } else {
                let total = self.frames.len() as i32;
                scope.record_frame(
                    unit.frame,
                    self.committed,
                    total,
                    0.95 * self.committed as f32 / total as f32,
                );
            }
        }
        if elapsed_ms > 0 {
            self.elapsed_ms[ordinal] = elapsed_ms;
        }
        Ok(())
    }
}

/// Per-invocation receipt: never infer a job's reason from a shared broker snapshot.
#[derive(Default)]
pub(super) struct Report {
    pub warnings: Vec<String>,
    pub ineligibility: Option<serde_json::Value>,
}

impl Report {
    fn local(&mut self, reason: &'static str, warning: String) {
        self.ineligibility
            .get_or_insert_with(|| json!({"reason":reason}));
        self.warnings.push(warning);
    }

    fn home_only(&mut self, detail: serde_json::Value) {
        let reason = detail["reason"].as_str().unwrap_or("worker_unavailable");
        if let (Some(required), Some(available)) = (
            detail["required_bytes"].as_u64(),
            detail["available_bytes"].as_u64(),
        ) {
            self.warnings.push(format!("Rendered locally ({reason}): worker requires {required} bytes, {available} available."));
        } else {
            self.warnings.push(render_plan::local_warning(reason));
        }
        self.ineligibility.get_or_insert(detail);
    }

    fn ready(&mut self, session: &str) -> bool {
        if let Some(reason) = render_plan::with_client(|c| c.ineligible(session))
            .unwrap_or(Some("broker_unavailable"))
        {
            self.local(reason, render_plan::local_warning(reason));
            false
        } else {
            true
        }
    }
}

/// A render class the farm leaves on the ordinary local path, reported to the client and to
/// the caller with an actionable warning.
fn stay_local(session: &str, reason: &'static str, report: &mut Report) {
    render_plan::local_only(session, reason);
    report.local(reason, render_plan::skip_warning(reason));
}

// --------------------------------------------------------------------------- //
// render.sequence
// --------------------------------------------------------------------------- //

/// A single checked export for a take. ba_frames still owns cache lookup,
/// run splitting, repair and verification. The broker sees the entire pending
/// list once per attempt, even if the public chunk cap is one.
pub(super) struct SequenceFarm {
    pub scene: memmap2::Mmap,
    recipe: Recipe,
    session: String,
    stage: TempDir,
    pub audio: Option<PathBuf>,
    batch: Option<Batch>,
    pub mixed: bool,
    pub rendered_here: bool,
}

struct Batch {
    stage: TempDir,
    frames: Vec<i32>,
    elapsed_ms: Vec<u64>,
}

impl SequenceFarm {
    pub fn directory(&self) -> &Path {
        self.stage.path()
    }

    pub fn publish(
        &self,
        frames: &[i32],
        dir: &Path,
        video: Option<&str>,
    ) -> Result<(), CommandError> {
        let mut files: Vec<_> = frames
            .iter()
            .map(|&frame| {
                (
                    frame_png_path(self.directory(), frame),
                    frame_png_path(dir, frame),
                )
            })
            .collect();
        let cached = self.directory().join("frames.json").is_file();
        if cached {
            for name in ["frame-report.json", "frames.json"] {
                files.push((self.directory().join(name), dir.join(name)));
            }
        }
        if let Some(video) = video {
            files.push((self.directory().join("video.mp4"), PathBuf::from(video)));
        }
        ba_supervisor::farm::publication::publish(
            &ba_protocol::platform::runtime_dir(),
            &files,
            jobs::is_cancelled,
        )
        .map_err(|e| {
            if jobs::is_cancelled() {
                cancelled_render()
            } else {
                io_err(
                    format!("Could not publish the farm render: {e}"),
                    "Check output permissions and free space, then retry.",
                )
            }
        })?;
        if !cached {
            ba_frames::retire_delivery(dir).map_err(super::sequence_error)?;
        }
        Ok(())
    }

    pub fn dispatch(
        &mut self,
        eng: &BlenderEngine,
        missing: Vec<i32>,
        chunk_size: usize,
        report: &mut Report,
    ) -> Result<(), CommandError> {
        self.batch = None;
        if missing.len() < 2 {
            stay_local(&self.session, "single_frame", report);
            self.rendered_here = true;
            return Ok(());
        }
        let stage = TempDir(unique_path(self.directory(), "pending"));
        let mut lane = FarmLane::new(eng, self.recipe, missing, stage.path().to_owned())?;
        let spec = RunSpec {
            session: self.session.clone(),
            job: jobs::current_job_id(),
            recipe: self.recipe,
            frames: lane.frames.clone(),
            chunk_size: chunk_size as u32,
        };
        match render_plan::run(&spec, &self.scene, &mut lane)? {
            Outcome::Local(reason) => {
                render_plan::local_only(&self.session, reason);
                report.local(reason, render_plan::local_warning(reason));
                self.rendered_here = true;
                return Ok(());
            }
            Outcome::Complete => {}
            Outcome::HomeOnly(detail) => report.home_only(detail),
            Outcome::Mixed(other) if self.recipe.device == other => {
                report.warnings.push(format!(
                    "Mixed Cycles preview: different {} profiles passed a common frame comparison. Pixels can vary across machines.",
                    other.backend()
                ));
            }
            Outcome::Mixed(other) => {
                report.warnings.push(format!(
                    "Mixed Cycles preview: {} and {} passed a common frame comparison. Pixels can vary across devices.",
                    self.recipe.device.backend(),other.backend()));
                self.mixed = true;
            }
        }
        lane.verify_all()?;
        if jobs::is_cancelled() {
            return Err(cancelled_render());
        }
        self.rendered_here |= lane.rendered_here;
        self.batch = Some(Batch {
            stage,
            frames: lane.frames,
            elapsed_ms: lane.elapsed_ms,
        });
        Ok(())
    }

    /// Transfer only the requested run into ba_frames' fresh stage. It
    /// can be on a different filesystem from the actor's scratch.
    pub fn supply(&self, run: &[i32], stage: &Path) -> anyhow::Result<Option<Vec<f64>>> {
        let Some(batch) = &self.batch else {
            return Ok(None);
        };
        let mut times = Vec::with_capacity(run.len());
        for &frame in run {
            let index = batch
                .frames
                .binary_search(&frame)
                .map_err(|_| anyhow::anyhow!("frame {frame} outside the pending farm plan"))?;
            std::fs::copy(
                batch.stage.path().join(format!("{index:010}.png")),
                frame_png_path(stage, frame),
            )?;
            times.push(batch.elapsed_ms[index] as f64);
        }
        Ok(Some(times))
    }
}

pub(super) fn prepare_sequence(
    ctx: &CommandContext<'_>,
    count: usize,
    [width, height, percentage]: [i32; 3],
    samples: Option<i32>,
    audio: Option<&Path>,
    report: &mut Report,
) -> Result<Option<SequenceFarm>, CommandError> {
    let session = &ctx.state.session_id;
    if !ctx.config.farm || !report.ready(session) {
        return Ok(None);
    }
    let eng = ctx.engine;
    let recipe = (|| {
        if count < 2 {
            return Err("single_frame");
        }
        if rna_str(eng, "scene.render.engine").as_deref() != Some("CYCLES") {
            return Err("not_cycles");
        }
        if let Some(reason) = unsupported_scene(eng) {
            return Err(reason);
        }
        let device = effective_device(eng).ok_or("unknown_device")?;
        let recipe = render_plan::recipe(
            Product::Sequence,
            device,
            width,
            height,
            percentage,
            samples.unwrap_or(0),
        )
        .ok_or("settings")?;
        let [w, h] = recipe.dimensions().ok_or("settings")?;
        if u64::from(w) * u64::from(h) < MIN_FARM_UNIT_PIXELS {
            return Err("small");
        }
        Ok(recipe)
    })();
    let recipe = match recipe {
        Ok(recipe) => recipe,
        Err(reason) => {
            stay_local(session, reason, report);
            return Ok(None);
        }
    };
    crate::render_flush::prepare(eng)?;
    let scene = match seal(eng, &ctx.state.scratch_dir) {
        Ok(bytes) => bytes,
        Err(reason) => {
            render_plan::local_only(session, reason);
            report.local(reason, render_plan::export_warning(reason));
            return Ok(None);
        }
    };
    let stage = TempDir(unique_path(&ctx.state.scratch_dir, "ba-farm-seq"));
    std::fs::create_dir_all(stage.path()).map_err(|e| {
        io_err(
            format!("Cannot stage farm sequence: {e}"),
            "Check the session scratch directory.",
        )
    })?;
    // Mux audio stays at home; freeze it before dispatch.
    let audio = audio
        .map(|source| {
            let file = stage.path().join("soundtrack");
            std::fs::copy(source, &file).map_err(|e| {
                io_err(
                    format!("Cannot freeze the soundtrack: {e}"),
                    "Check the audio file and scratch space.",
                )
            })?;
            Ok::<_, CommandError>(file)
        })
        .transpose()?;
    Ok(Some(SequenceFarm {
        scene,
        recipe,
        session: session.clone(),
        stage,
        audio,
        batch: None,
        mixed: false,
        rendered_here: false,
    }))
}

// --------------------------------------------------------------------------- //
// render.contact_sheet
// --------------------------------------------------------------------------- //

/// A completed sheet farm run: one decoded tile per entry of the requested missing frames.
pub(crate) struct SheetFarm {
    images: Vec<RgbaImage>,
    elapsed_ms: Vec<f64>,
    rendered_here: bool,
}

impl SheetFarm {
    /// The tiles in requested order, their elapsed ms, and whether this actor rendered any.
    pub(crate) fn into_parts(self) -> (Vec<RgbaImage>, Vec<f64>, bool) {
        (self.images, self.elapsed_ms, self.rendered_here)
    }
}

/// Try the farm for a sheet's missing tiles, in grid order. `None` means the ordinary local
/// path renders them; `Some` holds one decoded tile per entry of `frames` plus its elapsed ms.
///
/// Only a full-quality (`preset scene`) Cycles sheet with no per-cell camera override is
/// distributed: preview presets and per-camera cells stay local, and so does a warm-up render.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_sheet(
    ctx: &mut CommandContext<'_>,
    mode: &str,
    engine: Option<&str>,
    cameras: &[String],
    warmup: bool,
    frames: &[i32],
    (tile_width, tile_height): (u32, u32),
    samples: i32,
    report: &mut Report,
) -> Result<Option<SheetFarm>, CommandError> {
    // A sheet with only cache hits never probes the broker.
    if frames.is_empty() || !report.ready(&ctx.state.session_id) {
        return Ok(None);
    }
    let eng = ctx.engine;
    let session = ctx.state.session_id.clone();
    let unsupported = if mode != "scene" {
        Some("preview")
    } else if warmup {
        Some("warmup")
    } else if !cameras.is_empty() {
        Some("cameras")
    } else {
        None
    };
    if let Some(reason) = unsupported {
        stay_local(&session, reason, report);
        return Ok(None);
    }
    let effective = engine
        .map(str::to_string)
        .or_else(|| rna_str(eng, "scene.render.engine"))
        .unwrap_or_default();
    if effective != "CYCLES" {
        stay_local(&session, "not_cycles", report);
        return Ok(None);
    }
    if let Some(reason) = unsupported_scene(eng) {
        stay_local(&session, reason, report);
        return Ok(None);
    }
    let samples = if samples != 0 {
        samples
    } else {
        rna_i32(eng, "scene.cycles.samples").unwrap_or(0)
    };
    let Some(device) = effective_device(eng) else {
        stay_local(&session, "unknown_device", report);
        return Ok(None);
    };
    let Some(recipe) = render_plan::recipe(
        Product::Tile,
        device,
        tile_width as i32,
        tile_height as i32,
        100,
        samples,
    ) else {
        stay_local(&session, "settings", report);
        return Ok(None);
    };
    let Some([w, h]) = recipe.dimensions() else {
        return Ok(None);
    };
    if u64::from(w) * u64::from(h) < MIN_FARM_UNIT_PIXELS {
        stay_local(&session, "small", report);
        return Ok(None);
    }
    let scene = match seal(eng, &ctx.state.scratch_dir) {
        Ok(bytes) => bytes,
        Err(reason) => {
            render_plan::local_only(&session, reason);
            report.local(reason, render_plan::export_warning(reason));
            return Ok(None);
        }
    };
    let stage = TempDir(unique_path(&ctx.state.scratch_dir, "ba-farm-sheet"));
    let mut lane = FarmLane::new(eng, recipe, frames.to_vec(), stage.path().to_path_buf())?;
    let spec = RunSpec {
        session: session.clone(),
        job: jobs::current_job_id(),
        recipe,
        frames: frames.to_vec(),
        chunk_size: TILE_CHUNK,
    };
    let outcome = render_plan::run(&spec, &scene, &mut lane)?;
    match outcome {
        Outcome::Local(reason) => {
            render_plan::local_only(&session, reason);
            report.local(reason, render_plan::local_warning(reason));
            return Ok(None);
        }
        Outcome::Complete => {}
        Outcome::HomeOnly(detail) => report.home_only(detail),
        Outcome::Mixed(_) => {
            return Err(CommandError::new(
                ErrorCode::InvalidState,
                "Unapproved mixed sheet",
            ));
        }
    }
    lane.verify_all()?;
    if jobs::is_cancelled() {
        return Err(cancelled_render());
    }
    let mut images = Vec::with_capacity(frames.len());
    for (ordinal, frame) in frames.iter().enumerate() {
        let png = lane.read(ordinal)?;
        let (width, height, data) = ba_imaging::decode_rgba8(&png).map_err(|e| {
            CommandError::new(
                ErrorCode::BlenderError,
                format!("Could not decode the farm tile for frame {frame}: {e}"),
            )
            .with_hint("The unit was verified before staging; retry the sheet.")
        })?;
        if (width, height) != (w, h) {
            return Err(CommandError::new(
                ErrorCode::BlenderError,
                format!("The farm tile for frame {frame} is {width}x{height}, expected {w}x{h}"),
            )
            .with_hint("Keep the tile size fixed for every unit of one sheet."));
        }
        images.push(RgbaImage {
            width,
            height,
            data,
        });
    }
    Ok(Some(SheetFarm {
        images,
        elapsed_ms: lane.elapsed().iter().map(|ms| *ms as f64).collect(),
        rendered_here: lane.rendered_here,
    }))
}

// --------------------------------------------------------------------------- //
// Publishing
// --------------------------------------------------------------------------- //

/// Seal the scene for a worker; the one place this crate names the exporter.
fn seal(eng: &BlenderEngine, scratch: &Path) -> Result<memmap2::Mmap, &'static str> {
    crate::render_export::seal(eng, scratch)
}
