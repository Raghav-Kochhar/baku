//! # `ba-fluid-gpu`
//!
//! Cross-platform, pure-Rust + standalone WGSL 3D GPU fluid solver for Baku:
//! APIC/FLIP liquid, EmberGen-class smoke/fire/explosion gas, coupled
//! liquid + gas, sparse `8^3` brick acceleration, GPU surface extraction and
//! DCC-ready export.
//!
//! The crate is deliberately split into two halves:
//!
//! * The **host layer** ([`gpu_context`], [`session`], [`liquid_solver`],
//!   [`gas_solver`], [`mesher`], [`sparse_grid`], ...) owns the `wgpu` device,
//!   pipelines, buffer pools and per-frame scheduling. It has no Blender or
//!   Python dependency: the same code runs inside Blender, on a CLI render-farm
//!   node, or in a unit test.
//! * The **shader layer** ([`shaders`]) is eleven self-contained WGSL 1.0
//!   compute sources. Each one compiles on its own for Vulkan (Linux), Metal
//!   (macOS) and DX12 (Windows): no `#include`, no vendor extensions, no
//!   64-bit integers, no float atomics, and only `vec4`-packed structs so no
//!   backend can pad a binding differently.
//!
//! Configuration and error types are re-exported at the crate root, so the
//! common entry points are reachable without module paths:
//!
//! ```
//! use ba_fluid_gpu::{DomainConfig, FluidError};
//!
//! fn build() -> Result<DomainConfig, FluidError> {
//!     let config = DomainConfig::default();
//!     config.validate()?;
//!     Ok(config)
//! }
//! ```
//!
//! [`list_presets_json`] renders every built-in preset (liquid, gas, adhesion)
//! plus the shader manifest as one `serde_json::Value`, for UIs and tooling
//! that cannot link the solver directly.

pub mod bench_scene;
pub mod collider;
pub mod config;
pub mod emitter;
pub mod error;
pub mod export;
pub mod gas_solver;
pub mod gpu_context;
pub mod liquid_solver;
pub mod materials;
pub mod mc_tables;
pub mod mesher;
pub mod sequence;
pub mod session;
pub mod shallow_water;
pub mod sparse_grid;
pub mod thin_film;
pub mod types;
pub mod vdb_writer;

// ---------------------------------------------------------------------------
// Crate-root re-exports
// ---------------------------------------------------------------------------

pub use config::*;
pub use error::{FluidError, FluidResult};
pub use types::*;

/// Version of the `ba-fluid-gpu` crate, as declared in its `Cargo.toml`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

// ---------------------------------------------------------------------------
// Standalone WGSL shaders
// ---------------------------------------------------------------------------

/// Raw WGSL sources for every standalone compute shader shipped with the crate.
///
/// The constants are the exact files under `crates/ba-fluid-gpu/shaders/`,
/// embedded at compile time so a deployed binary never has to locate shader
/// files on disk. Every source is valid WGSL 1.0 on its own; the host layer
/// creates one `ShaderModule` per source and specialises entry points through
/// pipeline descriptors rather than string splicing.
///
/// The table is also exposed through [`all_shaders`], which is what
/// [`list_presets_json`] reports and what integration tests iterate over.
pub mod shaders {
    /// `(name, WGSL source)` pair, as returned by [`all_shaders`].
    pub type ShaderSource = (&'static str, &'static str);

