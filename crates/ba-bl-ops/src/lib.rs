//! Native Rust + Psychoscript implementations of Blender 5.4 headless-useful
//! scripts/startup/bl_operators/ operators and of the pose_library add-on (scripts/addons_core/
//! pose_library/), as the "bl_ops" builtin module.
//!
//! The metadata table reproduces the live RNA of each stock operator: its idname, label,
//! description, options and every declared property (name, type, subtype, default, range,
//! enum items), plus the three facts the table owns beyond RNA: whether the body is JavaScript
//! (`OpDispatch::Js`) or runs in the host (`OpDispatch::Host`), whether the operator reads or
//! writes a file, and the context its poll() needs. js_module_source() concatenates the modular
//! JavaScript implementation with this table as JSON, so the runtime defaults, schemas and
//! operator bodies cannot drift apart.
//!
//! A host-dispatched operator has its metadata here and its body in ba-commands (the bvh, SVG
//! and UV-layout add-ons, the FBX/glTF exchange formats and Cycles' denoise/merge): schema.search
//! and schema.describe see their full schemas, and bpy.ops reaches RNA for them instead of the
//! JavaScript runtime. `is_host_dispatched` reads that one flag, so no separate list can drift
//! from the table.
//!
//! Zero C++: everything here is Rust metadata and JavaScript run by script.run.

mod specs_b3;

pub const BLENDER_VERSION: &str = "5.4.0 Alpha";

mod specs_b5;
mod specs_bvh;
mod specs_host_io;

mod specs_poselib;
mod specs_svg;

/// Where an operator's body runs: the bl_ops JavaScript runtime, or the host (ba-commands) for
/// the operations that read and write files and Blender data through native code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpDispatch {
    /// The body is JavaScript in js/, registered with __bl_register; bpy.ops runs it in the VM.
    Js,
    /// The metadata is here and the body is in ba-commands; bpy.ops goes through the host
    /// operator dispatcher, which owns the poll and the file policy for it.
    Host,
}

/// The context an operator's poll() needs, as the one fact schema.describe reads to say why an
/// operator cannot run in the current session. It is a requirement (what must be in context),
/// never a claim about the current session: the live check happens in schema.describe, which
/// reads the session's context and names what is missing in poll_error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextRequirement {
    /// Nothing beyond a scene: the operators that poll true everywhere.
    Always,
    /// An active object (context.object / context.active_object).
    ActiveObject,
    /// An editable active object in object or pose mode.
    EditableObject,
    /// The active object in object mode (context.mode == 'OBJECT').
    ObjectMode,
    /// An active mesh object.
    ActiveMesh,
    /// The active object in edit mode on a mesh (context.mode == 'EDIT_MESH').
    EditMesh,
    /// An active mesh object with a UV layer (uv.export_layout's poll).
    ActiveUvMesh,
    /// The active object with a rigid body (context.object.rigid_body).
    ActiveRigidBody,
    /// An editable grease pencil object with an active layer.
    ActiveGreasePencil,
    /// An armature object, in any mode.
    ActiveArmature,
    /// An armature in edit or pose mode.
    EditOrPoseArmature,
    /// An armature in pose mode with a pose (pose-mode operators).
    PoseArmature,
    /// Pose mode and an active pose selection set (the *_NeedSelSetMixin poll).
    PoseSelectionSet,
    /// An active constraint in context (context.constraint).
    ActiveConstraint,
    /// An animated ID in context (context.animated_id).
    AnimatedId,
    /// An active NLA strip in context (context.nla_strip).
    ActiveNlaStrip,
    /// An asset in context (context.asset, an Asset Browser selection).
    ActiveAsset,
    /// An Asset Browser area in context (context.space_data, browse mode ASSETS).
    AssetBrowser,
    /// A world whose node tree can render a volume (world.convert_volume_to_mesh).
    ActiveWorld,
    /// An active light (cycles.use_shading_nodes' poll).
    ActiveLight,
    /// An editable (non-linked) scene.
    EditableScene,
    /// A non-empty object selection.
    Selection,
    /// The scene's sequence editor.
    Sequencer,
    /// The sequence editor and its active strip.
    SequencerStrip,
    /// A Freestyle line set in the view layer's Freestyle settings.
    FreestyleLineSet,
    /// An Action in context (context.id, asset.assign_action's poll).
    ActionInContext,
    /// Pose mode and an Action asset in context (PoseAssetUser.poll).
    PoseAsset,
    /// The pose Action the clipboard/previous-action state names.
    PreviousPoseAction,
    /// An editor a headless build has not got (a 3D viewport, a node editor, an outliner).
    /// Nothing in the table needs it today; it exists so a future operator can say so.
    GuiOnly,
}

impl ContextRequirement {
    /// Whether a headless session supplies the requirement itself, as live state.
    ///
    /// False is not "unsupported": an operator whose poll reads a screen pointer is reachable
    /// when the caller passes that pointer as a context override (the runtime's override members
    /// and bpy's temp_override names), and schema.describe publishes which override in
    /// poll_error. True means the poll can pass in a headless session as it stands; a GUI-editor
    /// requirement is false because nothing a caller passes can make one exist.
    pub fn headless(self) -> bool {
        !matches!(
            self,
            Self::GuiOnly
                | Self::AnimatedId
                | Self::ActiveNlaStrip
                | Self::ActiveAsset
                | Self::AssetBrowser
                | Self::ActionInContext
                | Self::PoseAsset
        )
    }

