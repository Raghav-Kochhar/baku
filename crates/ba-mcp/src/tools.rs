//! MCP tool definitions generated directly from ba-spec.
//!
//! The registry is the single source of truth: every command becomes one MCP
//! tool, its description is the registry summary verbatim (what it does and
//! which neighbour to use instead), its inputSchema is a compact projection of
//! the registry parameter schema (see [`input_schema`]) and its outputSchema the
//! same projection of the result schema (see [`output_schema`]). The full spec (full
//! description, per-parameter text, examples, result schema) stays one call away
//! in the server-answered [`DESCRIBE_TOOL`], the MCP equivalent of
//! `ba describe --full --json`, so tools/list stays small. The daemon still validates
//! every call against the full schema.
//!
//! The stateless (pooled) catalog is [`ToolIndex::addressed`]: a copy of the index whose
//! tools carry the per-call `session` routing field, and whose two creation tools
//! (`session.open`, `session.reset`) also take a `request_key` and return the session
//! they acted on. One [`ToolPolicy`] classifies every command, so listing, describing and
//! dispatch agree on which tools may create a document and which only act on an existing
//! one. The legacy catalog keeps the connection's selected session and no routing field.

use ba_spec::job_options::{JOB_OPTION_KEYS, LONG_RUNNING_COMMANDS, accepts_job_options};
use ba_spec::schema::CommandExample;
use ba_spec::{CommandSpec, SpecRegistry};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_TOOL_NAME_LEN: usize = 128;

/// Tool answered by the MCP server from the registry: a command's full spec.
pub const DESCRIBE_TOOL: &str = "ba_describe";
/// Server-answered tool that shows or switches the Baku session a connection drives.
pub const SESSION_TOOL: &str = "ba_session_use";

/// Defaults longer than this (compact JSON) are left to [`DESCRIBE_TOOL`].
const MAX_DEFAULT_BYTES: usize = 24;
/// A nested subschema at least this long (compact JSON) that repeats one already
/// emitted in the same tool collapses to its type.
const MIN_DEDUP_BYTES: usize = 100;
/// Schema keywords copied as they are. Everything else that only narrows what is
/// valid (additionalProperties: false, minLength, pattern, ...) is left to the
/// daemon, so the projection never rejects a call the daemon accepts.
const KEPT_KEYWORDS: [&str; 10] = [
    "type",
    "enum",
    "const",
    "required",
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "minItems",
    "maxItems",
];
/// The part of [`KEPT_KEYWORDS`] an outputSchema keeps.
const SHAPE_KEYWORDS: [&str; 4] = ["type", "enum", "const", "required"];
/// outputSchema nodes at this property depth (1 = a top-level result key) collapse
/// to their type: deeper structure is in the result itself and in [`DESCRIBE_TOOL`].
const OUTPUT_MAX_DEPTH: usize = 1;

/// How [`slim`] projects a schema: inputs keep bounds so a client can check a
/// call; outputs keep only shapes (types, enums, required) to a fixed depth.
#[derive(Clone, Copy)]
struct Projection {
    /// Keep numeric and item-count bounds and short phrases.
    checks: bool,
    /// Deepest node that keeps `required`.
    required_depth: usize,
    /// Shallowest node a repeat may collapse.
    dedup_depth: usize,
    max_depth: usize,
}

const INPUT: Projection = Projection {
    checks: true,
    required_depth: usize::MAX,
    dedup_depth: 2,
    max_depth: usize::MAX,
};
const OUTPUT: Projection = Projection {
    checks: false,
    required_depth: 0,
    dedup_depth: 1,
    max_depth: OUTPUT_MAX_DEPTH,
};

/// The routing field [`ToolIndex::addressed`] adds to every modern tool, and
/// [`ToolPolicy`] classifies how each tool uses it.
const SESSION_KEY: &str = "session";
/// The retry key the modern creation tools take, beside their optional session.
const REQUEST_KEY: &str = "request_key";
/// A valid session name for examples (an invalid `<id>` teaches the wrong shape).
const EXAMPLE_SESSION: &str = "film7-shot04";

/// What a command does to the session it names, whichever spelling arrives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolPolicy {
    /// Answered by the MCP server itself; no Blender session involved.
    Local,
    /// `session.open` / `session.reset`: a named (or generated) document is created or
    /// replaced, so an unknown name may start a worker.
    CreateOrReplace,
    /// Acts on that exact live or resumable session and never creates one: an unknown or
    /// stale name is an error, not an empty scene.
    Existing,
    /// Session-independent RNA, served by a live worker without starting one.
    AnyLive,
}