    /// `(name, entry point names)` pair, as reported by [`entry_points`].
    pub type ShaderEntryPoints = (&'static str, &'static [&'static str]);

    /// Number of standalone WGSL shaders shipped with the crate.
    pub const SHADER_COUNT: usize = 13;

    /// Liquid MLS-MPM particle-to-grid: `clear_grid`, `p2g_scatter`.
    pub const LIQUID_P2G: &str = include_str!("../shaders/liquid_p2g.wgsl");
    /// Liquid fixed-point grid normalisation/forces plus red-black viscous diffusion:
    /// `grid_normalize_and_forces`, `grid_viscosity_rb`.
    pub const LIQUID_GRID_UPDATE: &str = include_str!("../shaders/liquid_grid_update.wgsl");
    /// Shared liquid/gas pressure projection: `compute_divergence`, `pressure_sor_red`,
    /// `pressure_sor_black`, `subtract_pressure_gradient`.
    pub const PRESSURE_SOLVE: &str = include_str!("../shaders/pressure_solve.wgsl");
    /// Liquid FLIP/APIC particle advection with obstacle push-out and whitewater emission:
    /// `g2p_advect`.
    pub const LIQUID_G2P: &str = include_str!("../shaders/liquid_g2p.wgsl");
    /// Secondary spray/foam/bubble particle integration: `step_whitewater`.
    pub const WHITEWATER: &str = include_str!("../shaders/whitewater.wgsl");
    /// Gas/smoke/fire emission, combustion, vorticity confinement and advection:
    /// `gas_emit_and_forces`, `gas_vorticity`, `gas_advect_forward`,
    /// `gas_advect_maccormack`.
    pub const GAS_ADVECT: &str = include_str!("../shaders/gas_advect.wgsl");
    /// Analytic obstacle SDF union and moving-collider velocity voxelisation:
    /// `voxelize_colliders`.
    pub const COLLIDER_SDF: &str = include_str!("../shaders/collider_sdf.wgsl");
    /// Sparse `8^3` brick activity tracking, compaction and indirect dispatch:
    /// `clear_bricks`, `mark_liquid_bricks`, `mark_gas_bricks`, `compact_bricks`,
    /// `write_dispatch_args`.
    pub const SPARSE_BRICKS: &str = include_str!("../shaders/sparse_bricks.wgsl");
    /// Deterministic Morton Z-order particle sorting: `compute_morton_keys`,
    /// `bitonic_sort_step`, `reorder_particles`.
    pub const MORTON_SORT: &str = include_str!("../shaders/morton_sort.wgsl");
    /// Anisotropic PCA particle splatting and narrow-band SDF smoothing:
    /// `clear_surface`, `splat_particles_sdf`, `finalize_sdf`, `smooth_sdf_narrow_band`.
    pub const SURFACE_SDF: &str = include_str!("../shaders/surface_sdf.wgsl");
    /// GPU Marching Cubes extraction with canonical edge IDs, smooth normals and
    /// motion-blur velocities: `classify_active_cells`, `extract_triangles`.
    pub const MARCHING_CUBES: &str = include_str!("../shaders/marching_cubes.wgsl");
    /// 2D GPU conservative lubrication / thin-film rivulet solver for vertical walls:
    /// `film_clear_deposit`, `film_deposit_particles`, `film_apply_deposit_and_pressure`,
    /// `film_step_conservative`.
    pub const THIN_FILM: &str = include_str!("../shaders/thin_film.wgsl");
    /// 2D GPU conservative shallow-water wave/wake solver for lakes & swamps:
    /// `sw_step_flux`, `sw_apply_impact`.
    pub const SHALLOW_WATER: &str = include_str!("../shaders/shallow_water.wgsl");

    /// Every standalone shader as `(name, WGSL source)`, in pipeline order.
    pub static ALL_SHADERS: [ShaderSource; SHADER_COUNT] = [
        ("liquid_p2g", LIQUID_P2G),
        ("liquid_grid_update", LIQUID_GRID_UPDATE),
        ("pressure_solve", PRESSURE_SOLVE),
        ("liquid_g2p", LIQUID_G2P),
        ("whitewater", WHITEWATER),
        ("gas_advect", GAS_ADVECT),
        ("collider_sdf", COLLIDER_SDF),
        ("sparse_bricks", SPARSE_BRICKS),
        ("morton_sort", MORTON_SORT),
        ("surface_sdf", SURFACE_SDF),
        ("marching_cubes", MARCHING_CUBES),
        ("thin_film", THIN_FILM),
        ("shallow_water", SHALLOW_WATER),
    ];

    /// Compute entry point names of every standalone shader, in the same order
    /// as [`ALL_SHADERS`].
    pub static SHADER_ENTRY_POINTS: [ShaderEntryPoints; SHADER_COUNT] = [
        ("liquid_p2g", &["clear_grid", "p2g_scatter"]),
        (
            "liquid_grid_update",
            &["grid_normalize_and_forces", "grid_viscosity_rb"],
        ),
        (
            "pressure_solve",
            &[
                "compute_divergence",
                "pressure_sor_red",
                "pressure_sor_black",
                "subtract_pressure_gradient",
            ],
        ),
        ("liquid_g2p", &["g2p_advect"]),
        ("whitewater", &["step_whitewater"]),
        (
            "gas_advect",
            &[
                "gas_emit_and_forces",
                "gas_vorticity",
                "gas_advect_forward",
                "gas_advect_maccormack",
            ],
        ),
        ("collider_sdf", &["voxelize_colliders"]),
        (
            "sparse_bricks",
            &[
                "clear_bricks",
                "mark_liquid_bricks",
                "mark_gas_bricks",
                "compact_bricks",
                "write_dispatch_args",
            ],
        ),
        (
            "morton_sort",
            &[
                "compute_morton_keys",
                "bitonic_sort_step",
                "reorder_particles",
            ],
        ),
        (
            "surface_sdf",
            &[
                "clear_surface",
                "accumulate_moments",
                "finalize_moments",
                "splat_particles_sdf",
                "finalize_sdf",
                "smooth_sdf_narrow_band",
            ],
        ),
        (
            "marching_cubes",
            &["classify_active_cells", "extract_triangles"],
        ),
        (
            "thin_film",
            &[
                "film_clear_deposit",
                "film_deposit_particles",
                "film_apply_deposit_and_pressure",
                "film_step_conservative",
            ],
        ),
        ("shallow_water", &["sw_step_flux", "sw_apply_impact"]),
    ];

    /// All standalone shaders as `(name, WGSL source)` pairs, in pipeline
    /// order. The returned slice is the static [`ALL_SHADERS`] table.
    pub fn all_shaders() -> &'static [ShaderSource] {
        &ALL_SHADERS
    }

    /// Returns the WGSL source registered under `name`, or `None` if no shader
    /// carries that name.
    pub fn get(name: &str) -> Option<&'static str> {
        ALL_SHADERS
            .iter()
            .find(|(shader, _)| *shader == name)
            .map(|&(_, source)| source)
    }