    /// The context override a caller must pass for a requirement the live session cannot supply,
    /// as schema.describe's poll_error names it: the runtime's override member(s), e.g.
    /// "asset browser (space_data, area)" for poselib.paste_asset. None for a requirement live
    /// state satisfies, and for a GUI-only one, which no override can.
    pub fn override_needs(self) -> Option<&'static str> {
        match self {
            Self::AssetBrowser => Some("asset browser (space_data, area)"),
            Self::ActiveAsset | Self::PoseAsset => Some("an asset (context.asset)"),
            Self::ActionInContext => Some("an Action (context.id)"),
            Self::AnimatedId => Some("an animated ID (context.animated_id)"),
            Self::ActiveNlaStrip => Some("an NLA strip (context.nla_strip)"),
            _ => None,
        }
    }

    /// What the requirement asks for, as a poll_error names it.
    pub fn needs(self) -> &'static str {
        match self {
            Self::Always => "no context beyond a scene",
            Self::ActiveObject => "an active object",
            Self::EditableObject => "an editable active object in object or pose mode",
            Self::ObjectMode => "object mode (context.mode == 'OBJECT')",
            Self::ActiveMesh => "an active mesh object",
            Self::EditMesh => "the mesh edit mode (context.mode == 'EDIT_MESH')",
            Self::ActiveUvMesh => "an active mesh object with a UV layer",
            Self::ActiveRigidBody => "an active object with a rigid body",
            Self::ActiveGreasePencil => "an editable grease pencil object with an active layer",
            Self::ActiveArmature => "an armature object",
            Self::EditOrPoseArmature => "an armature in edit or pose mode",
            Self::PoseArmature => "an armature in pose mode",
            Self::PoseSelectionSet => "pose mode and an active selection set",
            Self::ActiveConstraint => "an active constraint (context.constraint)",
            Self::AnimatedId => "an animated ID (context.animated_id)",
            Self::ActiveNlaStrip => "an active NLA strip (context.nla_strip)",
            Self::ActiveAsset => "an asset in context (context.asset)",
            Self::AssetBrowser => "an Asset Browser in context (context.space_data)",
            Self::ActiveWorld => "a world whose output node has a volume",
            Self::ActiveLight => "an active light",
            Self::EditableScene => "an editable scene",
            Self::Selection => "a non-empty object selection",
            Self::Sequencer => "the sequence editor",
            Self::SequencerStrip => "the sequence editor and an active strip",
            Self::FreestyleLineSet => "a Freestyle line set",
            Self::ActionInContext => "an Action in context (context.id)",
            Self::PoseAsset => "pose mode and an Action asset in context (context.asset)",
            Self::PreviousPoseAction => "an Action asset the previous-action state names",
            Self::GuiOnly => "a GUI editor",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PropKind {
    Bool,
    Int,
    Float,
    String,
    Enum,
    /// An RNA collection of structs (e.g. wm.batch_rename.actions or ImportHelper's `files`).
    Collection,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PropDefault {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(&'static str),
    Flags(&'static [&'static str]),
    Ints(&'static [i64]),
    Floats(&'static [f64]),
    Bools(&'static [bool]),
    Strs(&'static [&'static str]),
}

#[derive(Debug, Clone, Copy)]
pub struct EnumItem {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
}

#[derive(Debug, Clone, Copy)]
pub struct PropSpec {
    pub name: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub kind: PropKind,
    pub subtype: &'static str,
    /// RNA array length: 0 for a scalar, 2..4 for a vector property.
    pub array_length: u8,
    pub is_enum_flag: bool,
    pub default: PropDefault,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub soft_min: Option<f64>,
    pub soft_max: Option<f64>,
    pub items: &'static [EnumItem],
    pub is_hidden: bool,
    pub is_required: bool,
    pub options: &'static [&'static str],
}

#[derive(Debug, Clone, Copy)]
pub struct OpSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub options: &'static [&'static str],
    pub props: &'static [PropSpec],
    /// Where the body runs. One flag for the whole table: is_host_dispatched() reads it, so no
    /// second list of BVH/UV/SVG/glTF/FBX/Cycles ids can drift from the table.
    pub dispatch: OpDispatch,
    /// Whether calling the operator reads or writes a file (and therefore needs the host's file
    /// policy rather than only Blender data).
    pub requires_file_io: bool,
    /// What its poll() needs in context.
    pub context_requirement: ContextRequirement,
}

impl OpSpec {
    /// The fields an operator that needs nothing special shares: a JavaScript body, no file I/O
    /// and no context requirement. A spec names its own id, label, description and props and
    /// takes the rest from here (`..OpSpec::PLAIN`); a spec that differs names the field, and
    /// the tests check the whole table (every JavaScript id has a body, and the file-I/O set is
    /// exactly the operators that touch files), so a forgotten field cannot pass unnoticed.
    pub const PLAIN: OpSpec = OpSpec {
        id: "",
        label: "",
        description: "",
        options: &[],
        props: &[],
        dispatch: OpDispatch::Js,
        requires_file_io: false,
        context_requirement: ContextRequirement::Always,
    };

    /// The property called name, when the operator declares one.
    pub fn prop(&self, name: &str) -> Option<&'static PropSpec> {
        self.props.iter().find(|p| p.name == name)
    }
}

mod specs_b2;
mod specs_b4;
mod specs_uv_layout;