/// Tools the MCP server answers itself, as dotted names, so both spellings classify alike.
const LOCAL_TOOLS: [&str; 7] = [
    "ba.describe",
    "ba.session.use",
    "session.list",
    "task",
    "put",
    "wait",
    "status",
];

/// Commands that may create or replace a document ([ToolPolicy::CreateOrReplace]).
const SCHEMA_COMMANDS: [&str; 2] = ["schema.search", "schema.describe"];
const CREATING_COMMANDS: [&str; 2] = ["session.open", "session.reset"];

/// Commands that need an existing session ([ToolPolicy::Existing]): DESIGN.md §3's audit
/// table, exhaustive for the registry. `asset.import` joins it when `origin/no-python` lands;
/// until then an unlisted name already fails closed to this policy.
const EXISTING_COMMANDS: [&str; 32] = [
    "session.ping",
    "session.info",
    "session.save",
    "session.shutdown",
    "scene.inspect",
    "scene.object_inspect",
    "scene.overlaps",
    "scene.validate",
    "camera.fit",
    "camera.project",
    "mesh.bmesh_ops",
    "snapshot.save",
    "snapshot.restore",
    "snapshot.diff",
    "script.run",
    "render.frame",
    "render.sequence",
    "render.contact_sheet",
    "bake.clear",
    "bake.physics",
    "asset.catalog",
    "asset.library",
    "asset.load",
    "asset.import",
    "asset.export",
    "image.save",
    "config.get",
    "config.set",
    "job.list",
    "job.status",
    "job.wait",
    "job.cancel",
];

/// How `command` uses the session it names, whichever of its two spellings (dotted
/// registry command or underscored MCP tool) arrives. Every registry command is classified;
/// an unknown name fails closed to [ToolPolicy::Existing], which can act on a session but
/// never create one.
pub fn policy(command: &str) -> ToolPolicy {
    let dotted = command.replace('_', ".");
    if LOCAL_TOOLS.contains(&dotted.as_str()) {
        ToolPolicy::Local
    } else if SCHEMA_COMMANDS.contains(&dotted.as_str()) {
        ToolPolicy::AnyLive
    } else if CREATING_COMMANDS.contains(&dotted.as_str()) {
        ToolPolicy::CreateOrReplace
    } else {
        ToolPolicy::Existing
    }
}

/// Whether `command` is one of the commands [policy] classifies, in either spelling. The
/// registry test uses it to fail on a command added without a policy.
pub fn classified(command: &str) -> bool {
    let dotted = command.replace('_', ".");
    LOCAL_TOOLS.contains(&dotted.as_str())
        || SCHEMA_COMMANDS.contains(&dotted.as_str())
        || CREATING_COMMANDS.contains(&dotted.as_str())
        || EXISTING_COMMANDS
            .iter()
            .any(|name| *name == command || name.replace('.', "_") == command)
}

#[derive(Debug, Clone)]
pub struct ToolEntry {
    pub spec: CommandSpec,
    pub mcp_name: String,
}

#[derive(Debug, Clone)]
pub struct ToolIndex {
    entries: Vec<ToolEntry>,
    by_mcp_name: BTreeMap<String, usize>,
    by_command_name: BTreeMap<String, usize>,
}

fn require_session(schema: &mut Value) {
    if let Some(required) = schema["required"].as_array_mut() {
        required.push(json!("session"));
    } else {
        schema["required"] = json!(["session"]);
    }
}

impl ToolIndex {
    pub fn from_specs(specs: &[CommandSpec]) -> Result<Self, String> {
        let mut entries = Vec::with_capacity(specs.len());
        for spec in specs {
            let mcp_name = spec.mcp_tool_name();
            validate_tool_name(&mcp_name)?;
            for key in [SESSION_KEY, REQUEST_KEY] {
                if spec.params_schema["properties"].get(key).is_some() {
                    return Err(format!(
                        "command '{}' already has a '{key}' parameter, which is reserved for session routing",
                        spec.name
                    ));
                }
            }
            entries.push(ToolEntry {
                spec: spec.clone(),
                mcp_name,
            });
        }
        entries.sort_by(|a, b| a.mcp_name.cmp(&b.mcp_name));

        let mut by_mcp_name = BTreeMap::new();
        let mut by_command_name = BTreeMap::new();
        for (index, entry) in entries.iter().enumerate() {
            if by_mcp_name.insert(entry.mcp_name.clone(), index).is_some() {
                return Err(format!(
                    "duplicate MCP tool name '{}' (command '{}')",
                    entry.mcp_name, entry.spec.name
                ));
            }
            by_command_name.insert(entry.spec.name.clone(), index);
        }
        Ok(Self {
            entries,
            by_mcp_name,
            by_command_name,
        })
    }

