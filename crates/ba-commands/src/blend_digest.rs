//! Content digest of the live scene, for the per-shot contact-sheet tile cache.
//!
//! The scene is saved as an exact copy kept in memory (uncompressed, `ba_file_save_exact_to`)
//! and its bytes are parsed here: blocks are grouped per datablock (an ID block plus the DATA blocks after it) and
//! every datablock is hashed byte for byte with its SDNA, so anything Blender saves is
//! covered (animation, drivers, node values, materials, world, render and colour settings,
//! modifiers, packed files) without listing properties. Pointer members (found through the
//! file's SDNA) are hashed as what they point at, not as saved addresses: a block of the same
//! datablock by its position, another datablock by its name (a linked one with its library's,
//! as it shares its name with its override), anything unsaved as null (which is what reading
//! the file gives). IDProperty groups are hashed with their members in any
//! order (renders re-register add-on properties and reorder them).
//! Fields that only cache evaluation results (Object.base_flag/base_local_view_bits, driver
//! curval, the texture-space "evaluated" bit and auto texture-space bounds) are masked, and path
//! members Blender's `clean_paths()` normalizes on load hash `\` and `/` as one separator (`/`),
//! so an unchanged scene hashes the same on every save and across recovery loads.
//!
//! What is left out of the global hash, and why:
//! - UI datablocks (window manager, screens, workspaces): they never reach a render.
//! - Scene.camera, Scene.markers (and the TimelineMarker blocks), Scene.r.cfra/subframe:
//!   renders switch scene.camera through markers and restore the frame; the shot key
//!   carries the camera and frames itself. Scene.r.pic (the output path) never shows in a
//!   render.
//! - Isolated shot cameras: a camera object nothing else points at (no children, constraint,
//!   driver, modifier or node references; not in a collection that is instanced or used by
//!   anything but its parent collections and scenes; its name in no scripted driver
//!   expression), together with camera data and actions used only by such cameras. Each one
//!   gets its own digest, so editing one shot's camera keeps the other shots' tiles.
//!
//! Two strengths share this canonical form. The caches keep the 64-bit `DefaultHasher` digests
//! above: cheap, and only ever compared with themselves. A whole take's persistent identity
//! (`sequence_digest`) hashes the same canonical bytes with SHA-256, keeps scene routing
//! (camera, markers including the timeline markers that switch cameras, frame), every camera
//! and every render setting, and writes each reference and nested IDProperty group in full
//! (names, ordinals, 32-byte digests) instead of a 64-bit hash, so the value can be persisted
//! and compared across saves, runs and machines. The requested frame and the output path are
//! left out: they belong to the request, not to what it shows.

use blender_sys::ExactSave;
use sha2::{Digest as _, Sha256};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{DefaultHasher, Hasher};

/// Datablocks whose content never reaches a render (window manager, screens, workspaces).
const UI_CODES: [&[u8; 2]; 3] = [b"WM", b"SR", b"WS"];
/// Structs that only express membership (view-layer bases, collection contents, markers).
const MEMBERSHIP_STRUCTS: [&str; 5] = [
    "Base",
    "CollectionObject",
    "CollectionChild",
    "LayerCollection",
    "TimeMarker",
];
/// Structs whose presence means a render can depend on caches or media outside the .blend
/// or on evaluation history (physics point caches, geometry-node bakes, sequencer strips).
const UNCACHEABLE_STRUCTS: [(&str, &str); 3] = [
    ("PointCache", "physics or particle point caches"),
    ("NodesModifierBake", "geometry-node bakes"),
    ("Strip", "video sequencer strips"),
];
/// Geometry Nodes can depend on simulation history, bake files, or paths
/// resolved at evaluation time. An Import socket can be linked or animated;
/// even a packed .blend cannot seal the bytes it will read.
fn unsealed_node(name: &[u8]) -> bool {
    name.starts_with(b"GeometryNodeImport")
        || matches!(name, b"GeometryNodeSimulationOutput" | b"GeometryNodeBake")
}
const ID_FLAG_EMBEDDED_DATA: u16 = 1 << 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraDigest {
    /// True when the camera's datablocks are hashed into `local` instead of the global hash.
    pub isolated: bool,
    /// Hash of the camera's own datablocks (0 when not isolated).
    pub local: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneDigest {
    /// Hash of every render-relevant datablock outside the isolated cameras.
    pub global: u64,
    /// Per requested camera object name.
    pub cameras: BTreeMap<String, CameraDigest>,
    /// Why tiles of this scene must not be cached, if they must not.
    pub uncacheable: Option<String>,
    /// Number of datablocks hashed (global + local).
    pub datablocks: usize,
}

#[derive(PartialEq)]
struct Block<'a> {
    code: [u8; 4],
    sdna: usize,
    old: u64,
    nr: usize,
    data: Cow<'a, [u8]>,
}

struct SdnaStruct {
    type_index: usize,
    /// (type index, member name) in declaration order.
    members: Vec<(usize, String)>,
}

struct Sdna {
    types: Vec<String>,
    type_sizes: Vec<usize>,
    structs: Vec<SdnaStruct>,
    struct_by_type: HashMap<String, usize>,
}

fn read_u16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}
fn read_u32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}
fn read_u64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

fn read_names(b: &[u8], pos: &mut usize, tag: &[u8; 4]) -> Option<Vec<String>> {
    if b.get(*pos..*pos + 4)? != tag {
        return None;
    }
    let count = read_u32(b, *pos + 4)? as usize;
    *pos += 8;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let len = b.get(*pos..)?.iter().position(|c| *c == 0)?;
        out.push(String::from_utf8_lossy(&b[*pos..*pos + len]).into_owned());
        *pos += len + 1;
    }
    *pos = pos.next_multiple_of(4);
    Some(out)
}

impl Sdna {
    fn parse(b: &[u8]) -> Option<Self> {
        if b.get(0..4)? != b"SDNA" {
            return None;
        }
        let mut pos = 4;
        let names = read_names(b, &mut pos, b"NAME")?;
        let types = read_names(b, &mut pos, b"TYPE")?;
        if b.get(pos..pos + 4)? != b"TLEN" {
            return None;
        }
        pos += 4;
        let mut type_sizes = Vec::with_capacity(types.len());
        for i in 0..types.len() {
            type_sizes.push(read_u16(b, pos + 2 * i)? as usize);
        }
        pos = (pos + 2 * types.len()).next_multiple_of(4);
        if b.get(pos..pos + 4)? != b"STRC" {
            return None;
        }
        let count = read_u32(b, pos + 4)? as usize;
        pos += 8;
        let mut structs = Vec::with_capacity(count);
        let mut struct_by_type = HashMap::new();
        for index in 0..count {
            let type_index = read_u16(b, pos)? as usize;
            let member_count = read_u16(b, pos + 2)? as usize;
            pos += 4;
            let mut members = Vec::with_capacity(member_count);
            for _ in 0..member_count {
                let t = read_u16(b, pos)? as usize;
                let n = read_u16(b, pos + 2)? as usize;
                members.push((t, names.get(n)?.clone()));
                pos += 4;
            }
            struct_by_type.insert(types.get(type_index)?.clone(), index);
            structs.push(SdnaStruct {
                type_index,
                members,
            });
        }
        Some(Self {
            types,
            type_sizes,
            structs,
            struct_by_type,
        })
    }

    fn struct_name(&self, sdna: usize) -> &str {
        self.structs
            .get(sdna)
            .and_then(|s| self.types.get(s.type_index))
            .map_or("", String::as_str)
    }

    /// Size of one member: pointers are 8 bytes, arrays multiply.
    fn member_size(&self, type_index: usize, name: &str) -> usize {
        let count: usize = name
            .split('[')
            .skip(1)
            .filter_map(|part| part.split(']').next()?.parse::<usize>().ok())
            .product();
        let unit = if name.starts_with('*') || name.starts_with('(') {
            8
        } else {
            self.type_sizes.get(type_index).copied().unwrap_or(0)
        };
        unit * count.max(1)
    }

    /// Byte offset and size of a (nested) member, e.g. `["r", "cfra"]` in Scene.
    fn member(&self, struct_type: &str, path: &[&str]) -> Option<(usize, usize)> {
        let mut st = &self.structs[*self.struct_by_type.get(struct_type)?];
        let mut base = 0;
        for (depth, want) in path.iter().enumerate() {
            let mut offset = 0;
            let mut found = None;
            for (t, name) in &st.members {
                let bare = name.trim_start_matches('*').split('[').next().unwrap_or("");
                let size = self.member_size(*t, name);
                if bare == *want {
                    found = Some((*t, offset, size, name.starts_with('*')));
                    break;
                }
                offset += size;
            }
            let (t, offset, size, is_ptr) = found?;
            base += offset;
            if depth + 1 == path.len() {
                return Some((base, size));
            }
            if is_ptr {
                return None;
            }
            st = &self.structs[*self.struct_by_type.get(self.types.get(t)?)?];
        }
        None
    }

    fn struct_size(&self, struct_type: &str) -> Option<usize> {
        let index = *self.struct_by_type.get(struct_type)?;
        self.type_sizes.get(self.structs[index].type_index).copied()
    }
}

