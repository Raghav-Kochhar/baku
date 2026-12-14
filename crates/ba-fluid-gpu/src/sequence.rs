//! Layered fluid sequences, shared by the standalone CLI and Blender.
//!
//! `sequence.json` is a sealed index, published last. Liquid frames keep the
//! original `.bfluid` v1 layout (including whitewater); volumes are OpenVDB.
//! The regular grids use implicit topology rather than repeating every triangle,
//! UV position and normal. `.ba_mseq` = `TF01` or `SW01`, frame, width and height
//! (u32 LE), then four zlib-compressed, row-major f32 LE planes in one stream:
//! thickness, U/V flux, wet mask; or depth, X/Y momentum, bed elevation. The
//! index carries the world transform and physical settings. Playback uses the
//! same CPU tessellation as live extraction, with no GPU or solver initialization.

use crate::export::{self, BfluidFrame};
use crate::mesher::FluidMesh;
use crate::session::FluidSession;
use crate::shallow_water::ShallowWaterConfig;
use crate::thin_film::ThinFilmConfig;
use crate::{FluidError, FluidResult, SolverMode, vdb_writer};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::Path;
use tempfile::NamedTempFile;
use zlib_rs::{Inflate, InflateFlush, Status};

pub const MANIFEST: &str = "sequence.json";
const VERSION: u32 = 1;

/// A playable surface, with the layer's scalar POINT attributes in vertex order.
#[derive(Debug, Default)]
pub struct Surface {
    pub mesh: FluidMesh,
    pub scalars: Vec<(&'static str, Vec<f32>)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layer {
    Liquid,
    ThinFilm,
    ShallowWater,
    Vdb,
}

impl Layer {
    pub fn name(self) -> &'static str {
        match self {
            Self::Liquid => "liquid",
            Self::ThinFilm => "thin_film",
            Self::ShallowWater => "shallow_water",
            Self::Vdb => "vdb",
        }
    }

    pub fn file(self, frame: u32) -> String {
        match self {
            Self::Liquid => format!("frame_{frame:04}.bfluid"),
            Self::ThinFilm | Self::ShallowWater => format!("{}_{frame:04}.ba_mseq", self.name()),
            Self::Vdb => format!("frame_{frame:04}.vdb"),
        }
    }