    pub fn from_registry(registry: &SpecRegistry) -> Result<Self, String> {
        let specs: Vec<CommandSpec> = registry.all().into_iter().cloned().collect();
        Self::from_specs(&specs)
    }

    /// The modern (stateless) catalog: a clone of this index whose tools name their
    /// session per call, so no connection-selected default exists and listing, describing
    /// and dispatch share one policy. `attach_only` (autostart off, a fixed socket) forbids
    /// creation: open/reset require an existing session and no example omits it.
    pub fn addressed(&self, attach_only: bool) -> Self {
        let mut index = self.clone();
        for entry in &mut index.entries {
            address(&mut entry.spec, attach_only);
        }
        index
    }

    pub fn entries(&self) -> &[ToolEntry] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Resolve either the MCP (underscored) tool name or the dotted daemon
    /// command name. Being forgiving here keeps hand-written agents working.
    pub fn resolve(&self, name: &str) -> Option<&ToolEntry> {
        if let Some(&index) = self.by_mcp_name.get(name) {
            return self.entries.get(index);
        }
        self.by_command_name
            .get(name)
            .and_then(|&index| self.entries.get(index))
    }

    /// Every command's tool, then [`DESCRIBE_TOOL`].
    pub fn definitions(&self) -> Vec<Value> {
        let mut tools: Vec<Value> = self.entries.iter().map(tool_definition).collect();
        tools.push(describe_tool_definition());
        tools
    }
}

/// Turn one command's spec into its modern tool: the routing fields of [`policy`], the
/// session a creation tool returns, and clear creation/replacement wording. The registry
/// spec itself is never mutated, so the daemon keeps its own schemas.
fn address(spec: &mut CommandSpec, attach_only: bool) {
    let route = policy(&spec.name);
    if route == ToolPolicy::Local {
        return;
    }
    let creating = route == ToolPolicy::CreateOrReplace;
    let mut session = json!({"type":"string","minLength":1,"maxLength":64,"pattern":"^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$"});
    let text = match route {
        ToolPolicy::AnyLive => "Optional; defaults to any running worker.",
        ToolPolicy::CreateOrReplace if attach_only => "Running session to replace.",
        ToolPolicy::CreateOrReplace => "Name to create or replace.",
        _ => "Existing id from session_open, session_reset or session_list.",
    };
    session["description"] = json!(text);
    // Only titles enter the compact catalog. Required session parameters
    // share one instruction instead of repeating it on thirty tools.
    if route != ToolPolicy::Existing {
        session["title"] = json!(text);
    }
    add_property(&mut spec.params_schema, SESSION_KEY, session);
    if creating {
        add_property(
            &mut spec.result_schema,
            SESSION_KEY,
            json!({"type": "string", "description": "Session this call ran in; pass it to later calls."}),
        );
        require_session(&mut spec.result_schema);
        add_property(&mut spec.params_schema, REQUEST_KEY, request_key_schema());
        spec.summary = creation_summary(&spec.name, attach_only);
        if attach_only {
            require_session(&mut spec.params_schema);
        } else {
            // The untouched examples are creations: no session, a generated id.
            spec.examples.push(replace_example(&spec.name));
        }
    } else if route == ToolPolicy::Existing {
        require_session(&mut spec.params_schema);
    }
    if creating && !attach_only && spec.name == "session.reset" {
        // A bare foreground reset is recorded before any worker exists and answers "pending".
        add_property(&mut spec.result_schema, "state", pending_state_schema());
        add_property(&mut spec.result_schema, "expires_at", expires_schema());
    }
    if route == ToolPolicy::Existing || (creating && attach_only) {
        // Every call must name one; only a creation example stays without a session.
        for example in &mut spec.examples {
            example.params[SESSION_KEY] = json!(EXAMPLE_SESSION);
        }
    }
}

/// The creation tools' summaries: the targeting rule is the first sentence, because the
/// short describe keeps only that sentence. A name creates or replaces; omitted makes a new id.
fn creation_summary(command: &str, attach_only: bool) -> String {
    let reset = command == "session.reset";
    match (attach_only, reset) {
        (false, false) => {
            "Open a .blend in a named or new session; replaces its scene. Returns session. → asset.load: add data-blocks."
        }
        (false, true) => {
            "Start empty in a named or new session; replaces its scene. Set resolution, EEVEE samples and FPS. Returns session. → snapshot.restore: undo."
        }
        (true, false) => "Needs session; never creates one. Open that session's .blend, replacing its scene. Returns session.",
        (true, true) => "Needs session; never creates one. Replace that session's scene with an empty one. Returns session.",
    }
    .to_string()
}