fn parse_blocks<'a>(bytes: &'a ExactSave<'_>) -> Result<Vec<Block<'a>>, String> {
    let file = bytes.get(0..17).ok_or("not a .blend file")?;
    if &file[..7] != b"BLENDER" {
        return Err("not a .blend file".into());
    }
    // Legacy header "BLENDER-v###" (8-byte pointers, little endian) with SmallBHead8, or the
    // 5.x header "BLENDER17-01v####" with LargeBHead8.
    let (mut pos, large) = match file[7] {
        b'-' if file[8] == b'v' => (12, false),
        b'1' if &file[7..13] == b"17-01v" => (17, true),
        _ => return Err("unsupported .blend header (needs 64-bit little endian)".into()),
    };
    let mut blocks = Vec::new();
    let head = if large { 32 } else { 24 };
    loop {
        let h = bytes.get(pos..pos + head).ok_or("truncated .blend file")?;
        let code = h[..4].try_into().map_err(|_| "missing block code")?;
        let old = read_u64(&h, 8).unwrap();
        let (sdna, len, nr) = if large {
            (
                read_u32(&h, 4).unwrap() as usize,
                read_u64(&h, 16).unwrap() as usize,
                read_u64(&h, 24).unwrap() as usize,
            )
        } else {
            (
                read_u32(&h, 16).unwrap() as usize,
                read_u32(&h, 4).unwrap() as usize,
                read_u32(&h, 20).unwrap() as usize,
            )
        };
        pos += head;
        if &code == b"ENDB" {
            return Ok(blocks);
        }
        let data = bytes
            .get(pos..pos.checked_add(len).ok_or("bad block length")?)
            .ok_or("truncated .blend block")?;
        blocks.push(Block {
            code,
            sdna,
            old,
            nr,
            data,
        });
        pos += len;
    }
}

/// One datablock: its ID block and the DATA blocks written after it.
struct Group {
    /// ID type from the name prefix (OB, CA, ...); block codes differ for some (screens).
    code: [u8; 2],
    name: String,
    embedded: bool,
    /// The Library datablock of a linked ID (its placeholder shares the name of a local or
    /// override ID).
    library: Option<usize>,
    blocks: std::ops::Range<usize>,
}

fn is_id_code(code: &[u8; 4]) -> bool {
    code[2] == 0 && code[3] == 0 && code[0].is_ascii_uppercase()
}

fn c_str(b: &[u8]) -> &[u8] {
    &b[..b.iter().position(|c| *c == 0).unwrap_or(b.len())]
}

/// Normalize path separators (`\` -> `/`) up to the NUL terminator and zero any tail bytes, so
/// Blender's `clean_paths()` rewriting separators on load leaves a datablock's digest unchanged.
fn normalize_path_cstr(s: &mut [u8]) {
    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    for byte in &mut s[..end] {
        if *byte == b'\\' {
            *byte = b'/';
        }
    }
    s[end..].fill(0);
}

/// Pointer members and masked fields of one struct, flattened through nested structs.
#[derive(Default, Clone)]
struct Layout {
    pointers: Vec<usize>,
    /// Offsets of bNode.type_legacy (SDNA "type") and its stable idname.
    node_type: Option<(usize, usize)>,
    /// (offset, length, bits kept)
    masks: Vec<(usize, usize, u8)>,
    /// Texture-space flag offset and the bounds it makes derived when "auto" is on.
    auto_texspace: Option<(usize, Vec<(usize, usize)>)>,
    /// (offset, length) of the C strings: what follows a string's terminator is not part of
    /// it (a shorter value written over a longer one leaves the longer one's tail).
    strings: Vec<(usize, usize)>,
    /// (offset, length) of fixed `char[N]` path members visited by `clean_paths()`.
    path_strings: Vec<(usize, usize)>,
    /// Offsets of `char *` pointer members whose target `DATA` block is a path string visited by
    /// `clean_paths()`.
    path_pointers: Vec<usize>,
    /// `bNodeSocketValueString`: `(subtype_offset, (value_offset, value_len))`, normalized only
    /// when `subtype == PROP_FILEPATH`.
    filepath_socket: Option<(usize, (usize, usize))>,
}

impl Sdna {
    /// SDNA has no string type. In particular bTransformConstraint.map[3]
    /// stores axes, where zero means X, not an end marker. Ignore trailing
    /// bytes only for fields known to hold one NUL-terminated string.
    fn text_field(&self, si: usize, member: &str) -> bool {
        let Some((field, _)) = member.split_once('[') else {
            return false;
        };
        matches!(
            (self.struct_name(si), field),
            (
                "ID" | "IDProperty"
                    | "bConstraint"
                    | "ModifierData"
                    | "bPoseChannel"
                    | "TimeMarker"
                    | "ViewLayer",
                "name"
            ) | ("bNode" | "bNodeSocket", "name" | "label" | "idname")
                | ("ChannelDriver", "expression")
                | ("DriverVar", "name")
                | ("RenderData", "pic" | "engine")
                | ("Image" | "Library", "filepath")
        )
    }

    /// Pointer members and proven text fields, flattened through nested structs.
    fn collect_members(&self, si: usize, base: usize, layout: &mut Layout, depth: u32) {
        let mut off = 0;
        for (t, name) in &self.structs[si].members {
            let size = self.member_size(*t, name);
            if name.starts_with('*') || name.starts_with('(') {
                layout
                    .pointers
                    .extend((0..size / 8).map(|k| base + off + 8 * k));
            } else if self.types.get(*t).is_some_and(|n| n == "char") && self.text_field(si, name) {
                layout.strings.push((base + off, size));
            } else if depth < 32
                && let Some(&child) = self.types.get(*t).and_then(|n| self.struct_by_type.get(n))
                && let Some(&child_size) = self.type_sizes.get(*t)
                && child_size > 0
            {
                for k in 0..size / child_size {
                    self.collect_members(child, base + off + k * child_size, layout, depth + 1);
                }
            }
            off += size;
        }
    }

    fn layout(&self, sdna: usize) -> Layout {
        let mut layout = Layout::default();
        if sdna >= self.structs.len() {
            return layout;
        }
        self.collect_members(sdna, 0, &mut layout, 0);
        let name = self.struct_name(sdna);
        for (st, member, keep) in EVALUATION_FIELDS {
            if st == name
                && let Some((off, len)) = self.member(st, &[member])
            {
                layout.masks.push((off, len, keep));
            }
        }
        if name == "bNode"
            && let Some((ty, 2)) = self.member(name, &["type"])
            && let Some((id, _)) = self.member(name, &["idname"])
        {
            layout.node_type = Some((ty, id));
        }
        // FLUID_DOMAIN_FILE_LOAD (1 << 6) is set by BKE_modifier_blend_read_data as a transient
        // load marker in byte 0 of FluidDomainSettings.flags (little-endian); keep all other bits.
        if name == "FluidDomainSettings"
            && let Some((off, len)) = self.member(name, &["flags"])
            && len >= 1
        {
            layout.masks.push((off, 1, !(1u8 << 6)));
        }
        // With auto texture space on, evaluation writes the computed bounds back.
        if AUTO_TEXSPACE.contains(&name)
            && let Some((flag, _)) = self.member(name, &["texflag"])
        {
            let bounds = ["loc", "size"]
                .iter()
                .filter_map(|m| self.member(name, &[m]))
                .collect();
            layout.auto_texspace = Some((flag, bounds));
        }
        for (st, path) in PATH_FIELDS {
            if st == name
                && let Some(span) = self.member(st, path)
            {
                layout.path_strings.push(span);
            }
        }
        for (st, member) in PATH_POINTER_FIELDS {
            if st == name
                && let Some((off, _)) = self.member(st, &[member])
            {
                layout.path_pointers.push(off);
            }
        }
        if name == "bNodeSocketValueString"
            && let (Some((subtype_off, _)), Some(value_span)) = (
                self.member(name, &["subtype"]),
                self.member(name, &["value"]),
            )
        {
            layout.filepath_socket = Some((subtype_off, value_span));
        }
        layout
    }
}

