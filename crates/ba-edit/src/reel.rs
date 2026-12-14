//! Seal directory-backed plates into immutable, content-addressed reels. A
//! reel is metadata only: verified receipts plus blob pointers, never pixels,
//! so undo, redo and page reads stay small.
use crate::{Blob, Project, Source, Take};
use anyhow::{Context, Result, ensure};
use ba_frames::{Frozen, Manifest, Receipt, sha256, verify};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs};

/// One immutable take: the shared dependency proof and its pinned frames.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reel {
    pub frozen: Frozen,
    pub frames: BTreeMap<i32, PinnedFrame>,
}

/// Pixels live once in `media/blobs`; the receipt is the verified description.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PinnedFrame {
    pub receipt: Receipt,
    pub blob: Blob,
}

fn hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Reel {
    /// Re-check a metadata page without reading any blob bytes.
    pub(crate) fn validate(&self, [a, b]: [i32; 2], size: [u32; 2]) -> Result<()> {
        ensure!(
            a < b && self.frozen.size == size && self.frames.keys().copied().eq(a..b),
            "reel does not cover the take"
        );
        for (&f, PinnedFrame { receipt: r, blob }) in &self.frames {
            ensure!(
                r.frame == f
                    && r.key == self.frozen.frame_key(f)?
                    && [&r.blob, &r.pixels, &blob.blake3, &blob.sha256]
                        .iter()
                        .all(|s| hex(s))
                    && [r.stats.width, r.stats.height] == size
                    && r.blob == blob.sha256
                    && r.bytes == blob.bytes
                    && blob.path == format!("media/blobs/{}", blob.blake3),
                "invalid reel frame {f}"
            );
        }
        Ok(())
    }
}

impl Project {
    /// Window a sealed delivery, including its handles. A host can resolve
    /// each project-relative blob with `check_blob` before decoding it.
    pub fn take_frames(&self, take: &Take, [start, end]: [i32; 2]) -> Result<Vec<PinnedFrame>> {
        let Source::Reel { index } = &take.source else {
            anyhow::bail!("take is not a sealed PNG reel")
        };
        ensure!(
            take.available[0] <= start
                && start < end
                && end <= take.available[1]
                && i64::from(end) - i64::from(start) <= 256,
            "invalid frame window"
        );
        let reel: Reel = self.get_page("reels", index)?;
        (start..end)
            .map(|f| reel.frames.get(&f).cloned().context("missing pinned frame"))
            .collect()
    }

    /// Replace a directory-backed plate with one immutable reel; other source
    /// kinds are left untouched.
    pub(crate) fn seal_reel(&self, size: [u32; 2], take: &mut Take) -> Result<()> {
        let reel = match &take.source {
            Source::Frames { directory, hashes } => {
                self.reel_frames(size, take.available, hashes, |f| {
                    format!("{directory}/frame_{f:04}.png")
                })?
            }
            Source::Png { images, range } => {
                let paths = images.paths(self, *range)?;
                let [a, b] = take.available;
                ensure!(
                    paths.len() as i64 == i64::from(b) - i64::from(a),
                    "PNG count must match take.available"
                );
                self.reel_frames(size, take.available, &[], |f| {
                    paths[(f - a) as usize].clone()
                })?
            }
            Source::Sequence {
                directory,
                sha256: pin,
            } => self.reel_sequence(size, take.available, directory, pin)?,
            _ => return Ok(()),
        };
        take.source = Source::Reel {
            index: self.put_page("reels", &reel)?,
        };
        Ok(())
    }

    fn reel_frames(
        &self,
        size: [u32; 2],
        [a, b]: [i32; 2],
        hashes: &[String],
        path: impl Fn(i32) -> String,
    ) -> Result<Reel> {
        ensure!(
            a < b
                && (hashes.is_empty() || hashes.len() as i64 == i64::from(b) - i64::from(a))
                && hashes.iter().all(|h| hex(h)),
            "unsealed PNG list"
        );
        let mut frozen = Frozen::new(size, &"sealed-images", &"png-srgb:v1")?;
        let mut frames = BTreeMap::new();
        for f in a..b {
            let hint = path(f);
            let file = self.media(&hint)?;
            ensure!(file.is_file(), "not a PNG file: {hint}");
            let bytes = fs::read(file)?;
            let hash = match hashes.get((i64::from(f) - i64::from(a)) as usize) {
                Some(h) => {
                    ensure!(sha256(&bytes) == *h, "changed plate {hint}");
                    h.clone()
                }
                None => sha256(&bytes),
            };
            frozen.mapped.insert(f, hash);
            let receipt =
                verify(&frozen, f, &bytes).with_context(|| format!("invalid plate {hint}"))?;
            frames.insert(f, self.ingest_frame(receipt, &hint)?);
        }
        Ok(Reel { frozen, frames })
    }

    fn reel_sequence(
        &self,
        size: [u32; 2],
        [a, b]: [i32; 2],
        directory: &str,
        pin: &str,
    ) -> Result<Reel> {
        let hint = format!("{directory}/frames.json");
        let bytes = fs::read(self.media(&hint)?)?;
        let digest = sha256(&bytes);
        let pin = if pin.is_empty() { digest.as_str() } else { pin };
        ensure!(
            a < b && hex(pin) && digest == *pin,
            "changed sequence manifest {hint}"
        );
        let manifest: Manifest = serde_json::from_slice(&bytes)?;
        ensure!(manifest.frozen.size == size, "wrong sequence proof");
        let mut pinned = BTreeMap::new();
        for r in manifest.frames {
            ensure!(pinned.insert(r.frame, r).is_none(), "duplicate frame");
        }
        let mut frames = BTreeMap::new();
        for f in a..b {
            let receipt = pinned
                .remove(&f)
                .with_context(|| format!("{directory} missing frame {f}"))?;
            let hint = format!("{directory}/frame_{f:04}.png");
            let bytes = fs::read(self.media(&hint)?)?;
            ensure!(
                verify(&manifest.frozen, f, &bytes)? == receipt,
                "receipt mismatch at {hint}"
            );
            frames.insert(f, self.ingest_frame(receipt, &hint)?);
        }
        Ok(Reel {
            frozen: manifest.frozen,
            frames,
        })
    }

    /// Content-address one verified frame and keep only its page-sized pointer.
    fn ingest_frame(&self, receipt: Receipt, hint: &str) -> Result<PinnedFrame> {
        let blob = self.ingest(hint)?;
        ensure!(
            hex(&blob.blake3)
                && hex(&blob.sha256)
                && blob.path == format!("media/blobs/{}", blob.blake3)
                && blob.sha256 == receipt.blob
                && blob.bytes == receipt.bytes,
            "ingested blob does not match frame receipt"
        );
        self.check_blob(&blob)?;
        Ok(PinnedFrame { receipt, blob })
    }
}