/// Batch 1's native operators, in Blender registration order. Later batches live in their
/// own specs_<batch>.rs and all_specs() (below) is the whole table.
pub static SPECS: &[OpSpec] = &[
    OpSpec {
        id: "mesh.primitive_torus_add",
        label: "Add Torus",
        description: "Construct a torus mesh",
        options: &["PRESET", "REGISTER", "UNDO"],
        props: &[
            PropSpec {
                name: "align",
                label: "Align",
                description: "",
                kind: PropKind::Enum,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Str("WORLD"),
                min: None,
                max: None,
                soft_min: None,
                soft_max: None,
                items: &[
                    EnumItem {
                        id: "WORLD",
                        label: "World",
                        description: "Align the new object to the world",
                    },
                    EnumItem {
                        id: "VIEW",
                        label: "View",
                        description: "Align the new object to the view",
                    },
                    EnumItem {
                        id: "CURSOR",
                        label: "3D Cursor",
                        description: "Use the 3D cursor orientation for the new object",
                    },
                ],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "location",
                label: "Location",
                description: "",
                kind: PropKind::Float,
                subtype: "TRANSLATION",
                array_length: 3,
                is_enum_flag: false,
                default: PropDefault::Floats(&[0.0, 0.0, 0.0]),
                min: Some(-3.4028234663852886e+38),
                max: Some(3.4028234663852886e+38),
                soft_min: Some(-3.4028234663852886e+38),
                soft_max: Some(3.4028234663852886e+38),
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "rotation",
                label: "Rotation",
                description: "",
                kind: PropKind::Float,
                subtype: "EULER",
                array_length: 3,
                is_enum_flag: false,
                default: PropDefault::Floats(&[0.0, 0.0, 0.0]),
                min: Some(-3.4028234663852886e+38),
                max: Some(3.4028234663852886e+38),
                soft_min: Some(-3.4028234663852886e+38),
                soft_max: Some(3.4028234663852886e+38),
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "major_segments",
                label: "Major Segments",
                description: "Number of segments for the main ring of the torus",
                kind: PropKind::Int,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Int(48),
                min: Some(3.0),
                max: Some(256.0),
                soft_min: Some(3.0),
                soft_max: Some(256.0),
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "minor_segments",
                label: "Minor Segments",
                description: "Number of segments for the minor ring of the torus",
                kind: PropKind::Int,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Int(12),
                min: Some(3.0),
                max: Some(256.0),
                soft_min: Some(3.0),
                soft_max: Some(256.0),
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "mode",
                label: "Dimensions Mode",
                description: "",
                kind: PropKind::Enum,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Str("MAJOR_MINOR"),
                min: None,
                max: None,
                soft_min: None,
                soft_max: None,
                items: &[
                    EnumItem {
                        id: "MAJOR_MINOR",
                        label: "Major/Minor",
                        description: "Use the major/minor radii for torus dimensions",
                    },
                    EnumItem {
                        id: "EXT_INT",
                        label: "Exterior/Interior",
                        description: "Use the exterior/interior radii for torus dimensions",
                    },
                ],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "major_radius",
                label: "Major Radius",
                description: "Radius from the origin to the center of the cross sections",
                kind: PropKind::Float,
                subtype: "DISTANCE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Float(1.0),
                min: Some(0.0),
                max: Some(10000.0),
                soft_min: Some(0.0),
                soft_max: Some(100.0),
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "minor_radius",
                label: "Minor Radius",
                description: "Radius of the torus's cross section",
                kind: PropKind::Float,
                subtype: "DISTANCE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Float(0.25),
                min: Some(0.0),
                max: Some(10000.0),
                soft_min: Some(0.0),
                soft_max: Some(100.0),
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "abso_major_rad",
                label: "Exterior Radius",
                description: "Total Exterior Radius of the torus",
                kind: PropKind::Float,
                subtype: "DISTANCE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Float(1.25),
                min: Some(0.0),
                max: Some(10000.0),
                soft_min: Some(0.0),
                soft_max: Some(100.0),
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "abso_minor_rad",
                label: "Interior Radius",
                description: "Total Interior Radius of the torus",
                kind: PropKind::Float,
                subtype: "DISTANCE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Float(0.75),
                min: Some(0.0),
                max: Some(10000.0),
                soft_min: Some(0.0),
                soft_max: Some(100.0),
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "generate_uvs",
                label: "Generate UVs",
                description: "Generate a default UV map",
                kind: PropKind::Bool,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Bool(true),
                min: None,
                max: None,
                soft_min: None,
                soft_max: None,
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
        ],
        context_requirement: crate::ContextRequirement::EditableScene,
        ..OpSpec::PLAIN
    },
    OpSpec {
        id: "mesh.select_next_item",
        label: "Select Next Element",
        description: "Select the next element (using selection order)",
        options: &["REGISTER", "UNDO"],
        props: &[],
        context_requirement: crate::ContextRequirement::EditMesh,
        ..OpSpec::PLAIN
    },
    OpSpec {
        id: "mesh.select_prev_item",
        label: "Select Previous Element",
        description: "Select the previous element (using selection order)",
        options: &["REGISTER", "UNDO"],
        props: &[],
        context_requirement: crate::ContextRequirement::EditMesh,
        ..OpSpec::PLAIN
    },
    OpSpec {
        id: "object.align",
        label: "Align Objects",
        description: "Align objects",
        options: &["REGISTER", "UNDO"],
        props: &[
            PropSpec {
                name: "bb_quality",
                label: "High Quality",
                description: "Enables high quality but slow calculation of the bounding box for perfect results on complex shape meshes with rotation/scale",
                kind: PropKind::Bool,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Bool(true),
                min: None,
                max: None,
                soft_min: None,
                soft_max: None,
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "align_mode",
                label: "Align Mode",
                description: "Side of object to use for alignment",
                kind: PropKind::Enum,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Str("OPT_2"),
                min: None,
                max: None,
                soft_min: None,
                soft_max: None,
                items: &[
                    EnumItem {
                        id: "OPT_1",
                        label: "Negative Sides",
                        description: "",
                    },
                    EnumItem {
                        id: "OPT_2",
                        label: "Centers",
                        description: "",
                    },
                    EnumItem {
                        id: "OPT_3",
                        label: "Positive Sides",
                        description: "",
                    },
                ],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "relative_to",
                label: "Relative To",
                description: "Reference location to align to",
                kind: PropKind::Enum,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Str("OPT_4"),
                min: None,
                max: None,
                soft_min: None,
                soft_max: None,
                items: &[
                    EnumItem {
                        id: "OPT_1",
                        label: "Scene Origin",
                        description: "Use the scene origin as the position for the selected objects to align to",
                    },
                    EnumItem {
                        id: "OPT_2",
                        label: "3D Cursor",
                        description: "Use the 3D cursor as the position for the selected objects to align to",
                    },
                    EnumItem {
                        id: "OPT_3",
                        label: "Selection",
                        description: "Use the selected objects as the position for the selected objects to align to",
                    },
                    EnumItem {
                        id: "OPT_4",
                        label: "Active",
                        description: "Use the active object as the position for the selected objects to align to",
                    },
                ],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "align_axis",
                label: "Align",
                description: "Align to axis",
                kind: PropKind::Enum,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: true,
                default: PropDefault::Flags(&[]),
                min: None,
                max: None,
                soft_min: None,
                soft_max: None,
                items: &[
                    EnumItem {
                        id: "X",
                        label: "X",
                        description: "",
                    },
                    EnumItem {
                        id: "Y",
                        label: "Y",
                        description: "",
                    },
                    EnumItem {
                        id: "Z",
                        label: "Z",
                        description: "",
                    },
                ],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
        ],
        context_requirement: crate::ContextRequirement::ObjectMode,
        ..OpSpec::PLAIN
    },
    OpSpec {
        id: "object.anim_transforms_to_deltas",
        label: "Animated Transforms to Deltas",
        description: "Convert object animation for normal transforms to delta transforms",
        options: &["REGISTER", "UNDO"],
        props: &[],
        context_requirement: crate::ContextRequirement::EditableScene,
        ..OpSpec::PLAIN
    },
    OpSpec {
        id: "object.assign_property_defaults",
        label: "Assign Custom Property Values as Default",
        description: "Assign the current values of custom properties as their defaults, for use as part of the rest pose state in NLA track mixing",
        options: &["REGISTER", "UNDO"],
        props: &[
            PropSpec {
                name: "process_data",
                label: "Process data properties",
                description: "",
                kind: PropKind::Bool,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Bool(true),
                min: None,
                max: None,
                soft_min: None,
                soft_max: None,
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "process_bones",
                label: "Process bone properties",
                description: "",
                kind: PropKind::Bool,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Bool(true),
                min: None,
                max: None,
                soft_min: None,
                soft_max: None,
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
        ],
        context_requirement: crate::ContextRequirement::EditableObject,
        ..OpSpec::PLAIN
    },
    OpSpec {
        id: "object.hide_render_clear_all",
        label: "Clear All Restrict Render",
        description: "Reveal all render objects by setting the hide render flag",
        options: &["REGISTER", "UNDO"],
        props: &[],
        ..OpSpec::PLAIN
    },
    OpSpec {
        id: "object.instance_offset_from_cursor",
        label: "Set Offset from Cursor",
        description: "Set offset used for collection instances based on cursor position",
        options: &["INTERNAL", "UNDO"],
        props: &[],
        ..OpSpec::PLAIN
    },
    OpSpec {
        id: "object.instance_offset_from_object",
        label: "Set Offset from Object",
        description: "Set offset used for collection instances based on the active object position",
        options: &["INTERNAL", "UNDO"],
        props: &[],
        context_requirement: crate::ContextRequirement::ActiveObject,
        ..OpSpec::PLAIN
    },
    OpSpec {
        id: "object.instance_offset_to_cursor",
        label: "Set Cursor to Offset",
        description: "Set cursor position to the offset used for collection instances",
        options: &["INTERNAL", "UNDO"],
        props: &[],
        ..OpSpec::PLAIN
    },
    OpSpec {
        id: "object.isolate_type_render",
        label: "Restrict Render Unselected",
        description: "Hide unselected render objects of same type as active by setting the hide render flag",
        options: &["REGISTER", "UNDO"],
        props: &[],
        context_requirement: crate::ContextRequirement::ActiveObject,
        ..OpSpec::PLAIN
    },
    OpSpec {
        id: "object.join_uvs",
        label: "Transfer UV Maps",
        description: "Transfer UV Maps from active to selected objects (needs matching geometry)",
        options: &["REGISTER", "UNDO"],
        props: &[],
        context_requirement: crate::ContextRequirement::ActiveMesh,
        ..OpSpec::PLAIN
    },
    OpSpec {
        id: "object.make_dupli_face",
        label: "Make Instance Face",
        description: "Convert objects into instanced faces",
        options: &["REGISTER", "UNDO"],
        props: &[],
        ..OpSpec::PLAIN
    },
    OpSpec {
        id: "object.randomize_transform",
        label: "Randomize Transform",
        description: "Randomize objects location, rotation, and scale",
        options: &["REGISTER", "UNDO"],
        props: &[
            PropSpec {
                name: "random_seed",
                label: "Random Seed",
                description: "Seed value for the random generator",
                kind: PropKind::Int,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Int(0),
                min: Some(0.0),
                max: Some(10000.0),
                soft_min: Some(0.0),
                soft_max: Some(10000.0),
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "use_delta",
                label: "Transform Delta",
                description: "Randomize delta transform values instead of regular transform",
                kind: PropKind::Bool,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Bool(false),
                min: None,
                max: None,
                soft_min: None,
                soft_max: None,
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "use_loc",
                label: "Randomize Location",
                description: "Randomize the location values",
                kind: PropKind::Bool,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Bool(true),
                min: None,
                max: None,
                soft_min: None,
                soft_max: None,
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "loc",
                label: "Location",
                description: "Maximum distance the objects can spread over each axis",
                kind: PropKind::Float,
                subtype: "TRANSLATION",
                array_length: 3,
                is_enum_flag: false,
                default: PropDefault::Floats(&[0.0, 0.0, 0.0]),
                min: Some(-100.0),
                max: Some(100.0),
                soft_min: Some(-100.0),
                soft_max: Some(100.0),
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "use_rot",
                label: "Randomize Rotation",
                description: "Randomize the rotation values",
                kind: PropKind::Bool,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Bool(true),
                min: None,
                max: None,
                soft_min: None,
                soft_max: None,
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "rot",
                label: "Rotation",
                description: "Maximum rotation over each axis",
                kind: PropKind::Float,
                subtype: "EULER",
                array_length: 3,
                is_enum_flag: false,
                default: PropDefault::Floats(&[0.0, 0.0, 0.0]),
                min: Some(-3.141592025756836),
                max: Some(3.141592025756836),
                soft_min: Some(-3.141592025756836),
                soft_max: Some(3.141592025756836),
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "use_scale",
                label: "Randomize Scale",
                description: "Randomize the scale values",
                kind: PropKind::Bool,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Bool(true),
                min: None,
                max: None,
                soft_min: None,
                soft_max: None,
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "scale_even",
                label: "Scale Even",
                description: "Use the same scale value for all axis",
                kind: PropKind::Bool,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Bool(false),
                min: None,
                max: None,
                soft_min: None,
                soft_max: None,
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "scale",
                label: "Scale",
                description: "Maximum scale randomization over each axis",
                kind: PropKind::Float,
                subtype: "NONE",
                array_length: 3,
                is_enum_flag: false,
                default: PropDefault::Floats(&[1.0, 1.0, 1.0]),
                min: Some(-100.0),
                max: Some(100.0),
                soft_min: Some(-100.0),
                soft_max: Some(100.0),
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
        ],
        context_requirement: crate::ContextRequirement::ObjectMode,
        ..OpSpec::PLAIN
    },
    OpSpec {
        id: "object.select_camera",
        label: "Select Camera",
        description: "Select the active camera",
        options: &["REGISTER", "UNDO"],
        props: &[PropSpec {
            name: "extend",
            label: "Extend",
            description: "Extend the selection",
            kind: PropKind::Bool,
            subtype: "NONE",
            array_length: 0,
            is_enum_flag: false,
            default: PropDefault::Bool(false),
            min: None,
            max: None,
            soft_min: None,
            soft_max: None,
            items: &[],
            is_hidden: false,
            is_required: false,
            options: &[],
        }],
        ..OpSpec::PLAIN
    },
    OpSpec {
        id: "object.select_hierarchy",
        label: "Select Hierarchy",
        description: "Select object relative to the active object's position in the hierarchy",
        options: &["REGISTER", "UNDO"],
        props: &[
            PropSpec {
                name: "direction",
                label: "Direction",
                description: "Direction to select in the hierarchy",
                kind: PropKind::Enum,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Str("PARENT"),
                min: None,
                max: None,
                soft_min: None,
                soft_max: None,
                items: &[
                    EnumItem {
                        id: "PARENT",
                        label: "Parent",
                        description: "",
                    },
                    EnumItem {
                        id: "CHILD",
                        label: "Child",
                        description: "",
                    },
                ],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "extend",
                label: "Extend",
                description: "Extend the existing selection",
                kind: PropKind::Bool,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Bool(false),
                min: None,
                max: None,
                soft_min: None,
                soft_max: None,
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
        ],
        context_requirement: crate::ContextRequirement::ActiveObject,
        ..OpSpec::PLAIN
    },
    OpSpec {
        id: "object.select_pattern",
        label: "Select Pattern",
        description: "Select objects matching a naming pattern",
        options: &["REGISTER", "UNDO"],
        props: &[
            PropSpec {
                name: "pattern",
                label: "Pattern",
                description: "Name filter using '*', '?' and '[abc]' unix style wildcards",
                kind: PropKind::String,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Str("*"),
                min: None,
                max: None,
                soft_min: None,
                soft_max: None,
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "case_sensitive",
                label: "Case Sensitive",
                description: "Do a case sensitive compare",
                kind: PropKind::Bool,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Bool(false),
                min: None,
                max: None,
                soft_min: None,
                soft_max: None,
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "extend",
                label: "Extend",
                description: "Extend the existing selection",
                kind: PropKind::Bool,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Bool(true),
                min: None,
                max: None,
                soft_min: None,
                soft_max: None,
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
        ],
        ..OpSpec::PLAIN
    },
    OpSpec {
        id: "object.shape_key_transfer",
        label: "Transfer Shape Key",
        description: "Copy the active shape key of another selected object to this one",
        options: &["REGISTER", "UNDO"],
        props: &[
            PropSpec {
                name: "mode",
                label: "Transformation Mode",
                description: "Relative shape positions to the new shape method",
                kind: PropKind::Enum,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Str("OFFSET"),
                min: None,
                max: None,
                soft_min: None,
                soft_max: None,
                items: &[
                    EnumItem {
                        id: "OFFSET",
                        label: "Offset",
                        description: "Apply the relative positional offset",
                    },
                    EnumItem {
                        id: "RELATIVE_FACE",
                        label: "Relative Face",
                        description: "Calculate relative position (using faces)",
                    },
                    EnumItem {
                        id: "RELATIVE_EDGE",
                        label: "Relative Edge",
                        description: "Calculate relative position (using edges)",
                    },
                ],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "use_clamp",
                label: "Clamp Offset",
                description: "Clamp the transformation to the distance each vertex moves in the original shape",
                kind: PropKind::Bool,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Bool(false),
                min: None,
                max: None,
                soft_min: None,
                soft_max: None,
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
        ],
        context_requirement: crate::ContextRequirement::ActiveMesh,
        ..OpSpec::PLAIN
    },
    OpSpec {
        id: "object.subdivision_set",
        label: "Subdivision Set",
        description: "Sets a Subdivision Surface level (1 to 5)",
        options: &["REGISTER", "UNDO"],
        props: &[
            PropSpec {
                name: "level",
                label: "Level",
                description: "",
                kind: PropKind::Int,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Int(1),
                min: Some(-100.0),
                max: Some(100.0),
                soft_min: Some(-6.0),
                soft_max: Some(6.0),
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "relative",
                label: "Relative",
                description: "Apply the subdivision surface level as an offset relative to the current level",
                kind: PropKind::Bool,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Bool(false),
                min: None,
                max: None,
                soft_min: None,
                soft_max: None,
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "ensure_modifier",
                label: "Ensure Modifier",
                description: "Create the corresponding modifier if it does not exist",
                kind: PropKind::Bool,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Bool(true),
                min: None,
                max: None,
                soft_min: None,
                soft_max: None,
                items: &[],
                is_hidden: true,
                is_required: false,
                options: &[],
            },
        ],
        ..OpSpec::PLAIN
    },
    OpSpec {
        id: "object.transforms_to_deltas",
        label: "Transforms to Deltas",
        description: "Convert normal object transforms to delta transforms, any existing delta transforms will be included as well",
        options: &["REGISTER", "UNDO"],
        props: &[
            PropSpec {
                name: "mode",
                label: "Mode",
                description: "Which transforms to transfer",
                kind: PropKind::Enum,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Str("ALL"),
                min: None,
                max: None,
                soft_min: None,
                soft_max: None,
                items: &[
                    EnumItem {
                        id: "ALL",
                        label: "All Transforms",
                        description: "Transfer location, rotation, and scale transforms",
                    },
                    EnumItem {
                        id: "LOC",
                        label: "Location",
                        description: "Transfer location transforms only",
                    },
                    EnumItem {
                        id: "ROT",
                        label: "Rotation",
                        description: "Transfer rotation transforms only",
                    },
                    EnumItem {
                        id: "SCALE",
                        label: "Scale",
                        description: "Transfer scale transforms only",
                    },
                ],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
            PropSpec {
                name: "reset_values",
                label: "Reset Values",
                description: "Clear transform values after transferring to deltas",
                kind: PropKind::Bool,
                subtype: "NONE",
                array_length: 0,
                is_enum_flag: false,
                default: PropDefault::Bool(true),
                min: None,
                max: None,
                soft_min: None,
                soft_max: None,
                items: &[],
                is_hidden: false,
                is_required: false,
                options: &[],
            },
        ],
        context_requirement: crate::ContextRequirement::EditableScene,
        ..OpSpec::PLAIN
    },
    OpSpec {
        id: "render.swap_dimensions",
        label: "Swap Dimensions",
        description: "Flip X and Y resolutions",
        options: &["INTERNAL"],
        props: &[],
        ..OpSpec::PLAIN
    },
    OpSpec {
        id: "wm.blend_strings_utf8_validate",
        label: "Validate .blend strings",
        description: "Check and fix all strings in current .blend file to be valid UTF-8 Unicode (needed for some old, 2.4x area files)",
        options: &["REGISTER"],
        props: &[],
        ..OpSpec::PLAIN
    },
    OpSpec {
        id: "world.convert_volume_to_mesh",
        label: "Convert Volume",
        description: "Convert the volume of a world to a mesh. The world's volume used to be rendered by EEVEE Legacy. Conversion is needed for it to render properly",
        options: &["REGISTER", "UNDO"],
        props: &[],
        context_requirement: crate::ContextRequirement::ActiveWorld,
        ..OpSpec::PLAIN
    },
];

/// Every batch's operator table, in registration order. A new batch appends its own file's
/// `SPECS` here, so batches never share an edit in the table itself.
pub static BATCHES: &[&[OpSpec]] = &[
    SPECS,
    specs_b2::SPECS,
    specs_b3::SPECS,
    specs_b4::SPECS,
    specs_b5::SPECS,
    specs_uv_layout::SPECS,
    specs_poselib::SPECS,
    specs_svg::SPECS,
    specs_bvh::SPECS,
    specs_host_io::SPECS,
];

/// Whether the identifier, canonical lowercase category.name, is host-dispatched: metadata in
/// this table, body in ba-commands. The answer is the spec's own dispatch flag, so the table is
/// the only source of truth for which ids JavaScript implements and which the host does.
pub fn is_host_dispatched(id: &str) -> bool {
    find_spec(id).is_some_and(|spec| spec.dispatch == OpDispatch::Host)
}

/// Whether the identifier, canonical lowercase category.name, is implemented natively by the
/// bl_ops runtime (JavaScript bodies beside this table).
pub fn is_native_bl_op(id: &str) -> bool {
    find_spec(id).is_some_and(|spec| spec.dispatch == OpDispatch::Js)
}

/// Whether calling the identifier reads or writes a file (it needs the host's file policy).
pub fn requires_file_io(id: &str) -> bool {
    find_spec(id).is_some_and(|spec| spec.requires_file_io)
}

/// Every operator whose body is JavaScript, in registration order.
pub fn js_ops() -> impl Iterator<Item = &'static OpSpec> {
    all_specs()
        .iter()
        .filter(|spec| spec.dispatch == OpDispatch::Js)
}

/// Every host-dispatched operator, in registration order.
pub fn host_ops() -> impl Iterator<Item = &'static OpSpec> {
    all_specs()
        .iter()
        .filter(|spec| spec.dispatch == OpDispatch::Host)
}

/// Every native operator, in Blender registration order.
pub fn all_specs() -> &'static [OpSpec] {
    static ALL: std::sync::OnceLock<Vec<OpSpec>> = std::sync::OnceLock::new();
    ALL.get_or_init(|| {
        BATCHES
            .iter()
            .flat_map(|batch| batch.iter().copied())
            .collect()
    })
    .as_slice()
}

/// The native operator called id.
pub fn find_spec(id: &str) -> Option<&'static OpSpec> {
    all_specs().iter().find(|spec| spec.id == id)
}

/// The JavaScript parts of the "bl_ops" builtin module, concatenated in this order. Every batch
/// after the first adds its operators in its own file, so parallel work never touches one file;
/// addon_poselib.js is the add-on module (scripts/addons_core/pose_library) rather than a batch
/// of startup operators.
pub const JS_PARTS: [&str; 7] = [
    include_str!("js/runtime.js"),
    include_str!("js/b1_core_object_mesh.js"),
    include_str!("js/b2_uv_paint_img_gn.js"),
    include_str!("js/b3_fx_physics_constraints.js"),
    include_str!("js/b4_anim_rig_transform.js"),
    include_str!("js/b5_seq_freestyle_props.js"),
    include_str!("js/addon_poselib.js"),
];

/// The JavaScript parts by file name, for the host and the tests: the runtime first, then one
/// file per batch and the pose-library add-on.
pub const JS_PART_NAMES: [&str; 7] = [
    "runtime.js",
    "b1_core_object_mesh.js",
    "b2_uv_paint_img_gn.js",
    "b3_fx_physics_constraints.js",
    "b4_anim_rig_transform.js",
    "b5_seq_freestyle_props.js",
    "addon_poselib.js",
];

/// The JavaScript parts as (file name, source): the modular chunks the "bl_ops" module is made
/// of. They share one module scope (a batch registers with the runtime's register() without an
/// import), so they are chunks of one module rather than separately importable modules; a host
/// that serves them one by one must still evaluate them in this order in one scope.
pub fn javascript_parts() -> [(&'static str, &'static str); 7] {
    let mut out = [("", ""); 7];
    for index in 0..JS_PARTS.len() {
        out[index] = (JS_PART_NAMES[index], JS_PARTS[index]);
    }
    out
}

/// The builtin modules this crate provides, as (module name, source): one "bl_ops" module whose
/// parts are `javascript_parts`. The table and the environment's datafiles roots are appended
/// after the bodies, so a batch registers before the specs exist and install_specs() can freeze
/// the registry.
pub fn builtin_modules() -> Vec<(&'static str, String)> {
    vec![("bl_ops", js_module_source())]
}

/// The source of the "bl_ops" builtin module: the runtime and batch files, then the operator
/// table as JSON and the datafiles roots the environment names. A single module scope, so a batch
/// file registers through the runtime's register without imports.
pub fn js_module_source() -> String {
    let mut out = String::new();
    for part in JS_PARTS {
        out.push_str(part);
        if !part.ends_with('\n') {
            out.push('\n');
        }
    }
    out.push_str("__bl_install_specs(");
    out.push_str(&specs_json());
    out.push_str(");\n");
    let roots = installed_datafiles();
    out.push_str("__bl_install_datafiles([");
    for (i, root) in roots.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_json_string(&mut out, root);
    }
    out.push_str("]);\n");
    out
}

/// Where an install keeps Blender's datafiles, as the environment names them: operators that load
/// shipped assets (object.quick_fur's hair node groups) read them before the program-relative
/// places, because a run whose program is not an install (a test binary in a target tree, a
/// daemon started through another program) still has its distribution's datafiles.
///
/// `BAKU_LIB_DIR` is a distribution's lib directory (`<lib>/<major.minor>/datafiles`), the same
/// layout its `5.4/` directory has and the default install `~/opt/baku/lib` beside it;
/// `BLENDER_SYSTEM_DATAFILES` is the datafiles directory itself and `BLENDER_SYSTEM_RESOURCES` its
/// parent, as Blender reads them.
fn installed_datafiles() -> Vec<String> {
    let version = &BLENDER_VERSION[..BLENDER_VERSION.rfind('.').unwrap_or(BLENDER_VERSION.len())];
    let mut roots = Vec::new();
    let lib = std::env::var_os("BAKU_LIB_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(|home| {
                    std::path::PathBuf::from(home)
                        .join("opt")
                        .join("baku")
                        .join("lib")
                })
        });
    if let Some(lib) = lib {
        roots.push(lib.join(version).join("datafiles"));
    }
    if let Some(dir) = std::env::var_os("BLENDER_SYSTEM_DATAFILES") {
        roots.push(std::path::PathBuf::from(dir));
    }
    if let Some(dir) = std::env::var_os("BLENDER_SYSTEM_RESOURCES") {
        roots.push(std::path::PathBuf::from(dir).join("datafiles"));
    }
    roots
        .into_iter()
        .map(|root| root.to_string_lossy().into_owned())
        .collect()
}

