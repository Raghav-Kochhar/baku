//! CPU-side export of solved fluid surfaces and spray.
//!
//! Four sinks are implemented here, all strictly validated before a single byte
//! reaches the disk. Every entry point consumes the canonical
//! [`FluidMesh`](crate::mesher::FluidMesh) produced by the GPU mesher, so the
//! exporters never define a second, drifting mesh type:
//!
//! * [`write_bfluid_bytes`] / [`read_bfluid_bytes`] — the compact `.bfluid` frame
//!   container used for deterministic playblast/render caches.
//! * [`write_ply_file`] — binary little-endian `.ply` with position, normal and
//!   velocity vertex properties (Houdini/Blender/Cycles motion-blur ready).
//! * [`write_obj_file`] — ASCII `.obj` with `v`, `vn` and `f` records.
//! * [`to_blender_mesh_payload`] — a zero-disk, in-memory payload matching
//!   Blender 5.3's `ba_mesh_upload` C ABI (flat XYZ vertices, flat face indices,
//!   per-face sizes).
//!
//! # `.bfluid` layout (version 1, all integers and floats little-endian)
//!
//! ```text
//! offset  size  field
//! 0       4     magic b"BFLD"
//! 4       4     format version (1)
//! 8       4     frame index
//! 12      4     vertex count  (n)
//! 16      4     index count   (m, a multiple of 3)
//! 20      4     whitewater count (w)
//! 24      12*n  positions  x, y, z    (f32 per vertex)
//! ...     12*n  normals    nx, ny, nz (f32 per vertex)
//! ...     12*n  velocities vx, vy, vz (f32 per vertex)
//! ...     4*m   indices    u32 triangle indices, all < n
//! ...     48*w  whitewater  [`GpuWhitewater`] records (pos_life, vel_kind, meta)
//! ```
//!
//! The container is deliberately header-counted: the reader derives the exact
//! expected length from the counts with checked arithmetic, rejects truncation
//! and trailing garbage, verifies every float is finite and every index is in
//! bounds, so a corrupt cache can never index out of bounds or allocate from a
//! hostile count.

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;

use crate::error::{FluidError, FluidResult};
use crate::mesher::FluidMesh;
use crate::types::GpuWhitewater;

/// `.bfluid` magic number at byte offset 0.
pub const BFLUID_MAGIC: [u8; 4] = *b"BFLD";
/// `.bfluid` container version understood by this module.
pub const BFLUID_VERSION: u32 = 1;
/// Size of the fixed `.bfluid` header in bytes.
pub const BFLUID_HEADER_LEN: usize = 24;
/// Stride of one whitewater record inside a `.bfluid` payload.
pub const BFLUID_WHITEWATER_STRIDE: usize = 48;

/// Bytes of position/normal/velocity data stored per vertex (3 floats each).
const VERTEX_STRIDE: usize = 36;
/// Bytes of one `u32` triangle index.
const INDEX_STRIDE: usize = 4;

/// Exact "is this exactly 0, 1 or 2" test for the whitewater kind lane.
///
/// Written through `total_cmp` so no float equality lint fires and NaN/Inf are
/// rejected without panicking.
fn whitewater_kind_is_valid(kind: f32) -> bool {
    let rounded = kind as i32;
    (0..=2).contains(&rounded) && kind.total_cmp(&(rounded as f32)).is_eq()
}

/// Shorthand for a geometry/format failure.
fn invalid_geometry<T>(message: impl Into<String>) -> FluidResult<T> {
    Err(FluidError::InvalidGeometry(message.into()))
}

/// A single vectorizable reduction on the hot path; find the bad component
/// for diagnostics only if a column actually contains a NaN or infinity.
pub(crate) fn all_finite(values: &[f32]) -> bool {
    let mut finite = true;
    for &value in values {
        finite &= value.is_finite();
    }
    finite
}

/// Validate a mesher mesh before export.
///
/// Rejects mismatched parallel-array lengths, non-triangle index lists,
/// non-finite positions/normals/velocities and indices that point past the
/// vertex arrays. Every exporter calls this first, so a bad GPU readback fails
/// with a descriptive [`FluidError::InvalidGeometry`] instead of writing garbage.
pub fn validate_mesh(mesh: &FluidMesh) -> FluidResult<()> {
    let vertex_count = mesh.positions.len();
    if mesh.normals.len() != vertex_count {
        return invalid_geometry(format!(
            "mesh has {vertex_count} positions but {} normals",
            mesh.normals.len()
        ));
    }
    if mesh.velocities.len() != vertex_count {
        return invalid_geometry(format!(
            "mesh has {vertex_count} positions but {} velocities",
            mesh.velocities.len()
        ));
    }

    if !mesh.indices.len().is_multiple_of(3) {
        return invalid_geometry(format!(
            "mesh has {} indices, which is not a multiple of 3 (triangles only)",
            mesh.indices.len()
        ));
    }

    for (name, values) in [
        ("position", mesh.positions.as_flattened()),
        ("normal", mesh.normals.as_flattened()),
        ("velocity", mesh.velocities.as_flattened()),
    ] {
        if !all_finite(values) {
            let i = values.iter().position(|v| !v.is_finite()).unwrap();
            return invalid_geometry(format!(
                "mesh vertex {} {name} component {} is not finite ({})",
                i / 3,
                i % 3,
                values[i]
            ));
        }
    }

    if let Some(i) = mesh
        .indices
        .iter()
        .position(|&v| v as usize >= vertex_count)
    {
        return invalid_geometry(format!(
            "mesh triangle {} corner {} indexes vertex {}, but only {vertex_count} vertices exist",
            i / 3,
            i % 3,
            mesh.indices[i]
        ));
    }

    Ok(())
}

