//! `extension.json` (`baku.extension/1`) and `integrity.json` models, validation,
//! schema checking, and dependency DAG verification.

use crate::error::{ExtError, ExtErrorCode, ExtResult};
use crate::esm_scan::{ALLOWED_BUILTINS, scan_imports};
use crate::jcs::{decode_hex32, jcs_blake3_raw, parse_json_strict};
use crate::path_hygiene::{check_no_collisions, resolve_package_relative, validate_rel_path};
use crate::semver::SemVer;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Supported extension manifest schema identifier.
pub const EXTENSION_SCHEMA: &str = "baku.extension/1";
/// Supported Psychoscript ESM runtime ABI.
pub const HOST_RUNTIME_ABI: &str = "baku.ps-esm/1";
/// Supported Blender major.minor version.
pub const HOST_BLENDER_VERSION: &str = "5.4";

/// Known declarative side-effect categories.
/// A trailing `?` marks an optional effect (allowed when granted, skipped when not).
pub const KNOWN_EFFECTS: &[&str] = &["scene", "stage", "render", "worker", "read", "fs_stage"];

/// Effects automatically granted by default on local install (zero-spend local effects).
pub const DEFAULT_LOCAL_GRANTS: &[&str] = &["scene", "stage", "render", "read", "fs_stage"];