    /// Returns the compute entry point names registered under `name`, or an
    /// empty slice if no shader carries that name.
    pub fn entry_points(name: &str) -> &'static [&'static str] {
        match SHADER_ENTRY_POINTS
            .iter()
            .find(|(shader, _)| *shader == name)
        {
            Some(&(_, entries)) => entries,
            None => &[],
        }
    }
}

// ---------------------------------------------------------------------------
// Preset introspection
// ---------------------------------------------------------------------------

/// Serialises every built-in preset and the shader manifest into one JSON
/// value.
///
/// The shape is stable and additive (consumers must ignore unknown keys):
///
/// ```text
/// {
///   "schema_version": 1,
///   "crate": "ba-fluid-gpu",
///   "version": "<crate version>",
///   "modes": ["liquid", "gas", "coupled"],
///   "liquid_presets": [{ "preset": "water", "config": { ... } }, ...],
///   "gas_presets":    [{ "preset": "fire",  "config": { ... } }, ...],
///   "adhesion_presets": [{ "preset": "water", "config": { ... } }, ...],
///   "defaults": { "domain": {...}, "meshing": {...}, "memory_budget": {...}, "whitewater": {...} },
///   "shaders": ["liquid_p2g", ...]
/// }
/// ```
///
/// `custom` presets carry the documented baseline parameters so a UI can start
/// from them and edit individual fields. Serialisation failures are reported
/// per entry as an `"error"` string instead of aborting the whole payload.
pub fn list_presets_json() -> serde_json::Value {
    use serde_json::{Value, json};

    const LIQUID_PRESETS: [(LiquidPreset, &str); 6] = [
        (LiquidPreset::Water, "water"),
        (LiquidPreset::ArterialBlood, "arterial_blood"),
        (LiquidPreset::ThickBlood, "thick_blood"),
        (LiquidPreset::Ooze, "ooze"),
        (LiquidPreset::Honey, "honey"),
        (LiquidPreset::Custom, "custom"),
    ];
    const GAS_PRESETS: [(GasPreset, &str); 5] = [
        (GasPreset::Smoke, "smoke"),
        (GasPreset::Fire, "fire"),
        (GasPreset::Explosion, "explosion"),
        (GasPreset::Steam, "steam"),
        (GasPreset::Custom, "custom"),
    ];

    let liquid_presets: Vec<Value> = LIQUID_PRESETS
        .iter()
        .map(|&(preset, name)| {
            let mut config = LiquidConfig::from_preset(preset);
            config.preset = preset;
            preset_entry(name, &config)
        })
        .collect();

    let gas_presets: Vec<Value> = GAS_PRESETS
        .iter()
        .map(|&(preset, name)| {
            let mut config = GasConfig::from_preset(preset);
            config.preset = preset;
            preset_entry(name, &config)
        })
        .collect();

    let adhesion_presets: Vec<Value> = [
        ("water", AdhesionConfig::water()),
        ("arterial_blood", AdhesionConfig::arterial_blood()),
        ("thick_blood", AdhesionConfig::thick_blood()),
        ("ooze", AdhesionConfig::ooze()),
        ("honey", AdhesionConfig::honey()),
    ]
    .iter()
    .map(|(name, config)| preset_entry(name, config))
    .collect();

    let modes =
        [SolverMode::Liquid, SolverMode::Gas, SolverMode::Coupled].map(|mode| value_or_null(&mode));

    let shader_names: Vec<&str> = shaders::all_shaders()
        .iter()
        .map(|(name, _)| *name)
        .collect();

    json!({
        "schema_version": 1,
        "crate": env!("CARGO_PKG_NAME"),
        "version": VERSION,
        "modes": modes,
        "liquid_presets": liquid_presets,
        "gas_presets": gas_presets,
        "adhesion_presets": adhesion_presets,
        "scenarios": bench_scene::scenario_presets_json(),
        "usage_rules": [
            "Prefer a high-level scenario preset (wall_splat_rivulets, lake_splash, swamp_plunge, blood_spray, fireball, smoke_plume) with 1 clean emitter instead of stacking many overlapping spheres.",
            "Every emitter must start strictly OUTSIDE solid colliders; overlapping colliders or stacking overlapping emitters fails closed with a fix_hint."
        ],
        "defaults": {
            "domain": value_or_null(&DomainConfig::default()),
            "meshing": value_or_null(&MeshingConfig::default()),
            "memory_budget": value_or_null(&MemoryBudgetConfig::default()),
            "whitewater": value_or_null(&WhitewaterConfig::default()),
        },
        "shaders": shader_names,
    })
}

