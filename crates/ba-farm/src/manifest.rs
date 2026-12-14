//! Canonical, bounded descriptors for exact farm payloads.
//!
//! A [`Manifest`] freezes one exact byte string - a packed scene or a returned
//! PNG - into equal-sized leaves with a short tail. Every chunk carries both hashes the farm
//! contract needs: SHA-256 for the release-grade identity and BLAKE3 for the
//! content-addressed store key. The encoded descriptor is the root of the
//! transfer: workers ask for exactly the chunks it lists and home rehashes the
//! assembled bytes before it opens or publishes anything.
//!
//! Encoding is canonical and bounded: one version byte followed by a postcard
//! body in this fixed field order (`chunks`, `len`, `sha256`, `recipe`).
//! [`Manifest::decode`] rejects unknown versions, trailing or otherwise
//! non-canonical bytes, more than [`MAX_CHUNKS`] chunks, chunk sizes outside
//! `1..=CHUNK_SIZE`, short non-final chunks, a length that disagrees with the
//! chunk list, an unrenderable recipe and descriptors over
//! [`MAX_DESCRIPTOR`] bytes.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::{Hash, Recipe, sha256};

/// Largest leaf. Small exact saves use finer boundaries so relocating a
/// pointer does not also invalidate all unchanged scene data.
pub const CHUNK_SIZE: u32 = crate::wire::MAX_BULK_LEAF;
const SMALL: u32 = 32 * 1024;
/// Preserve existing content addresses for every previously supported scene.
const TARGET_LEAVES: u64 = 512;

fn stride(len: u64) -> u32 {
    let mut size = SMALL;
    while size < CHUNK_SIZE && len > u64::from(size) * TARGET_LEAVES {
        size *= 2;
    }
    size
}

/// Keep the v1 stride for existing payloads, then grow the leaf table
/// once the largest wire leaf is reached.
pub const MAX_CHUNKS: usize = (MAX_DATA / CHUNK_SIZE as u64) as usize;

/// Maximum described byte string.
pub const MAX_DATA: u64 = ba_protocol::farm::MAX_SCENE_BYTES;

/// Maximum canonical descriptor size.
pub const MAX_DESCRIPTOR: usize = 2 << 20;

/// Bumped whenever the descriptor layout or chunking rule changes.
const VERSION: u8 = 1;

/// Domain separation for [`Manifest::recipe_hash`].
const RECIPE_DOMAIN: &[u8] = b"baku/recipe/1";

fn blake3_of(data: &[u8]) -> Hash {
    *blake3::hash(data).as_bytes()
}

/// One ordered leaf of a manifest: its length and both digests.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chunk {
    /// Byte length of this chunk.
    pub len: u32,
    /// SHA-256 of the chunk bytes.
    pub sha256: Hash,
    /// BLAKE3 of the chunk bytes, also the content-addressed store key.
    pub blake3: Hash,
}

impl Chunk {
    /// Describe one chunk of data.
    pub fn new(data: &[u8]) -> Self {
        let len = u32::try_from(data.len()).unwrap_or(u32::MAX);
        Self {
            len,
            sha256: sha256(data),
            blake3: blake3_of(data),
        }
    }

    /// Check length and both digests against exactly these bytes.
    pub fn check(&self, data: &[u8]) -> Result<()> {
        if self.len == 0 || self.len > CHUNK_SIZE {
            bail!("chunk length {} outside 1..={CHUNK_SIZE}", self.len);
        }
        if data.len() != self.len as usize {
            bail!(
                "chunk declares {} bytes but carries {}",
                self.len,
                data.len()
            );
        }
        if sha256(data) != self.sha256 {
            bail!("chunk sha256 mismatch");
        }
        if blake3_of(data) != self.blake3 {
            bail!("chunk blake3 mismatch");
        }
        Ok(())
    }
}

/// Exact bytes of one immutable payload plus the recipe they render.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Manifest {
    /// Ordered fixed-size chunks; every chunk except the last is full.
    pub chunks: Vec<Chunk>,
    /// Total assembled length in bytes.
    pub len: u64,
    /// SHA-256 of the assembled bytes.
    pub sha256: Hash,
    /// Effective render recipe this payload belongs to.
    pub recipe: Recipe,
}

impl Manifest {
    /// Freeze exactly these bytes for this recipe.
    pub fn from_bytes(data: &[u8], recipe: Recipe) -> Result<Self> {
        if data.is_empty() {
            bail!("cannot describe an empty payload");
        }
        if data.len() as u64 > MAX_DATA {
            bail!("payload is {} bytes (max {MAX_DATA})", data.len());
        }
        if recipe.dimensions().is_none() {
            bail!("recipe is not renderable");
        }
        let chunks = data
            .chunks(stride(data.len() as u64) as usize)
            .map(Chunk::new)
            .collect();
        let manifest = Self {
            chunks,
            len: data.len() as u64,
            sha256: sha256(data),
            recipe,
        };
        manifest.structure()?;
        Ok(manifest)
    }