/// Maximum allowed UTF-8 bytes for a summary string.
pub const MAX_SUMMARY_BYTES: usize = 200;
/// Maximum allowed UTF-8 bytes for an operation schema file.
pub const MAX_SCHEMA_FILE_BYTES: u64 = 64 * 1024;
/// Maximum allowed UTF-8 bytes for a single compiled search card.
pub const MAX_CARD_BYTES: usize = 512;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionManifest {
    pub schema: String,
    pub id: String,
    pub version: String,
    pub summary: String,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub cards: BTreeMap<String, OperationCardSpec>,
    pub runtime: RuntimeSpec,
    #[serde(default)]
    pub quickstart: BTreeMap<String, QuickstartSpec>,
    #[serde(default)]
    pub provides: Vec<String>,
    pub operations: BTreeMap<String, OperationSpec>,
    #[serde(default)]
    pub modules: BTreeMap<String, String>,
    #[serde(default)]
    pub packs: BTreeMap<String, String>,
    #[serde(default)]
    pub assets: BTreeMap<String, AssetSpec>,
    #[serde(default)]
    pub workers: BTreeMap<String, Value>,
    #[serde(default)]
    pub dependencies: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeSpec {
    pub abi: String,
    pub blender: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OperationCardSpec {
    #[serde(default)]
    pub cap: Option<String>,
    pub usage: String,
    pub example: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuickstartSpec {
    #[serde(default)]
    pub intents: Vec<String>,
    #[serde(default)]
    pub adapter: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OperationSpec {
    pub entry: String,
    pub schema: String,
    #[serde(default)]
    pub needs: Vec<String>,
    #[serde(default)]
    pub optional: Vec<String>,
    #[serde(default)]
    pub effects: Vec<String>,
    #[serde(default)]
    pub cap: Option<String>,
    #[serde(default)]
    pub usage: Option<String>,
    #[serde(default)]
    pub example: Option<Value>,
    #[serde(default)]
    pub intents: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetSpec {
    #[serde(rename = "type")]
    pub kind: String,
    pub bytes: u64,
    pub blake3: String,
}

/// One file entry inside `integrity.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrityEntry {
    #[serde(default = "default_entry_kind")]
    pub kind: String,
    pub bytes: u64,
    pub blake3: String,
}

fn default_entry_kind() -> String {
    "file".to_string()
}

/// `integrity.json`: normalized relative package path -> `{kind, bytes, blake3}`.
pub type IntegrityTable = BTreeMap<String, IntegrityEntry>;

/// Files excluded from `integrity.json` per spec.
pub fn is_integrity_excluded(rel_path: &str) -> bool {
    rel_path == "extension.json"
        || rel_path == "integrity.json"
        || rel_path == "root"
        || rel_path == "signature"
        || rel_path.ends_with(".sig")
}

/// Returns true iff `rel` has a strict lowercase ESM suffix (`.js` or `.mjs`).
pub fn is_esm_path(rel: &str) -> bool {
    rel.ends_with(".js") || rel.ends_with(".mjs")
}

/// Validate that `rel` is a normalized relative package path ending in lowercase `.js` or `.mjs`.
pub fn validate_esm_rel_path(rel: &str) -> ExtResult<()> {
    validate_rel_path(rel)?;
    if !is_esm_path(rel) {
        return Err(ExtError::new(
            ExtErrorCode::InvalidManifest,
            format!("ESM module path '{rel}' must end with lowercase '.js' or '.mjs'"),
        ));
    }
    Ok(())
}

/// Parse an `"esm/path/file.js#exportName"` entry point.
pub fn parse_entry_spec(entry: &str) -> ExtResult<(&str, &str)> {
    let (file, export) = entry.split_once('#').ok_or_else(|| {
        ExtError::new(
            ExtErrorCode::InvalidManifest,
            format!("operation entry '{entry}' must have format '<rel_path>#<export_name>'"),
        )
    })?;
    validate_esm_rel_path(file)?;
    if !is_valid_js_ident(export) {
        return Err(ExtError::new(
            ExtErrorCode::InvalidManifest,
            format!("invalid JS export identifier '{export}' in entry '{entry}'"),
        ));
    }
    Ok((file, export))
}

fn contains_control_chars(s: &str) -> bool {
    s.chars()
        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
}

pub fn is_valid_js_ident(ident: &str) -> bool {
    let mut chars = ident.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_' || first == '$') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

/// Validate canonical extension ID: lowercase ASCII, 2..=64 bytes, `[a-z][a-z0-9._-]*`.
pub fn validate_extension_id(id: &str) -> ExtResult<()> {
    if id.len() < 2 || id.len() > 64 {
        return Err(ExtError::new(
            ExtErrorCode::InvalidManifest,
            format!("extension id '{id}' must be 2..=64 ASCII characters"),
        ));
    }
    let bytes = id.as_bytes();
    if !bytes[0].is_ascii_lowercase() {
        return Err(ExtError::new(
            ExtErrorCode::InvalidManifest,
            format!("extension id '{id}' must start with a lowercase ASCII letter"),
        ));
    }
    if bytes
        .last()
        .is_some_and(|b| matches!(b, b'.' | b'-' | b'_'))
        || id.contains("..")
    {
        return Err(ExtError::new(
            ExtErrorCode::InvalidManifest,
            format!("extension id '{id}' has invalid punctuation"),
        ));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(ExtError::new(
            ExtErrorCode::InvalidManifest,
            format!("extension id '{id}' contains disallowed characters"),
        ));
    }
    Ok(())
}

/// Validate an operation name (e.g. `motion.walk`, `character.create`).
pub fn validate_operation_name(name: &str) -> ExtResult<()> {
    if name.is_empty() || name.len() > 64 {
        return Err(ExtError::new(
            ExtErrorCode::InvalidManifest,
            format!("operation name '{name}' must be 1..=64 characters"),
        ));
    }
    let bytes = name.as_bytes();
    if !bytes[0].is_ascii_lowercase() || name.contains("..") || bytes.last() == Some(&b'.') {
        return Err(ExtError::new(
            ExtErrorCode::InvalidManifest,
            format!("invalid operation name '{name}'"),
        ));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(ExtError::new(
            ExtErrorCode::InvalidManifest,
            format!("invalid operation name '{name}'"),
        ));
    }
    Ok(())
}

/// Validate effect name (with optional trailing `?`), returning `(base_effect, is_optional)`.
pub fn parse_effect(effect: &str) -> ExtResult<(&str, bool)> {
    let (base, optional) = match effect.strip_suffix('?') {
        Some(b) => (b, true),
        None => (effect, false),
    };
    if !KNOWN_EFFECTS.contains(&base) {
        return Err(ExtError::new(
            ExtErrorCode::InvalidManifest,
            format!(
                "unknown effect '{effect}'; known effects: {}",
                KNOWN_EFFECTS.join(", ")
            ),
        ));
    }
    Ok((base, optional))
}

impl ExtensionManifest {
    /// Strictly parse `extension.json` (rejecting duplicate keys, unsafe ints, non-finite floats).
    pub fn parse_strict(json_str: &str) -> ExtResult<(Self, Value, [u8; 32])> {
        let value = parse_json_strict(json_str)?;
        let manifest_b3 = jcs_blake3_raw(&value)?;
        let manifest: Self = serde_json::from_value(value.clone()).map_err(|e| {
            ExtError::new(
                ExtErrorCode::InvalidManifest,
                format!("extension.json schema error: {e}"),
            )
        })?;
        manifest.validate_self()?;
        Ok((manifest, value, manifest_b3))
    }

    /// Resolve effective usage text for an operation (from `cards[op]` or `operations[op]`).
    pub fn op_usage<'a>(&'a self, op_name: &str) -> Option<&'a str> {
        self.cards
            .get(op_name)
            .map(|c| c.usage.as_str())
            .or_else(|| {
                self.operations
                    .get(op_name)
                    .and_then(|o| o.usage.as_deref())
            })
    }

    /// Resolve effective minimal example for an operation (from `cards[op]` or `operations[op]`).
    pub fn op_example<'a>(&'a self, op_name: &str) -> Option<&'a Value> {
        self.cards.get(op_name).map(|c| &c.example).or_else(|| {
            self.operations
                .get(op_name)
                .and_then(|o| o.example.as_ref())
        })
    }

    /// Resolve effective capability label for an operation.
    pub fn op_capability<'a>(&'a self, op_name: &str) -> Option<&'a str> {
        self.cards
            .get(op_name)
            .and_then(|c| c.cap.as_deref())
            .or_else(|| self.operations.get(op_name).and_then(|o| o.cap.as_deref()))
    }

    /// Resolve combined quickstart intents for an operation.
    pub fn op_intents(&self, op_name: &str) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(qs) = self.quickstart.get(op_name) {
            out.extend(qs.intents.iter().cloned());
        }
        if let Some(op) = self.operations.get(op_name) {
            out.extend(op.intents.iter().cloned());
        }
        out
    }

    /// Validate manifest fields, ABI, SemVer, effects, and internal references.
    pub fn validate_self(&self) -> ExtResult<()> {
        if self.schema != EXTENSION_SCHEMA {
            return Err(ExtError::new(
                ExtErrorCode::InvalidManifest,
                format!(
                    "unsupported manifest schema '{}'; expected '{EXTENSION_SCHEMA}'",
                    self.schema
                ),
            ));
        }
        validate_extension_id(&self.id)?;
        SemVer::parse(&self.version)?;
        if self.summary.trim().is_empty() || self.summary.len() > MAX_SUMMARY_BYTES {
            return Err(ExtError::new(
                ExtErrorCode::InvalidManifest,
                format!("manifest summary must be 1..={MAX_SUMMARY_BYTES} UTF-8 bytes"),
            ));
        }
        if contains_control_chars(&self.summary) {
            return Err(ExtError::new(
                ExtErrorCode::InvalidManifest,
                "manifest summary must be single-line text without control characters",
            ));
        }
        // Check runtime ABI & Blender compatibility.
        if self.runtime.abi != HOST_RUNTIME_ABI {
            return Err(ExtError::new(
                ExtErrorCode::AbiMismatch,
                format!(
                    "extension '{}' requires runtime ABI '{}', host supports '{HOST_RUNTIME_ABI}'",
                    self.id, self.runtime.abi
                ),
            ));
        }
        if !blender_version_compatible(&self.runtime.blender) {
            return Err(ExtError::new(
                ExtErrorCode::AbiMismatch,
                format!(
                    "extension '{}' requires Blender '{}', host runs '{HOST_BLENDER_VERSION}'",
                    self.id, self.runtime.blender
                ),
            ));
        }
        if self.operations.is_empty() {
            return Err(ExtError::new(
                ExtErrorCode::InvalidManifest,
                format!(
                    "extension '{}' must declare at least one operation",
                    self.id
                ),
            ));
        }
        // Validate modules table paths (must be lowercase .js/.mjs).
        for (mod_name, rel) in &self.modules {
            if mod_name.is_empty() {
                return Err(ExtError::new(
                    ExtErrorCode::InvalidManifest,
                    "module key must not be empty",
                ));
            }
            validate_esm_rel_path(rel)?;
        }
        // Validate packs table paths.
        for rel in self.packs.values() {
            validate_rel_path(rel)?;
        }
        // Validate asset digests.
        for (asset_name, asset) in &self.assets {
            if asset_name.is_empty() || asset.kind.is_empty() {
                return Err(ExtError::new(
                    ExtErrorCode::InvalidManifest,
                    format!("invalid asset descriptor '{asset_name}'"),
                ));
            }
            decode_hex32(&asset.blake3)?;
        }
        // Validate dependencies syntax & prevent self-dependency.
        for (dep_id, range) in &self.dependencies {
            validate_extension_id(dep_id)?;
            if dep_id == &self.id {
                return Err(ExtError::new(
                    ExtErrorCode::InvalidManifest,
                    format!("extension '{}' cannot depend on itself", self.id),
                ));
            }
            // Validate SemVer range syntax using a probe version.
            let probe = SemVer::parse("1.0.0")?;
            let _ = probe.matches_range(range)?;
        }
        // Validate operations, cards, quickstarts.
        for (op_name, op) in &self.operations {
            validate_operation_name(op_name)?;
            parse_entry_spec(&op.entry)?;
            validate_rel_path(&op.schema)?;
            for need in &op.needs {
                if !self.modules.contains_key(need) {
                    return Err(ExtError::new(
                        ExtErrorCode::InvalidManifest,
                        format!("operation '{op_name}' needs undeclared module '{need}'"),
                    ));
                }
            }
            for opt in &op.optional {
                if !self.modules.contains_key(opt) {
                    return Err(ExtError::new(
                        ExtErrorCode::InvalidManifest,
                        format!("operation '{op_name}' lists undeclared optional module '{opt}'"),
                    ));
                }
            }
            for eff in &op.effects {
                parse_effect(eff)?;
            }
            let usage = self.op_usage(op_name).ok_or_else(|| {
                ExtError::new(
                    ExtErrorCode::InvalidManifest,
                    format!(
                        "operation '{op_name}' must declare 'usage' in cards.{op_name} or operations.{op_name}"
                    ),
                )
            })?;
            if usage.trim().is_empty() {
                return Err(ExtError::new(
                    ExtErrorCode::InvalidManifest,
                    format!("operation '{op_name}' usage must not be empty"),
                ));
            }
            if contains_control_chars(usage) {
                return Err(ExtError::new(
                    ExtErrorCode::InvalidManifest,
                    format!(
                        "operation '{op_name}' usage must be single-line text without control characters"
                    ),
                ));
            }
            let example = self.op_example(op_name).ok_or_else(|| {
                ExtError::new(
                    ExtErrorCode::InvalidManifest,
                    format!(
                        "operation '{op_name}' must declare 'example' in cards.{op_name} or operations.{op_name}"
                    ),
                )
            })?;
            if !example.is_object() {
                return Err(ExtError::new(
                    ExtErrorCode::InvalidManifest,
                    format!("operation '{op_name}' example must be a JSON object"),
                ));
            }
        }
        // Reject cards or quickstarts referencing unknown operations.
        for card_op in self.cards.keys() {
            if !self.operations.contains_key(card_op) {
                return Err(ExtError::new(
                    ExtErrorCode::InvalidManifest,
                    format!("card '{card_op}' references undeclared operation"),
                ));
            }
        }
        for (qs_op, qs) in &self.quickstart {
            if !self.operations.contains_key(qs_op) {
                return Err(ExtError::new(
                    ExtErrorCode::InvalidManifest,
                    format!("quickstart '{qs_op}' references undeclared operation"),
                ));
            }
            if let Some(adapter) = &qs.adapter {
                parse_entry_spec(adapter)?;
            }
        }
        Ok(())
    }

    /// Verify all manifest references exist in `integrity.json`, verify closed ESM import graph,
    /// check for import cycles, and validate every operation's minimal example against its schema.
    pub fn validate_against_files(
        &self,
        integrity: &IntegrityTable,
        files: &BTreeMap<String, Vec<u8>>,
    ) -> ExtResult<()> {
        // 1. Path hygiene & no case/NFKC collisions across all integrity entries.
        check_no_collisions(integrity.keys().map(String::as_str))?;
        for (path, entry) in integrity {
            if is_integrity_excluded(path) {
                return Err(ExtError::new(
                    ExtErrorCode::InvalidManifest,
                    format!("integrity.json must exclude '{path}'"),
                ));
            }
            decode_hex32(&entry.blake3)?;
            let actual = files.get(path).ok_or_else(|| {
                ExtError::new(
                    ExtErrorCode::HashMismatch,
                    format!("missing file '{path}' listed in integrity.json"),
                )
            })?;
            if actual.len() as u64 != entry.bytes {
                return Err(ExtError::new(
                    ExtErrorCode::HashMismatch,
                    format!(
                        "size mismatch for '{path}': integrity.json says {} bytes, actual {} bytes",
                        entry.bytes,
                        actual.len()
                    ),
                ));
            }
            let actual_b3 = crate::jcs::blake3_hex(actual);
            if actual_b3 != entry.blake3 {
                return Err(ExtError::new(
                    ExtErrorCode::HashMismatch,
                    format!(
                        "BLAKE3 mismatch for '{path}': expected {}, actual {actual_b3}",
                        entry.blake3
                    ),
                ));
            }
        }
        // Reject any undeclared extra files present in the package.
        for path in files.keys() {
            if !is_integrity_excluded(path) && !integrity.contains_key(path) {
                return Err(ExtError::new(
                    ExtErrorCode::InvalidManifest,
                    format!("undeclared package file '{path}' missing from integrity.json"),
                ));
            }
        }
        // 2. Check all manifest file references are present in integrity.json.
        let require_file = |rel: &str, what: &str| -> ExtResult<()> {
            if !integrity.contains_key(rel) {
                return Err(ExtError::new(
                    ExtErrorCode::UndeclaredImport,
                    format!("{what} references '{rel}', which is missing from integrity.json"),
                ));
            }
            Ok(())
        };
        for (mod_name, rel) in &self.modules {
            require_file(rel, &format!("modules.{mod_name}"))?;
        }
        for (pack_name, rel) in &self.packs {
            require_file(rel, &format!("packs.{pack_name}"))?;
        }
        for (qs_op, qs) in &self.quickstart {
            if let Some(adapter) = &qs.adapter {
                let (file, _) = parse_entry_spec(adapter)?;
                require_file(file, &format!("quickstart.{qs_op}.adapter"))?;
            }
        }
        for (op_name, op) in &self.operations {
            let (entry_file, _) = parse_entry_spec(&op.entry)?;
            require_file(entry_file, &format!("operations.{op_name}.entry"))?;
            require_file(&op.schema, &format!("operations.{op_name}.schema"))?;
            // Validate schema size and JSON validity, then pre-validate minimal example!
            let schema_bytes = &files[&op.schema];
            if schema_bytes.len() as u64 > MAX_SCHEMA_FILE_BYTES {
                return Err(ExtError::new(
                    ExtErrorCode::InvalidManifest,
                    format!(
                        "schema '{}' exceeds maximum {} bytes",
                        op.schema, MAX_SCHEMA_FILE_BYTES
                    ),
                ));
            }
            let schema_str = std::str::from_utf8(schema_bytes).map_err(|_| {
                ExtError::new(
                    ExtErrorCode::InvalidManifest,
                    format!("schema '{}' is not valid UTF-8", op.schema),
                )
            })?;
            let schema_val = parse_json_strict(schema_str)?;
            if !schema_val.is_object() {
                return Err(ExtError::new(
                    ExtErrorCode::InvalidManifest,
                    format!("schema '{}' must be a JSON object", op.schema),
                ));
            }
            if let Some(example) = self.op_example(op_name) {
                validate_example_against_schema(
                    op_name,
                    example,
                    &schema_val,
                    self.quickstart
                        .get(op_name)
                        .and_then(|q| q.adapter.as_deref())
                        .is_some(),
                )?;
            }
        }

        // 3. Scan every JS/MJS file in integrity.json to build & verify the closed import DAG.
        let mut graph: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (rel, entry) in integrity {
            let lower = rel.to_ascii_lowercase();
            if (entry.kind == "esm" || lower.ends_with(".js") || lower.ends_with(".mjs"))
                && !is_esm_path(rel)
            {
                return Err(ExtError::new(
                    ExtErrorCode::InvalidManifest,
                    format!("ESM file '{rel}' must use lowercase '.js' or '.mjs' extension"),
                ));
            }
        }
        for (rel, bytes) in files {
            if is_integrity_excluded(rel) || !is_esm_path(rel) {
                continue;
            }
            let src = std::str::from_utf8(bytes).map_err(|_| {
                ExtError::new(
                    ExtErrorCode::InvalidManifest,
                    format!("ESM module '{rel}' is not valid UTF-8"),
                )
            })?;
            let specs = scan_imports(src, rel)?;
            let mut edges = Vec::new();
            for spec in specs {
                if ALLOWED_BUILTINS.contains(&spec.as_str()) {
                    continue;
                }
                let target = resolve_package_relative(rel, &spec)?;
                validate_esm_rel_path(&target)?;
                if !integrity.contains_key(&target) {
                    return Err(ExtError::new(
                        ExtErrorCode::UndeclaredImport,
                        format!(
                            "module '{rel}' imports '{spec}' (resolved '{target}'), which is not declared in integrity.json"
                        ),
                    ));
                }
                edges.push(target);
            }
            graph.insert(rel.clone(), edges);
        }

        // 4. Reject cycles in the ESM import DAG.
        detect_cycle(&graph)?;

        // 5. Verify each operation's reachable imports stay within its declared closure
        // (entry file's local imports + declared `needs` + `optional` modules + adapter).
        for (op_name, op) in &self.operations {
            let mut allowed_roots: BTreeSet<String> = BTreeSet::new();
            let (entry_file, _) = parse_entry_spec(&op.entry)?;
            allowed_roots.insert(entry_file.to_string());
            for key in op.needs.iter().chain(op.optional.iter()) {
                if let Some(path) = self.modules.get(key) {
                    allowed_roots.insert(path.clone());
                }
            }
            if let Some(adapter) = self
                .quickstart
                .get(op_name)
                .and_then(|q| q.adapter.as_deref())
            {
                let (file, _) = parse_entry_spec(adapter)?;
                allowed_roots.insert(file.to_string());
            }
            // Any file in `self.modules` that is NOT in `needs` or `optional` must NOT be
            // imported by this operation's closure (enforces lazy area isolation!).
            let forbidden_module_files: BTreeSet<&str> = self
                .modules
                .iter()
                .filter(|(k, _)| !op.needs.contains(k) && !op.optional.contains(k))
                .map(|(_, v)| v.as_str())
                .collect();
            let reachable = collect_reachable(&allowed_roots, &graph);
            for file in &reachable {
                if forbidden_module_files.contains(file.as_str()) && !allowed_roots.contains(file) {
                    return Err(ExtError::new(
                        ExtErrorCode::UndeclaredImport,
                        format!(
                            "operation '{op_name}' imports '{file}', which belongs to a module not listed in needs/optional"
                        ),
                    ));
                }
            }
        }

        Ok(())
    }

    /// Compute the closed set of allowed relative file paths for a single operation.
    pub fn operation_closure(
        &self,
        op_name: &str,
        files: &BTreeMap<String, Vec<u8>>,
    ) -> ExtResult<BTreeSet<String>> {
        let op = self.operations.get(op_name).ok_or_else(|| {
            ExtError::new(
                ExtErrorCode::ExtNotInstalled,
                format!("operation '{op_name}' not found in '{}'", self.id),
            )
        })?;
        let mut graph: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (rel, bytes) in files {
            if is_integrity_excluded(rel) || !is_esm_path(rel) {
                continue;
            }
            let src = std::str::from_utf8(bytes).map_err(|_| {
                ExtError::new(
                    ExtErrorCode::InvalidManifest,
                    format!("ESM module '{rel}' is not valid UTF-8"),
                )
            })?;
            let specs = scan_imports(src, rel)?;
            let mut edges = Vec::new();
            for spec in specs {
                if ALLOWED_BUILTINS.contains(&spec.as_str()) {
                    continue;
                }
                let target = resolve_package_relative(rel, &spec)?;
                validate_esm_rel_path(&target)?;
                edges.push(target);
            }
            graph.insert(rel.clone(), edges);
        }
        let mut roots = BTreeSet::new();
        let (entry_file, _) = parse_entry_spec(&op.entry)?;
        roots.insert(entry_file.to_string());
        for key in op.needs.iter().chain(op.optional.iter()) {
            if let Some(p) = self.modules.get(key) {
                roots.insert(p.clone());
            }
        }
        if let Some(adapter) = self
            .quickstart
            .get(op_name)
            .and_then(|q| q.adapter.as_deref())
        {
            let (file, _) = parse_entry_spec(adapter)?;
            roots.insert(file.to_string());
        }
        Ok(collect_reachable(&roots, &graph))
    }
}