/// A creation tool's replacement example: the valid name makes the destructive half of
/// "create or replace" concrete, without repeating it on the 32 existing-session tools.
fn replace_example(command: &str) -> CommandExample {
    if command == "session.reset" {
        CommandExample {
            params: json!({"session": EXAMPLE_SESSION}),
            note: format!("Replace {EXAMPLE_SESSION}'s scene with an empty one."),
        }
    } else {
        CommandExample {
            params: json!({"session": EXAMPLE_SESSION, "path": "/film/04.blend"}),
            note: format!("Replace {EXAMPLE_SESSION}'s scene with that file."),
        }
    }
}

fn request_key_schema() -> Value {
    json!({
        "type": "string",
        "minLength": 1,
        "title":"Unique retry id (24 h).",
        "maxLength": ba_supervisor::receipt::MAX_KEY_BYTES,
        "description": "Stable id for this logical call: a retry with the same key and arguments returns the first receipt (pending or done) instead of opening or resetting again.",
    })
}

fn pending_state_schema() -> Value {
    json!({
        "type": "string",
        "enum": ["pending", "ready"],
        "description": "pending: the reset is recorded and starts on first use before expires_at; ready: applied in a live session."
    })
}

fn expires_schema() -> Value {
    json!({
        "type": "integer",
        "description": "Unix time after which a pending reset is discarded; create it again instead of retrying."
    })
}

/// Insert a property at the schema root, and inside root alternatives so no closed branch
/// misses the routing field. [`require_session`] only needs the root.
fn add_property(schema: &mut Value, key: &str, value: Value) {
    let branches = ["anyOf", "oneOf"]
        .into_iter()
        .find(|k| schema[*k].is_array())
        .and_then(|k| schema[k].as_array_mut());
    if let Some(branches) = branches {
        for branch in branches {
            add_property(branch, key, value.clone());
        }
        return;
    }
    let Some(object) = schema.as_object_mut() else {
        return;
    };
    object
        .entry("properties")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .expect("schema properties is an object")
        .insert(key.into(), value);
}

pub fn validate_tool_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > MAX_TOOL_NAME_LEN {
        return Err(format!(
            "MCP tool name must be 1..={MAX_TOOL_NAME_LEN} bytes, got {}: '{name}'",
            name.len()
        ));
    }
    if !name
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
    {
        return Err(format!(
            "MCP tool name '{name}' contains characters outside [A-Za-z0-9_.-]"
        ));
    }
    Ok(())
}

/// The MCP inputSchema of a command: every parameter of the registry schema with
/// its type, kept no stricter than the registry schema so any call the daemon
/// accepts stays valid.
///
/// - A root `anyOf`/`oneOf` of alternative shapes is merged into one object
///   (MCP clients reject combinators at the root); only keys every shape requires
///   stay required.
/// - Kept: type, enum, const, required, numeric and item-count bounds, short
///   defaults but `false`, and a top-level parameter's `title` as its description.
///   Nested descriptions, string length and pattern limits and closed objects are
///   left to the daemon; `oneOf` becomes `anyOf`.
/// - A long nested subschema repeated within the tool collapses to its type after
///   its first occurrence.
/// - The result is plain JSON Schema 2020-12 (a tuple `items` list becomes the
///   union of its element types).
/// - Job options (background/job_name) are listed only on
///   [`LONG_RUNNING_COMMANDS`]; the daemon accepts them on every non-`job.*` tool.
pub fn input_schema(spec: &CommandSpec) -> Value {
    let mut root = match &spec.params_schema {
        Value::Object(object) => object.clone(),
        _ => Map::new(),
    };
    merge_root_alternatives(&mut root, false);
    if let Some(Value::Object(props)) = root.get_mut("properties") {
        for key in JOB_OPTION_KEYS {
            props.remove(key);
        }
    }
    let mut schema = slim(&Value::Object(root), 0, &mut BTreeSet::new(), INPUT);
    schema["type"] = json!("object");
    if !schema.get("properties").is_some_and(Value::is_object) {
        schema["properties"] = json!({});
    }
    if accepts_job_options(&spec.name) && LONG_RUNNING_COMMANDS.contains(&spec.name.as_str()) {
        let props = schema["properties"].as_object_mut().expect("object");
        props.insert("background".into(), json!({"type": "boolean"}));
        props.insert("job_name".into(), json!({"type": "string"}));
    }
    schema
}