    pub fn attributes(self) -> &'static [&'static str] {
        match self {
            Self::Liquid => &["custom_normal", "velocity"],
            Self::ThinFilm => &["custom_normal", "velocity", "thickness", "wet_mask"],
            Self::ShallowWater => &["custom_normal", "velocity", "height", "foam"],
            Self::Vdb => &[],
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Sidecar {
    Obj,
    Ply,
}

/// `stride` samples the output, never the solver time step. A sample holds
/// until the next one or the inclusive end of the requested range.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Output {
    pub layers: Option<Vec<Layer>>,
    pub preroll: u32,
    pub stride: u32,
    pub include_velocity: bool,
    pub no_mesh: bool,
    pub sidecar: Option<Sidecar>,
}

impl Default for Output {
    fn default() -> Self {
        Self {
            layers: None,
            preroll: 0,
            stride: 1,
            include_velocity: true,
            no_mesh: false,
            sidecar: None,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Sample {
    pub frame: u32,
    pub vertices: usize,
    pub triangles: usize,
    pub bytes: usize,
    blake3: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    sidecar: Option<(usize, String)>,
}

/// Scene binding at bake time. Importers choose their own target rather than
/// letting a file name an object to be overwritten.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct Binding {
    pub output_object: String,
    pub keyed: bool,
    pub materials: BTreeMap<Layer, String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Sequence {
    version: u32,
    pub recipe: String,
    pub frame_start: u32,
    pub frame_end: u32,
    pub output: Output,
    pub fps: f32,
    pub resolution: [u32; 3],
    pub domain_min: [f32; 3],
    pub domain_max: [f32; 3],
    thin_film: Option<ThinFilmConfig>,
    shallow_water: Option<ShallowWaterConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binding: Option<Binding>,
    pub layers: BTreeMap<Layer, Vec<Sample>>,
}

#[derive(Serialize, Deserialize)]
struct Index<T> {
    sequence: T,
    blake3: String,
}

fn invalid(message: impl Into<String>) -> FluidError {
    FluidError::InvalidGeometry(message.into())
}

fn digest(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

fn encode(value: &impl Serialize) -> FluidResult<Vec<u8>> {
    serde_json::to_vec(value).map_err(|e| invalid(e.to_string()))
}

fn publish(dir: &Path, name: &str, bytes: &[u8]) -> FluidResult<()> {
    let mut tmp = NamedTempFile::new_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.persist(dir.join(name)).map_err(|e| e.error)?;
    Ok(())
}

// Cache filenames are derived from layer + frame, never taken from a manifest.
// In particular a cache under a script root cannot point out of it via symlinks.
fn read(dir: &Path, name: &str, limit: usize) -> FluidResult<Vec<u8>> {
    let path = dir.join(name);
    let meta = path
        .symlink_metadata()
        .map_err(|e| invalid(format!("{}: {e}", path.display())))?;
    if !meta.is_file() || meta.len() > limit as u64 {
        return Err(invalid(format!(
            "invalid or oversized cache file: {}",
            path.display()
        )));
    }
    Ok(fs::read(path)?)
}

impl Sequence {
    /// Resolve the selected layers and fingerprint the effective recipe, including
    /// explicit emitter windows, before the first GPU step.
    pub fn new(session: &FluidSession, start: u32, end: u32, output: Output) -> FluidResult<Self> {
        let domain = session
            .domain()
            .ok_or_else(|| FluidError::InvalidState("missing fluid domain".into()))?;
        let film = session.film_config();
        let water = session.water_config();
        let mut layers = BTreeMap::new();
        for (layer, enabled) in [
            (Layer::Liquid, domain.mode != SolverMode::Gas),
            (Layer::ThinFilm, film.is_some() && !output.no_mesh),
            (Layer::ShallowWater, water.is_some() && !output.no_mesh),
            (Layer::Vdb, domain.mode != SolverMode::Liquid),
        ] {
            if let Some(selected) = &output.layers {
                if !selected.contains(&layer) {
                    continue;
                }
                if !enabled || (output.no_mesh && layer != Layer::Vdb) {
                    return Err(FluidError::InvalidConfig(format!(
                        "layer '{}' is unavailable for this solve",
                        layer.name()
                    )));
                }
            } else if !enabled {
                continue;
            }
            layers.insert(layer, Vec::new());
        }
        if layers.is_empty()
            || output
                .layers
                .as_ref()
                .is_some_and(|l| l.len() != layers.len())
        {
            return Err(FluidError::InvalidConfig(
                "layers must be nonempty and unique".into(),
            ));
        }
        // Emitters/colliders may contain detailed meshes. Hash their description
        // incrementally rather than materializing another copy in the manifest.
        let mut recipe = blake3::Hasher::new();
        serde_json::to_writer(
            &mut recipe,
            &(
                VERSION,
                domain,
                session.liquid_emitters(),
                session.gas_emitters(),
                session.obstacles(),
                film,
                water,
                start,
                end,
                &output,
            ),
        )
        .map_err(|e| invalid(e.to_string()))?;
        let seq = Self {
            version: VERSION,
            recipe: recipe.finalize().to_hex().to_string(),
            frame_start: start,
            frame_end: end,
            output,
            fps: domain.fps,
            resolution: domain.resolution,
            domain_min: domain.domain_min,
            domain_max: domain.domain_max,
            thin_film: film.cloned(),
            shallow_water: water.cloned(),
            binding: None,
            layers,
        };
        seq.steps()?;
        Ok(seq)
    }

    pub fn steps(&self) -> FluidResult<u32> {
        if self.output.stride == 0 {
            return Err(FluidError::InvalidConfig("stride must be positive".into()));
        }
        self.frame_end
            .checked_sub(self.frame_start)
            .and_then(|n| n.checked_add(1))
            .and_then(|n| n.checked_add(self.output.preroll))
            .ok_or_else(|| {
                FluidError::InvalidConfig("invalid frame range including preroll".into())
            })
    }

    /// Convert zero-based solver time to a requested scene sample, if any.
    pub fn frame_at(&self, step: u32) -> Option<u32> {
        let offset = step.checked_sub(self.output.preroll)?;
        let frame = self.frame_start.checked_add(offset)?;
        (frame <= self.frame_end && offset.is_multiple_of(self.output.stride)).then_some(frame)
    }

    /// Capture a selected layer once. `None` for the directory extracts a live
    /// mesh without serializing it. Gas has no Blender mesh.
    pub fn capture(
        &mut self,
        session: &mut FluidSession,
        layer: Layer,
        frame: u32,
        dir: Option<&Path>,
    ) -> FluidResult<Option<Surface>> {
        if !self.layers.contains_key(&layer) {
            return Err(FluidError::InvalidConfig(format!(
                "unselected layer {}",
                layer.name()
            )));
        }
        let (surface, bytes) = match layer {
            Layer::Liquid => {
                let mesh = if self.output.no_mesh {
                    FluidMesh::default()
                } else {
                    session.extract_mesh()?
                };
                let cache = BfluidFrame {
                    frame,
                    mesh,
                    whitewater: if dir.is_some() {
                        session.read_whitewater()?
                    } else {
                        vec![]
                    },
                };
                let bytes = if dir.is_some() {
                    export::write_bfluid_bytes(&cache)?
                } else {
                    vec![]
                };
                (
                    Some(Surface {
                        mesh: cache.mesh,
                        scalars: vec![],
                    }),
                    bytes,
                )
            }
            Layer::ThinFilm | Layer::ShallowWater => {
                let cells = if layer == Layer::ThinFilm {
                    session.thin_film_state()?
                } else {
                    session.shallow_water_state()?
                };
                let surface = self.grid_surface(layer, &cells)?;
                let bytes = if dir.is_some() {
                    encode_grid(self.header(layer, frame)?, &cells)?
                } else {
                    vec![]
                };
                (Some(surface), bytes)
            }
            Layer::Vdb => {
                let bytes = if dir.is_some() {
                    vdb_writer::write_vdb_bytes(
                        &session.extract_gas_frame(1e-3)?,
                        self.output.include_velocity,
                    )?
                } else {
                    vec![]
                };
                (None, bytes)
            }
        };
        if let Some(dir) = dir {
            self.record(dir, layer, frame, surface.as_ref(), &bytes)?;
        }
        Ok(surface)
    }

    fn record(
        &mut self,
        dir: &Path,
        layer: Layer,
        frame: u32,
        surface: Option<&Surface>,
        bytes: &[u8],
    ) -> FluidResult<()> {
        let name = layer.file(frame);
        publish(dir, &name, bytes)?;
        let sidecar = if let (Some(kind), Some(surface)) = (self.output.sidecar, surface) {
            let temp = NamedTempFile::new_in(dir)?;
            let len = match kind {
                Sidecar::Obj => export::write_obj_file(temp.path(), &surface.mesh)?,
                Sidecar::Ply => {
                    export::write_ply_columns(temp.path(), &surface.mesh, &surface.scalars)?
                }
            };
            let hash = digest(&fs::read(temp.path())?);
            temp.persist(dir.join(&name).with_extension(kind.extension()))
                .map_err(|e| e.error)?;
            Some((len, hash))
        } else {
            None
        };
        self.layers
            .get_mut(&layer)
            .ok_or_else(|| invalid("unselected layer"))?
            .push(Sample {
                frame,
                vertices: surface.map_or(0, |s| s.mesh.vertex_count()),
                triangles: surface.map_or(0, |s| s.mesh.triangle_count()),
                bytes: bytes.len(),
                blake3: digest(bytes),
                sidecar,
            });
        Ok(())
    }

    fn header(&self, layer: Layer, frame: u32) -> FluidResult<[u32; 4]> {
        let (magic, [x, y]) = match layer {
            Layer::ThinFilm => (
                *b"TF01",
                self.thin_film
                    .as_ref()
                    .ok_or_else(|| invalid("missing thin_film grid"))?
                    .resolution,
            ),
            Layer::ShallowWater => (
                *b"SW01",
                self.shallow_water
                    .as_ref()
                    .ok_or_else(|| invalid("missing shallow_water grid"))?
                    .resolution,
            ),
            _ => return Err(invalid("not a grid layer")),
        };
        Ok([u32::from_le_bytes(magic), frame, x, y])
    }

    fn grid_surface(&self, layer: Layer, cells: &[[f32; 4]]) -> FluidResult<Surface> {
        let [_, _, x, y] = self.header(layer, 0)?;
        if cells.len() != x as usize * y as usize || !export::all_finite(cells.as_flattened()) {
            return Err(invalid("bad grid cell count or non-finite fluid state"));
        }
        let surface = match layer {
            Layer::ThinFilm => self.thin_film.as_ref().unwrap().surface(cells, 1e-6, 1.0),
            Layer::ShallowWater => self.shallow_water.as_ref().unwrap().surface(cells),
            _ => unreachable!(),
        };
        export::validate_mesh(&surface.mesh)?;
        Ok(surface)
    }

    fn validate(&self) -> FluidResult<()> {
        if self.version != VERSION || self.layers.is_empty() {
            return Err(invalid("unknown or empty fluid sequence"));
        }
        self.steps()?;
        if let Some(cfg) = &self.thin_film {
            cfg.validate()?;
        }
        if let Some(cfg) = &self.shallow_water {
            cfg.validate()?;
        }
        let count = (self.frame_end - self.frame_start) / self.output.stride + 1;
        for (layer, samples) in &self.layers {
            if samples.len() != count as usize
                || samples
                    .iter()
                    .enumerate()
                    .any(|(i, s)| s.frame != self.frame_start + i as u32 * self.output.stride)
            {
                return Err(invalid(format!(
                    "incomplete {} track: expected {count} samples",
                    layer.name()
                )));
            }
        }
        Ok(())
    }

    pub fn seal(&self, dir: &Path) -> FluidResult<()> {
        self.validate()?;
        let index = Index {
            sequence: self,
            blake3: digest(&encode(self)?),
        };
        publish(dir, MANIFEST, &encode(&index)?)
    }

    pub fn open(dir: &Path) -> FluidResult<Self> {
        let bytes = read(dir, MANIFEST, 64 << 20)?;
        let index: Index<Sequence> =
            serde_json::from_slice(&bytes).map_err(|e| invalid(format!("{MANIFEST}: {e}")))?;
        if digest(&encode(&index.sequence)?) != index.blake3 {
            return Err(invalid("fluid sequence manifest checksum mismatch"));
        }
        index.sequence.validate()?;
        Ok(index.sequence)
    }

    fn checked_bytes(dir: &Path, layer: Layer, sample: &Sample) -> FluidResult<Vec<u8>> {
        let name = layer.file(sample.frame);
        let bytes = read(dir, &name, sample.bytes)?;
        if bytes.len() != sample.bytes || digest(&bytes) != sample.blake3 {
            return Err(invalid(format!("fluid frame {name} checksum mismatch")));
        }
        Ok(bytes)
    }

    /// Before skipping a bake or binding a whole sequence, check every file.
    /// A coupled solve may keep volumes in a different directory from meshes.
    pub fn verify(&self, dir: &Path, vdb_dir: Option<&Path>) -> FluidResult<()> {
        for (&layer, samples) in &self.layers {
            let root = if layer == Layer::Vdb {
                vdb_dir.unwrap_or(dir)
            } else {
                dir
            };
            for sample in samples {
                Self::checked_bytes(root, layer, sample)?;
                if let (Some((size, hash)), Some(kind)) = (&sample.sidecar, self.output.sidecar) {
                    let name = layer.file(sample.frame);
                    let path = Path::new(&name).with_extension(kind.extension());
                    let bytes = read(root, &path.to_string_lossy(), *size)?;
                    if bytes.len() != *size || digest(&bytes) != *hash {
                        return Err(invalid(format!("{} checksum mismatch", path.display())));
                    }
                }
            }
        }
        Ok(())
    }

    /// Seek without stepping the solver. An explicitly empty sample is a real
    /// frame; a missing or damaged one must never fall back to another surface.
    pub fn load(&self, dir: &Path, layer: Layer, frame: u32) -> FluidResult<Surface> {
        if !(self.frame_start..=self.frame_end).contains(&frame) || layer == Layer::Vdb {
            return Err(invalid(format!(
                "not a playable {} frame: {frame}",
                layer.name()
            )));
        }
        let idx = ((frame - self.frame_start) / self.output.stride) as usize;
        let sample = self
            .layers
            .get(&layer)
            .and_then(|track| track.get(idx))
            .ok_or_else(|| invalid(format!("no {} frame {frame}", layer.name())))?;
        let bytes = Self::checked_bytes(dir, layer, sample)?;
        let surface = if layer == Layer::Liquid {
            let cache = export::read_bfluid_bytes(&bytes)?;
            if cache.frame != sample.frame {
                return Err(invalid(format!("wrong liquid frame {}", cache.frame)));
            }
            Surface {
                mesh: cache.mesh,
                scalars: vec![],
            }
        } else {
            let cells = decode_grid(self.header(layer, sample.frame)?, &bytes)?;
            self.grid_surface(layer, &cells)?
        };
        if (surface.mesh.vertex_count(), surface.mesh.triangle_count())
            != (sample.vertices, sample.triangles)
        {
            return Err(invalid(format!(
                "wrong topology in {} frame {frame}",
                layer.name()
            )));
        }
        Ok(surface)
    }

    /// File count and bytes, excluding the index but including optional sidecars.
    pub fn file_totals(&self) -> (usize, usize) {
        self.layers
            .values()
            .flatten()
            .fold((0, 0), |(files, bytes), sample| {
                let extra = sample.sidecar.as_ref().map_or(0, |s| s.0);
                (
                    files + 1 + usize::from(sample.sidecar.is_some()),
                    bytes + sample.bytes + extra,
                )
            })
    }

    /// Bounded receipts, even for long bakes. Per-frame counts and hashes stay on disk.
    pub fn summary(&self) -> Value {
        let mut layers = json!({});
        for (&layer, samples) in &self.layers {
            let bytes: usize = samples.iter().map(|s| s.bytes).sum();
            layers[layer.name()] = json!({
                "frames": samples.len(), "bytes": bytes, "first": samples.first().map(|s| layer.file(s.frame)),
                "attributes": layer.attributes(),
                "nonempty": samples.iter().filter(|s| s.triangles > 0 || layer == Layer::Vdb).count(),
            });
        }
        layers
    }
}

impl Sidecar {
    fn extension(self) -> &'static str {
        match self {
            Self::Obj => "obj",
            Self::Ply => "ply",
        }
    }
}

fn encode_grid(header: [u32; 4], cells: &[[f32; 4]]) -> FluidResult<Vec<u8>> {
    // Like components compress together; the thickness and wet mask are
    // contiguous float maps rather than interleaved particle records.
    let mut planes = Vec::with_capacity(4 * cells.len());
    for lane in 0..4 {
        planes.extend(cells.iter().map(|c| c[lane].to_bits().to_le()));
    }
    let src = bytemuck::cast_slice(&planes);
    let mut bytes = vec![0; 16 + zlib_rs::compress_bound(src.len())];
    bytes[..16].copy_from_slice(bytemuck::bytes_of(&header.map(u32::to_le)));
    let config = zlib_rs::DeflateConfig {
        level: 3,
        ..Default::default()
    };
    let (compressed, status) = zlib_rs::compress_slice(&mut bytes[16..], src, config);
    if status != zlib_rs::ReturnCode::Ok {
        return Err(invalid(format!("grid compression failed: {status:?}")));
    }
    let len = 16 + compressed.len();
    bytes.truncate(len);
    Ok(bytes)
}

fn decode_grid(header: [u32; 4], bytes: &[u8]) -> FluidResult<Vec<[f32; 4]>> {
    if bytes.len() < 16
        || !header
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .eq(bytes[..16].iter().copied())
    {
        return Err(invalid("wrong grid layer, version, dimensions or frame"));
    }
    // Dimensions are validated by the layer config before decompression.
    let count = header[2] as usize * header[3] as usize;
    let mut planes = vec![0u32; 4 * count];
    let mut decoder = Inflate::new(true, 15);
    let status = decoder
        .decompress(
            &bytes[16..],
            bytemuck::cast_slice_mut(&mut planes),
            InflateFlush::Finish,
        )
        .map_err(|e| invalid(format!("invalid grid data: {e:?}")))?;
    if status != Status::StreamEnd
        || decoder.total_in() != (bytes.len() - 16) as u64
        || decoder.total_out() != count as u64 * 16
    {
        return Err(invalid("truncated or oversized grid"));
    }
    Ok((0..count)
        .map(|i| std::array::from_fn(|lane| f32::from_bits(u32::from_le(planes[lane * count + i]))))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DomainConfig;
    use std::collections::HashMap;

    fn fixture() -> FluidSession {
        let mut session = FluidSession::new();
        session.init_domain(DomainConfig::default()).unwrap();
        session
            .attach_thin_film(ThinFilmConfig {
                resolution: [8, 8],
                ..Default::default()
            })
            .unwrap();
        session
            .attach_shallow_water(ShallowWaterConfig {
                resolution: [8, 8],
                ..Default::default()
            })
            .unwrap();
        session
    }

    #[test]
    fn film_closes_dry_rims_even_at_diagonal_contacts() {
        let cfg = ThinFilmConfig {
            resolution: [8, 8],
            ..Default::default()
        };
        let mut cells = [[0.0; 4]; 64];
        for (u, v) in [(0, 0), (2, 2), (4, 4), (4, 5), (5, 4)] {
            cells[u + 8 * v] = [0.0005, 0.0, -0.0001, 0.7];
        }
        let Surface { mesh, scalars } = cfg.surface(&cells, 1e-6, 1.0);
        assert!(mesh.triangle_count() > 40);
        assert!(scalars[0].1.contains(&0.0005));
        assert!(scalars[1].1.contains(&0.7));
        assert!(scalars.iter().all(|(_, v)| v.len() == mesh.vertex_count()));
        let mut edges = HashMap::new();
        for &[a, b, c] in mesh.indices.as_chunks::<3>().0 {
            for (p, q) in [(a, b), (b, c), (c, a)] {
                assert_ne!(mesh.positions[p as usize], mesh.positions[q as usize]);
                *edges.entry((p, q)).or_insert(0) += 1;
            }
        }
        for (&(a, b), &count) in &edges {
            assert_eq!(count, 1);
            assert_eq!(edges.get(&(b, a)), Some(&1));
        }
        assert!(
            mesh.normals
                .iter()
                .all(|n| (n.iter().map(|c| c * c).sum::<f32>() - 1.0).abs() < 1e-5)
        );
    }

    #[test]
    fn checked_grids_seek_holds_empties_and_deformed_waves_without_a_gpu() {
        let session = fixture();
        let output = Output {
            layers: Some(vec![Layer::ThinFilm, Layer::ShallowWater]),
            preroll: 3,
            stride: 2,
            ..Default::default()
        };
        let mut seq = Sequence::new(&session, 12, 17, output).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let frames: Vec<_> = (0..seq.steps().unwrap())
            .filter_map(|step| seq.frame_at(step))
            .collect();
        assert_eq!(frames, [12, 14, 16]);
        for frame in frames {
            let mut film = [[0.0; 4]; 64];
            if frame != 14 {
                film[frame as usize] = [0.001, 0.0, -0.0002, 0.9];
            }
            let mut waves = [[0.45, 0.0, 0.0, -0.45]; 64];
            waves[frame as usize][0] += 0.02;
            for (layer, cells) in [(Layer::ThinFilm, film), (Layer::ShallowWater, waves)] {
                let header = seq.header(layer, frame).unwrap();
                let bytes = encode_grid(header, &cells).unwrap();
                assert!(decode_grid(header, &bytes[..bytes.len() - 1]).is_err());
                assert!(decode_grid(seq.header(layer, frame + 1).unwrap(), &bytes).is_err());
                assert_eq!(decode_grid(header, &bytes).unwrap(), cells);
                let surface = seq.grid_surface(layer, &cells).unwrap();
                seq.record(root, layer, frame, Some(&surface), &bytes)
                    .unwrap();
            }
        }
        seq.seal(root).unwrap();
        let reopened = Sequence::open(root).unwrap();
        reopened.verify(root, None).unwrap();
        let film = |f| reopened.load(root, Layer::ThinFilm, f).unwrap().mesh;
        assert_ne!(film(17).positions, film(12).positions);
        assert_eq!(film(12).positions, film(13).positions);
        assert!(film(15).is_empty());
        let wave = reopened.load(root, Layer::ShallowWater, 16).unwrap();
        assert_eq!(wave.mesh.vertex_count(), 64);
        assert!(wave.mesh.positions[16][2] > 0.01);
        assert!(wave.scalars[1].1[16] > 0.4);
        assert!(wave.mesh.normals[17][0] > 0.0);
        assert!(reopened.load(root, Layer::Liquid, 12).is_err());
        assert!(reopened.load(root, Layer::ThinFilm, 18).is_err());
        let path = root.join(Layer::ThinFilm.file(14));
        let mut bytes = fs::read(&path).unwrap();
        bytes[16] ^= 1;
        fs::write(&path, bytes).unwrap();
        assert!(reopened.verify(root, None).is_err());
        fs::remove_file(path).unwrap();
        assert!(
            reopened
                .load(root, Layer::ThinFilm, 15)
                .unwrap_err()
                .to_string()
                .contains("0014")
        );
    }

    #[test]
    fn a_partial_take_or_changed_recipe_cannot_be_reused() {
        let mut session = FluidSession::new();
        session.init_domain(DomainConfig::default()).unwrap();
        let mut seq = Sequence::new(&session, 1, 2, Output::default()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for frame in [1, 2] {
            assert!(seq.seal(root).is_err());
            let data = export::write_bfluid_bytes(&BfluidFrame {
                frame,
                ..Default::default()
            })
            .unwrap();
            seq.record(root, Layer::Liquid, frame, Some(&Surface::default()), &data)
                .unwrap();
        }
        seq.seal(root).unwrap();
        let old = Sequence::open(root).unwrap();
        old.verify(root, None).unwrap();
        assert!(old.load(root, Layer::Liquid, 1).unwrap().mesh.is_empty());
        session
            .init_domain(DomainConfig {
                fps: 40.0,
                ..Default::default()
            })
            .unwrap();
        assert_ne!(
            old.recipe,
            Sequence::new(&session, 1, 2, Output::default())
                .unwrap()
                .recipe
        );
        let mut index: Value =
            serde_json::from_slice(&fs::read(root.join(MANIFEST)).unwrap()).unwrap();
        index["sequence"]["fps"] = json!(40);
        fs::write(root.join(MANIFEST), index.to_string()).unwrap();
        assert!(Sequence::open(root).is_err());
    }

    #[test]
    fn invalid_output_selection_fails_before_stepping() {
        let session = fixture();
        for output in [
            Output {
                layers: Some(vec![Layer::Vdb]),
                ..Default::default()
            },
            Output {
                layers: Some(vec![Layer::ThinFilm; 2]),
                ..Default::default()
            },
            Output {
                layers: Some(vec![]),
                ..Default::default()
            },
            Output {
                stride: 0,
                ..Default::default()
            },
            Output {
                preroll: u32::MAX,
                ..Default::default()
            },
        ] {
            assert!(Sequence::new(&session, 1, 3, output).is_err());
        }
    }
}