/// Strictly parse `integrity.json`.
pub fn parse_integrity_strict(json_str: &str) -> ExtResult<(IntegrityTable, Value, [u8; 32])> {
    let value = parse_json_strict(json_str)?;
    let integrity_b3 = jcs_blake3_raw(&value)?;
    let table: IntegrityTable = serde_json::from_value(value.clone()).map_err(|e| {
        ExtError::new(
            ExtErrorCode::InvalidManifest,
            format!("integrity.json schema error: {e}"),
        )
    })?;
    Ok((table, value, integrity_b3))
}

fn blender_version_compatible(spec: &str) -> bool {
    let trimmed = spec.trim();
    if trimmed == HOST_BLENDER_VERSION || trimmed == "5.4.0" {
        return true;
    }
    if let Ok(host) = SemVer::parse("5.4.0")
        && let Ok(matched) = host.matches_range(trimmed)
    {
        return matched;
    }
    false
}

fn detect_cycle(graph: &BTreeMap<String, Vec<String>>) -> ExtResult<()> {
    // 0 = unvisited, 1 = visiting, 2 = visited
    let mut state: BTreeMap<&str, u8> = BTreeMap::new();
    fn dfs<'a>(
        node: &'a str,
        graph: &'a BTreeMap<String, Vec<String>>,
        state: &mut BTreeMap<&'a str, u8>,
    ) -> ExtResult<()> {
        state.insert(node, 1);
        if let Some(neighbors) = graph.get(node) {
            for next in neighbors {
                match state.get(next.as_str()).copied().unwrap_or(0) {
                    1 => {
                        return Err(ExtError::new(
                            ExtErrorCode::InvalidManifest,
                            format!("cyclic ESM import detected involving '{node}' -> '{next}'"),
                        ));
                    }
                    0 => dfs(next, graph, state)?,
                    _ => {}
                }
            }
        }
        state.insert(node, 2);
        Ok(())
    }
    for node in graph.keys() {
        if state.get(node.as_str()).copied().unwrap_or(0) == 0 {
            dfs(node, graph, &mut state)?;
        }
    }
    Ok(())
}