/// Fields that only cache evaluation results or process identity: (struct, member, bits kept).
const EVALUATION_FIELDS: [(&str, &str, u8); 12] = [
    // Linked objects are written as bare ID stubs. Blender assigns these
    // a new session_uid on load; their identity is the ID name and library.
    ("ID", "session_uid", 0),
    ("Object", "base_flag", 0),
    ("Object", "base_local_view_bits", 0),
    // A view-layer Base caches what the depsgraph last saw: every flag but the user's
    // selection (bit 0) and the outliner's hide toggle (bit 8) is evaluation output, and the
    // collection-derived flags, local-view and local-collection bits are runtime state.
    ("Base", "flag", 0x01),
    ("Base", "flag_from_collection", 0),
    ("Base", "local_view_bits", 0),
    ("Base", "local_collections_bits", 0),
    ("LayerCollection", "runtime_flag", 0),
    ("ChannelDriver", "curval", 0),
    ("DriverVar", "curval", 0),
    // ME/CU_TEXSPACE_FLAG_AUTO_EVALUATED; the file SDNA still calls texspace_flag texflag
    // (and texspace_location/size loc/size).
    ("Mesh", "texflag", !2),
    ("Curve", "texflag", !2),
];
/// Structs whose texture space bounds are computed when texflag has the "auto" bit (1).
const AUTO_TEXSPACE: [&str; 3] = ["Mesh", "Curve", "MetaBall"];
/// Fixed `char[N]` path members visited by Blender's `clean_paths()` (`BKE_bpath_foreach_path_main`
/// plus `Scene.r.pic`), using the struct and member names stored in `.blend` SDNA (see
/// `dna_rename_defs.h`). Hashed separator-neutrally (`\` -> `/`) on every platform.
const PATH_FIELDS: [(&str, &[&str]); 21] = [
    ("Image", &["name"]),
    ("Library", &["name"]),
    ("bSound", &["name"]),
    ("MovieClip", &["name"]),
    ("CacheFile", &["filepath"]),
    ("VFont", &["name"]),
    ("Volume", &["filepath"]),
    ("LibraryWeakReference", &["library_filepath"]),
    ("Camera", &["custom_filepath"]),
    ("CustomDataExternal", &["filename"]),
    ("PointCache", &["path"]),
    // SDNA calls StripData `Strip`, StripData.dirpath `dir`, and StripElem.filename `name`.
    ("Strip", &["dir"]),
    ("StripElem", &["name"]),
    ("FluidDomainSettings", &["cache_directory"]),
    ("FluidsimSettings", &["surfdataPath"]),
    ("MeshCacheModifierData", &["filepath"]),
    ("OceanModifierData", &["cachepath"]),
    ("NodeShaderTexIES", &["filepath"]),
    ("NodeShaderScript", &["filepath"]),
    ("Scene", &["r", "pic"]),
    ("RenderData", &["pic"]),
];
/// Heap-allocated `char *` path members visited by `clean_paths()` via
/// `BKE_bpath_foreach_path_allocated_process`, using `.blend` SDNA names.
const PATH_POINTER_FIELDS: [(&str, &str); 4] = [
    ("Text", "name"),
    ("NodesModifierData", "simulation_bake_directory"),
    ("NodesModifierData", "bake_directory"),
    ("NodesModifierBake", "directory"),
];
/// `PropertySubType::PROP_FILEPATH` in Blender's `RNA_types.hh`.
const PROP_FILEPATH: u32 = 1;

/// What a pointer refers to, as a stable value: never a saved address, which follows allocation
/// order rather than content.
#[derive(Debug, Clone, Copy)]
enum Ref<'a> {
    /// Points at nothing saved (runtime data): reads back as null.
    Null,
    /// Sub-data of the same datablock, by its position in it.
    Ordinal(usize),
    /// A datablock, by its name and, for a linked one, its library's name.
    Id {
        name: &'a str,
        library: Option<&'a str>,
    },
}

/// One pointer-sized field of a block: a reference, or the nested digest of an inline
/// IDProperty.
#[derive(Clone, Copy)]
enum Slot<'a, H> {
    Ref(Ref<'a>),
    Hash(H),
}

/// Where a digest accumulates: the caches' `DefaultHasher` or the take digest's SHA-256.
trait Sink {
    fn write(&mut self, bytes: &[u8]);
    /// A count or a length, in the bytes the caches have always hashed.
    fn write_usize(&mut self, value: usize);
}

impl Sink for DefaultHasher {
    fn write(&mut self, bytes: &[u8]) {
        Hasher::write(self, bytes);
    }

    fn write_usize(&mut self, value: usize) {
        Hasher::write_usize(self, value);
    }
}

impl Sink for Sha256 {
    fn write(&mut self, bytes: &[u8]) {
        self.update((bytes.len() as u64).to_le_bytes());
        self.update(bytes);
    }

    fn write_usize(&mut self, value: usize) {
        self.update((value as u64).to_le_bytes());
    }
}

/// One digest strength: the same canonical bytes, kept in 64 bits or in SHA-256.
trait Mode {
    type Sink: Sink;
    /// A finished datablock or IDProperty digest.
    type Hash: Copy + Default + Ord;

    fn sink() -> Self::Sink;
    fn finish(sink: Self::Sink) -> Self::Hash;
    fn inline(_slot: Slot<'_, Self::Hash>) -> Option<[u8; 8]> {
        None
    }
    /// Write a reference so that two different targets never produce the same bytes.
    fn write_ref(sink: &mut Self::Sink, reference: Ref<'_>);
    fn write_hash(sink: &mut Self::Sink, hash: Self::Hash);
}

/// The caches' 64-bit digest: cheap, and only compared within one process run.
struct Fast;

impl Mode for Fast {
    type Sink = DefaultHasher;
    type Hash = u64;

    fn sink() -> Self::Sink {
        DefaultHasher::new()
    }

    fn finish(sink: Self::Sink) -> Self::Hash {
        sink.finish()
    }

    fn inline(slot: Slot<'_, u64>) -> Option<[u8; 8]> {
        // Tag bits keep a datablock reference apart from a sub-block ordinal and from null.
        let reference = match slot {
            Slot::Hash(h) => return Some(h.to_le_bytes()),
            Slot::Ref(r) => r,
        };
        let value = match reference {
            Ref::Null => 0,
            Ref::Ordinal(ordinal) => (1 << 63) | ordinal as u64,
            Ref::Id { name, library } => {
                let mut h = DefaultHasher::new();
                Hasher::write(&mut h, name.as_bytes());
                if let Some(library) = library {
                    Hasher::write_u8(&mut h, 0);
                    Hasher::write(&mut h, library.as_bytes());
                }
                h.finish() | (1 << 62)
            }
        };
        Some(value.to_le_bytes())
    }
    fn write_ref(sink: &mut Self::Sink, reference: Ref<'_>) {
        Hasher::write(sink, &Self::inline(Slot::Ref(reference)).unwrap());
    }

    fn write_hash(sink: &mut Self::Sink, hash: Self::Hash) {
        Hasher::write_u64(sink, hash);
    }
}

/// The whole take's digest: SHA-256, with every reference and nested digest written in full.
struct Strong;

impl Mode for Strong {
    type Sink = Sha256;
    type Hash = [u8; 32];

    fn sink() -> Self::Sink {
        Sha256::new()
    }

    fn finish(sink: Self::Sink) -> Self::Hash {
        let mut out = [0u8; 32];
        out.copy_from_slice(sink.finalize().as_slice());
        out
    }

    fn write_ref(sink: &mut Self::Sink, reference: Ref<'_>) {
        match reference {
            Ref::Null => sink.update([0u8]),
            Ref::Ordinal(ordinal) => {
                sink.update([1u8]);
                sink.update((ordinal as u64).to_le_bytes());
            }
            Ref::Id { name, library } => {
                sink.update([2u8]);
                sink.update((name.len() as u64).to_le_bytes());
                sink.update(name.as_bytes());
                match library {
                    Some(library) => {
                        sink.update([1u8]);
                        sink.update((library.len() as u64).to_le_bytes());
                        sink.update(library.as_bytes());
                    }
                    None => sink.update([0u8]),
                }
            }
        }
    }

    fn write_hash(sink: &mut Self::Sink, hash: Self::Hash) {
        sink.update([3]);
        sink.update(hash);
    }
}

/// IDProperty member offsets.
struct IdpLayout {
    size: usize,
    kind: usize,
    subtype: usize,
    pointer: usize,
    group_first: usize,
    next: usize,
    /// Fields left out of a property's own hash: list links, runtime lookup, UI data,
    /// allocation size.
    ignored: Vec<(usize, usize)>,
}

impl IdpLayout {
    fn new(dna: &Sdna) -> Option<Self> {
        let m = |path: &[&str]| dna.member("IDProperty", path);
        let mut ignored: Vec<(usize, usize)> = [
            &["next"][..],
            &["prev"][..],
            &["data", "pointer"][..],
            &["data", "group"][..],
            &["data", "children_map"][..],
            &["totallen"][..],
            &["ui_data"][..],
        ]
        .iter()
        .filter_map(|p| m(p))
        .collect();
        ignored.sort();
        Some(Self {
            size: dna.struct_size("IDProperty")?,
            kind: m(&["type"])?.0,
            subtype: m(&["subtype"])?.0,
            pointer: m(&["data", "pointer"])?.0,
            group_first: m(&["data", "group", "first"])?.0,
            next: m(&["next"])?.0,
            ignored,
        })
    }
}

const IDP_ARRAY: u8 = 5;
const IDP_GROUP: u8 = 6;
const IDP_ID: u8 = 7;
const IDP_IDPARRAY: u8 = 9;

struct Canon<'a> {
    blocks: &'a [Block<'a>],
    dna: &'a Sdna,
    groups: &'a [Group],
    id_by_old: &'a HashMap<u64, usize>,
    local_by_old: &'a [HashMap<u64, (usize, usize)>],
    layouts: HashMap<usize, Layout>,
    idp: Option<IdpLayout>,
    referrers: Vec<BTreeSet<usize>>,
    scene_zero: Vec<(usize, usize)>,
    /// Whether scene routing (camera, markers, timeline markers, frame) is part of the hash.
    /// The shot cache leaves it out (its key carries the camera and frames); the datablock
    /// digest used to report what a script changed includes it.
    include_scene_routing: bool,
}