/// The operator table as the JSON the JavaScript runtime installs: defaults, ranges and enum
/// items included, so bpy.ops applies exactly stock's defaults.
pub fn specs_json() -> String {
    let mut out = String::from("[");
    for (index, spec) in all_specs().iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str("{\"id\":");
        push_json_string(&mut out, spec.id);
        out.push_str(",\"label\":");
        push_json_string(&mut out, spec.label);
        out.push_str(",\"description\":");
        push_json_string(&mut out, spec.description);
        out.push_str(",\"options\":[");
        for (i, option) in spec.options.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            push_json_string(&mut out, option);
        }
        out.push_str("],\"props\":[");
        for (i, prop) in spec.props.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"name\":");
            push_json_string(&mut out, prop.name);
            out.push_str(",\"label\":");
            push_json_string(&mut out, prop.label);
            out.push_str(",\"description\":");
            push_json_string(&mut out, prop.description);
            out.push_str(",\"kind\":");
            push_json_string(
                &mut out,
                match prop.kind {
                    PropKind::Bool => "bool",
                    PropKind::Int => "int",
                    PropKind::Float => "float",
                    PropKind::String => "string",
                    PropKind::Enum => "enum",
                    PropKind::Collection => "collection",
                },
            );
            out.push_str(",\"subtype\":");
            push_json_string(&mut out, prop.subtype);
            out.push_str(&format!(
                ",\"array_length\":{},\"is_enum_flag\":{},\"is_hidden\":{},\"is_required\":{}",
                prop.array_length, prop.is_enum_flag, prop.is_hidden, prop.is_required
            ));
            out.push_str(",\"default\":");
            push_json_default(&mut out, &prop.default);
            for (key, value) in [
                ("min", prop.min),
                ("max", prop.max),
                ("soft_min", prop.soft_min),
                ("soft_max", prop.soft_max),
            ] {
                out.push_str(&format!(",\"{key}\":"));
                match value {
                    Some(number) => out.push_str(&format!("{number}")),
                    None => out.push_str("null"),
                }
            }
            out.push_str(",\"options\":[");
            for (i, option) in prop.options.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                push_json_string(&mut out, option);
            }
            out.push_str("],\"items\":[");
            for (i, item) in prop.items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str("{\"id\":");
                push_json_string(&mut out, item.id);
                out.push_str(",\"label\":");
                push_json_string(&mut out, item.label);
                out.push_str(",\"description\":");
                push_json_string(&mut out, item.description);
                out.push('}');
            }
            out.push_str("]}");
        }
        out.push_str("]}");
    }
    out.push(']');
    out
}