/// One exported simulation frame: surface mesh plus surviving spray/foam/bubbles.
#[derive(Debug, Clone, Default)]
pub struct BfluidFrame {
    /// Simulation frame index this payload was extracted from.
    pub frame: u32,
    /// Extracted surface mesh.
    pub mesh: FluidMesh,
    /// Active secondary whitewater particles.
    pub whitewater: Vec<GpuWhitewater>,
}

// ---------------------------------------------------------------------------
// little-endian primitives
// ---------------------------------------------------------------------------

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_f32(out: &mut Vec<u8>, value: f32) {
    out.extend_from_slice(&value.to_le_bytes());
}

/// All .bfluid columns consist of consecutive 32-bit words. Bulk-copying on
/// little-endian hosts avoids a per-component encode/decode loop for every
/// vertex and whitewater particle without changing a byte of the v1 format.
fn push_column<T: bytemuck::Pod>(out: &mut Vec<u8>, items: &[T]) {
    #[cfg(target_endian = "little")]
    out.extend_from_slice(bytemuck::cast_slice(items));
    #[cfg(target_endian = "big")]
    for &word in bytemuck::cast_slice::<T, u32>(items) {
        push_u32(out, word);
    }
}

/// Reject non-finite lanes and unknown whitewater kinds before encoding.
fn validate_whitewater(particles: &[GpuWhitewater]) -> FluidResult<()> {
    for (index, particle) in particles.iter().enumerate() {
        let fields: [(&str, &[f32; 4]); 3] = [
            ("position/lifetime", &particle.pos_life),
            ("velocity/kind", &particle.vel_kind),
            ("metadata", &particle.meta),
        ];
        for (name, lanes) in fields {
            if let Some(lane) = lanes.iter().position(|component| !component.is_finite()) {
                return invalid_geometry(format!(
                    "whitewater particle {index} {name} component {lane} is not finite ({})",
                    lanes[lane]
                ));
            }
        }
        let kind = particle.vel_kind[3];
        if !whitewater_kind_is_valid(kind) {
            return invalid_geometry(format!(
                "whitewater particle {index} has kind {kind}, expected 0 (spray), 1 (foam) or 2 (bubble)"
            ));
        }
    }
    Ok(())
}

/// Exact payload size (excluding the header) for the given counts.
fn bfluid_payload_len(
    vertex_count: u32,
    index_count: u32,
    whitewater_count: u32,
) -> FluidResult<usize> {
    let vertices = (vertex_count as usize)
        .checked_mul(VERTEX_STRIDE)
        .ok_or_else(|| {
            FluidError::InvalidGeometry(".bfluid vertex payload overflows usize".to_string())
        })?;
    let indices = (index_count as usize)
        .checked_mul(INDEX_STRIDE)
        .ok_or_else(|| {
            FluidError::InvalidGeometry(".bfluid index payload overflows usize".to_string())
        })?;
    let whitewater = (whitewater_count as usize)
        .checked_mul(BFLUID_WHITEWATER_STRIDE)
        .ok_or_else(|| {
            FluidError::InvalidGeometry(".bfluid whitewater payload overflows usize".to_string())
        })?;
    vertices
        .checked_add(indices)
        .and_then(|total| total.checked_add(whitewater))
        .ok_or_else(|| {
            FluidError::InvalidGeometry(".bfluid payload size overflows usize".to_string())
        })
}

/// Add the fixed header length to a payload length with overflow checking.
fn bfluid_total_len(payload: usize) -> FluidResult<usize> {
    BFLUID_HEADER_LEN.checked_add(payload).ok_or_else(|| {
        FluidError::InvalidGeometry(".bfluid frame size overflows usize".to_string())
    })
}

// ---------------------------------------------------------------------------
// .bfluid encoding
// ---------------------------------------------------------------------------

/// Serialize one frame into the compact `.bfluid` byte container.
///
/// Rejects oversized counts, non-finite floats, out-of-bounds indices and a
/// non-triangle index list before allocating the output buffer.
pub fn write_bfluid_bytes(frame: &BfluidFrame) -> FluidResult<Vec<u8>> {
    validate_mesh(&frame.mesh)?;
    validate_whitewater(&frame.whitewater)?;

    let vertex_count = u32::try_from(frame.mesh.positions.len()).map_err(|_| {
        FluidError::InvalidGeometry(format!(
            "mesh has {} vertices, more than the .bfluid header can address",
            frame.mesh.positions.len()
        ))
    })?;
    let index_count = u32::try_from(frame.mesh.indices.len()).map_err(|_| {
        FluidError::InvalidGeometry(format!(
            "mesh has {} indices, more than the .bfluid header can address",
            frame.mesh.indices.len()
        ))
    })?;
    let whitewater_count = u32::try_from(frame.whitewater.len()).map_err(|_| {
        FluidError::InvalidGeometry(format!(
            "frame {} has {} whitewater particles, more than the .bfluid header can address",
            frame.frame,
            frame.whitewater.len()
        ))
    })?;

    let payload = bfluid_payload_len(vertex_count, index_count, whitewater_count)?;
    let total = bfluid_total_len(payload)?;

    let mut out: Vec<u8> = Vec::with_capacity(total);
    out.extend_from_slice(&BFLUID_MAGIC);
    push_u32(&mut out, BFLUID_VERSION);
    push_u32(&mut out, frame.frame);
    push_u32(&mut out, vertex_count);
    push_u32(&mut out, index_count);
    push_u32(&mut out, whitewater_count);

    push_column(&mut out, &frame.mesh.positions);
    push_column(&mut out, &frame.mesh.normals);
    push_column(&mut out, &frame.mesh.velocities);
    push_column(&mut out, &frame.mesh.indices);
    push_column(&mut out, &frame.whitewater);

    debug_assert_eq!(out.len(), total);
    Ok(out)
}