impl<'a> Canon<'a> {
    /// What a pointer stored in datablock `gi` refers to, as a stable value.
    fn pointer(&mut self, gi: usize, v: u64, record: bool) -> Ref<'a> {
        if v == 0 {
            return Ref::Null;
        }
        if let Some(&(ordinal, _)) = self.local_by_old[gi].get(&v) {
            return Ref::Ordinal(ordinal);
        }
        match self.id_by_old.get(&v) {
            Some(&target) => {
                if record {
                    self.referrers[target].insert(gi);
                }
                let groups = self.groups;
                Ref::Id {
                    name: groups[target].name.as_str(),
                    library: groups[target].library.map(|lib| groups[lib].name.as_str()),
                }
            }
            // Points at nothing saved (runtime data): reads back as null.
            None => Ref::Null,
        }
    }

    /// The block of datablock `gi` that `v` points at.
    fn local_block(&self, gi: usize, v: u64) -> Option<usize> {
        self.local_by_old[gi]
            .get(&v)
            .filter(|_| v != 0)
            .map(|&(_, bi)| bi)
    }

    fn layout(&mut self, sdna: usize) -> &Layout {
        let dna = self.dna;
        self.layouts.entry(sdna).or_insert_with(|| dna.layout(sdna))
    }

    /// Hash of one IDProperty (element `k` of block `bi`): its own fields, its value data, and
    /// for groups its children in an order-independent way (Blender reorders group members,
    /// e.g. when add-on properties are re-registered, without changing their meaning).
    fn idprop<M: Mode>(
        &mut self,
        gi: usize,
        bi: usize,
        k: usize,
        record: bool,
        seen: &mut BTreeSet<usize>,
        depth: u32,
    ) -> M::Hash {
        let Some(idp) = &self.idp else {
            return <M::Hash as Default>::default();
        };
        let (size, kind_off, subtype_off, pointer_off, first_off, next_off) = (
            idp.size,
            idp.kind,
            idp.subtype,
            idp.pointer,
            idp.group_first,
            idp.next,
        );
        let data = &self.blocks[bi].data;
        let Some(raw) = data.get(k * size..(k + 1) * size) else {
            return <M::Hash as Default>::default();
        };
        seen.insert(bi);
        let mut own = raw.to_vec();
        for (off, len) in &idp.ignored {
            own[*off..off + len].fill(0);
        }
        let mut h = M::sink();
        h.write(&own);
        if depth > 64 {
            return M::finish(h);
        }
        let (kind, subtype) = (raw[kind_off], raw[subtype_off]);
        if kind == IDP_GROUP {
            let mut children = Vec::new();
            let mut child = read_u64(raw, first_off).unwrap_or(0);
            while let Some(cbi) = self.local_block(gi, child) {
                if seen.contains(&cbi) {
                    break;
                }
                children.push(self.idprop::<M>(gi, cbi, 0, record, seen, depth + 1));
                child = read_u64(&self.blocks[cbi].data, next_off).unwrap_or(0);
            }
            children.sort_unstable();
            for child in &children {
                M::write_hash(&mut h, *child);
            }
        }
        let value = read_u64(raw, pointer_off).unwrap_or(0);
        if kind == IDP_ID {
            let p = self.pointer(gi, value, record);
            M::write_ref(&mut h, p);
        } else if let Some(vbi) = self.local_block(gi, value) {
            seen.insert(vbi);
            let vb = &self.blocks[vbi];
            if kind == IDP_IDPARRAY {
                for j in 0..vb.nr {
                    let e = self.idprop::<M>(gi, vbi, j, record, seen, depth + 1);
                    M::write_hash(&mut h, e);
                }
            } else if kind == IDP_ARRAY && subtype == IDP_ID {
                for w in vb.data.as_chunks::<8>().0 {
                    let p = self.pointer(gi, u64::from_le_bytes(*w), record);
                    M::write_ref(&mut h, p);
                }
            } else {
                h.write(&vb.data);
            }
        }
        // UI data (descriptions, soft limits, defaults) never reaches a render.
        if let Some(ui_off) = self.dna.member("IDProperty", &["ui_data"]).map(|(o, _)| o)
            && let Some(ubi) = self.local_block(gi, read_u64(raw, ui_off).unwrap_or(0))
        {
            seen.insert(ubi);
            let ub = &self.blocks[ubi];
            let pointers = self.layout(ub.sdna).pointers.clone();
            for p in pointers {
                if let Some(t) = read_u64(&ub.data, p).and_then(|v| self.local_block(gi, v)) {
                    seen.insert(t);
                }
            }
        }
        M::finish(h)
    }

    /// Digest of one datablock: its identity, then each block's struct and canonicalised data.
    fn hash_group<M: Mode>(&mut self, gi: usize, scan: bool) -> M::Hash {
        let g = &self.groups[gi];
        let mut h = M::sink();
        h.write(&g.code);
        h.write(g.name.as_bytes());
        let mut seen: BTreeSet<usize> = BTreeSet::new();
        let mut path_blocks: BTreeSet<usize> = BTreeSet::new();
        for bi in g.blocks.clone() {
            if seen.contains(&bi) {
                continue;
            }
            let b = &self.blocks[bi];
            let st = self.dna.struct_name(b.sdna);
            if st == "TimeMarker" && !self.include_scene_routing {
                continue;
            }
            h.write(&b.code);
            h.write(st.as_bytes());
            h.write_usize(b.nr);
            h.write_usize(b.data.len());
            if path_blocks.contains(&bi) {
                let mut data = b.data.to_vec();
                normalize_path_cstr(&mut data);
                h.write(&data);
                continue;
            }
            let size = self.dna.struct_size(st).unwrap_or(0);
            let layout = self.layout(b.sdna).clone();
            let (pointers, masks) = (&layout.pointers, &layout.masks);
            let is_struct = size > 0 && b.data.len() == size * b.nr && st != "raw_data";
            if !is_struct
                || (pointers.is_empty()
                    && masks.is_empty()
                    && layout.strings.is_empty()
                    && layout.path_strings.is_empty()
                    && layout.path_pointers.is_empty()
                    && layout.node_type.is_none()
                    && layout.filepath_socket.is_none())
            {
                h.write(&b.data);
                continue;
            }
            let record = scan && !MEMBERSHIP_STRUCTS.contains(&st);
            let mut data = b.data.to_vec();
            // Each pointer-sized field, with what it hashes as: the data between them is
            // written byte for byte, so a pointer is never a saved address.
            let mut slots: Vec<(usize, Slot<'_, M::Hash>)> = Vec::new();
            for k in 0..b.nr {
                let base = k * size;
                // Blender 5.3 node.cc:get_next_auto_legacy_type randomizes
                // the start on every process launch. Only generated positive
                // IDs (BKE_node.hh:NODE_LEGACY_TYPE_GENERATION_START) are
                // transient. Keep the idname itself and all authored fields.
                if let Some((ty, id)) = layout.node_type
                    && data.get(base + id).is_some_and(|b| *b != 0)
                    && matches!(read_u16(&data, base + ty), Some(5000..=32767))
                {
                    data[base + ty..base + ty + 2].fill(0);
                }
                for &p in &layout.path_pointers {
                    if let Some(v) = read_u64(&data, base + p)
                        && let Some(t) = self.local_block(gi, v)
                    {
                        path_blocks.insert(t);
                    }
                }
                for p in pointers {
                    if st == "Scene"
                        && self
                            .scene_zero
                            .iter()
                            .any(|(off, len)| (*off..off + len).contains(p))
                    {
                        continue;
                    }
                    let at = base + p;
                    let Some(v) = read_u64(&data, at) else {
                        continue;
                    };
                    let target = self.local_block(gi, v);
                    let slot = match target {
                        Some(t) if self.dna.struct_name(self.blocks[t].sdna) == "IDProperty" => {
                            Slot::Hash(self.idprop::<M>(gi, t, 0, record, &mut seen, 0))
                        }
                        _ => Slot::Ref(self.pointer(gi, v, record)),
                    };
                    if let Some(word) = M::inline(slot) {
                        // Ordinary mirror and shot digests still rewrite in
                        // place: no slot allocations or per-field hash calls.
                        data[at..at + 8].copy_from_slice(&word);
                    } else {
                        slots.push((at, slot));
                    }
                }
                for (off, len, keep) in masks {
                    if let Some(s) = data.get_mut(base + off..base + off + len) {
                        s.iter_mut().for_each(|byte| *byte &= keep);
                    }
                }
                // A string hashes as what it reads: its bytes after the terminator as zeros,
                // which a fresh string has, so a clean scene hashes as before.
                for (off, len) in &layout.strings {
                    if let Some(s) = data.get_mut(base + off..base + off + len)
                        && let Some(end) = s.iter().position(|&c| c == 0)
                    {
                        s[end..].fill(0);
                    }
                }
                for (off, len) in &layout.path_strings {
                    if let Some(s) = data.get_mut(base + off..base + off + len) {
                        normalize_path_cstr(s);
                    }
                }
                if let Some((subtype_off, (off, len))) = layout.filepath_socket
                    && read_u32(&data, base + subtype_off) == Some(PROP_FILEPATH)
                    && let Some(s) = data.get_mut(base + off..base + off + len)
                {
                    normalize_path_cstr(s);
                }
                if let Some((flag, bounds)) = &layout.auto_texspace
                    && data.get(base + flag).is_some_and(|f| f & 1 != 0)
                {
                    for (off, len) in bounds {
                        if let Some(s) = data.get_mut(base + off..base + off + len) {
                            s.fill(0);
                        }
                    }
                }
                if st == "Scene" {
                    for (off, len) in &self.scene_zero {
                        if let Some(s) = data.get_mut(base + off..base + off + len) {
                            s.fill(0);
                        }
                    }
                }
            }
            // The data between pointers, then each pointer's canonical value.
            let mut from = 0;
            for (at, slot) in slots {
                h.write(&data[from..at]);
                match slot {
                    Slot::Ref(reference) => M::write_ref(&mut h, reference),
                    Slot::Hash(hash) => M::write_hash(&mut h, hash),
                }
                from = at + 8;
            }
            h.write(&data[from..]);
        }
        M::finish(h)
    }
}