fn collect_reachable(
    roots: &BTreeSet<String>,
    graph: &BTreeMap<String, Vec<String>>,
) -> BTreeSet<String> {
    let mut visited = BTreeSet::new();
    let mut stack: Vec<String> = roots.iter().cloned().collect();
    while let Some(node) = stack.pop() {
        if !visited.insert(node.clone()) {
            continue;
        }
        if let Some(neighbors) = graph.get(&node) {
            for next in neighbors {
                if !visited.contains(next) {
                    stack.push(next.clone());
                }
            }
        }
    }
    visited
}

fn validate_example_against_schema(
    op_name: &str,
    example: &Value,
    schema: &Value,
    has_brief_adapter: bool,
) -> ExtResult<()> {
    // If a brief quickstart adapter is declared and example is a brief object, allow it.
    if has_brief_adapter
        && example
            .as_object()
            .and_then(|o| o.get("brief"))
            .is_some_and(Value::is_string)
    {
        return Ok(());
    }
    let errs = validate_json_schema(example, schema, "$");
    if !errs.is_empty() {
        return Err(ExtError::new(
            ExtErrorCode::InvalidManifest,
            format!(
                "operation '{op_name}' example failed schema validation: {}",
                errs.join("; ")
            ),
        ));
    }
    Ok(())
}