/// Cursor over a `.bfluid` payload with bounds-checked little-endian reads.
struct ByteReader<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> ByteReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.offset)
    }

    fn take(&mut self, len: usize) -> FluidResult<&'a [u8]> {
        let end = self.offset.checked_add(len).ok_or_else(|| {
            FluidError::InvalidGeometry(format!(
                ".bfluid payload offset overflows at byte {}",
                self.offset
            ))
        })?;
        let slice = self.bytes.get(self.offset..end).ok_or_else(|| {
            FluidError::InvalidGeometry(format!(
                ".bfluid frame truncated: need {len} bytes at byte {}, only {} remain",
                self.offset,
                self.remaining()
            ))
        })?;
        self.offset = end;
        Ok(slice)
    }

    fn u32(&mut self) -> FluidResult<u32> {
        let bytes = self.take(INDEX_STRIDE)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn column<T: bytemuck::Pod>(&mut self, count: usize) -> FluidResult<Vec<T>> {
        let len = count
            .checked_mul(size_of::<T>())
            .ok_or_else(|| FluidError::InvalidGeometry(".bfluid column size overflow".into()))?;
        let src = self.take(len)?;
        // The byte buffer passed by a caller need not be aligned.
        let mut column = vec![T::zeroed(); count];
        bytemuck::cast_slice_mut(&mut column).copy_from_slice(src);
        #[cfg(target_endian = "big")]
        for word in bytemuck::cast_slice_mut::<T, u32>(&mut column) {
            *word = u32::from_le(*word);
        }
        Ok(column)
    }
}

/// Parse and strictly validate one `.bfluid` frame.
///
/// Every failure mode (bad magic, unknown version, truncated header or payload,
/// trailing bytes, non-finite floats, out-of-range indices, invalid whitewater
/// kind) is reported as [`FluidError::InvalidGeometry`] before any data is used.
pub fn read_bfluid_bytes(bytes: &[u8]) -> FluidResult<BfluidFrame> {
    let mut reader = ByteReader::new(bytes);

    let magic = reader.take(4)?;
    if magic != BFLUID_MAGIC.as_slice() {
        return invalid_geometry(format!(
            "not a .bfluid file: magic {magic:?}, expected {BFLUID_MAGIC:?}"
        ));
    }

    let version = reader.u32()?;
    if version != BFLUID_VERSION {
        return invalid_geometry(format!(
            "unsupported .bfluid version {version}, this build reads version {BFLUID_VERSION}"
        ));
    }

    let frame_index = reader.u32()?;
    let vertex_count_u32 = reader.u32()?;
    let index_count_u32 = reader.u32()?;
    let whitewater_count_u32 = reader.u32()?;

    if !index_count_u32.is_multiple_of(3) {
        return invalid_geometry(format!(
            ".bfluid frame {frame_index} declares {index_count_u32} indices, which is not a multiple of 3"
        ));
    }

    let payload = bfluid_payload_len(vertex_count_u32, index_count_u32, whitewater_count_u32)?;
    let expected = bfluid_total_len(payload)?;
    let actual = bytes.len();
    if actual != expected {
        let problem = if actual < expected {
            "truncated"
        } else {
            "has trailing bytes"
        };
        return invalid_geometry(format!(
            ".bfluid frame {frame_index} {problem}: header {{vertices: {vertex_count_u32}, indices: {index_count_u32}, whitewater: {whitewater_count_u32}}} requires {expected} bytes, found {actual}"
        ));
    }

    let vertex_count = vertex_count_u32 as usize;
    let index_count = index_count_u32 as usize;
    let whitewater_count = whitewater_count_u32 as usize;

    let mesh = FluidMesh {
        positions: reader.column(vertex_count)?,
        normals: reader.column(vertex_count)?,
        velocities: reader.column(vertex_count)?,
        indices: reader.column(index_count)?,
        ..FluidMesh::default()
    };
    validate_mesh(&mesh)?;
    let whitewater = reader.column::<GpuWhitewater>(whitewater_count)?;
    validate_whitewater(&whitewater)?;
    debug_assert_eq!(reader.remaining(), 0);
    Ok(BfluidFrame {
        frame: frame_index,
        mesh,
        whitewater,
    })
}

/// Serialize one frame and write it to `path`, returning the byte count written.
pub fn write_bfluid_file(path: &Path, frame: &BfluidFrame) -> FluidResult<usize> {
    let bytes = write_bfluid_bytes(frame)?;
    fs::write(path, &bytes)?;
    Ok(bytes.len())
}

/// Read, validate and return one `.bfluid` frame from `path`.
pub fn read_bfluid_file(path: &Path) -> FluidResult<BfluidFrame> {
    let bytes = fs::read(path)?;
    read_bfluid_bytes(&bytes)
}

// ---------------------------------------------------------------------------
// .ply (binary little-endian)
// ---------------------------------------------------------------------------

/// Buffered writer that counts the logical bytes handed to it.
struct CountingWriter<W: Write> {
    inner: W,
    written: usize,
}

impl<W: Write> CountingWriter<W> {
    fn new(inner: W) -> Self {
        Self { inner, written: 0 }
    }

    fn written(&self) -> usize {
        self.written
    }
}

impl<W: Write> Write for CountingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let written = self.inner.write(buf)?;
        self.written += written;
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

fn counting_writer(path: &Path) -> FluidResult<CountingWriter<BufWriter<File>>> {
    Ok(CountingWriter::new(BufWriter::new(File::create(path)?)))
}

/// PLY vertex property names in storage order: `x, y, z, nx, ny, nz, vx, vy, vz`.
const PLY_PROPERTIES: [&str; 9] = ["x", "y", "z", "nx", "ny", "nz", "vx", "vy", "vz"];

