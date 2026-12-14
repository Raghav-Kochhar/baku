//! Structured error codes for Baku's extension host.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fmt;

/// Stable machine-readable extension receipt codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ExtErrorCode {
    QueryRequired,
    ExtNotInstalled,
    IndexChanged,
    AbiMismatch,
    HashMismatch,
    PackMissing,
    CapabilityMissing,
    TopologyMismatch,
    RevisionConflict,
    UnverifiedSegment,
    InvalidManifest,
    PathEscape,
    UndeclaredImport,
    CardOversized,
    ArchiveError,
    LockError,
    ValidationError,
    IoError,
}

impl ExtErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::QueryRequired => "QUERY_REQUIRED",
            Self::ExtNotInstalled => "EXT_NOT_INSTALLED",
            Self::IndexChanged => "INDEX_CHANGED",
            Self::AbiMismatch => "ABI_MISMATCH",
            Self::HashMismatch => "HASH_MISMATCH",
            Self::PackMissing => "PACK_MISSING",
            Self::CapabilityMissing => "CAPABILITY_MISSING",
            Self::TopologyMismatch => "TOPOLOGY_MISMATCH",
            Self::RevisionConflict => "REVISION_CONFLICT",
            Self::UnverifiedSegment => "UNVERIFIED_SEGMENT",
            Self::InvalidManifest => "INVALID_MANIFEST",
            Self::PathEscape => "PATH_ESCAPE",
            Self::UndeclaredImport => "UNDECLARED_IMPORT",
            Self::CardOversized => "CARD_OVERSIZED",
            Self::ArchiveError => "ARCHIVE_ERROR",
            Self::LockError => "LOCK_ERROR",
            Self::ValidationError => "VALIDATION_ERROR",
            Self::IoError => "IO_ERROR",
        }
    }

    pub const fn default_hint(self) -> &'static str {
        match self {
            Self::QueryRequired => {
                "Provide a concise search query (1-12 terms, <=160 bytes), optionally with exact tag:x, cap:x, or id:x filters."
            }
            Self::ExtNotInstalled => {
                "Install the extension with `ba extension install <dir|archive> --project <dir>` or re-search with ba_describe {topic:\"extensions\",query}."
            }
            Self::IndexChanged => {
                "Re-run ba_describe {topic:\"extensions\",query} to obtain a fresh ext:<32hex> selector for the current lock generation."
            }
            Self::AbiMismatch => {
                "Install an extension release matching host runtime ABI baku.ps-esm/1 and Blender 5.4."
            }
            Self::HashMismatch => {
                "Run `ba extension verify` and reinstall the extension from a clean verified package."
            }
            Self::PackMissing => {
                "Stage the missing content-addressed asset blob into the project CAS before re-running."
            }
            Self::CapabilityMissing => {
                "Grant the required effect in the project lock or choose an operation within current grants."
            }
            Self::TopologyMismatch => {
                "Re-bind or re-fit the target asset against the expected topology digest."
            }
            Self::RevisionConflict => {
                "Inspect the latest revision and re-submit with the updated expected_revision."
            }
            Self::UnverifiedSegment => {
                "Verify the segment integrity and provenance before committing."
            }
            Self::InvalidManifest => {
                "Fix extension.json or integrity.json to satisfy the baku.extension/1 contract."
            }
            Self::PathEscape => {
                "Use normalized relative package paths without '..', symlinks, absolute prefixes, or case collisions."
            }
            Self::UndeclaredImport => {
                "Declare all imported files in integrity.json and the operation's needs/optional module graph."
            }
            Self::CardOversized => {
                "Shorten the operation usage or minimal example so the compiled card fits within 512 UTF-8 bytes."
            }
            Self::ArchiveError => {
                "Provide a valid .tar or .tar.gz archive containing normalized regular files and extension.json."
            }
            Self::LockError => {
                "Inspect baku.extensions.lock and re-run `ba extension verify` or reinstall."
            }
            Self::ValidationError => {
                "Check the operation schema with ba_describe {command:hit.module,full:true} and fix invalid fields."
            }
            Self::IoError => "Check directory permissions and disk space, then retry.",
        }
    }
}

impl fmt::Display for ExtErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{code}: {message}")]
pub struct ExtError {
    pub code: ExtErrorCode,
    pub message: String,
    pub fix_hint: Option<String>,
    pub details: Option<Value>,
}

impl ExtError {
    pub fn new(code: ExtErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            fix_hint: Some(code.default_hint().to_string()),
            details: None,
        }
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.fix_hint = Some(hint.into());
        self
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }

    pub fn details_with_code(&self) -> Value {
        let mut map = match &self.details {
            Some(Value::Object(m)) => m.clone(),
            Some(other) => {
                let mut m = serde_json::Map::new();
                m.insert("info".to_string(), other.clone());
                m
            }
            None => serde_json::Map::new(),
        };
        map.insert("ext_code".to_string(), json!(self.code.as_str()));
        Value::Object(map)
    }

    pub fn io(context: impl fmt::Display, err: std::io::Error) -> Self {
        Self::new(ExtErrorCode::IoError, format!("{context}: {err}"))
    }
}

pub type ExtResult<T> = Result<T, ExtError>;