/// Lightweight, deterministic JSON Schema validator used for both install-time card example
/// validation and runtime `submit(input)` validation.
pub fn validate_json_schema(value: &Value, schema: &Value, path: &str) -> Vec<String> {
    let mut errors = Vec::new();
    let Some(obj) = schema.as_object() else {
        return errors;
    };

    if let Some(c) = obj.get("const")
        && value != c
    {
        errors.push(format!("{path}: expected constant {c}"));
        return errors;
    }
    if let Some(Value::Array(variants)) = obj.get("enum")
        && !variants.contains(value)
    {
        errors.push(format!("{path}: value not in enum"));
        return errors;
    }
    if let Some(Value::Array(branches)) = obj.get("oneOf") {
        let matches = branches
            .iter()
            .filter(|b| validate_json_schema(value, b, path).is_empty())
            .count();
        if matches != 1 {
            errors.push(format!(
                "{path}: expected exactly one oneOf branch to match (matched {matches})"
            ));
        }
    }
    if let Some(Value::Array(branches)) = obj.get("anyOf") {
        let matches = branches
            .iter()
            .filter(|b| validate_json_schema(value, b, path).is_empty())
            .count();
        if matches == 0 {
            errors.push(format!("{path}: value matched none of anyOf branches"));
        }
    }

    if let Some(ty) = obj.get("type") {
        let type_matches = |t: &str| -> bool {
            match t {
                "null" => value.is_null(),
                "boolean" => value.is_boolean(),
                "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
                "number" => value.is_number(),
                "string" => value.is_string(),
                "array" => value.is_array(),
                "object" => value.is_object(),
                _ => true,
            }
        };
        let ok = match ty {
            Value::String(s) => type_matches(s),
            Value::Array(arr) => arr.iter().filter_map(Value::as_str).any(type_matches),
            _ => true,
        };
        if !ok {
            errors.push(format!("{path}: expected type {ty}"));
            return errors;
        }
    }

    match value {
        Value::String(s) => {
            let char_len = s.chars().count() as u64;
            if let Some(min) = obj.get("minLength").and_then(Value::as_u64)
                && char_len < min
            {
                errors.push(format!(
                    "{path}: string length {char_len} < minLength {min}"
                ));
            }
            if let Some(max) = obj.get("maxLength").and_then(Value::as_u64)
                && char_len > max
            {
                errors.push(format!(
                    "{path}: string length {char_len} > maxLength {max}"
                ));
            }
        }
        Value::Number(n) => {
            if let Some(f) = n.as_f64() {
                if !f.is_finite() {
                    errors.push(format!("{path}: non-finite number"));
                }
                if let Some(min) = obj.get("minimum").and_then(Value::as_f64)
                    && f < min
                {
                    errors.push(format!("{path}: {f} < minimum {min}"));
                }
                if let Some(max) = obj.get("maximum").and_then(Value::as_f64)
                    && f > max
                {
                    errors.push(format!("{path}: {f} > maximum {max}"));
                }
                if let Some(min) = obj.get("exclusiveMinimum").and_then(Value::as_f64)
                    && f <= min
                {
                    errors.push(format!("{path}: {f} <= exclusiveMinimum {min}"));
                }
                if let Some(max) = obj.get("exclusiveMaximum").and_then(Value::as_f64)
                    && f >= max
                {
                    errors.push(format!("{path}: {f} >= exclusiveMaximum {max}"));
                }
            }
        }
        Value::Array(arr) => {
            let len = arr.len() as u64;
            if let Some(min) = obj.get("minItems").and_then(Value::as_u64)
                && len < min
            {
                errors.push(format!("{path}: array length {len} < minItems {min}"));
            }
            if let Some(max) = obj.get("maxItems").and_then(Value::as_u64)
                && len > max
            {
                errors.push(format!("{path}: array length {len} > maxItems {max}"));
            }
            if let Some(item_schema) = obj.get("items") {
                for (i, item) in arr.iter().enumerate() {
                    errors.extend(validate_json_schema(
                        item,
                        item_schema,
                        &format!("{path}[{i}]"),
                    ));
                }
            }
        }
        Value::Object(map) => {
            if let Some(Value::Array(req)) = obj.get("required") {
                for r in req.iter().filter_map(Value::as_str) {
                    if !map.contains_key(r) {
                        errors.push(format!("{path}: missing required property '{r}'"));
                    }
                }
            }
            let props = obj.get("properties").and_then(Value::as_object);
            let addl = obj.get("additionalProperties");
            for (k, v) in map {
                let child_path = format!("{path}.{k}");
                if let Some(prop_schema) = props.and_then(|p| p.get(k)) {
                    errors.extend(validate_json_schema(v, prop_schema, &child_path));
                } else if let Some(addl_schema) = addl {
                    match addl_schema {
                        Value::Bool(false) => {
                            errors.push(format!("{child_path}: unknown property '{k}'"));
                        }
                        Value::Object(_) => {
                            errors.extend(validate_json_schema(v, addl_schema, &child_path));
                        }
                        _ => {}
                    }
                }
            }
        }
        _ => {}
    }
    errors
}