/// Write a binary little-endian `.ply` with position, normal and velocity vertex
/// properties and triangle faces, returning the byte count written.
///
/// Blender, Houdini and MeshLab read this directly; the velocity property lets
/// Cycles reconstruct motion blur without a sidecar cache.
pub fn write_ply_file(path: &Path, mesh: &FluidMesh) -> FluidResult<usize> {
    write_ply_columns(path, mesh, &[])
}

/// The layered writer also carries the scalar attributes into a PLY sidecar.
pub(crate) fn write_ply_columns(
    path: &Path,
    mesh: &FluidMesh,
    columns: &[(&str, Vec<f32>)],
) -> FluidResult<usize> {
    validate_mesh(mesh)?;

    let vertex_count = u32::try_from(mesh.positions.len()).map_err(|_| {
        FluidError::InvalidGeometry(format!(
            "mesh has {} vertices, more than the .ply header can address",
            mesh.positions.len()
        ))
    })?;
    let triangle_count = mesh.indices.len() / 3;
    let face_count = u32::try_from(triangle_count).map_err(|_| {
        FluidError::InvalidGeometry(format!(
            "mesh has {triangle_count} triangles, more than the .ply header can address"
        ))
    })?;

    let mut header = String::with_capacity(320);
    header.push_str("ply\n");
    header.push_str("format binary_little_endian 1.0\n");
    header.push_str("comment ba-fluid-gpu surface mesh\n");
    header.push_str(&format!("element vertex {vertex_count}\n"));
    for name in PLY_PROPERTIES {
        header.push_str(&format!("property float {name}\n"));
    }
    for (name, values) in columns {
        if values.len() != mesh.vertex_count() || !values.iter().all(|v| v.is_finite()) {
            return invalid_geometry(format!("invalid PLY column {name}"));
        }
        header.push_str(&format!("property float {name}\n"));
    }
    header.push_str(&format!("element face {face_count}\n"));
    header.push_str("property list uchar int vertex_indices\n");
    header.push_str("end_header\n");

    let stride = VERTEX_STRIDE + columns.len() * size_of::<f32>();
    let mut vertex_bytes = Vec::with_capacity(mesh.positions.len().saturating_mul(stride));
    for (i, ((position, normal), velocity)) in mesh
        .positions
        .iter()
        .zip(&mesh.normals)
        .zip(&mesh.velocities)
        .enumerate()
    {
        for lane in [
            position[0],
            position[1],
            position[2],
            normal[0],
            normal[1],
            normal[2],
            velocity[0],
            velocity[1],
            velocity[2],
        ] {
            push_f32(&mut vertex_bytes, lane);
        }
        for (_, values) in columns {
            push_f32(&mut vertex_bytes, values[i]);
        }
    }

    let mut face_bytes = Vec::with_capacity(triangle_count.saturating_mul(13));
    for corners in mesh.indices.as_chunks::<3>().0 {
        face_bytes.push(3u8);
        for &index in corners {
            let index = i32::try_from(index).map_err(|_| {
                FluidError::InvalidGeometry(format!(
                    "vertex index {index} does not fit the .ply signed 32-bit face layout"
                ))
            })?;
            face_bytes.extend_from_slice(&index.to_le_bytes());
        }
    }

    let mut writer = counting_writer(path)?;
    writer.write_all(header.as_bytes())?;
    writer.write_all(&vertex_bytes)?;
    writer.write_all(&face_bytes)?;
    writer.flush()?;
    Ok(writer.written())
}

// ---------------------------------------------------------------------------
// .obj (ASCII)
// ---------------------------------------------------------------------------

/// Write an ASCII `.obj` with `v`, `vn` and triangle `f` records, returning the
/// byte count written.
///
/// Normals are emitted one-to-one with vertices and referenced with `v//vn`, so
/// importers that split on smoothing groups still get the solver normals.
pub fn write_obj_file(path: &Path, mesh: &FluidMesh) -> FluidResult<usize> {
    validate_mesh(mesh)?;

    let mut writer = counting_writer(path)?;
    writer.write_all(b"# ba-fluid-gpu surface mesh\n")?;
    writer.write_all(
        format!(
            "# {} vertices, {} triangles\n",
            mesh.vertex_count(),
            mesh.triangle_count()
        )
        .as_bytes(),
    )?;

    for [x, y, z] in &mesh.positions {
        writeln!(writer, "v {x:.6} {y:.6} {z:.6}")?;
    }
    for [x, y, z] in &mesh.normals {
        writeln!(writer, "vn {x:.6} {y:.6} {z:.6}")?;
    }
    for corners in mesh.indices.as_chunks::<3>().0 {
        let a = corners[0] + 1;
        let b = corners[1] + 1;
        let c = corners[2] + 1;
        writeln!(writer, "f {a}//{a} {b}//{b} {c}//{c}")?;
    }

    writer.flush()?;
    Ok(writer.written())
}

// ---------------------------------------------------------------------------
// Blender in-memory handoff
// ---------------------------------------------------------------------------

/// Zero-disk mesh payload matching Blender 5.3's `ba_mesh_upload` C ABI.
///
/// `verts_xyz` is a flat XYZ triple list, `face_verts` concatenates the 0-based
/// vertex indices of every face and `face_sizes` gives each face's loop count
/// (3 for these triangle meshes). Nothing is written to disk: the daemon hands
/// the vectors straight to the Blender bridge.
#[derive(Debug, Clone, Default)]
pub struct BlenderMeshPayload {
    /// Flat XYZ triples: `[x0, y0, z0, x1, y1, z1, ...]`.
    pub verts_xyz: Vec<f32>,
    /// Concatenated 0-based vertex indices for every face.
    pub face_verts: Vec<i32>,
    /// Number of vertices in each face (always 3 for this module).
    pub face_sizes: Vec<i32>,
    /// Shade smooth across the surface when Blender builds the mesh.
    pub smooth: bool,
}

