//! The on-disk `baku.edit/1` contract. Frame intervals are half open;
//! sound never participates in deciding the picture's end.
use crate::{
    mix::{self, Stem},
    time::{Beat, Rate},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const SCHEMA: &str = "baku.edit/1";
pub type Range = [u32; 2];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Timeline {
    pub schema: String,
    #[serde(skip)]
    pub name: String,
    #[serde(default)]
    pub revision: u64,
    pub rate: Rate,
    pub canvas: [u32; 2],
    #[serde(default)]
    pub chapters: Vec<Chapter>,
    #[serde(default)]
    pub shots: BTreeMap<String, Shot>,
    /// Per-arrangement choices; the project owns the shared immutable takes.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub picks: BTreeMap<String, String>,
    #[serde(default)]
    pub clips: Vec<Clip>,
    #[serde(default)]
    pub beats: Vec<Beat>,
    #[serde(default)]
    pub stems: Vec<Stem>,
    #[serde(default = "default_profiles")]
    pub profiles: Vec<Profile>,
    #[serde(default)]
    pub notes: Vec<Note>,
    #[serde(default)]
    pub grade: Grade,
    #[serde(default)]
    pub mastering: Mastering,
}

fn default_profiles() -> Vec<Profile> {
    vec![Profile::Sdr]
}

impl Default for Timeline {
    fn default() -> Self {
        Self {
            schema: SCHEMA.into(),
            name: "main".into(),
            revision: 0,
            rate: Rate::default(),
            canvas: [1920, 1080],
            chapters: vec![],
            shots: BTreeMap::new(),
            picks: BTreeMap::new(),
            clips: vec![],
            beats: vec![],
            stems: vec![],
            profiles: default_profiles(),
            notes: vec![],
            grade: Grade::default(),
            mastering: Mastering::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Grade {
    /// Linear exposure offset in thousandths of a stop.
    pub exposure_milli_ev: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Mastering {
    pub gain_ratio: [u32; 2],
    pub ceiling_mdbtp: i32,
}
impl Default for Mastering {
    fn default() -> Self {
        Self {
            gain_ratio: [1, 1],
            ceiling_mdbtp: -1000,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    Sdr,
    Hdr10,
    Web,
    Phone,
}

impl Profile {
    pub fn name(self) -> &'static str {
        match self {
            Self::Sdr => "sdr",
            Self::Hdr10 => "hdr10",
            Self::Web => "web",
            Self::Phone => "phone",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Chapter {
    pub id: String,
    pub at: Range,
    pub contract_frames: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shot {
    pub pick: String,
    pub takes: BTreeMap<String, Take>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Take {
    /// Signed source coordinates, including handles. Native picture zero is
    /// always available[0], including after sealing a directory into a reel.
    pub available: [i32; 2],
    pub source: Source,
    /// A stable scene name and the precise registration consumed at add time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<SourceEvent>,
}

/// A trigger belongs to the picture, not to any particular placement.
/// Integral units keep the take's serialized identity exact.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceEvent {
    pub id: String,
    pub kind: String,
    pub source_frame: i32,
    /// Phase within the source picture, in millionths, for ordering.
    #[serde(default)]
    pub sub_frame_ppm: u32,
    /// Authoritative signed offset from each displayed frame's 48 kHz
    /// boundary. Do not add the source phase a second time.
    #[serde(default)]
    pub sample_offset: i32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub world_pos_mm: Option<[i64; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uv_ppm: Option<[u32; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intensity_ppm: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedEvent {
    pub clip_id: String,
    pub event_id: String,
    pub kind: String,
    pub source_frame: i32,
    pub record_frame: u32,
    pub sample: i64,
}

impl Take {
    pub fn digest(&self) -> Result<String> {
        crate::blob::content_id(&("take:v1", self))
    }

    fn validate_events(&self) -> Result<()> {
        let [a, b] = self.available;
        let mut ids = BTreeSet::new();
        for e in &self.events {
            ensure!(
                !e.id.trim().is_empty() && !e.kind.trim().is_empty() && ids.insert(&e.id),
                "duplicate or empty event ID or empty kind: {}",
                e.id
            );
            ensure!(
                (a..b).contains(&e.source_frame) && e.sub_frame_ppm < 1_000_000,
                "invalid source time for event {}",
                e.id
            );
        }
        ensure!(
            self.events
                .is_sorted_by(|x, y| (x.source_frame, x.sub_frame_ppm, &x.id)
                    <= (y.source_frame, y.sub_frame_ppm, &y.id)),
            "take events must be ordered by source_frame, sub_frame_ppm, id"
        );
        Ok(())
    }
}

/// Project-relative PNG file, directory, filename glob or ordered paths.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PngImages {
    Path(String),
    List(Vec<String>),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Source {
    /// Import-only. Seal chosen files into the same immutable reel as numbered frames.
    Png {
        images: PngImages,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        range: Option<Range>,
    },
    /// Content-addressed, individually verified rendered frames.
    Reel {
        index: String,
    },
    /// A still, title, or texture from the project's media bin.
    Image {
        media: String,
        #[serde(default)]
        asset_hash: String,
    },
    /// Proven scene time supplied by a host renderer, or already in the shared store.
    Scene {
        frozen: ba_frames::Frozen,
    },
    Solid {
        rgb: [u8; 3],
    },
    /// Pinned built-in glyphs. A blink closes the eyes in the lower third.
    Card {
        title: String,
        ink: [u8; 3],
        background: [u8; 3],
        #[serde(default)]
        blink: Option<[i32; 2]>,
    },
    /// Immutable ordered PNG list, numbered by source time.
    Frames {
        directory: String,
        #[serde(default)]
        hashes: Vec<String>,
    },
    /// `render.sequence` delivery; pin its manifest, not its directory name.
    Sequence {
        directory: String,
        #[serde(default)]
        sha256: String,
    },
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Clip {
    pub id: String,
    pub shot: String,
    pub at: Range,
    #[serde(default)]
    pub source_in: i32,
    /// Exact [local record boundary, source boundary] knots. Hold sampling.
    #[serde(default)]
    pub ramp: Vec<[i32; 2]>,
    #[serde(default)]
    pub beat: Option<String>,
    /// Transition into this clip, never an extra duration.
    #[serde(default)]
    pub transition: Option<Transition>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Transition {
    pub kind: Effect,
    pub left: u32,
    pub right: u32,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    Dissolve,
    Wipe,
    Dip,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Note {
    pub id: String,
    pub rev: u64,
    pub shot: String,
    pub take_hash: String,
    pub record_frame: u32,
    pub source_frame: i32,
    pub text: String,
}

impl Clip {
    /// Exact inverse over the clip's half-open record span. Unlike a
    /// continuous inverse this can return zero, one or many frame numbers,
    /// including disjoint visits to a picture on a non-monotone ramp.
    pub fn record_frames_for(&self, source_frame: i32) -> Result<Vec<u32>> {
        let mut frames = Vec::new();
        for f in self.at[0]..self.at[1] {
            if self.source_at(f)? == source_frame {
                frames.push(f);
            }
        }
        Ok(frames)
    }

    /// Evaluate at an absolute record frame, extending the end slopes into
    /// transition handles. A negative slope and an explicit zero are legal.
    pub fn source_at(&self, frame: u32) -> Result<i32> {
        let t = i128::from(frame) - i128::from(self.at[0]);
        if self.ramp.is_empty() {
            return Ok(i32::try_from(i128::from(self.source_in) + t)?);
        }
        ensure!(self.ramp.len() >= 2, "retime requires two knots");
        let i = self
            .ramp
            .partition_point(|k| i128::from(k[0]) <= t)
            .clamp(1, self.ramp.len() - 1);
        let [a, x] = self.ramp[i - 1].map(i128::from);
        let [b, y] = self.ramp[i].map(i128::from);
        ensure!(b > a, "invalid ramp segment");
        Ok(i32::try_from(x + ((t - a) * (y - x)).div_euclid(b - a))?)
    }
}

/// One closed-GOP candidate; `join` uses `clip-1` and `clip`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    pub at: Range,
    pub clip: usize,
    pub join: bool,
}

impl Timeline {
    pub fn end(&self) -> u32 {
        self.clips.last().map_or(0, |c| c.at[1])
    }
    pub fn samples(&self) -> Result<i64> {
        self.rate.sample(i64::from(self.end()))
    }
    pub fn selected(&self, shot: &str) -> Result<&Take> {
        let s = self
            .shots
            .get(shot)
            .with_context(|| format!("unknown shot {shot}"))?;
        s.takes
            .get(&s.pick)
            .with_context(|| format!("unknown pick {} for {shot}", s.pick))
    }

    /// Project selected takes' events into record order. Scan a placement
    /// once regardless of event count; use the exact forward sampler so a
    /// skipped picture never gets a trigger and every held picture does.
    pub fn resolve_events(&self, clip_id: Option<&str>) -> Result<Vec<ResolvedEvent>> {
        self.validate()?;
        let clips = match clip_id {
            Some(id) => std::slice::from_ref(
                self.clips
                    .iter()
                    .find(|c| c.id == id)
                    .with_context(|| format!("unknown clip {id}"))?,
            ),
            None => self.clips.as_slice(),
        };
        let mut result = Vec::new();
        for clip in clips {
            let events = &self.selected(&clip.shot)?.events;
            if events.is_empty() {
                continue;
            }
            for f in clip.at[0]..clip.at[1] {
                let source = clip.source_at(f)?;
                let first = events.partition_point(|e| e.source_frame < source);
                for e in events[first..]
                    .iter()
                    .take_while(|e| e.source_frame == source)
                {
                    result.push(ResolvedEvent {
                        clip_id: clip.id.clone(),
                        event_id: e.id.clone(),
                        kind: e.kind.clone(),
                        source_frame: source,
                        record_frame: f,
                        sample: self.rate.sample(i64::from(f))? + i64::from(e.sample_offset),
                    });
                }
            }
        }
        Ok(result)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.schema == SCHEMA,
            "unsupported timeline schema {}",
            self.schema
        );
        self.rate.validate()?;
        let [gain, scale] = self.mastering.gain_ratio;
        ensure!(
            scale > 0
                && gain as u64 <= 64 * scale as u64
                && (-60_000..=-1000).contains(&self.mastering.ceiling_mdbtp),
            "invalid master gain or ceiling"
        );
        ensure!(
            (-8000..=8000).contains(&self.grade.exposure_milli_ev),
            "grade must be within eight stops"
        );
        let Rate { num, den } = self.rate;
        ensure!(
            num >= den && num <= 1_000_000 && u64::from(num) <= u64::from(den) * 240,
            "unsupported rate"
        );
        ensure!(
            self.canvas
                .iter()
                .all(|x| (4..=16384).contains(x) && x % 2 == 0),
            "canvas must have even dimensions in 4..=16384"
        );
        ensure!(
            !self.profiles.is_empty()
                && self.profiles.iter().collect::<BTreeSet<_>>().len() == self.profiles.len(),
            "missing or duplicate profile"
        );
        ensure!(
            self.end() <= 1_000_000 && self.samples()? <= 48_000 * 60 * 60 * 4,
            "timeline exceeds build limits"
        );
        let mut seen = BTreeSet::new();
        let mut prev = 0;
        for chapter in &self.chapters {
            let [a, b] = chapter.at;
            ensure!(
                seen.insert(&chapter.id)
                    && !chapter.id.is_empty()
                    && prev <= a
                    && a < b
                    && b <= self.end()
                    && b - a == chapter.contract_frames,
                "chapter contract drift or overlap: {}",
                chapter.id
            );
            prev = b;
        }
        let mut beats = BTreeMap::new();
        for b in &self.beats {
            ensure!(
                !b.id.is_empty() && beats.insert(&b.id, b.sample).is_none(),
                "duplicate or empty beat id"
            );
        }
        ensure!(
            self.beats.windows(2).all(|b| b[0].sample < b[1].sample),
            "beat samples must increase"
        );
        for (id, shot) in &self.shots {
            ensure!(!id.is_empty(), "empty shot ID");
            self.selected(id)?;
            for (name, take) in &shot.takes {
                let [a, b] = take.available;
                ensure!(!name.is_empty() && a < b, "invalid take {id}/{name}");
                take.validate_events()
                    .with_context(|| format!("events in take {id}/{name}"))?;
                ensure!(
                    take.scene.is_some() == take.scene_hash.is_some()
                        && take.scene_hash.as_deref().is_none_or(digest),
                    "unsealed scene reference"
                );
                match &take.source {
                    Source::Reel { index } => ensure!(digest(index), "invalid reel ID"),
                    Source::Image { media, asset_hash } => ensure!(
                        !media.is_empty() && digest(asset_hash),
                        "unsealed bin image"
                    ),
                    Source::Solid { .. } => {}
                    Source::Scene { frozen } => ensure!(
                        frozen.size == self.canvas
                            && digest(&frozen.scene)
                            && digest(&frozen.renderer),
                        "invalid scene proof"
                    ),
                    Source::Card { title, blink, .. } => {
                        ensure!(
                            !title.is_empty()
                                && title.len() <= 256
                                && title.bytes().all(|b| (32..=126).contains(&b)),
                            "card needs printable built-in glyphs"
                        );
                        ensure!(
                            blink.is_none_or(|[x, y]| a <= x && x < y && y <= b),
                            "blink outside take"
                        );
                    }
                    Source::Png { .. } => anyhow::bail!("unsealed PNG selection"),
                    Source::Frames { hashes, .. } => {
                        ensure!(
                            hashes.len() as i64 == i64::from(b) - i64::from(a)
                                && hashes.iter().all(|h| digest(h)),
                            "unsealed PNG list"
                        );
                    }
                    Source::Sequence { sha256, .. } => ensure!(digest(sha256), "unsealed sequence"),
                }
            }
        }
        let mut ids = BTreeSet::new();
        let mut end = 0;
        for (i, c) in self.clips.iter().enumerate() {
            let [a, b] = c.at;
            ensure!(
                ids.insert(&c.id) && !c.id.is_empty(),
                "duplicate or empty clip ID"
            );
            ensure!(
                a == end && a < b && b <= self.end(),
                "gap, overlap or empty interval at {}",
                c.id
            );
            end = b;
            if let Some(id) = &c.beat {
                let sample = *beats
                    .get(id)
                    .with_context(|| format!("unknown beat {id}"))?;
                ensure!(
                    self.rate.nearest_frame(sample)? == i64::from(a),
                    "locked beat {id} misses cut {a}"
                );
            }
            if !c.ramp.is_empty() {
                ensure!(
                    c.ramp.first() == Some(&[0, c.source_in])
                        && c.ramp.last().is_some_and(|k| k[0] == (b - a) as i32)
                        && c.ramp.windows(2).all(|w| w[0][0] < w[1][0]),
                    "invalid retime endpoints or knot order for {}",
                    c.id
                );
            }
            if let Some(t) = c.transition {
                ensure!(
                    i > 0
                        && t.left <= 48
                        && t.right <= 48
                        && (2..=48).contains(&(t.left + t.right)),
                    "transition needs two neighbors and 2..48 frames"
                );
            }
            let incoming = c.transition;
            let outgoing = self.clips.get(i + 1).and_then(|n| n.transition);
            let head = incoming.map_or(0, |t| t.left);
            let tail = outgoing.map_or(0, |t| t.right);
            ensure!(
                incoming
                    .map_or(0, |t| t.right)
                    .saturating_add(outgoing.map_or(0, |t| t.left))
                    <= b - a,
                "overlapping transitions at {}",
                c.id
            );
            let [lo, hi] = self.selected(&c.shot)?.available;
            // On each linear piece, extrema occur at the first and last
            // consumed integer samples. The final boundary is not a sample.
            let expanded = [
                a.checked_sub(head).context("short incoming handle")?,
                b.checked_add(tail).context("handle overflow")? - 1,
            ];
            for f in expanded.into_iter().chain(
                c.ramp
                    .iter()
                    .skip(1)
                    .map(|k| a + k[0] as u32)
                    .filter(|&f| f < b),
            ) {
                let s = c.source_at(f)?;
                ensure!(
                    (lo..hi).contains(&s),
                    "insufficient handles: {} reads {s} outside [{lo},{hi})",
                    c.id
                );
            }
        }
        let mut notes = BTreeSet::new();
        for n in &self.notes {
            ensure!(
                !n.id.is_empty()
                    && notes.insert(&n.id)
                    && !n.text.is_empty()
                    && n.rev <= self.revision
                    && digest(&n.take_hash),
                "invalid review note {}",
                n.id
            );
        }
        mix::validate(&self.stems)
    }

    /// Bound spans on clip-local boundaries so a ripple leaves the tail's
    /// segment recipes intact. The neighboring join has its own key.
    pub fn spans(&self) -> Result<Vec<Span>> {
        self.validate()?;
        let mut spans = Vec::new();
        for (i, c) in self.clips.iter().enumerate() {
            let [mut a, mut b] = c.at;
            if let Some(t) = c.transition {
                spans.push(Span {
                    at: [a - t.left, a + t.right],
                    clip: i,
                    join: true,
                });
                a += t.right;
            }
            if let Some(t) = self.clips.get(i + 1).and_then(|n| n.transition) {
                b -= t.left;
            }
            while a < b {
                let end = (a + 48).min(b);
                spans.push(Span {
                    at: [a, end],
                    clip: i,
                    join: false,
                });
                a = end;
            }
        }
        Ok(spans)
    }

    pub fn anchor(&self, id: String, frame: u32, text: String) -> Result<Note> {
        let i = self.clips.partition_point(|c| c.at[1] <= frame);
        let c = self.clips.get(i).context("note outside cut")?;
        Ok(Note {
            id,
            rev: self.revision,
            shot: c.shot.clone(),
            take_hash: self.selected(&c.shot)?.digest()?,
            record_frame: frame,
            source_frame: c.source_at(frame)?,
            text,
        })
    }
}

fn digest(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}