/// The .blend structures both digests share: its blocks, SDNA and datablock grouping.
struct Parsed<'a> {
    blocks: Vec<Block<'a>>,
    dna: Sdna,
    groups: Vec<Group>,
    /// Datablock each block belongs to; usize::MAX for the SDNA and other loose blocks.
    owner: Vec<usize>,
    /// Saved addresses of datablocks file-wide.
    id_by_old: HashMap<u64, usize>,
    /// Saved addresses of sub-data per datablock (Blender resolves data pointers only among
    /// the blocks of the datablock being read).
    local_by_old: Vec<HashMap<u64, (usize, usize)>>,
}

fn parse_scene<'a>(bytes: &'a ExactSave<'_>) -> Result<Parsed<'a>, String> {
    let blocks = parse_blocks(bytes)?;
    let dna = blocks
        .iter()
        .find(|b| &b.code == b"DNA1")
        .and_then(|b| Sdna::parse(&b.data))
        .ok_or("the .blend has no readable SDNA")?;
    let (name_off, name_len) = dna.member("ID", &["name"]).ok_or("SDNA lacks ID.name")?;
    let (flag_off, _) = dna.member("ID", &["flag"]).ok_or("SDNA lacks ID.flag")?;
    let (lib_off, _) = dna.member("ID", &["lib"]).ok_or("SDNA lacks ID.lib")?;

    // Group blocks per datablock.
    let mut groups: Vec<Group> = Vec::new();
    let mut owner = vec![usize::MAX; blocks.len()];
    for (i, b) in blocks.iter().enumerate() {
        if is_id_code(&b.code) {
            let name = c_str(b.data.get(name_off..name_off + name_len).unwrap_or(&[]));
            groups.push(Group {
                code: [
                    name.first().copied().unwrap_or(b.code[0]),
                    name.get(1).copied().unwrap_or(b.code[1]),
                ],
                name: String::from_utf8_lossy(name).into_owned(),
                embedded: read_u16(&b.data, flag_off).unwrap_or(0) & ID_FLAG_EMBEDDED_DATA != 0,
                library: None,
                blocks: i..i + 1,
            });
        } else if &b.code == b"DATA"
            && let Some(g) = groups.last_mut()
        {
            g.blocks.end = i + 1;
        } else {
            continue;
        }
        owner[i] = groups.len() - 1;
    }
    let mut id_by_old: HashMap<u64, usize> = HashMap::new();
    let mut local_by_old: Vec<HashMap<u64, (usize, usize)>> = Vec::with_capacity(groups.len());
    for (gi, g) in groups.iter().enumerate() {
        id_by_old.entry(blocks[g.blocks.start].old).or_insert(gi);
        let mut local = HashMap::new();
        let mut ordinal = 0usize;
        for bi in g.blocks.clone() {
            if dna.struct_name(blocks[bi].sdna) == "TimeMarker" {
                continue;
            }
            local.entry(blocks[bi].old).or_insert((ordinal, bi));
            ordinal += 1;
        }
        local_by_old.push(local);
    }
    for gi in 0..groups.len() {
        groups[gi].library = read_u64(&blocks[groups[gi].blocks.start].data, lib_off)
            .filter(|p| *p != 0)
            .and_then(|p| id_by_old.get(&p).copied());
    }
    Ok(Parsed {
        blocks,
        dna,
        groups,
        owner,
        id_by_old,
        local_by_old,
    })
}

fn is_ui(g: &Group) -> bool {
    UI_CODES.iter().any(|c| **c == g.code)
}