impl BlenderMeshPayload {
    /// Number of vertices in the payload.
    pub fn vertex_count(&self) -> usize {
        self.verts_xyz.len() / 3
    }

    /// Number of faces in the payload.
    pub fn polygon_count(&self) -> usize {
        self.face_sizes.len()
    }

    /// True when the payload has no faces to hand to Blender.
    pub fn is_empty(&self) -> bool {
        self.face_sizes.is_empty()
    }
}

/// Convert a solved triangle mesh into Blender's in-memory upload payload.
///
/// Returns [`FluidError::InvalidGeometry`] for mismatched parallel arrays,
/// non-finite vertices, non-triangle index lists, out-of-bounds indices or
/// vertices that do not fit Blender's signed 32-bit face layout.
pub fn to_blender_mesh_payload(mesh: &FluidMesh, smooth: bool) -> FluidResult<BlenderMeshPayload> {
    validate_mesh(mesh)?;

    let mut verts_xyz = Vec::with_capacity(mesh.positions.len().saturating_mul(3));
    for position in &mesh.positions {
        verts_xyz.extend_from_slice(position);
    }

    let mut face_verts = Vec::with_capacity(mesh.indices.len());
    for &index in &mesh.indices {
        let signed = i32::try_from(index).map_err(|_| {
            FluidError::InvalidGeometry(format!(
                "vertex index {index} does not fit Blender's signed 32-bit face layout"
            ))
        })?;
        face_verts.push(signed);
    }

    let face_sizes = vec![3i32; mesh.indices.len() / 3];

    Ok(BlenderMeshPayload {
        verts_xyz,
        face_verts,
        face_sizes,
        smooth,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quad() -> FluidMesh {
        FluidMesh {
            positions: vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [1.0, 1.0, 0.0],
                [0.0, 1.0, 0.0],
            ],
            normals: vec![[0.0, 0.0, 1.0]; 4],
            velocities: vec![
                [0.1, 0.0, 0.0],
                [0.2, 0.0, 0.0],
                [0.3, 0.0, 0.0],
                [0.4, 0.0, 0.0],
            ],
            indices: vec![0, 1, 2, 0, 2, 3],
            ..FluidMesh::default()
        }
    }

    fn spray() -> Vec<GpuWhitewater> {
        vec![
            GpuWhitewater {
                pos_life: [0.5, 0.75, 0.25, 1.5],
                vel_kind: [0.0, 1.0, 0.0, 0.0],
                meta: [0.02, 2.0, 0.5, 0.0],
            },
            GpuWhitewater {
                pos_life: [1.5, 2.75, -0.25, 0.25],
                vel_kind: [-1.0, 0.5, 2.0, 1.0],
                meta: [0.01, 1.0, 0.25, 0.0],
            },
        ]
    }

    fn sample_frame() -> BfluidFrame {
        BfluidFrame {
            frame: 4242,
            mesh: quad(),
            whitewater: spray(),
        }
    }

    struct Offsets {
        normals: usize,
        velocities: usize,
        indices: usize,
        whitewater: usize,
    }

    fn offsets(vertex_count: usize, index_count: usize) -> Offsets {
        let positions = BFLUID_HEADER_LEN;
        let normals = positions + vertex_count * 12;
        let velocities = normals + vertex_count * 12;
        let indices = velocities + vertex_count * 12;
        let whitewater = indices + index_count * 4;
        Offsets {
            normals,
            velocities,
            indices,
            whitewater,
        }
    }

    fn f32_at(bytes: &[u8], offset: usize) -> f32 {
        f32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("4 bytes"))
    }

    fn u32_at(bytes: &[u8], offset: usize) -> u32 {
        u32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("4 bytes"))
    }

    fn i32_at(bytes: &[u8], offset: usize) -> i32 {
        i32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("4 bytes"))
    }

    fn is_invalid_geometry<T>(result: FluidResult<T>) -> bool {
        matches!(result, Err(FluidError::InvalidGeometry(_)))
    }

    #[test]
    fn bfluid_roundtrip_preserves_every_field() {
        let frame = sample_frame();
        let bytes = write_bfluid_bytes(&frame).expect("encode");
        let layout = offsets(4, 6);

        assert_eq!(
            bytes.len(),
            layout.whitewater + 2 * BFLUID_WHITEWATER_STRIDE
        );
        assert_eq!(bytes.len(), BFLUID_HEADER_LEN + 4 * 36 + 6 * 4 + 2 * 48);

        assert_eq!(&bytes[0..4], b"BFLD");
        assert_eq!(u32_at(&bytes, 4), BFLUID_VERSION);
        assert_eq!(u32_at(&bytes, 8), 4242);
        assert_eq!(u32_at(&bytes, 12), 4);
        assert_eq!(u32_at(&bytes, 16), 6);
        assert_eq!(u32_at(&bytes, 20), 2);

        assert_eq!(f32_at(&bytes, BFLUID_HEADER_LEN), 0.0);
        assert_eq!(f32_at(&bytes, BFLUID_HEADER_LEN + 4), 0.0);
        assert_eq!(f32_at(&bytes, layout.normals + 8), 1.0);
        assert_eq!(f32_at(&bytes, layout.velocities), 0.1);
        assert_eq!(u32_at(&bytes, layout.indices + 4), 1);
        assert_eq!(f32_at(&bytes, layout.whitewater + 12), 1.5);
        assert_eq!(u32_at(&bytes, layout.whitewater + 16), 0);

        let decoded = read_bfluid_bytes(&bytes).expect("decode");
        assert_eq!(decoded.frame, 4242);
        assert_eq!(decoded.mesh.indices, vec![0, 1, 2, 0, 2, 3]);
        assert_eq!(decoded.mesh.positions, frame.mesh.positions);
        assert_eq!(decoded.mesh.normals, frame.mesh.normals);
        assert_eq!(decoded.mesh.velocities, frame.mesh.velocities);
        assert_eq!(decoded.whitewater.len(), 2);
        for (actual, expected) in decoded.whitewater.iter().zip(&frame.whitewater) {
            assert_eq!(actual.pos_life, expected.pos_life);
            assert_eq!(actual.vel_kind, expected.vel_kind);
            assert_eq!(actual.meta, expected.meta);
        }
        assert_eq!(decoded.mesh.vertex_count(), 4);
        assert_eq!(decoded.mesh.triangle_count(), 2);
        assert!(!decoded.mesh.is_empty());
    }

    #[test]
    fn bfluid_empty_frame_roundtrips() {
        let bytes = write_bfluid_bytes(&BfluidFrame::default()).expect("encode");
        assert_eq!(bytes.len(), BFLUID_HEADER_LEN);
        let decoded = read_bfluid_bytes(&bytes).expect("decode");
        assert_eq!(decoded.frame, 0);
        assert!(decoded.mesh.positions.is_empty());
        assert!(decoded.mesh.indices.is_empty());
        assert!(decoded.whitewater.is_empty());
        assert!(decoded.mesh.is_empty());
    }

    #[test]
    fn bfluid_rejects_bad_magic() {
        let mut bytes = write_bfluid_bytes(&sample_frame()).expect("encode");
        bytes[0] = b'X';
        assert!(is_invalid_geometry(read_bfluid_bytes(&bytes)));
    }

    #[test]
    fn bfluid_rejects_unknown_version() {
        let mut bytes = write_bfluid_bytes(&sample_frame()).expect("encode");
        bytes[4..8].copy_from_slice(&(BFLUID_VERSION + 1).to_le_bytes());
        assert!(is_invalid_geometry(read_bfluid_bytes(&bytes)));
    }

    #[test]
    fn bfluid_rejects_every_truncation() {
        let bytes = write_bfluid_bytes(&sample_frame()).expect("encode");
        for cut in 0..bytes.len() {
            assert!(
                is_invalid_geometry(read_bfluid_bytes(&bytes[..cut])),
                "prefix of {cut} bytes must be rejected"
            );
        }
    }

    #[test]
    fn bfluid_rejects_trailing_bytes() {
        let mut bytes = write_bfluid_bytes(&sample_frame()).expect("encode");
        bytes.push(0);
        assert!(is_invalid_geometry(read_bfluid_bytes(&bytes)));
    }

    #[test]
    fn bfluid_rejects_non_finite_vertices_on_write() {
        let mut frame = sample_frame();
        frame.mesh.positions[1][1] = f32::NAN;
        assert!(is_invalid_geometry(write_bfluid_bytes(&frame)));

        let mut frame = sample_frame();
        frame.mesh.normals[0][2] = f32::INFINITY;
        assert!(is_invalid_geometry(write_bfluid_bytes(&frame)));

        let mut frame = sample_frame();
        frame.mesh.velocities[3][0] = f32::NEG_INFINITY;
        assert!(is_invalid_geometry(write_bfluid_bytes(&frame)));

        let mut frame = sample_frame();
        frame.whitewater[0].meta[0] = f32::NEG_INFINITY;
        assert!(is_invalid_geometry(write_bfluid_bytes(&frame)));
    }

    #[test]
    fn bfluid_rejects_non_finite_payload_floats() {
        let layout = offsets(4, 6);

        let mut bytes = write_bfluid_bytes(&sample_frame()).expect("encode");
        bytes[BFLUID_HEADER_LEN..BFLUID_HEADER_LEN + 4].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(is_invalid_geometry(read_bfluid_bytes(&bytes)));

        let mut bytes = write_bfluid_bytes(&sample_frame()).expect("encode");
        bytes[layout.normals..layout.normals + 4].copy_from_slice(&f32::INFINITY.to_le_bytes());
        assert!(is_invalid_geometry(read_bfluid_bytes(&bytes)));

        let mut bytes = write_bfluid_bytes(&sample_frame()).expect("encode");
        bytes[layout.velocities..layout.velocities + 4]
            .copy_from_slice(&f32::NEG_INFINITY.to_le_bytes());
        assert!(is_invalid_geometry(read_bfluid_bytes(&bytes)));
    }

    #[test]
    fn bfluid_rejects_mismatched_parallel_arrays_on_write() {
        let mut frame = sample_frame();
        frame.mesh.normals.pop();
        assert!(is_invalid_geometry(write_bfluid_bytes(&frame)));

        let mut frame = sample_frame();
        frame.mesh.velocities.clear();
        assert!(is_invalid_geometry(write_bfluid_bytes(&frame)));
    }

    #[test]
    fn bfluid_rejects_out_of_bounds_index_on_write() {
        let mut frame = sample_frame();
        frame.mesh.indices[4] = 4;
        assert!(is_invalid_geometry(write_bfluid_bytes(&frame)));
    }

    #[test]
    fn bfluid_rejects_out_of_bounds_index_in_bytes() {
        let mut bytes = write_bfluid_bytes(&sample_frame()).expect("encode");
        let layout = offsets(4, 6);
        bytes[layout.indices..layout.indices + 4].copy_from_slice(&4u32.to_le_bytes());
        assert!(is_invalid_geometry(read_bfluid_bytes(&bytes)));
    }

    #[test]
    fn bfluid_rejects_non_triangle_index_count() {
        let mut bytes = write_bfluid_bytes(&sample_frame()).expect("encode");
        let layout = offsets(4, 6);
        bytes[16..20].copy_from_slice(&4u32.to_le_bytes());
        bytes.truncate(layout.indices + 4 * 4);
        assert!(is_invalid_geometry(read_bfluid_bytes(&bytes)));
    }

    #[test]
    fn bfluid_rejects_hostile_counts_without_allocating() {
        let mut bytes = vec![0u8; BFLUID_HEADER_LEN];
        bytes[0..4].copy_from_slice(&BFLUID_MAGIC);
        bytes[4..8].copy_from_slice(&BFLUID_VERSION.to_le_bytes());
        bytes[8..12].copy_from_slice(&7u32.to_le_bytes());
        bytes[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        bytes[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        bytes[20..24].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(is_invalid_geometry(read_bfluid_bytes(&bytes)));
    }

    #[test]
    fn whitewater_kind_validation_accepts_only_spray_foam_bubble() {
        assert!(whitewater_kind_is_valid(0.0));
        assert!(whitewater_kind_is_valid(1.0));
        assert!(whitewater_kind_is_valid(2.0));
        for kind in [
            -0.5,
            1.5,
            2.5,
            3.0,
            -1.0,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
        ] {
            assert!(
                !whitewater_kind_is_valid(kind),
                "kind {kind} must be rejected"
            );
        }
    }

    #[test]
    fn bfluid_rejects_invalid_whitewater_kind() {
        let mut frame = sample_frame();
        frame.whitewater[0].vel_kind[3] = 7.0;
        assert!(is_invalid_geometry(write_bfluid_bytes(&frame)));

        let mut frame = sample_frame();
        frame.whitewater[1].vel_kind[3] = 1.5;
        assert!(is_invalid_geometry(write_bfluid_bytes(&frame)));

        let mut bytes = write_bfluid_bytes(&sample_frame()).expect("encode");
        let layout = offsets(4, 6);
        bytes[layout.whitewater + 28..layout.whitewater + 32]
            .copy_from_slice(&3.0f32.to_le_bytes());
        assert!(is_invalid_geometry(read_bfluid_bytes(&bytes)));
    }

    #[test]
    fn bfluid_file_roundtrip_matches_bytes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("frame_0042.bfluid");
        let frame = sample_frame();
        let expected = write_bfluid_bytes(&frame).expect("encode");

        let written = write_bfluid_file(&path, &frame).expect("write");
        assert_eq!(written, expected.len());
        assert_eq!(std::fs::read(&path).expect("read bytes"), expected);

        let decoded = read_bfluid_file(&path).expect("read frame");
        assert_eq!(decoded.frame, frame.frame);
        assert_eq!(decoded.mesh.indices, frame.mesh.indices);
        assert_eq!(decoded.mesh.positions, frame.mesh.positions);
        assert_eq!(decoded.whitewater.len(), frame.whitewater.len());
    }

    #[test]
    fn bfluid_write_failure_does_not_create_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("broken.bfluid");
        let mut frame = sample_frame();
        frame.mesh.indices[0] = 99;
        assert!(is_invalid_geometry(write_bfluid_file(&path, &frame)));
        assert!(!path.exists());
    }

    #[test]
    fn bfluid_read_missing_file_reports_io_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("absent.bfluid");
        assert!(matches!(read_bfluid_file(&path), Err(FluidError::Io(_))));
    }

    #[test]
    fn bfluid_rejects_truncated_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("truncated.bfluid");
        write_bfluid_file(&path, &sample_frame()).expect("write");
        let mut bytes = std::fs::read(&path).expect("read bytes");
        bytes.truncate(bytes.len() - 8);
        std::fs::write(&path, &bytes).expect("rewrite");
        assert!(is_invalid_geometry(read_bfluid_file(&path)));
    }

    #[test]
    fn ply_writes_documented_header_and_payload() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mesh.ply");
        let written = write_ply_file(&path, &quad()).expect("write ply");
        let bytes = std::fs::read(&path).expect("read ply");
        assert_eq!(written, bytes.len());

        let header_end = bytes
            .windows(11)
            .position(|window| window == b"end_header\n")
            .expect("header terminator")
            + 11;
        let header = std::str::from_utf8(&bytes[..header_end]).expect("utf8 header");
        assert!(header.starts_with("ply\nformat binary_little_endian 1.0\n"));
        assert!(header.contains("element vertex 4\n"));
        assert!(header.contains("element face 2\n"));
        assert!(header.contains("property list uchar int vertex_indices\n"));
        for name in PLY_PROPERTIES {
            assert!(
                header.contains(&format!("property float {name}\n")),
                "missing {name} property"
            );
        }

        let body = &bytes[header_end..];
        assert_eq!(body.len(), 4 * 36 + 2 * 13);
        let floats: Vec<f32> = body[..36]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| f32::from_le_bytes(*chunk))
            .collect();
        assert_eq!(floats, vec![0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.1, 0.0, 0.0]);

        let second_face = 4 * 36 + 13;
        assert_eq!(body[4 * 36], 3);
        assert_eq!(i32_at(body, 4 * 36 + 1), 0);
        assert_eq!(i32_at(body, 4 * 36 + 5), 1);
        assert_eq!(i32_at(body, 4 * 36 + 9), 2);
        assert_eq!(body[second_face], 3);
        assert_eq!(i32_at(body, second_face + 1), 0);
        assert_eq!(i32_at(body, second_face + 5), 2);
        assert_eq!(i32_at(body, second_face + 9), 3);
    }

    #[test]
    fn ply_empty_mesh_writes_header_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("empty.ply");
        let written = write_ply_file(&path, &FluidMesh::default()).expect("write ply");
        let bytes = std::fs::read(&path).expect("read ply");
        assert_eq!(written, bytes.len());
        let header = std::str::from_utf8(&bytes).expect("utf8 header");
        assert!(header.starts_with("ply\n"));
        assert!(header.contains("element vertex 0\n"));
        assert!(header.contains("element face 0\n"));
        assert!(header.ends_with("end_header\n"));
    }

    #[test]
    fn ply_rejects_invalid_mesh() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("bad.ply");

        let mut mesh = quad();
        mesh.indices = vec![0, 1, 2, 9];
        assert!(is_invalid_geometry(write_ply_file(&path, &mesh)));

        let mut mesh = quad();
        mesh.normals[2][0] = f32::NAN;
        assert!(is_invalid_geometry(write_ply_file(&path, &mesh)));
        assert!(!path.exists());
    }

    #[test]
    fn obj_writes_v_vn_and_f_records() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mesh.obj");
        let written = write_obj_file(&path, &quad()).expect("write obj");
        let bytes = std::fs::read(&path).expect("read obj");
        assert_eq!(written, bytes.len());
        let text = String::from_utf8(bytes).expect("utf8 obj");

        let v_lines: Vec<&str> = text.lines().filter(|line| line.starts_with("v ")).collect();
        let vn_lines: Vec<&str> = text
            .lines()
            .filter(|line| line.starts_with("vn "))
            .collect();
        let f_lines: Vec<&str> = text.lines().filter(|line| line.starts_with("f ")).collect();
        assert_eq!(v_lines.len(), 4);
        assert_eq!(vn_lines.len(), 4);
        assert_eq!(f_lines.len(), 2);
        assert_eq!(v_lines[0], "v 0.000000 0.000000 0.000000");
        assert_eq!(v_lines[3], "v 0.000000 1.000000 0.000000");
        assert_eq!(vn_lines[0], "vn 0.000000 0.000000 1.000000");
        assert_eq!(f_lines[0], "f 1//1 2//2 3//3");
        assert_eq!(f_lines[1], "f 1//1 3//3 4//4");
    }

    #[test]
    fn obj_empty_mesh_has_no_geometry_records() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("empty.obj");
        let written = write_obj_file(&path, &FluidMesh::default()).expect("write obj");
        let bytes = std::fs::read(&path).expect("read obj");
        assert_eq!(written, bytes.len());
        let text = String::from_utf8(bytes).expect("utf8 obj");
        assert!(!text.lines().any(|line| line.starts_with("v ")));
        assert!(!text.lines().any(|line| line.starts_with("vn ")));
        assert!(!text.lines().any(|line| line.starts_with("f ")));
        assert!(text.starts_with("# ba-fluid-gpu surface mesh\n"));
    }

    #[test]
    fn blender_payload_is_flat_and_triangulated() {
        let payload = to_blender_mesh_payload(&quad(), true).expect("payload");
        assert_eq!(payload.verts_xyz.len(), 12);
        assert_eq!(payload.verts_xyz[..3], [0.0, 0.0, 0.0]);
        assert_eq!(payload.verts_xyz[9..12], [0.0, 1.0, 0.0]);
        assert_eq!(payload.face_verts, vec![0, 1, 2, 0, 2, 3]);
        assert_eq!(payload.face_sizes, vec![3, 3]);
        assert!(payload.smooth);
        assert_eq!(payload.vertex_count(), 4);
        assert_eq!(payload.polygon_count(), 2);
        assert!(!payload.is_empty());

        let flat = to_blender_mesh_payload(&quad(), false).expect("payload");
        assert!(!flat.smooth);
    }

    #[test]
    fn blender_payload_default_is_empty() {
        let payload = BlenderMeshPayload::default();
        assert!(payload.verts_xyz.is_empty());
        assert!(payload.face_verts.is_empty());
        assert!(payload.face_sizes.is_empty());
        assert!(!payload.smooth);
        assert!(payload.is_empty());
        assert_eq!(payload.vertex_count(), 0);
        assert_eq!(payload.polygon_count(), 0);
    }

    #[test]
    fn blender_payload_rejects_invalid_mesh() {
        let mut mesh = quad();
        mesh.indices = vec![0, 1, 2, 7];
        assert!(is_invalid_geometry(to_blender_mesh_payload(&mesh, true)));

        let mut mesh = quad();
        mesh.positions[0][0] = f32::INFINITY;
        assert!(is_invalid_geometry(to_blender_mesh_payload(&mesh, true)));

        let mut mesh = quad();
        mesh.indices.pop();
        assert!(is_invalid_geometry(to_blender_mesh_payload(&mesh, true)));
    }

    #[test]
    fn mesh_validation_accepts_a_well_formed_quad() {
        let mesh = quad();
        validate_mesh(&mesh).expect("quad is valid");
        assert_eq!(mesh.vertex_count(), 4);
        assert_eq!(mesh.triangle_count(), 2);
        assert!(!mesh.is_empty());
    }

    #[test]
    fn mesh_validation_rejects_non_finite_and_oob_data() {
        let mut mesh = quad();
        mesh.indices = vec![0, 1, 2, 3];
        assert!(is_invalid_geometry(validate_mesh(&mesh)));

        let mut mesh = quad();
        mesh.indices = vec![0, 1, 5];
        assert!(is_invalid_geometry(validate_mesh(&mesh)));

        let mut mesh = quad();
        mesh.velocities[3][1] = f32::NAN;
        assert!(is_invalid_geometry(validate_mesh(&mesh)));

        let mut mesh = quad();
        mesh.normals.truncate(2);
        assert!(is_invalid_geometry(validate_mesh(&mesh)));
    }

    #[test]
    fn bfluid_offsets_match_documented_layout() {
        let layout = offsets(4, 6);
        assert_eq!(layout.normals, BFLUID_HEADER_LEN + 48);
        assert_eq!(layout.velocities, BFLUID_HEADER_LEN + 96);
        assert_eq!(layout.indices, BFLUID_HEADER_LEN + 144);
        assert_eq!(layout.whitewater, layout.indices + 24);
        assert_eq!(
            bfluid_payload_len(4, 6, 2).expect("payload"),
            4 * 36 + 6 * 4 + 2 * 48
        );
        assert_eq!(bfluid_total_len(0).expect("total"), BFLUID_HEADER_LEN);
    }
}