/// What a tool returns instead of its result when called with `background: true`
/// (the daemon's job acceptance), reduced to the keys a script needs: repeated in
/// every job-accepting tool's outputSchema, so it stays minimal.
fn job_accepted_schema() -> Value {
    json!({
        "type": "object",
        "properties": {"background": {"const": true}, "job_id": {"type": "string"}},
        "required": ["background", "job_id"]
    })
}

/// The MCP outputSchema of a command: its registry result schema projected like
/// [`input_schema`], never stricter, so every result the daemon's result_schema
/// accepts validates here and is the tool's `structuredContent` as it is.
///
/// - Root alternatives merge into one object; a key the branches type differently
///   becomes the union of their types, and only keys every branch requires stay
///   required.
/// - Kept: type, enum and const down to [`OUTPUT_MAX_DEPTH`], and the root's
///   required keys; deeper nodes and repeated subschemas collapse to their type.
///   Descriptions, bounds and closed objects are dropped.
/// - Every tool that accepts the job options (all but `job.*`, whether or not its
///   inputSchema lists them) may return the job acceptance instead, so its schema
///   is `anyOf` [result, acceptance] under `type: object`. An addressed tool's
///   acceptance also names its `session`.
/// - An addressed creation reset may answer a pending descriptor instead of a reset
///   result (no worker exists yet), so its schema is `anyOf` [result, pending] too.
pub fn output_schema(spec: &CommandSpec) -> Value {
    let mut root = match &spec.result_schema {
        Value::Object(object) => object.clone(),
        _ => Map::new(),
    };
    merge_root_alternatives(&mut root, true);
    // Optional diagnostics remain discoverable in ba_describe. The projected
    // schema is open, so calls can still return them without growing tools/list.
    if let Some(Value::Object(props)) = root.get_mut("properties") {
        props.remove("kernel_compile_ms");
        props.remove("device_fallback_reason");
        props.remove("farm_ineligibility");
        props.remove("frame_reuse");
        if matches!(spec.name.as_str(), "bake.physics" | "script.run") {
            props.remove("gpu_wait_ms");
            props.remove("gpu_slot");
        }
    }
    let mut schema = slim(&Value::Object(root), 0, &mut BTreeSet::new(), OUTPUT);
    schema["type"] = json!("object");
    // An addressed tool's result may name its session; a creation tool's result must.
    let names_session = spec.params_schema["properties"][SESSION_KEY].is_object()
        && (policy(&spec.name) == ToolPolicy::CreateOrReplace
            || LONG_RUNNING_COMMANDS.contains(&spec.name.as_str()));
    let mut branches = vec![schema];
    if accepts_job_options(&spec.name) {
        let mut job = job_accepted_schema();
        if names_session {
            job["properties"][SESSION_KEY] = json!({"type": "string"});
            require_session(&mut job);
        }
        branches.push(job);
    }
    if branches.len() == 1 {
        branches.remove(0)
    } else {
        json!({"type": "object", "anyOf": branches})
    }
}

/// Fold root `anyOf`/`oneOf` branches into the root `properties` and keep as
/// required only what the root or every branch requires. A key defined twice keeps
/// its first definition, or with `widen` the union of both definitions' types when
/// they differ.
fn merge_root_alternatives(root: &mut Map<String, Value>, widen: bool) {
    for combinator in ["anyOf", "oneOf"] {
        let Some(Value::Array(branches)) = root.remove(combinator) else {
            continue;
        };
        let mut props = match root.remove("properties") {
            Some(Value::Object(props)) => props,
            _ => Map::new(),
        };
        let mut shared: Option<BTreeSet<String>> = None;
        for branch in &branches {
            if let Some(Value::Object(branch_props)) = branch.get("properties") {
                for (key, value) in branch_props {
                    match props.get_mut(key) {
                        None => {
                            props.insert(key.clone(), value.clone());
                        }
                        Some(prev) if widen && prev != value => {
                            *prev = collapsed(&json!({"anyOf": [prev.clone(), value]}));
                        }
                        Some(_) => {}
                    }
                }
            }
            let required: BTreeSet<String> = string_set(branch.get("required"));
            shared = Some(match shared {
                Some(prev) => prev.intersection(&required).cloned().collect(),
                None => required,
            });
        }
        let mut required = string_set(root.get("required"));
        required.extend(shared.unwrap_or_default());
        root.insert("properties".into(), Value::Object(props));
        if required.is_empty() {
            root.remove("required");
        } else {
            root.insert("required".into(), json!(required));
        }
    }
}

fn string_set(value: Option<&Value>) -> BTreeSet<String> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item.as_str().map(str::to_string))
        .collect()
}

