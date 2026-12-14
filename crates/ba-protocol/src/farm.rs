//! Local render-lane contract. Only the normalized numbers travel off-machine;
//! session, destination, progress and cancellation belong to the caller.
use crate::CommandError;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Device {
    Cpu,
    Optix,
    Cuda,
    Hip,
    Oneapi,
    Metal,
}

impl Device {
    pub fn from_backend(s: &str) -> Option<Self> {
        Some(match s {
            "CPU" => Self::Cpu,
            "OPTIX" => Self::Optix,
            "CUDA" => Self::Cuda,
            "HIP" => Self::Hip,
            "ONEAPI" => Self::Oneapi,
            "METAL" => Self::Metal,
            _ => return None,
        })
    }

    pub fn backend(self) -> &'static str {
        match self {
            Self::Cpu => "CPU",
            Self::Optix => "OPTIX",
            Self::Cuda => "CUDA",
            Self::Hip => "HIP",
            Self::Oneapi => "ONEAPI",
            Self::Metal => "METAL",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Product {
    Sequence,
    Tile,
}

/// Effective Cycles settings, not user input. Width and height are pre-scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recipe {
    pub product: Product,
    pub device: Device,
    pub width: u32,
    pub height: u32,
    pub percentage: u32,
    pub samples: u32,
}

impl Recipe {
    pub fn dimensions(self) -> Option<[u32; 2]> {
        if !(1..=1000).contains(&self.percentage)
            || !(1..=65_536).contains(&self.samples)
            || !(1..=65_536).contains(&self.width)
            || !(1..=65_536).contains(&self.height)
        {
            return None;
        }
        let w = self.width.checked_mul(self.percentage)? / 100;
        let h = self.height.checked_mul(self.percentage)? / 100;
        (w > 0 && h > 0 && w.checked_mul(h)? <= 64_000_000).then_some([w, h])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Unit {
    pub ordinal: u32,
    pub frame: i32,
    pub recipe_index: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunSpec {
    pub session: String,
    pub job: Option<String>,
    pub recipe: Recipe,
    pub frames: Vec<i32>,
    pub chunk_size: u32,
}

/// Synchronous callbacks on the actor thread. `verified` may arrive out of order.
pub trait RenderLane {
    fn render(&mut self, unit: Unit) -> Result<Vec<u8>, CommandError>;
    fn verified(&mut self, unit: Unit, png: &[u8], elapsed_ms: u64) -> Result<(), CommandError>;
}

pub enum Outcome {
    /// No lease was issued. It is safe to run the ordinary local implementation.
    Local(&'static str),
    Complete,
    /// The broker already committed every unit locally. Do not repeat it.
    HomeOnly(serde_json::Value),
    /// A separately calibrated profile contributed pixels, possibly on the same backend.
    Mixed(Device),
}

/// Wire envelope: 16,384 independently verified 4 MiB leaves. The worker
/// may impose a smaller local quota; this is not a memory reservation.
pub const MAX_SCENE_BYTES: u64 = 64 << 30;

pub trait FarmClient {
    /// Cheap eligibility check before exporting a scene. Never starts a broker.
    fn available(&self, session: &str) -> bool;
    fn ineligible(&self, session: &str) -> Option<&'static str> {
        (!self.available(session)).then_some("worker_offline")
    }
    fn local_only(&self, session: &str, reason: &'static str);
    fn run(
        &self,
        spec: &RunSpec,
        scene: &[u8],
        lane: &mut dyn RenderLane,
    ) -> Result<Outcome, CommandError>;
}