/// Wraps one preset configuration, reporting serialisation failures as data
/// rather than panicking.
fn preset_entry<T>(name: &str, config: &T) -> serde_json::Value
where
    T: serde::Serialize + ?Sized,
{
    match serde_json::to_value(config) {
        Ok(config) => serde_json::json!({ "preset": name, "config": config }),
        Err(error) => serde_json::json!({ "preset": name, "error": error.to_string() }),
    }
}

/// Serialises a value, degrading to JSON `null` instead of panicking.
fn value_or_null<T>(value: &T) -> serde_json::Value
where
    T: serde::Serialize + ?Sized,
{
    serde_json::to_value(value).unwrap_or(serde_json::Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shader_table_is_complete() {
        assert_eq!(shaders::SHADER_COUNT, 13);
        assert_eq!(shaders::all_shaders().len(), shaders::SHADER_COUNT);
        assert_eq!(shaders::SHADER_ENTRY_POINTS.len(), shaders::SHADER_COUNT);
        for &(name, source) in shaders::all_shaders() {
            assert!(!name.is_empty());
            assert!(
                source.contains("@compute"),
                "{name} does not declare a compute entry point"
            );
            assert_eq!(shaders::get(name).map(str::len), Some(source.len()));
            assert!(
                !shaders::entry_points(name).is_empty(),
                "{name} has no recorded entry points"
            );
        }
        assert!(shaders::get("no_such_shader").is_none());
        assert!(shaders::entry_points("no_such_shader").is_empty());
    }

    #[test]
    fn presets_json_is_complete() {
        let presets = list_presets_json();
        assert_eq!(presets["schema_version"].as_u64(), Some(1));
        assert_eq!(presets["liquid_presets"].as_array().map(Vec::len), Some(6));
        assert_eq!(presets["gas_presets"].as_array().map(Vec::len), Some(5));
        assert_eq!(
            presets["adhesion_presets"].as_array().map(Vec::len),
            Some(5)
        );
        assert_eq!(
            presets["shaders"].as_array().map(Vec::len),
            Some(shaders::SHADER_COUNT)
        );
        assert_eq!(presets["modes"].as_array().map(Vec::len), Some(3));
        for entry in presets["liquid_presets"]
            .as_array()
            .into_iter()
            .flatten()
            .chain(presets["gas_presets"].as_array().into_iter().flatten())
        {
            assert!(
                entry.get("config").is_some(),
                "preset failed to serialise: {entry}"
            );
        }
        assert!(DomainConfig::default().validate().is_ok());
    }
}