/// Compact copy of one schema node; `depth` counts property nesting (1 = a
/// top-level parameter).
fn slim(node: &Value, depth: usize, seen: &mut BTreeSet<String>, proj: Projection) -> Value {
    let Value::Object(object) = node else {
        return node.clone();
    };
    if depth >= proj.max_depth {
        return collapsed(node);
    }
    if depth >= proj.dedup_depth {
        // Compared as projected: two subschemas that differ only in what the projection drops
        // (nested descriptions) are the same repeat.
        let key = slim(
            node,
            depth.max(proj.dedup_depth),
            &mut BTreeSet::new(),
            Projection {
                dedup_depth: usize::MAX,
                ..proj
            },
        )
        .to_string();
        if key.len() >= MIN_DEDUP_BYTES && !seen.insert(key) {
            return collapsed(node);
        }
    }
    let mut out = Map::new();
    for (key, value) in object {
        match key.as_str() {
            // A parameter's phrase is its `title`, set where the name, type, enum and the tool's
            // description don't say it; descriptions stay in [`DESCRIBE_TOOL`].
            "title" if depth == 1 && proj.checks => {
                out.insert("description".into(), value.clone());
            }
            // An optional flag is off unless set: `default: false` says nothing more.
            "default" if *value == json!(false) => {}
            "default" if value.to_string().len() <= MAX_DEFAULT_BYTES => {
                out.insert(key.clone(), value.clone());
            }
            "properties" => {
                let props = value
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(name, prop)| (name.clone(), slim(prop, depth + 1, seen, proj)))
                    .collect();
                out.insert(key.clone(), Value::Object(props));
            }
            // A tuple `items: [...]` (draft 4, still accepted by the daemon) is not
            // JSON Schema 2020-12, which strict providers enforce: list the union of
            // its element types instead and keep minItems/maxItems.
            "items" if value.is_array() => {
                let tuple = Value::Array(value.as_array().cloned().unwrap_or_default());
                out.insert(key.clone(), collapsed(&json!({"anyOf": tuple})));
            }
            // An empty schema allows anything, as an absent keyword does.
            "additionalProperties" if value.as_object().is_some_and(Map::is_empty) => {}
            "items" | "additionalProperties" if value.is_object() => {
                out.insert(key.clone(), slim(value, depth, seen, proj));
            }
            "anyOf" | "oneOf" => {
                let branches = value
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|branch| slim(branch, depth, seen, proj))
                    .collect();
                out.insert("anyOf".into(), Value::Array(branches));
            }
            "required" if depth > proj.required_depth => {}
            _ if KEPT_KEYWORDS.contains(&key.as_str())
                && (proj.checks || SHAPE_KEYWORDS.contains(&key.as_str())) =>
            {
                out.insert(key.clone(), value.clone());
            }
            _ => {}
        }
    }
    Value::Object(out)
}

/// A repeated subschema reduced to its JSON type(s).
fn collapsed(node: &Value) -> Value {
    match json_types(node).as_slice() {
        [] => json!({}),
        [single] => json!({"type": single}),
        many => json!({"type": many}),
    }
}

/// JSON types a schema node admits: its `type`, else the union of its
/// `anyOf`/`oneOf` branches, else the types of its `enum` values.
pub fn json_types(node: &Value) -> Vec<String> {
    let mut types: Vec<String> = Vec::new();
    let mut add = |name: &str| {
        if !types.iter().any(|t| t == name) {
            types.push(name.to_string());
        }
    };
    match node.get("type") {
        Some(Value::String(name)) => add(name),
        Some(Value::Array(names)) => names.iter().filter_map(Value::as_str).for_each(&mut add),
        _ => {
            for combinator in ["anyOf", "oneOf"] {
                for branch in node
                    .get(combinator)
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    json_types(branch).iter().for_each(|name| add(name));
                }
            }
            for value in node
                .get("enum")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                add(match value {
                    Value::Null => "null",
                    Value::Bool(_) => "boolean",
                    Value::Number(n) if n.is_i64() || n.is_u64() => "integer",
                    Value::Number(_) => "number",
                    Value::String(_) => "string",
                    Value::Array(_) => "array",
                    Value::Object(_) => "object",
                });
            }
        }
    }
    types
}

pub fn tool_definition(entry: &ToolEntry) -> Value {
    let spec = &entry.spec;
    json!({
        "name": entry.mcp_name,
        "title": spec.name,
        "description": spec.summary,
        "inputSchema": input_schema(spec),
        "outputSchema": output_schema(spec),
        "annotations": {
            "readOnlyHint": !spec.mutating,
            "openWorldHint": false
        }
    })
}

