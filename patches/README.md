# Blender 5.4 alpha / Metal experiments

The source pin is `19b49268ac05cb5f3acdecb16927c0342a6836f8` (2026-12-12). As of
2026-12-14 upstream has no `v5.4.0` or `blender-v5.4-release`. This was the newest
5.4 revision in the [official daily index](https://builder.blender.org/download/daily/?format=json&v=1)
with matching Linux x86-64, macOS arm64 and Windows x64 distributions. The latest
`main` observed (`71fb2b73a654`) and Ryan's base (`ea53f3320367`) had no matching
published kernel bundle in that index. Do not reuse 5.3 GPU binaries. Daily URLs
expire: retain the verified upstream archives or move the pin and checksums together.
`BAKU_BLENDER_ARCHIVE` accepts a cached Linux tar.xz; the SHA-256 check still applies.
Windows can use an extracted `PORTABLE_BLENDER_DIR` from the pinned ZIP.

| Precompiled dependency tree | gitlink |
| --- | --- |
| Linux x64 | `e17fb2bd5f8ed8b7417a92668ceffa0de8997fe2` |
| macOS arm64 | `3cc5e2a51c1f8d839b8fcdcd3ef3552950b37da5` |
| Windows x64 | `877c39f494ea17402a1d9ce8cc078bddb754cc74` |

Use a new source tree, build directory, USD overlay and install prefix. OpenUSD stays
at 26.08; the seven Blender patches and the source archive match 5.3. Build-time
node generation still needs a Python executable. The runtime uses `WITH_PYTHON=OFF`,
including OpenUSD. `BAKU_SCAN_ONLY=1` repeats the installation gate.

## Patch order

1. `blender-5.4-ba-lib.patch` applies on all platforms. It carries the C ABI, native
   RNA registration, headless render, #194 triangle guard and missing-pipeline error,
   and Python-free build changes. With 5.4's delayed audio recording, sample counters
   and the final short audio packet must use the recording lock and frame state.
2. `blender-5.4-metal-m5.patch` is the macOS-only layer. The installer applies the
   concatenation and stamps its SHA-256. Use `BAKU_METAL_M5=0` for the control build
   and its tests. Start with a fresh tree when changing variants. The layer changes
   the packed state and shadow kernel argument list; Linux and Windows use stock
   precompiled kernels and must never apply it.

Validate either series against a clean source without modifying the checkout:

```sh
cat patches/blender-5.4-{ba-lib,metal-m5}.patch | git -C "$BLENDER_DIR" apply --check -
```

## Ryan Vogel's series

Source: [anomalyco/cycles-metal-m5-patches](https://github.com/anomalyco/cycles-metal-m5-patches),
`ea53f332036791638a8c46a31390c57fa3d260c9..3321a90e656`. Numbers refer to
`COMMITS.txt`. These are adapted hunks, not the combined experimental patch.
The intent is to preserve the estimator and all samples. Wavefront order and
floating-point accumulation can change; compare decoded pixels and repeatability
against the same 5.4 build before treating any difference as a speed/quality win.

| # | Candidate in the Metal layer | Port notes |
| --- | --- | --- |
| 01 `ea95fd909b8` | local sort budget and live partitions | Use the 5.4 warp prefix; no extra slot or serial prefix. |
| 02 `c7c371db30d` | unoccluded shadow film writes | Only when there are no packed hits and no shadow volume. CPU still shades separately. |
| 03 `3f09bbbbf3c` | direct shared-event wait, one error handler per buffer, main compaction with 07 | Thread-safe timebase initialization. No thread QoS mutation or host memset: one queue cannot prove exclusive ownership. |
| 04 `6c936bb2fee` | MetalRT any-hit visibility | Low byte via hardware, retain software test for high visibility bits. |
| 05 `725797e8ff1` | G17/M5 detection and small background render state sizing | Bound the sample product before multiplication. No 32M state override or unchecked occupancy knobs on a 40-core Max. |
| 06 `44099fa715d` | compiler backoff, source hash, scalar uniforms, archive error handling | Preserve #194 before sleeping. Linked-intersection archives require macOS 27, even when built with SDK 27. |
| 07 `59cf1110d51` | drain-only main and space-aware shadow compaction | Reuse state moves; keep split reserve and forced shadow compaction under pressure. |
| 08 `6baa9d09069` | packed path / shadow state | 64/48-byte static assertions; hot queue keys remain separate. |
| 09 `94d448d5147` | skip unused normal for single-hit Metal SSS | Keep full initialization of volume closures; avoid partial initialization in shared code. |
| 39 `234aceb1e6d` | archive retention, overlapping blocking PSOs, uniform specialization | Bound retention override, omit unrelated cache fields. |

| # skipped | Reason |
| --- | --- |
| 10–11, 43 | Multi-queue sweeps need additional ordering and barrier validation. The initial sweep regressed workloads and was made opt-in. |
| 12 | SSS continuation adds path state and resume cases; no independently demonstrated benefit for the extra state. |
| 13, 16, 21–26, 29 | Radiance reuse, FP16 baking, and their fixes/UMA sharing require a different estimator or approximate data. |
| 14 | Overlaps Baku's persistent render lifecycle; standalone signal handling does not belong in an embedded library. |
| 15, 17–20, 42 | Similarity, perceptual stopping, MIS compensation, temporal noise and dependent changes modify sampling or require those modes. |
| 27 | Changes motion-vector semantics and camera layout. |
| 28, 30–31 | Volume continuations depend on omitted state and cache changes. Do not transplant partial resume paths. |
| 32, 41 | Roulette changes individual samples even when unbiased in expectation. Zero-leaf work is bundled with new coalescing/roulette. |
| 33–38, 40 | Biased volume shortcuts, adaptive steps, dependent drain fixes and persistent warm-frame scheduling. Probe skipping can race specialization startup. |