/// Why a saved scene has no content digest at all, if it has none: it depends on caches or
/// media outside the .blend, or on evaluation history.
fn uncacheable(blocks: &[Block<'_>], dna: &Sdna) -> Option<String> {
    let node_idname = dna.member("bNode", &["idname"]);
    let node_size = dna.struct_size("bNode");
    for b in blocks {
        let st = dna.struct_name(b.sdna);
        if let Some((_, why)) = UNCACHEABLE_STRUCTS.iter().find(|(s, _)| *s == st) {
            return Some(format!("the scene uses {why}"));
        }
        if st == "bNode"
            && let (Some((off, len)), Some(size)) = (node_idname, node_size)
            && size > 0
            && let Some(node) = (0..b.nr).find_map(|k| {
                let idname = c_str(b.data.get(k * size + off..k * size + off + len)?);
                unsealed_node(idname).then(|| String::from_utf8_lossy(idname))
            })
        {
            return Some(format!("the scene uses {node} nodes"));
        }
    }
    None
}

/// Digest a saved .blend (see the module docs). `cameras` are the shot camera object names.
pub fn digest_blend(bytes: &[u8], cameras: &[String]) -> Result<SceneDigest, String> {
    digest_scene(bytes, cameras, false)
}

/// Unlike shot tiles, a general derivative has no separate frame/camera key.
pub(crate) fn producer_digest(bytes: &[u8]) -> Result<u64, String> {
    let scene = digest_scene(bytes, &[], true)?;
    match scene.uncacheable {
        Some(why) => Err(format!("Cannot cache a derivative: {why}")),
        None => Ok(scene.global),
    }
}

fn digest_scene(
    bytes: &[u8],
    cameras: &[String],
    include_scene_routing: bool,
) -> Result<SceneDigest, String> {
    digest_exact(&ExactSave::from(bytes), cameras, include_scene_routing)
}

/// Digest a streamed exact re-save, borrowing unchanged input ranges.
pub fn digest_exact(
    bytes: &ExactSave<'_>,
    cameras: &[String],
    include_scene_routing: bool,
) -> Result<SceneDigest, String> {
    let Parsed {
        blocks,
        dna,
        groups,
        owner,
        id_by_old,
        local_by_old,
    } = parse_scene(bytes)?;

    let uncacheable = uncacheable(&blocks, &dna);

    // Active camera, markers and the current frame are not part of the scene digest.
    let scene_zero: Vec<(usize, usize)> = [
        &["camera"][..],
        &["markers"][..],
        &["r", "cfra"][..],
        &["r", "subframe"][..],
        // The render output path: where render.sequence writes, never what a render shows.
        &["r", "pic"][..],
    ]
    .iter()
    .filter_map(|path| dna.member("Scene", path))
    .collect();

    // Canonicalise and hash every datablock; record who points at whom (ignoring membership
    // structs and UI datablocks).
    let mut canon = Canon {
        blocks: &blocks,
        dna: &dna,
        groups: &groups,
        id_by_old: &id_by_old,
        local_by_old: &local_by_old,
        layouts: HashMap::new(),
        idp: IdpLayout::new(&dna),
        referrers: vec![BTreeSet::new(); groups.len()],
        scene_zero: if include_scene_routing {
            Vec::new()
        } else {
            scene_zero
        },
        include_scene_routing,
    };
    let mut group_hash = vec![0u64; groups.len()];
    for (gi, g) in groups.iter().enumerate() {
        group_hash[gi] = canon.hash_group::<Fast>(gi, !is_ui(g));
    }
    let referrers = canon.referrers;

    // Collections containing each object and parents of each collection (membership links).
    let mut containers: HashMap<usize, BTreeSet<usize>> = HashMap::new();
    for (bi, b) in blocks.iter().enumerate() {
        let st = dna.struct_name(b.sdna);
        let field = match st {
            "CollectionObject" => "ob",
            "CollectionChild" => "collection",
            _ => continue,
        };
        let (Some((off, _)), Some(size)) = (dna.member(st, &[field]), dna.struct_size(st)) else {
            continue;
        };
        for k in 0..b.nr {
            if let Some(&target) = read_u64(&b.data, k * size + off).and_then(|p| id_by_old.get(&p))
                && owner[bi] != usize::MAX
            {
                containers.entry(target).or_default().insert(owner[bi]);
            }
        }
    }
    // A collection is plain when only its parents and scenes use it (not instanced, not a
    // modifier/node/light-linking input), and so are its parents.
    fn plain(
        gi: usize,
        groups: &[Group],
        referrers: &[BTreeSet<usize>],
        containers: &HashMap<usize, BTreeSet<usize>>,
        seen: &mut BTreeSet<usize>,
    ) -> bool {
        if !seen.insert(gi) {
            return true;
        }
        let g = &groups[gi];
        if &g.code == b"SC" || (&g.code == b"GR" && g.embedded) {
            return true;
        }
        if &g.code != b"GR" || !referrers[gi].is_empty() {
            return false;
        }
        containers.get(&gi).is_none_or(|parents| {
            parents
                .iter()
                .all(|p| plain(*p, groups, referrers, containers, seen))
        })
    }

    // Driver expressions, scanned for camera names (a scripted expression can read any object).
    let expressions: Vec<Vec<u8>> = match (
        dna.member("ChannelDriver", &["expression"]),
        dna.struct_size("ChannelDriver"),
    ) {
        (Some((eoff, elen)), Some(size)) if size > 0 => blocks
            .iter()
            .filter(|b| dna.struct_name(b.sdna) == "ChannelDriver")
            .flat_map(|b| {
                (0..b.nr).filter_map(move |k| {
                    let expr = b.data.get(k * size + eoff..k * size + eoff + elen)?;
                    Some(c_str(expr).to_vec())
                })
            })
            .collect(),
        _ => Vec::new(),
    };
    let named_in_expression = |name: &str| {
        expressions
            .iter()
            .any(|e| e.windows(name.len().max(1)).any(|w| w == name.as_bytes()))
    };

    let mut seeds: BTreeMap<String, Option<usize>> = BTreeMap::new();
    for cam in cameras {
        let gi = groups
            .iter()
            .position(|g| &g.code == b"OB" && !g.embedded && g.name.get(2..) == Some(cam));
        let isolated = gi.filter(|gi| {
            referrers[*gi].is_empty()
                && !named_in_expression(cam)
                && containers.get(gi).is_none_or(|cs| {
                    cs.iter()
                        .all(|c| plain(*c, &groups, &referrers, &containers, &mut BTreeSet::new()))
                })
        });
        seeds.insert(cam.clone(), isolated);
    }

    // Camera data and actions used only by isolated cameras (or by each other) are local too.
    let mut local: BTreeSet<usize> = seeds.values().flatten().copied().collect();
    loop {
        let before = local.len();
        for (gi, g) in groups.iter().enumerate() {
            if (&g.code == b"CA" || &g.code == b"AC")
                && !local.contains(&gi)
                && !referrers[gi].is_empty()
                && referrers[gi].is_subset(&local)
            {
                local.insert(gi);
            }
        }
        if local.len() == before {
            break;
        }
    }

    let mut global = DefaultHasher::new();
    let mut datablocks = 0;
    for (gi, g) in groups.iter().enumerate() {
        if is_ui(g) || local.contains(&gi) {
            continue;
        }
        global.write_u64(group_hash[gi]);
        datablocks += 1;
    }

    let mut out = BTreeMap::new();
    for (cam, seed) in seeds {
        let Some(seed) = seed else {
            out.insert(
                cam,
                CameraDigest {
                    isolated: false,
                    local: 0,
                },
            );
            continue;
        };
        // The camera plus the local datablocks reachable from it.
        let mut owned = BTreeSet::from([seed]);
        loop {
            let before = owned.len();
            for gi in &local {
                if !owned.contains(gi) && !referrers[*gi].is_disjoint(&owned) {
                    owned.insert(*gi);
                }
            }
            if owned.len() == before {
                break;
            }
        }
        let mut h = DefaultHasher::new();
        for gi in &owned {
            h.write_u64(group_hash[*gi]);
        }
        datablocks += owned.len();
        out.insert(
            cam,
            CameraDigest {
                isolated: true,
                local: h.finish(),
            },
        );
    }

    Ok(SceneDigest {
        global: global.finish(),
        cameras: out,
        uncacheable,
        datablocks,
    })
}

/// SHA-256 of one take's whole render-relevant content: every datablock that can reach a
/// render (scene and render settings, colour management, worlds, lights, cameras, meshes,
/// materials, node trees, actions, drivers), the scene's camera and marker routing, including
/// the timeline markers that switch cameras, and every camera, isolated or not. UI datablocks
/// are left out, and so are the frame a request asks for and the render output path: both are
/// the request's, not the take's.
///
/// The canonical form is [`producer_digest`]'s, but references, IDProperty members and nested
/// IDProperty groups are written in full (names, ordinals, 32-byte digests) instead of 64-bit
/// hashes, and datablocks are hashed in name order, so this identity can be persisted and
/// compared across saves, runs and machines rather than only within one process.
///
/// A scene that depends on external nodes, bakes, strips or evaluation
/// history has no whole-take identity and is rejected. Other external files (textures, caches,
/// fonts) are not visible here: checking them is the caller's job.
pub(crate) fn sequence_digest(bytes: &[u8]) -> Result<[u8; 32], String> {
    let save = ExactSave::from(bytes);
    let scene = parse_scene(&save)?;
    if let Some(why) = uncacheable(&scene.blocks, &scene.dna) {
        return Err(format!("Cannot identify a take: {why}"));
    }
    Ok(strong_scene_hash(&scene))
}

/// SHA-256 over every render-relevant datablock in name order, with scene routing included.
fn strong_scene_hash(scene: &Parsed<'_>) -> [u8; 32] {
    let Parsed {
        blocks,
        dna,
        groups,
        id_by_old,
        local_by_old,
        ..
    } = scene;
    let mut canon = Canon {
        blocks: blocks.as_slice(),
        dna,
        groups: groups.as_slice(),
        id_by_old,
        local_by_old: local_by_old.as_slice(),
        layouts: HashMap::new(),
        idp: IdpLayout::new(dna),
        // The whole take is the unit here: no membership scan, no per-camera split.
        referrers: Vec::new(),
        // Camera, markers and timeline markers are routing and stay in. The frame a request
        // asks for and where its frames are written are the request's, not the take's.
        scene_zero: [
            &["r", "cfra"][..],
            &["r", "subframe"][..],
            &["r", "pic"][..],
            &["r", "filepath"][..],
        ]
        .iter()
        .filter_map(|path| dna.member("Scene", path))
        .collect(),
        include_scene_routing: true,
    };
    // Name order, not save order, so a re-save that reorders datablocks digests the same.
    let library = |gi: usize| groups[gi].library.map(|lib| groups[lib].name.as_str());
    let mut order: Vec<usize> = (0..groups.len())
        .filter(|&gi| !is_ui(&groups[gi]))
        .collect();
    order.sort_by(|a, b| {
        (groups[*a].code, groups[*a].name.as_str(), library(*a)).cmp(&(
            groups[*b].code,
            groups[*b].name.as_str(),
            library(*b),
        ))
    });
    let mut h = Strong::sink();
    // v2 renders could observe a repair's temporary range. Frame-list
    // renders always observe the authored sfra/efra/frame_step hashed above.
    h.write(b"baku.take.v3");
    for gi in order {
        Strong::write_hash(&mut h, canon.hash_group::<Strong>(gi, false));
    }
    Strong::finish(h)
}

/// What changed between two [`digest_blend_ids`] maps, grouped by datablock kind.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdDigestDiff {
    /// Only the kinds that changed, keyed by "objects", "materials", "lights", "cameras",
    /// "scenes", "meshes", "actions", "worlds", "node_trees", "collections", "armatures" or
    /// "other".
    pub categories: BTreeMap<&'static str, IdDigestCategory>,
}

impl IdDigestDiff {
    pub fn category(&self, name: &str) -> Option<&IdDigestCategory> {
        self.categories.get(name)
    }

    pub fn is_empty(&self) -> bool {
        self.categories.values().all(IdDigestCategory::is_empty)
    }
}

/// Added, removed and changed datablock names of one kind.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdDigestCategory {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub changed: Vec<String>,
}

impl IdDigestCategory {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.changed.is_empty()
    }
}

/// The human-readable kind of a datablock, by its ID code.
fn id_category(code: &str) -> &'static str {
    match code {
        "OB" => "objects",
        "MA" => "materials",
        "LA" => "lights",
        "CA" => "cameras",
        "SC" => "scenes",
        "ME" => "meshes",
        "AC" => "actions",
        "WO" => "worlds",
        "NT" => "node_trees",
        "GR" => "collections",
        "AR" => "armatures",
        _ => "other",
    }
}

/// Content digest of every datablock in a saved .blend, keyed by its ID code and name.
///
/// Unlike [`digest_blend`], this includes everything scene routing touches (timeline markers,
/// `Scene.camera`, `Scene.markers`, the frame range and current frame) and never moves
/// datablocks into the shot cache's isolated-camera digests: a change to a light, camera,
/// modifier, mesh, material or scene setting is visible here. UI datablocks (window manager,
/// screens, workspaces) are still left out: they never reach a render.
pub fn digest_blend_ids(bytes: &[u8]) -> Result<BTreeMap<(String, String), u64>, String> {
    let save = ExactSave::from(bytes);
    Ok(id_digests(&parse_scene(&save)?, &[]))
}