/// The headings used to list and retrieve help both come from the guide. Leave long
/// parenthetical examples in the body rather than the topic name.
pub(crate) fn guide_sections() -> impl Iterator<Item = (&'static str, &'static str)> {
    ba_spec::guide::core()
        .trim()
        .split("\n\n")
        .filter_map(|block| {
            let (heading, _) = block.split_once('\n')?;
            Some((heading.split(" (").next()?, block))
        })
}

fn describe_tool_definition() -> Value {
    json!({
        "name": DESCRIBE_TOOL,
        "title": "ba describe",
        "description": "Signatures/examples, schemas (full), guides (topic), errors.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "command": {"type": "string"},
                "full": {"type": "boolean"},
                "errors": {"type": "boolean"},
                "query": {"type": "string"},
                "topic": {"type":"string", "enum":guide_sections().map(|(name,_)|name).collect::<Vec<_>>()}
            }
        },
        "outputSchema": describe_output_schema(),
        "annotations": {"readOnlyHint": true, "openWorldHint": false}
    })
}

pub fn session_tool_definition() -> Value {
    json!({
        "name": SESSION_TOOL,
        "title": "ba session use",
        "description": "Show the current session or switch to name (started on first use). Switch back for job_wait.",
        "inputSchema": {
            "type": "object",
            "properties": {"name": {"type": "string"}}
        },
        "outputSchema": {
            "type": "object",
            "properties": {"session": {"type": "string"}, "previous": {"type": "string"}},
            "required": ["session"]
        },
        "annotations": {"readOnlyHint": false, "openWorldHint": false}
    })
}

/// The task system's tools (config `tasks`), answered by the MCP server itself.
pub const TASK_TOOLS: [&str; 4] = ["task", "put", "wait", "status"];

/// [`TASK_TOOLS`]' definitions, listed only while config `tasks` is on.
pub fn task_tool_definitions() -> Vec<Value> {
    let role = json!({"type": "string"});
    let strings = json!({"type": "array", "items": {"type": "string"}});
    let write = json!({"readOnlyHint": false, "openWorldHint": false});
    vec![
        json!({
            "name": "task",
            "title": "ba task",
            "description": "Tasks shared by agents. add: origin is the user's words verbatim, never changed. set: to, state, needs. note: wakes the assignee.",
            "inputSchema": {"type": "object", "required": ["op", "as"], "properties": {
                "op": {"enum": ["add", "set", "note"]},
                "as": {"type": "string", "description": "Your role, any name."},
                "id": {"type": "string"},
                "title": {"type": "string"},
                "origin": {"type": "string"},
                "parent": {"type": "string"},
                "to": {"type": "string"},
                "state": {"enum": ["open", "doing", "blocked", "review", "done", "cancelled"]},
                "needs": strings,
                "text": {"type": "string"}
            }},
            "annotations": write
        }),
        json!({
            "name": "put",
            "title": "ba put",
            "description": "Publish a file or folder from named inputs. For reproducible files, pass recipe with a new path to reuse matching output. On hit:false, build the file and repeat with the returned record key.",
            "inputSchema": {"type": "object", "required": ["name", "path", "as"], "properties": {
                "name": {"type": "string"},
                "path": {"type": "string"},
                "as": role,
                "from": strings,
                "task": {"type": "string"},
                "producer": {"type":"string","description":"Live session id, required with recipe in pooled mode; legacy uses the selected session."},
                "recipe": {"type":"string","description":"Include producer options. Declare inputs in from; keep the session and files fixed through record."},
                "record": {"type":"string","description":"Key from the miss; reject changed inputs."}
            }},
            "annotations": write
        }),
        json!({
            "name": "wait",
            "title": "ba wait",
            "description": "Blocks until you are needed: work assigned to you, another's note on your task, its needs all done, the job ended, or a task you created done, blocked or review. Returns events and task cards. Never poll; job_wait is one job.",
            "inputSchema": {"type": "object", "required": ["as"], "properties": {
                "as": role,
                "job": {"type": "string", "description": "session:job_id"},
                "timeout_ms": {"type": "integer"}
            }},
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        }),
        json!({
            "name": "status",
            "title": "ba status",
            "description": "All agents' open tasks, running jobs, latest artifacts (STALE marked), GPU queue. job_status is one job.",
            "inputSchema": {"type": "object", "properties": {}},
            "annotations": {"readOnlyHint": true, "openWorldHint": false}
        }),
    ]
}
/// [`DESCRIBE_TOOL`]'s answer for a tool the MCP server answers itself ([`DESCRIBE_TOOL`],
/// [`SESSION_TOOL`], `session_list`), in the shape of a command's.
pub fn server_tool_describe(name: &str, modern: bool) -> Option<Value> {
    let (tool, examples) = match name {
        DESCRIBE_TOOL => (
            describe_tool_definition(),
            json!([
                {"params": {"command": "camera.fit"}, "note": "Signature and an example of camera.fit."},
                {"params": {"command": "camera.fit", "full": true}, "note": "Full spec of camera.fit."},
                {"params": {"errors": true}, "note": "Every error code with its meaning, fix and retryability."}
            ]),
        ),
        crate::sessions::LIST => (crate::sessions::list_definition(modern), json!([])),
        SESSION_TOOL => (
            session_tool_definition(),
            json!([
                {"params": {}, "note": "Which session this connection drives."},
                {"params": {"name": "film7-shot04"}, "note": "Drive session film7-shot04 from now on."}
            ]),
        ),
        _ => return None,
    };
    Some(describe_definition(tool, examples))
}