    /// Encode the canonical bounded descriptor.
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.structure()?;
        let body = postcard::to_allocvec(self).context("encode manifest")?;
        let size = body
            .len()
            .checked_add(1)
            .context("manifest size overflow")?;
        if size > MAX_DESCRIPTOR {
            bail!("manifest descriptor is {size} bytes (max {MAX_DESCRIPTOR})");
        }
        let mut out = Vec::with_capacity(size);
        out.push(VERSION);
        out.extend_from_slice(&body);
        Ok(out)
    }

    /// Decode a canonical bounded descriptor.
    ///
    /// Re-encoding the parsed value must reproduce the input byte for byte, so
    /// overlong varints, trailing bytes and any other non-canonical spelling
    /// are refused.
    pub fn decode(data: &[u8]) -> Result<Self> {
        if data.len() > MAX_DESCRIPTOR {
            bail!(
                "manifest descriptor is {} bytes (max {MAX_DESCRIPTOR})",
                data.len()
            );
        }
        let Some((version, body)) = data.split_first() else {
            bail!("empty manifest descriptor");
        };
        if *version != VERSION {
            bail!("unsupported manifest version {version}");
        }
        let (count, _) = postcard::take_from_bytes::<u32>(body)?;
        if !(1..=MAX_CHUNKS as u32).contains(&count) {
            bail!("invalid descriptor chunk count");
        }
        let manifest: Self = postcard::from_bytes(body).context("decode manifest")?;
        manifest.structure()?;
        if manifest.encode()?.as_slice() != data {
            bail!("manifest descriptor is not canonical");
        }
        Ok(manifest)
    }

    /// Stable hash of the effective recipe.
    ///
    /// A recipe is a fixed-size record of integers and enums, so encoding it
    /// cannot fail short of allocation failure.
    pub fn recipe_hash(&self) -> Hash {
        let body = postcard::to_allocvec(&self.recipe).expect("fixed-size recipe encoding");
        let mut buffer = Vec::with_capacity(RECIPE_DOMAIN.len() + body.len());
        buffer.extend_from_slice(RECIPE_DOMAIN);
        buffer.extend_from_slice(&body);
        sha256(&buffer)
    }

    /// Borrow chunk `index` (0-based) out of the assembled bytes.
    ///
    /// The returned slice is bound to `data`; this only slices and never
    /// rehashes, so callers that need integrity use [`Manifest::verify`] or
    /// [`Chunk::check`].
    pub fn chunk<'a>(&self, index: u32, data: &'a [u8]) -> Result<&'a [u8]> {
        self.structure()?;
        self.validated_chunk(index, data)
    }

    // The broker owns an immutable manifest validated at construction.
    // Do not rescan every leaf for every request (quadratic on large scenes).
    pub(crate) fn validated_chunk<'a>(&self, index: u32, data: &'a [u8]) -> Result<&'a [u8]> {
        anyhow::ensure!(data.len() as u64 == self.len, "manifest length mismatch");
        let (start, end) = self.bounds(index)?;
        data.get(start..end)
            .with_context(|| format!("chunk {index} slice is out of range"))
    }

    /// Validate the assembled bytes end to end.
    pub fn verify(&self, data: &[u8]) -> Result<()> {
        self.structure()?;
        if data.len() as u64 != self.len {
            bail!(
                "data is {} bytes but the manifest declares {}",
                data.len(),
                self.len
            );
        }
        if sha256(data) != self.sha256 {
            bail!("payload sha256 does not match the manifest");
        }
        for (index, chunk) in self.chunks.iter().enumerate() {
            let (start, end) = self.bounds(index as u32)?;
            let slice = data
                .get(start..end)
                .with_context(|| format!("chunk {index} slice is out of range"))?;
            chunk
                .check(slice)
                .with_context(|| format!("chunk {index}"))?;
        }
        Ok(())
    }

    fn structure(&self) -> Result<()> {
        if self.chunks.is_empty() {
            bail!("manifest has no chunks");
        }
        if self.chunks.len() > MAX_CHUNKS {
            bail!(
                "manifest has {} chunks (max {MAX_CHUNKS})",
                self.chunks.len()
            );
        }
        if self.recipe.dimensions().is_none() {
            bail!("manifest recipe is not renderable");
        }
        let mut total: u64 = 0;
        let stride = stride(self.len);
        for (index, chunk) in self.chunks.iter().enumerate() {
            if chunk.len == 0 || chunk.len > stride {
                bail!(
                    "chunk {index} length {} outside 1..={CHUNK_SIZE}",
                    chunk.len
                );
            }
            if index + 1 < self.chunks.len() && chunk.len != stride {
                bail!("chunk {index} is short before the final chunk");
            }
            total = total
                .checked_add(u64::from(chunk.len))
                .context("manifest length overflow")?;
        }
        if total != self.len {
            bail!(
                "manifest length {} disagrees with chunk total {total}",
                self.len
            );
        }
        Ok(())
    }

    fn bounds(&self, index: u32) -> Result<(usize, usize)> {
        let offset = index as usize;
        let chunk = self.chunks.get(offset).with_context(|| {
            format!(
                "chunk index {index} out of range for {} chunks",
                self.chunks.len()
            )
        })?;
        let start = offset
            .checked_mul(stride(self.len) as usize)
            .context("chunk offset overflow")?;
        let end = start
            .checked_add(chunk.len as usize)
            .context("chunk end overflow")?;
        Ok((start, end))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Device, Product};

    fn recipe(samples: u32) -> Recipe {
        Recipe {
            product: Product::Sequence,
            device: Device::Cpu,
            width: 640,
            height: 360,
            percentage: 100,
            samples,
        }
    }

    fn payload(len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len);
        let mut state = 0x1234_5678u32;
        while out.len() < len {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            out.extend_from_slice(&state.to_le_bytes());
        }
        out.truncate(len);
        out
    }

    #[test]
    fn chunk_hashes_and_check() {
        let data = b"packed scene";
        let chunk = Chunk::new(data);
        assert_eq!(chunk.len, data.len() as u32);
        assert_eq!(chunk.sha256, sha256(data));
        assert_eq!(chunk.blake3, blake3_of(data));
        chunk.check(data).expect("matching chunk");
        assert!(chunk.check(b"packed scena").is_err());
        assert!(chunk.check(b"short").is_err());
    }

    #[test]
    fn chunk_check_bounds() {
        let empty = Chunk::new(b"");
        assert!(empty.check(b"").is_err());
        let too_big = Chunk::new(&vec![0u8; CHUNK_SIZE as usize + 1]);
        assert!(too_big.check(&vec![0u8; CHUNK_SIZE as usize + 1]).is_err());
    }

    #[test]
    fn roundtrip_is_canonical() {
        let data = payload(SMALL as usize * 2 + 17);
        let manifest = Manifest::from_bytes(&data, recipe(8)).expect("manifest");
        assert_eq!(manifest.chunks.len(), 3);
        assert_eq!(manifest.chunks[0].len, SMALL);
        assert_eq!(manifest.chunks[1].len, SMALL);
        assert_eq!(manifest.chunks[2].len, 17);
        let encoded = manifest.encode().expect("encode");
        assert!(encoded.len() <= MAX_DESCRIPTOR);
        assert_eq!(encoded[0], VERSION);
        let decoded = Manifest::decode(&encoded).expect("decode");
        assert_eq!(decoded.len, manifest.len);
        assert_eq!(decoded.sha256, manifest.sha256);
        assert_eq!(decoded.chunks.len(), manifest.chunks.len());
        assert_eq!(decoded.recipe, manifest.recipe);
        assert_eq!(decoded.encode().expect("re-encode"), encoded);
        decoded.verify(&data).expect("verify");
    }

    #[test]
    fn decode_rejects_bad_descriptors() {
        let data = payload(64 * 1024);
        let manifest = Manifest::from_bytes(&data, recipe(16)).expect("manifest");
        let encoded = manifest.encode().expect("encode");

        let mut trailing = encoded.clone();
        trailing.push(0);
        assert!(Manifest::decode(&trailing).is_err());

        assert!(Manifest::decode(&encoded[..encoded.len() - 1]).is_err());
        assert!(Manifest::decode(b"").is_err());

        let mut wrong_version = encoded.clone();
        wrong_version[0] = VERSION + 1;
        assert!(Manifest::decode(&wrong_version).is_err());

        assert!(Manifest::decode(&vec![0u8; MAX_DESCRIPTOR + 1]).is_err());

        // A body that parses but disagrees with its own chunk list.
        let mut broken = manifest.clone();
        broken.len += 1;
        let mut body = vec![VERSION];
        body.extend_from_slice(&postcard::to_allocvec(&broken).expect("body"));
        assert!(Manifest::decode(&body).is_err());
    }

    #[test]
    fn decode_rejects_non_canonical_varint() {
        let data = payload(32);
        let manifest = Manifest::from_bytes(&data, recipe(4)).expect("manifest");
        let encoded = manifest.encode().expect("encode");
        // The version byte is followed by the chunk-count varint. Spell the
        // same count as an overlong two-byte varint.
        let count = manifest.chunks.len();
        assert_eq!(count, 1);
        assert_eq!(encoded[1], 1);
        let mut overlong = Vec::with_capacity(encoded.len() + 1);
        overlong.push(encoded[0]);
        overlong.push(0x81);
        overlong.push(0x00);
        overlong.extend_from_slice(&encoded[2..]);
        assert!(Manifest::decode(&overlong).is_err());
    }

    #[test]
    fn verify_catches_tampering() {
        let data = payload(CHUNK_SIZE as usize + 5);
        let manifest = Manifest::from_bytes(&data, recipe(32)).expect("manifest");
        let mut tampered = data.clone();
        tampered[CHUNK_SIZE as usize + 1] ^= 0xff;
        assert!(manifest.verify(&tampered).is_err());
        assert!(manifest.verify(&data[..data.len() - 1]).is_err());
        assert!(manifest.verify(&data).is_ok());

        let mut chunk_tampered = manifest.clone();
        chunk_tampered.chunks[0].sha256[0] ^= 0xff;
        assert!(chunk_tampered.verify(&data).is_err());

        let mut order_tampered = manifest.clone();
        order_tampered.chunks.swap(0, 1);
        assert!(order_tampered.verify(&data).is_err());
    }

    #[test]
    fn chunk_slices_are_bounded() {
        let data = payload(SMALL as usize + 3);
        let manifest = Manifest::from_bytes(&data, recipe(2)).expect("manifest");
        assert_eq!(
            manifest.chunk(0, &data).expect("first").len(),
            SMALL as usize
        );
        assert_eq!(
            manifest.chunk(1, &data).expect("second"),
            &data[SMALL as usize..]
        );
        assert!(manifest.chunk(2, &data).is_err());
        assert!(manifest.chunk(0, &data[..10]).is_err());
    }

    #[test]
    fn recipe_hash_is_stable() {
        let data = payload(1024);
        let manifest = Manifest::from_bytes(&data, recipe(8)).expect("manifest");
        let hash = manifest.recipe_hash();
        assert_eq!(hash, manifest.recipe_hash());
        let decoded = Manifest::decode(&manifest.encode().expect("encode")).expect("decode");
        assert_eq!(decoded.recipe_hash(), hash);
        let other = Manifest::from_bytes(&data, recipe(9)).expect("other");
        assert_ne!(other.recipe_hash(), hash);
    }

    #[test]
    fn from_bytes_rejects_bad_input() {
        assert!(Manifest::from_bytes(b"", recipe(8)).is_err());
        let bad_recipe = Recipe {
            product: Product::Sequence,
            device: Device::Cpu,
            width: 0,
            height: 360,
            percentage: 100,
            samples: 8,
        };
        assert!(Manifest::from_bytes(b"abc", bad_recipe).is_err());
    }

    #[test]
    fn production_sizes_roundtrip_without_allocating_the_scene() {
        for len in [601 << 20, 2_801_826_229, 8 << 30, (16 << 30) + 1, 32 << 30] {
            let size = stride(len) as u64;
            let chunks = (0..len.div_ceil(size))
                .map(|i| Chunk {
                    len: size.min(len - i * size) as u32,
                    sha256: [1; 32],
                    blake3: [2; 32],
                })
                .collect();
            let manifest = Manifest {
                chunks,
                len,
                sha256: [3; 32],
                recipe: recipe(4),
            };
            let encoded = manifest.encode().unwrap();
            assert!(encoded.len() <= crate::wire::MAX_BULK_NODE as usize);
            let decoded = Manifest::decode(&encoded).unwrap();
            assert_eq!(
                decoded.bounds(decoded.chunks.len() as u32 - 1).unwrap().1 as u64,
                len
            );
            assert!(crate::worker::capacity(len, None, 100 << 30).is_none());
            assert!(crate::transfer::staging_ms(len) > 120_000);
        }
    }

    #[test]
    fn max_chunks_fit_the_descriptor() {
        let chunks: Vec<Chunk> = (0..MAX_CHUNKS)
            .map(|index| Chunk {
                len: CHUNK_SIZE,
                sha256: [index as u8; 32],
                blake3: [0xab; 32],
            })
            .collect();
        let manifest = Manifest {
            chunks,
            len: MAX_DATA,
            sha256: [0; 32],
            recipe: recipe(8),
        };
        let encoded = manifest.encode().expect("encode");
        assert!(encoded.len() <= MAX_DESCRIPTOR, "{}", encoded.len());
        let decoded = Manifest::decode(&encoded).expect("decode");
        assert_eq!(decoded.chunks.len(), MAX_CHUNKS);
    }
}