fn push_json_default(out: &mut String, default: &PropDefault) {
    match default {
        PropDefault::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
        PropDefault::Int(value) => out.push_str(&format!("{value}")),
        PropDefault::Float(value) => out.push_str(&format!("{value}")),
        PropDefault::Str(value) => push_json_string(out, value),
        PropDefault::Flags(values) => push_json_strings(out, values),
        PropDefault::Ints(values) => {
            out.push('[');
            for (i, value) in values.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&format!("{value}"));
            }
            out.push(']');
        }
        PropDefault::Floats(values) => {
            out.push('[');
            for (i, value) in values.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&format!("{value}"));
            }
            out.push(']');
        }
        PropDefault::Bools(values) => {
            out.push('[');
            for (i, value) in values.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(if *value { "true" } else { "false" });
            }
            out.push(']');
        }
        PropDefault::Strs(values) => push_json_strings(out, values),
    }
}

fn push_json_strings(out: &mut String, values: &[&str]) {
    out.push('[');
    for (i, value) in values.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_json_string(out, value);
    }
    out.push(']');
}

fn push_json_string(out: &mut String, value: &str) {
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_spec_is_canonical_and_unique() {
        let mut seen = std::collections::BTreeSet::new();
        for spec in all_specs() {
            assert!(seen.insert(spec.id), "duplicate spec {}", spec.id);
            assert_eq!(spec.id, spec.id.to_ascii_lowercase(), "{}", spec.id);
            let (category, name) = spec.id.split_once('.').expect("category.name");
            assert!(!category.is_empty() && !name.is_empty(), "{}", spec.id);
            assert!(
                spec.id.bytes().all(|b| b.is_ascii_lowercase()
                    || b.is_ascii_digit()
                    || b == b'_'
                    || b == b'.')
            );
            assert!(!spec.label.is_empty(), "{} has no label", spec.id);
            for prop in spec.props {
                assert!(!prop.name.is_empty(), "{} has an unnamed property", spec.id);
                /* The name is the RNA identifier verbatim, which stock spells PREF_BOX_DIV. */
                assert!(
                    prop.name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                    "{}: property name {} is not an RNA identifier",
                    spec.id,
                    prop.name
                );
                if prop.kind == PropKind::Enum {
                    assert!(
                        !prop.items.is_empty(),
                        "{}.{} has no enum items",
                        spec.id,
                        prop.name
                    );
                }
                if prop.array_length > 0 {
                    match (&prop.default, prop.kind) {
                        (PropDefault::Floats(values), PropKind::Float) => {
                            assert_eq!(values.len(), prop.array_length as usize)
                        }
                        (PropDefault::Ints(values), PropKind::Int) => {
                            assert_eq!(values.len(), prop.array_length as usize)
                        }
                        (PropDefault::Bools(values), PropKind::Bool) => {
                            assert_eq!(values.len(), prop.array_length as usize)
                        }
                        (default, _) => panic!(
                            "{}.{} default {default:?} is not a vector",
                            spec.id, prop.name
                        ),
                    }
                }
                if prop.kind == PropKind::Enum && !prop.is_enum_flag {
                    let PropDefault::Str(default) = &prop.default else {
                        panic!("{}.{} enum default is not a string", spec.id, prop.name);
                    };
                    assert!(
                        prop.items.iter().any(|item| item.id == *default),
                        "{}.{} default {default} is not an item",
                        spec.id,
                        prop.name
                    );
                }
            }
        }
    }

    /// A JSON value, parsed by this crate's own reader: ba-bl-ops has no dependencies, so the
    /// round-trip test reads the serialized table instead of trusting a substring search.
    #[derive(Debug, PartialEq)]
    enum Json {
        Null,
        Bool(bool),
        Num(f64),
        Str(String),
        Arr(Vec<Json>),
        Obj(BTreeMap<String, Json>),
    }

    use std::collections::{BTreeMap, BTreeSet};

    struct Reader<'a> {
        bytes: &'a [u8],
        at: usize,
    }

    impl<'a> Reader<'a> {
        fn parse(text: &'a str) -> Json {
            let mut reader = Reader {
                bytes: text.as_bytes(),
                at: 0,
            };
            let value = reader.value();
            reader.space();
            assert_eq!(reader.at, reader.bytes.len(), "trailing JSON text");
            value
        }

        fn space(&mut self) {
            while self.at < self.bytes.len() && (self.bytes[self.at] as char).is_ascii_whitespace()
            {
                self.at += 1;
            }
        }

        fn expect(&mut self, byte: u8) {
            self.space();
            assert_eq!(self.bytes.get(self.at).copied(), Some(byte), "JSON syntax");
            self.at += 1;
        }

        fn value(&mut self) -> Json {
            self.space();
            match self.bytes.get(self.at).copied() {
                Some(b'{') => {
                    self.at += 1;
                    let mut map = BTreeMap::new();
                    self.space();
                    if self.bytes.get(self.at) == Some(&b'}') {
                        self.at += 1;
                        return Json::Obj(map);
                    }
                    loop {
                        self.space();
                        let Json::Str(key) = self.value() else {
                            panic!("JSON key is not a string");
                        };
                        self.expect(b':');
                        let value = self.value();
                        map.insert(key, value);
                        self.space();
                        match self.bytes.get(self.at) {
                            Some(b',') => self.at += 1,
                            Some(b'}') => {
                                self.at += 1;
                                return Json::Obj(map);
                            }
                            _ => panic!("JSON object syntax"),
                        }
                    }
                }
                Some(b'[') => {
                    self.at += 1;
                    let mut items = Vec::new();
                    self.space();
                    if self.bytes.get(self.at) == Some(&b']') {
                        self.at += 1;
                        return Json::Arr(items);
                    }
                    loop {
                        items.push(self.value());
                        self.space();
                        match self.bytes.get(self.at) {
                            Some(b',') => self.at += 1,
                            Some(b']') => {
                                self.at += 1;
                                return Json::Arr(items);
                            }
                            _ => panic!("JSON array syntax"),
                        }
                    }
                }
                Some(b'"') => {
                    self.at += 1;
                    let mut out = String::new();
                    loop {
                        let byte = self.bytes[self.at];
                        self.at += 1;
                        match byte {
                            b'"' => return Json::Str(out),
                            b'\\' => {
                                let escape = self.bytes[self.at];
                                self.at += 1;
                                match escape {
                                    b'"' => out.push('"'),
                                    b'\\' => out.push('\\'),
                                    b'/' => out.push('/'),
                                    b'n' => out.push('\n'),
                                    b'r' => out.push('\r'),
                                    b't' => out.push('\t'),
                                    b'b' => out.push('\u{8}'),
                                    b'f' => out.push('\u{c}'),
                                    b'u' => {
                                        let hex =
                                            std::str::from_utf8(&self.bytes[self.at..self.at + 4])
                                                .expect("JSON escape");
                                        self.at += 4;
                                        let code =
                                            u32::from_str_radix(hex, 16).expect("JSON escape");
                                        out.push(char::from_u32(code).expect("JSON escape"));
                                    }
                                    _ => panic!("JSON escape"),
                                }
                            }
                            _other => {
                                let start = self.at - 1;
                                let mut mut_end = self.at;
                                while mut_end < self.bytes.len()
                                    && self.bytes[mut_end] != b'"'
                                    && self.bytes[mut_end] != b'\\'
                                {
                                    mut_end += 1;
                                }
                                out.push_str(
                                    std::str::from_utf8(&self.bytes[start..mut_end])
                                        .expect("UTF-8 in JSON"),
                                );
                                self.at = mut_end;
                            }
                        }
                    }
                }
                Some(b't') => {
                    assert_eq_bytes(self, b"true");
                    Json::Bool(true)
                }
                Some(b'f') => {
                    assert_eq_bytes(self, b"false");
                    Json::Bool(false)
                }
                Some(b'n') => {
                    assert_eq_bytes(self, b"null");
                    Json::Null
                }
                Some(_) => {
                    let start = self.at;
                    while self.at < self.bytes.len()
                        && matches!(
                            self.bytes[self.at],
                            b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E'
                        )
                    {
                        self.at += 1;
                    }
                    let text =
                        std::str::from_utf8(&self.bytes[start..self.at]).expect("JSON number");
                    Json::Num(text.parse().expect("JSON number"))
                }
                None => panic!("JSON ended early"),
            }
        }
    }

    fn assert_eq_bytes(reader: &mut Reader<'_>, expected: &[u8]) {
        assert_eq!(
            &reader.bytes[reader.at..reader.at + expected.len()],
            expected,
            "JSON keyword"
        );
        reader.at += expected.len();
    }

    fn text_of(value: &Json) -> &str {
        match value {
            Json::Str(text) => text,
            other => panic!("not a string: {other:?}"),
        }
    }

    fn items_of(value: &Json) -> &[Json] {
        match value {
            Json::Arr(items) => items,
            other => panic!("not an array: {other:?}"),
        }
    }

    fn field<'a>(value: &'a Json, key: &str) -> &'a Json {
        match value {
            Json::Obj(map) => map.get(key).unwrap_or_else(|| panic!("no {key}")),
            other => panic!("not an object: {other:?}"),
        }
    }

    fn kind_name(kind: PropKind) -> &'static str {
        match kind {
            PropKind::Bool => "bool",
            PropKind::Int => "int",
            PropKind::Float => "float",
            PropKind::String => "string",
            PropKind::Enum => "enum",
            PropKind::Collection => "collection",
        }
    }

    /// Whether a serialized default is the table's, field for field (floats by value).
    fn default_matches(default: &PropDefault, json: &Json) -> bool {
        match (default, json) {
            (PropDefault::Bool(value), Json::Bool(text)) => value == text,
            (PropDefault::Int(value), Json::Num(number)) => *value as f64 == *number,
            (PropDefault::Float(value), Json::Num(number)) => value == number,
            (PropDefault::Str(value), Json::Str(text)) => value == text,
            (PropDefault::Flags(values), Json::Arr(items))
            | (PropDefault::Strs(values), Json::Arr(items)) => {
                values.len() == items.len()
                    && values
                        .iter()
                        .zip(items)
                        .all(|(value, item)| matches!(item, Json::Str(text) if text == value))
            }
            (PropDefault::Ints(values), Json::Arr(items)) => values.len() == items.len()
                && values.iter().zip(items).all(
                    |(value, item)| matches!(item, Json::Num(number) if *number == *value as f64),
                ),
            (PropDefault::Floats(values), Json::Arr(items)) => {
                values.len() == items.len()
                    && values
                        .iter()
                        .zip(items)
                        .all(|(value, item)| matches!(item, Json::Num(number) if number == value))
            }
            (PropDefault::Bools(values), Json::Arr(items)) => {
                values.len() == items.len()
                    && values
                        .iter()
                        .zip(items)
                        .all(|(value, item)| matches!(item, Json::Bool(text) if text == value))
            }
            _ => false,
        }
    }

    #[test]
    fn the_table_round_trips_through_the_json_the_runtime_installs() {
        let parsed = Reader::parse(&specs_json());
        let serialized = items_of(&parsed);
        assert_eq!(serialized.len(), all_specs().len());
        for (value, spec) in serialized.iter().zip(all_specs()) {
            assert_eq!(text_of(field(value, "id")), spec.id);
            assert_eq!(text_of(field(value, "label")), spec.label);
            assert_eq!(text_of(field(value, "description")), spec.description);
            let options = items_of(field(value, "options"));
            assert_eq!(options.len(), spec.options.len(), "{} options", spec.id);
            for (option, expected) in options.iter().zip(spec.options) {
                assert_eq!(text_of(option), *expected, "{} options", spec.id);
            }
            let props = items_of(field(value, "props"));
            assert_eq!(props.len(), spec.props.len(), "{} props", spec.id);
            for (prop, expected) in props.iter().zip(spec.props) {
                let path = format!("{}.{}", spec.id, expected.name);
                assert_eq!(text_of(field(prop, "name")), expected.name, "{path}");
                assert_eq!(text_of(field(prop, "label")), expected.label, "{path}");
                assert_eq!(
                    text_of(field(prop, "description")),
                    expected.description,
                    "{path}"
                );
                assert_eq!(
                    text_of(field(prop, "kind")),
                    kind_name(expected.kind),
                    "{path}"
                );
                assert_eq!(
                    text_of(field(prop, "subtype")),
                    expected.subtype,
                    "{path} subtype"
                );
                assert_eq!(
                    field(prop, "array_length"),
                    &Json::Num(expected.array_length as f64),
                    "{path} array_length"
                );
                assert_eq!(
                    field(prop, "is_enum_flag"),
                    &Json::Bool(expected.is_enum_flag),
                    "{path}"
                );
                assert_eq!(
                    field(prop, "is_hidden"),
                    &Json::Bool(expected.is_hidden),
                    "{path}"
                );
                assert_eq!(
                    field(prop, "is_required"),
                    &Json::Bool(expected.is_required),
                    "{path}"
                );
                assert!(
                    default_matches(&expected.default, field(prop, "default")),
                    "{path} default"
                );
                let items = items_of(field(prop, "items"));
                assert_eq!(items.len(), expected.items.len(), "{path} items");
                for (item, expected_item) in items.iter().zip(expected.items) {
                    assert_eq!(
                        text_of(field(item, "id")),
                        expected_item.id,
                        "{path} item id"
                    );
                    assert_eq!(
                        text_of(field(item, "label")),
                        expected_item.label,
                        "{path} item label"
                    );
                    assert_eq!(
                        text_of(field(item, "description")),
                        expected_item.description,
                        "{path} item description"
                    );
                }
            }
        }
        assert_eq!(
            find_spec("object.align").map(|s| s.label),
            Some("Align Objects")
        );
        assert!(is_native_bl_op("mesh.primitive_torus_add"));
        assert!(!is_native_bl_op("mesh.primitive_cube_add"));
        assert!(!is_native_bl_op("OBJECT_OT_Align"));
    }

    #[test]
    fn every_javascript_operator_has_one_body_and_every_host_operator_none() {
        let source = js_module_source();
        // The two indirect registrations go through one helper, named here so a new indirect
        // registration cannot hide an operator without a body.
        let indirect = [
            "anim.slot_unassign_from_nla_strip",
            "anim.slot_unassign_from_constraint",
        ];
        let mut registered = 0;
        for spec in all_specs() {
            let direct = format!("__bl_register(\"{}\"", spec.id);
            let helper = format!("__b4_register_slot_unassign(\"{}\"", spec.id);
            let has_body = source.contains(&direct) || source.contains(&helper);
            if spec.dispatch == OpDispatch::Js {
                assert!(has_body, "{} is JavaScript with no body", spec.id);
                assert!(
                    source.contains(&direct) || indirect.contains(&spec.id),
                    "{} registers through an undocumented helper",
                    spec.id
                );
                registered += 1;
            } else {
                assert!(
                    !has_body,
                    "{} is host-dispatched but also registers a JavaScript body",
                    spec.id
                );
            }
        }
        assert_eq!(registered, js_ops().count());
        assert_eq!(
            js_ops().count() + host_ops().count(),
            all_specs().len(),
            "every operator is either JavaScript or host-dispatched"
        );
        // One dispatch function per host operator: is_host_dispatched is the table's flag.
        for spec in all_specs() {
            assert_eq!(
                is_host_dispatched(spec.id),
                spec.dispatch == OpDispatch::Host,
                "{}",
                spec.id
            );
        }
    }

    #[test]
    fn the_file_operators_are_the_ones_that_touch_files() {
        let mut expected = BTreeSet::new();
        for id in [
            "uv.export_layout",
            "import_curve.svg",
            "import_anim.bvh",
            "export_anim.bvh",
            "export_scene.gltf",
            "import_scene.gltf",
            "export_scene.fbx",
            "import_scene.fbx",
            "image.import_as_mesh_planes",
            "cycles.denoise_animation",
            "cycles.merge_images",
            "poselib.copy_as_asset",
            "poselib.paste_asset",
        ] {
            assert!(find_spec(id).is_some(), "{id} is not in the table");
            assert!(requires_file_io(id), "{id} must declare file I/O");
            expected.insert(id);
        }
        let declared: BTreeSet<&str> = all_specs()
            .iter()
            .filter(|spec| spec.requires_file_io)
            .map(|spec| spec.id)
            .collect();
        assert_eq!(declared, expected);
    }

    /// A requirement says what it needs, and whether a headless session supplies it: live state
    /// for most, a caller's context override for a screen pointer, and nothing at all for a GUI
    /// editor. The old shape of this test required every record to be headless-safe, which made
    /// the flag say nothing about an operator whose poll reads context.asset, context.id or an
    /// Asset Browser area.
    #[test]
    fn context_requirements_say_what_a_headless_session_can_supply() {
        use ContextRequirement as Need;
        use std::collections::BTreeSet;
        // Live state: a headless session can supply it now, and no override is involved.
        for need in [
            Need::Always,
            Need::ActiveObject,
            Need::EditableObject,
            Need::ObjectMode,
            Need::ActiveMesh,
            Need::EditMesh,
            Need::ActiveUvMesh,
            Need::ActiveRigidBody,
            Need::ActiveGreasePencil,
            Need::ActiveArmature,
            Need::EditOrPoseArmature,
            Need::PoseArmature,
            Need::PoseSelectionSet,
            Need::ActiveConstraint,
            Need::ActiveWorld,
            Need::ActiveLight,
            Need::EditableScene,
            Need::Selection,
            Need::Sequencer,
            Need::SequencerStrip,
            Need::FreestyleLineSet,
            Need::PreviousPoseAction,
        ] {
            assert!(need.headless(), "{need:?} is live state");
            assert!(
                need.override_needs().is_none(),
                "{need:?} needs no override"
            );
        }
        // Screen pointers: only a caller's context override supplies them, so the record is not
        // advertised as headless-safe and the override it takes is published.
        for need in [
            Need::AnimatedId,
            Need::ActiveNlaStrip,
            Need::ActiveAsset,
            Need::AssetBrowser,
            Need::ActionInContext,
            Need::PoseAsset,
        ] {
            assert!(!need.headless(), "{need:?} needs an override");
            assert!(
                need.override_needs().is_some_and(|text| !text.is_empty()),
                "{need:?} does not name its override"
            );
        }
        // A GUI editor exists in no headless session, and no override can conjure one.
        assert!(!Need::GuiOnly.headless());
        assert!(Need::GuiOnly.override_needs().is_none());

        for spec in all_specs() {
            if spec.context_requirement != ContextRequirement::Always {
                assert!(
                    !spec.context_requirement.needs().is_empty(),
                    "{} has no requirement text",
                    spec.id
                );
            }
            if let Some(override_needs) = spec.context_requirement.override_needs() {
                assert!(
                    !spec.context_requirement.headless(),
                    "{} says it is headless-safe and needs an override",
                    spec.id
                );
                assert!(!override_needs.is_empty(), "{} names no override", spec.id);
            }
        }
        // The operators that only an override reaches, pinned so a new one is a deliberate change
        // and never a silent "headless_safe: true".
        let override_only: BTreeSet<&str> = all_specs()
            .iter()
            .filter(|spec| !spec.context_requirement.headless())
            .map(|spec| spec.id)
            .collect();
        assert_eq!(
            override_only,
            BTreeSet::from([
                "anim.slot_new_for_id",
                "anim.slot_unassign_from_id",
                "anim.slot_unassign_from_nla_strip",
                "asset.assign_action",
                "asset.tag_add",
                "asset.tag_remove",
                "poselib.paste_asset",
                "poselib.pose_asset_select_bones",
            ])
        );
    }

    #[test]
    fn the_module_source_installs_the_table_last() {
        let modules = builtin_modules();
        assert_eq!(modules.len(), 1);
        assert_eq!(modules[0].0, "bl_ops");
        let source = js_module_source();
        assert_eq!(source, modules[0].1);
        assert!(source.contains("function __bl_register"));
        assert!(source.contains("__bl_install_specs("));
        // The table and the datafiles roots are installed after every body, so no batch can
        // register after the registry freezes.
        let install = source.rfind("__bl_install_specs(").expect("install");
        let last_register = source.rfind("__bl_register(\"").expect("register");
        assert!(install > last_register);
        assert!(source.trim_end().ends_with(");"));
        for (name, part) in javascript_parts() {
            assert!(!part.is_empty(), "{name} is empty");
            assert!(source.contains(part), "{name} is not in the module");
        }
    }
}