/// [`DESCRIBE_TOOL`]'s answer for one of [`TASK_TOOLS`], while config `tasks` lists it: its
/// definition, its result left open (the task store's cards are not a registry schema) and
/// one example per operation, so a client can learn the tool without calling it.
pub fn task_tool_describe(name: &str) -> Option<Value> {
    let definition = task_tool_definitions()
        .into_iter()
        .find(|tool| tool["name"] == name)?;
    let examples = match name {
        "task" => json!([
            {"params": {"op": "add", "as": "director", "title": "Render film7-shot04", "origin": "render shot 4 and save it"}, "note": "Record the user's words verbatim."},
            {"params": {"op": "set", "as": "director", "id": "t-1", "to": "artist", "state": "doing"}, "note": "Assign it."},
            {"params": {"op": "note", "as": "artist", "id": "t-1", "text": "saved /film/04.blend"}, "note": "Wake the assignee with a note."}
        ]),
        "put" => json!([
            {"params": {"name": "round-1", "path": "/film/out/round-1.blend", "as": "artist"}, "note": "Publish the artifact's next version."}
        ]),
        "wait" => json!([
            {"params": {"as": "director"}, "note": "Block until a task needs you; never poll."}
        ]),
        _ => json!([]),
    };
    Some(describe_definition(definition, examples))
}

/// A server-answered tool definition as a command's describe answer.
fn describe_definition(tool: Value, examples: Value) -> Value {
    json!({
        "name": tool["name"],
        "mcp_name": tool["name"],
        "summary": tool["description"],
        "description": tool["description"],
        "params_schema": tool["inputSchema"],
        "result_schema": tool.get("outputSchema").cloned().unwrap_or_else(|| json!({"type": "object"})),
        "examples": examples,
        "mutating": tool["annotations"]["readOnlyHint"] == false,
        "answered_by": "mcp_server",
    })
}

/// Session names as ba-supervisor accepts them.
pub(crate) fn check_session_name(name: &str) -> Result<(), crate::client::ClientError> {
    ba_supervisor::validate_session_id(name).map_err(|_| {
        crate::client::ClientError::new(
            "VALIDATION_ERROR",
            format!("invalid session name '{name}'"),
        )
        .with_hint(
            "Session names are 1-64 characters of [A-Za-z0-9._-], starting with a letter or digit.",
        )
    })
}

/// The keys of the short form and of [`describe_value`] (`full: true`) a script reads (the spec's other fields pass through), or
/// `errors`, the error catalog `{"errors": true}` returns instead.
pub fn describe_output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "name": {"type": "string"},
            "mcp_name": {"type": "string"},
            "signature": {"type": "string"},
            "summary": {"type": "string"},
            "example": {"type": "object"},
            "more": {"type": "string"},
            "description": {"type": "string"},
            "params_schema": {"type": "object"},
            "result_schema": {"type": "object"},
            "examples": {"type": "array"},
            "mutating": {"type": "boolean"},
            "topic": {"type": "string"},
            "guide": {"type": "string"},
            "errors": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "code": {"type": "string"},
                        "meaning": {"type": "string"},
                        "fix": {"type": "string"},
                        "retryable": {"type": "boolean"}
                    },
                    "required": ["code", "meaning", "fix", "retryable"]
                }
            }
        }
    })
}

/// [`DESCRIBE_TOOL`]'s answer with `full: true`: the spec as `ba describe --full --json` prints it.
pub fn describe_value(spec: &CommandSpec) -> Value {
    let mut value = serde_json::to_value(spec).unwrap_or(Value::Null);
    if let Value::Object(object) = &mut value {
        object.insert("mcp_name".into(), json!(spec.mcp_tool_name()));
    }
    value
}