/// Reuse an unchanged ID only if all its blocks and the interpretation of their pointers
/// are identical. A rename, changed library, address reassignment or different SDNA
/// invalidates the shortcut even for byte-identical payloads.
pub fn diff_saved_ids(before: &[u8], after: &ExactSave<'_>) -> Result<IdDigestDiff, String> {
    let source = ExactSave::from(before);
    let old = parse_scene(&source)?;
    let new = parse_scene(after)?;
    let same_ids = old.id_by_old == new.id_by_old
        && old.groups.len() == new.groups.len()
        && old
            .groups
            .iter()
            .zip(&new.groups)
            .all(|(a, b)| a.name == b.name && a.code == b.code && a.library == b.library)
        && old
            .blocks
            .iter()
            .find(|b| &b.code == b"DNA1")
            .map(|b| &b.data)
            == new
                .blocks
                .iter()
                .find(|b| &b.code == b"DNA1")
                .map(|b| &b.data);
    let unchanged = if same_ids {
        old.groups
            .iter()
            .zip(&new.groups)
            .map(|(a, b)| old.blocks[a.blocks.clone()] == new.blocks[b.blocks.clone()])
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    Ok(diff_id_digests(
        &id_digests(&old, &unchanged),
        &id_digests(&new, &unchanged),
    ))
}

fn id_digests(scene: &Parsed<'_>, unchanged: &[bool]) -> BTreeMap<(String, String), u64> {
    let Parsed {
        blocks,
        dna,
        groups,
        id_by_old,
        local_by_old,
        ..
    } = scene;
    let mut canon = Canon {
        blocks,
        dna,
        groups,
        id_by_old,
        local_by_old,
        layouts: HashMap::new(),
        idp: IdpLayout::new(dna),
        referrers: Vec::new(),
        scene_zero: Vec::new(),
        include_scene_routing: true,
    };
    let mut out = BTreeMap::new();
    for (gi, group) in groups.iter().enumerate() {
        if is_ui(group) {
            continue;
        }
        let code = String::from_utf8_lossy(&group.code).into_owned();
        let name = group.name.get(2..).unwrap_or(&group.name).to_owned();
        // The same sentinel on both sides preserves last-name-wins even for duplicates.
        let hash = if unchanged.get(gi) == Some(&true) {
            0
        } else {
            canon.hash_group::<Fast>(gi, false)
        };
        out.insert((code, name), hash);
    }
    out
}

/// What changed between two [`digest_blend_ids`] maps, as added, removed and changed names
/// per datablock kind.
pub fn diff_id_digests(
    before: &BTreeMap<(String, String), u64>,
    after: &BTreeMap<(String, String), u64>,
) -> IdDigestDiff {
    let mut diff = IdDigestDiff::default();
    for (key, hash) in after {
        let category = diff.categories.entry(id_category(&key.0)).or_default();
        match before.get(key) {
            None => category.added.push(key.1.clone()),
            Some(old) if old != hash => category.changed.push(key.1.clone()),
            Some(_) => {}
        }
    }
    for key in before.keys() {
        if !after.contains_key(key) {
            diff.categories
                .entry(id_category(&key.0))
                .or_default()
                .removed
                .push(key.1.clone());
        }
    }
    diff.categories.retain(|_, category| !category.is_empty());
    diff
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn member_sizes_follow_dna_rules() {
        let dna = Sdna {
            types: vec!["char".into(), "int".into(), "float".into(), "Thing".into()],
            type_sizes: vec![1, 4, 4, 24],
            structs: vec![SdnaStruct {
                type_index: 3,
                members: vec![
                    (0, "name[2][3]".into()),
                    (1, "*next".into()),
                    (2, "value".into()),
                    (1, "(*func)()".into()),
                ],
            }],
            struct_by_type: HashMap::from([("Thing".to_string(), 0)]),
        };
        assert_eq!(dna.member("Thing", &["name"]), Some((0, 6)));
        assert_eq!(dna.member("Thing", &["next"]), Some((6, 8)));
        assert_eq!(dna.member("Thing", &["value"]), Some((14, 4)));
        assert_eq!(dna.member("Thing", &["func"]), None);
        assert_eq!(dna.member("Thing", &["missing"]), None);
    }

    #[test]
    fn fast_references_keep_their_encoding() {
        // The caches' digests must not change: a datablock reference is the 64-bit hash of its
        // name (and library) with bit 62, a sub-block ordinal bit 63, both written as 8 bytes.
        let mut named = DefaultHasher::new();
        Hasher::write(&mut named, b"OBCam");
        Hasher::write_u8(&mut named, 0);
        Hasher::write(&mut named, b"lib.blend");
        let mut expected = DefaultHasher::new();
        Hasher::write(&mut expected, &(named.finish() | (1 << 62)).to_le_bytes());
        let mut got = DefaultHasher::new();
        Fast::write_ref(
            &mut got,
            Ref::Id {
                name: "OBCam",
                library: Some("lib.blend"),
            },
        );
        assert_eq!(got.finish(), expected.finish());

        let mut expected = DefaultHasher::new();
        Hasher::write(&mut expected, &((1 << 63) | 7u64).to_le_bytes());
        let mut got = DefaultHasher::new();
        Fast::write_ref(&mut got, Ref::Ordinal(7));
        assert_eq!(got.finish(), expected.finish());
    }

    #[test]
    fn strong_references_never_share_a_digest() {
        let digest = |reference: Ref<'_>| {
            let mut h = Strong::sink();
            Strong::write_ref(&mut h, reference);
            Strong::finish(h)
        };
        let references = [
            Ref::Null,
            Ref::Ordinal(0),
            Ref::Ordinal(1),
            Ref::Id {
                name: "OBCam",
                library: None,
            },
            Ref::Id {
                name: "OBCam",
                library: Some("lib.blend"),
            },
            Ref::Id {
                name: "OB",
                library: Some("Cam"),
            },
        ];
        let mut seen = BTreeSet::new();
        for reference in references {
            assert!(
                seen.insert(digest(reference)),
                "{reference:?} shares another reference's digest"
            );
        }
    }

    #[test]
    fn id_digests_group_changes_by_kind() {
        let map = |rows: &[(&str, &str, u64)]| {
            rows.iter()
                .map(|(code, name, hash)| ((code.to_string(), name.to_string()), *hash))
                .collect::<BTreeMap<_, _>>()
        };
        let before = map(&[
            ("OB", "Box", 1),
            ("OB", "Lamp", 2),
            ("LA", "Key", 3),
            ("SC", "Scene", 4),
        ]);
        let after = map(&[
            ("OB", "Box", 9),
            ("OB", "Crate", 2),
            ("LA", "Key", 3),
            ("SC", "Scene", 5),
            ("CA", "Cam", 1),
        ]);
        let diff = diff_id_digests(&before, &after);
        let objects = diff.category("objects").unwrap();
        assert_eq!(objects.added, vec!["Crate"]);
        assert_eq!(objects.removed, vec!["Lamp"]);
        assert_eq!(objects.changed, vec!["Box"]);
        let scenes = diff.category("scenes").unwrap();
        assert_eq!(scenes.changed, vec!["Scene"]);
        assert_eq!(diff.category("cameras").unwrap().added, vec!["Cam"]);
        assert!(diff.category("lights").is_none());
        assert!(!diff.is_empty());
    }

    #[test]
    fn rejects_files_that_are_not_blend_files() {
        assert!(digest_blend(b"not a blend file at all", &[]).is_err());
        assert!(digest_blend(b"BLENDER_v503xxxxxxxxxxxxxxxxxxxx", &[]).is_err());
    }

    #[test]
    fn normalize_path_cstr_folds_slashes_and_zeroes_tail() {
        let mut a = *b"//tex\\sub\\a.png\0tail";
        let mut b = *b"//tex/sub/a.png\0\0\0\0\0";
        normalize_path_cstr(&mut a);
        normalize_path_cstr(&mut b);
        assert_eq!(a, b);
        assert_eq!(&a[..16], b"//tex/sub/a.png\0");
        assert_eq!(&a[16..], &[0, 0, 0, 0]);
    }

    /// Build a minimal legacy 64-bit little-endian `.blend` containing one SDNA block and the
    /// given `(code, sdna_index, old_addr, nr, payload)` blocks, for pure-Rust digest unit tests.
    type SynthBlock<'a> = ([u8; 4], usize, u64, usize, &'a [u8]);

    fn synthetic_blend(
        types: &[(&str, u16)],
        structs: &[(usize, &[(&str, usize)])],
        blocks: &[SynthBlock<'_>],
    ) -> Vec<u8> {
        let mut names: Vec<&str> = Vec::new();
        for (_, members) in structs {
            for (name, _) in *members {
                if !names.contains(name) {
                    names.push(name);
                }
            }
        }
        let mut dna = Vec::new();
        dna.extend_from_slice(b"SDNA");
        let push_names = |buf: &mut Vec<u8>, tag: &[u8; 4], items: &[&str]| {
            buf.extend_from_slice(tag);
            buf.extend_from_slice(&(items.len() as u32).to_le_bytes());
            for item in items {
                buf.extend_from_slice(item.as_bytes());
                buf.push(0);
            }
            while !buf.len().is_multiple_of(4) {
                buf.push(0);
            }
        };
        push_names(&mut dna, b"NAME", &names);
        let type_names: Vec<&str> = types.iter().map(|(n, _)| *n).collect();
        push_names(&mut dna, b"TYPE", &type_names);
        dna.extend_from_slice(b"TLEN");
        for (_, sz) in types {
            dna.extend_from_slice(&sz.to_le_bytes());
        }
        while dna.len() % 4 != 0 {
            dna.push(0);
        }
        dna.extend_from_slice(b"STRC");
        dna.extend_from_slice(&(structs.len() as u32).to_le_bytes());
        for (ti, members) in structs {
            dna.extend_from_slice(&(*ti as u16).to_le_bytes());
            dna.extend_from_slice(&(members.len() as u16).to_le_bytes());
            for (mname, mt) in *members {
                let ni = names.iter().position(|n| n == mname).unwrap();
                dna.extend_from_slice(&(*mt as u16).to_le_bytes());
                dna.extend_from_slice(&(ni as u16).to_le_bytes());
            }
        }

        let mut out = Vec::new();
        out.extend_from_slice(b"BLENDER-v503");
        let push_block =
            |buf: &mut Vec<u8>, code: [u8; 4], sdna: usize, old: u64, nr: usize, data: &[u8]| {
                buf.extend_from_slice(&code);
                buf.extend_from_slice(&(data.len() as u32).to_le_bytes());
                buf.extend_from_slice(&old.to_le_bytes());
                buf.extend_from_slice(&(sdna as u32).to_le_bytes());
                buf.extend_from_slice(&(nr as u32).to_le_bytes());
                buf.extend_from_slice(data);
            };
        for &(code, sdna, old, nr, data) in blocks {
            push_block(&mut out, code, sdna, old, nr, data);
        }
        push_block(&mut out, *b"DNA1", 0, 0, 1, &dna);
        push_block(&mut out, *b"ENDB", 0, 0, 0, &[]);
        out
    }

    fn fixed_str(text: &[u8], cap: usize) -> Vec<u8> {
        let mut v = vec![0u8; cap];
        v[..text.len()].copy_from_slice(text);
        v
    }

    #[test]
    fn generated_node_types_survive_cold_reload_but_edits_do_not() {
        fn scene(legacy: u16, name: &[u8], setting: u16) -> Vec<u8> {
            let mut node = fixed_str(name, 64);
            node.extend(legacy.to_le_bytes());
            node.extend(setting.to_le_bytes());
            synthetic_blend(
                &[
                    ("char", 1),
                    ("short", 2),
                    ("raw_data", 0),
                    ("ID", 26),
                    ("bNode", 68),
                ],
                &[
                    (2, &[]),
                    (3, &[("name[16]", 0), ("flag", 1), ("*lib", 0)]),
                    (4, &[("idname[64]", 0), ("type", 1), ("custom1", 1)]),
                ],
                &[
                    (*b"NT\0\0", 1, 1, 1, &fixed_str(b"NTClump Hair", 26)),
                    (*b"DATA", 2, 2, 1, &node),
                ],
            )
        }
        let id = b"GeometryNodeGetGeometryComponent";
        let before = scene(5110, id, 7);
        let after = scene(5032, id, 7);
        let digest = |data: &[u8]| digest_blend(data, &[]).unwrap().global;
        assert_eq!(digest(&before), digest(&after));
        assert_eq!(
            sequence_digest(&before).unwrap(),
            sequence_digest(&after).unwrap()
        );
        assert_eq!(
            digest_blend_ids(&before).unwrap(),
            digest_blend_ids(&after).unwrap()
        );
        for edited in [
            scene(5032, b"Other", 7),
            scene(5032, id, 8),
            scene(4999, id, 7),
        ] {
            assert_ne!(digest(&before), digest(&edited));
            assert_ne!(
                sequence_digest(&before).unwrap(),
                sequence_digest(&edited).unwrap()
            );
            let diff = diff_saved_ids(&before, &ExactSave::from(&edited[..])).unwrap();
            assert_eq!(diff.categories["node_trees"].changed, ["Clump Hair"]);
        }
        assert_ne!(digest(&scene(5110, b"", 7)), digest(&scene(5032, b"", 7)));
    }

    #[test]
    fn path_fields_and_allocated_paths_hash_separator_neutrally() {
        // Types: 0=char(1), 1=short(2), 2=int(4), 3=raw_data(0), 4=ID(26),
        // 5=Image(58), 6=Text(34), 7=Strip(32), 8=StripElem(32),
        // 9=bNodeSocketValueString(36), 10=RenderData(32), 11=Scene(58)
        let types = [
            ("char", 1),
            ("short", 2),
            ("int", 4),
            ("raw_data", 0),
            ("ID", 26),
            ("Image", 58),
            ("Text", 34),
            ("Strip", 32),
            ("StripElem", 32),
            ("bNodeSocketValueString", 36),
            ("RenderData", 32),
            ("Scene", 58),
        ];
        let structs: &[(usize, &[(&str, usize)])] = &[
            (3, &[]),
            // 1: ID { name[16], short flag, void *lib } = 16 + 2 + 8 = 26
            (4, &[("name[16]", 0), ("flag", 1), ("*lib", 0)]),
            // 2: Image { ID id, char name[32] } = 26 + 32 = 58
            (5, &[("id", 4), ("name[32]", 0)]),
            // 3: Text { ID id, char *name } = 26 + 8 = 34
            (6, &[("id", 4), ("*name", 0)]),
            // 4: Strip { char dir[32] } = 32
            (7, &[("dir[32]", 0)]),
            // 5: StripElem { char name[32] } = 32
            (8, &[("name[32]", 0)]),
            // 6: bNodeSocketValueString { int subtype, char value[32] } = 4 + 32 = 36
            (9, &[("subtype", 2), ("value[32]", 0)]),
            // 7: RenderData { char pic[32] } = 32
            (10, &[("pic[32]", 0)]),
            // 8: Scene { ID id, RenderData r } = 26 + 32 = 58
            (11, &[("id", 4), ("r", 10)]),
        ];

        let make_id = |name: &[u8]| -> Vec<u8> {
            let mut v = fixed_str(name, 16);
            v.extend_from_slice(&0u16.to_le_bytes());
            v.extend_from_slice(&0u64.to_le_bytes());
            v
        };

        let build = |sep: u8, plain_sock_sep: u8| -> Vec<u8> {
            let with_sep = |s: &str, ch: u8| -> Vec<u8> {
                s.bytes().map(|b| if b == b'/' { ch } else { b }).collect()
            };
            let mut img = make_id(b"IMImg");
            img.extend_from_slice(&fixed_str(&with_sep("tex/a.png", sep), 32));

            let mut txt = make_id(b"TXNote");
            let txt_ptr = 0x2000u64;
            txt.extend_from_slice(&txt_ptr.to_le_bytes());
            let mut txt_path = with_sep("dir/note.txt", sep);
            txt_path.push(0);

            let mut sc = make_id(b"SCScene");
            sc.extend_from_slice(&fixed_str(&with_sep("out/frame_", sep), 32));
            let strip = fixed_str(&with_sep("seq/dir/", sep), 32);
            let elem = fixed_str(&with_sep("sub/f.png", sep), 32);

            let mut fp_sock = PROP_FILEPATH.to_le_bytes().to_vec();
            fp_sock.extend_from_slice(&fixed_str(&with_sep("gn/file.obj", sep), 32));

            let mut str_sock = 0u32.to_le_bytes().to_vec();
            str_sock.extend_from_slice(&fixed_str(&with_sep("plain/text", plain_sock_sep), 32));

            synthetic_blend(
                &types,
                structs,
                &[
                    (*b"IM\0\0", 2, 0x1000, 1, &img),
                    (*b"TX\0\0", 3, 0x1100, 1, &txt),
                    (*b"DATA", 0, txt_ptr, txt_path.len(), &txt_path),
                    (*b"SC\0\0", 8, 0x1200, 1, &sc),
                    (*b"DATA", 4, 0x2100, 1, &strip),
                    (*b"DATA", 5, 0x2200, 1, &elem),
                    (*b"DATA", 6, 0x2300, 1, &fp_sock),
                    (*b"DATA", 6, 0x2400, 1, &str_sock),
                ],
            )
        };

        let slash = build(b'/', b'/');
        let backslash = build(b'\\', b'/');
        assert_eq!(
            digest_blend_ids(&slash).unwrap(),
            digest_blend_ids(&backslash).unwrap(),
            "all path fields, allocated paths, and PROP_FILEPATH sockets must hash separator-neutrally"
        );
        assert_eq!(
            digest_blend(&slash, &[]).unwrap().global,
            digest_blend(&backslash, &[]).unwrap().global
        );

        // Non-filepath bNodeSocketValueString (subtype=0) must STILL distinguish `\` from `/`.
        let plain_diff = build(b'/', b'\\');
        assert_ne!(
            digest_blend_ids(&slash).unwrap(),
            digest_blend_ids(&plain_diff).unwrap(),
            "non-filepath string socket must keep `\\` distinct from `/`"
        );
    }
}
