//! GPU-free properties over the real ba-farm codecs and scheduler (PLAN §9, P-FARM).
//!
//! Independent rules, from the module docs and tear/PROPERTIES.md:
//!
//! * **P-FARM-1** A v1 control message and bulk header survive Writer/Reader with the assigned
//!   epoch and sequence; each frame carries VERSION, its tag and a bounded payload. Truncated
//!   frames, bad lengths/versions/tags and repeated sequences are rejected, never guessed. A
//!   Manifest fixes one byte string canonically: equal-sized chunks except the last, and any
//!   single-byte change (in place, inserted or removed) fails verify; trailing or missing
//!   descriptor bytes fail decode.
//! * **P-FARM-2** Under any interleaving of pulls, commits, renewals, expiries, releases and
//!   cancel, a verified ordinal is never handed out again, a lease is contiguous and bounded,
//!   counters partition the run, and completion means every unit is verified.
//! * **P-FARM-3** A lease grant is fenced by exactly (owner peer, connection epoch, attempt,
//!   ordinal, deadline): another peer, epoch, attempt or ordinal cannot use it, and renewal
//!   extends only a still-live matching grant.
//!
//! P-FARM-4..9 extend this to signed grants, the persistent CAS, preflight
//! guards, status and inactive clients. No daemon, network, GPU or Blender
//! session. All storage belongs to a temporary trial.
//! These six properties perform real durable writes. Their budget is
//! cases rather than milliseconds: disk scheduling is not an invariant.
//! All other health checks, shrinking and replay stay enabled.

#[path = "support/farm_authority.rs"]
mod farm_authority;
#[path = "support/farm_cas.rs"]
mod farm_cas;
#[path = "support/farm_fixture.rs"]
mod farm_fixture;
#[path = "support/farm_guards.rs"]
mod farm_guards;

use ba_farm::{
    Device, Hash, Id, Product, Recipe, Unit,
    leases::{LEASE_TTL, Owner},
    manifest::{CHUNK_SIZE, MAX_DESCRIPTOR, Manifest},
    scheduler::{MAX_ATTEMPTS, Reject, Scheduler},
    sha256,
    wire::{
        Bulk, FORMAT_PNG, FRAME_HEADER_LEN, Kind, MAX_CONTROL_FRAME, MAX_RESULT_BYTES, MAX_UNITS,
        Message, Reader, Reason, VERSION, Writer, read_bulk_header, write_bulk_header,
    },
};
use std::{
    collections::BTreeMap,
    io::Cursor,
    time::{Duration, Instant},
};
use tear_pbt::prelude::*;

fn id_gen() -> Gen<Id> {
    r#gen::bytes_len(16).map(|b| b.try_into().expect("16 bytes"))
}

fn hash_gen() -> Gen<Hash> {
    r#gen::bytes_len(32).map(|b| b.try_into().expect("32 bytes"))
}

fn device_gen() -> Gen<Device> {
    r#gen::constant_from(vec![
        Device::Cpu,
        Device::Optix,
        Device::Cuda,
        Device::Hip,
        Device::Oneapi,
        Device::Metal,
    ])
}

fn recipe_gen() -> Gen<Recipe> {
    r#gen::tuple((
        r#gen::constant_from(vec![Product::Sequence, Product::Tile]),
        device_gen(),
        r#gen::u32_range(1..=2048),
        r#gen::u32_range(1..=2048),
        r#gen::u32_range(1..=1024),
    ))
    .map(|(product, device, width, height, samples)| Recipe {
        product,
        device,
        width,
        height,
        percentage: 100,
        samples,
    })
}

fn kind_gen() -> Gen<Kind> {
    r#gen::constant_from(vec![Kind::Manifest, Kind::Input, Kind::Table, Kind::Output])
}

/// Contiguous units of one recipe, as a valid Lease carries them.
fn units_gen() -> Gen<Vec<Unit>> {
    r#gen::tuple((
        r#gen::u32_range(0..=1_000),
        r#gen::i32_range(-1_000..=1_000),
        r#gen::usize_range(1..=8),
        r#gen::u32_range(0..=3),
    ))
    .map(|(start, frame, len, recipe_index)| {
        (0..len as u32)
            .map(|i| Unit {
                ordinal: start + i,
                frame: frame + i as i32,
                recipe_index,
            })
            .collect()
    })
}

/// Representative v1 bodies with varying bounds. The remaining fixed tag samples belong to the
/// wire module's own contract test, not here.
fn message_gen() -> Gen<Message> {
    r#gen::frequency(vec![
        (
            1,
            r#gen::tuple((id_gen(), hash_gen()))
                .map(|(invite_id, token)| Message::Pair { invite_id, token }),
        ),
        (
            3,
            r#gen::tuple((
                id_gen(),
                id_gen(),
                units_gen(),
                r#gen::u32_range(1..=u32::MAX),
            ))
            .map(|(run, attempt, units, ttl_ms)| Message::Lease {
                run,
                offer: [0; 16],
                lane: 1,
                attempt,
                units,
                ttl_ms,
            }),
        ),
        (
            2,
            r#gen::tuple((
                id_gen(),
                id_gen(),
                hash_gen(),
                r#gen::u64_range(1..=1_000_000_000),
                hash_gen(),
                r#gen::u32_range(1..=u32::MAX),
            ))
            .map(
                |(run, offer, manifest_sha256, manifest_len, recipe_sha256, expires_ms)| {
                    Message::Offer {
                        run,
                        offer,
                        manifest_sha256,
                        manifest_len,
                        recipe_sha256,
                        logical_bytes: 4096,
                        expires_ms,
                    }
                },
            ),
        ),
        (
            3,
            r#gen::tuple((
                r#gen::tuple((
                    id_gen(),
                    id_gen(),
                    r#gen::u32_range(0..=u32::MAX),
                    hash_gen(),
                    r#gen::constant_from(vec![(1u32, 1u32), (16, 16), (1920, 1080), (65_536, 1)]),
                )),
                r#gen::tuple((
                    r#gen::u64_range(1..=MAX_RESULT_BYTES),
                    hash_gen(),
                    hash_gen(),
                    r#gen::vec(r#gen::u8_range(0..=u8::MAX), 0..=4),
                )),
            ))
            .map(
                |(
                    (run, attempt, ordinal, profile, (w, h)),
                    (len, sha256, chunk_table_root, warning_codes),
                )| {
                    Message::Result {
                        run,
                        attempt,
                        ordinal,
                        profile,
                        w,
                        h,
                        format: FORMAT_PNG,
                        len,
                        sha256,
                        chunk_table_root,
                        timing_ms: 7,
                        warning_codes,
                    }
                },
            ),
        ),
        (
            1,
            r#gen::tuple((
                id_gen(),
                kind_gen(),
                r#gen::vec(r#gen::u32_range(0..=u32::MAX), 1..=4),
            ))
            .map(|(offer, kind, indices)| Message::Need {
                offer,
                kind,
                indices,
            }),
        ),
        (
            1,
            r#gen::tuple((r#gen::u64_range(0..=u64::MAX), r#gen::vec(id_gen(), 0..=4)))
                .map(|(nonce, active)| Message::Ping { nonce, active }),
        ),
        (
            1,
            r#gen::constant_from(vec![
                Message::Error {
                    reason: Reason::Timeout,
                },
                Message::Error {
                    reason: Reason::Revoked,
                },
                Message::Cancel {
                    run: [0; 16],
                    attempt: None,
                },
            ]),
        ),
    ])
}

fn bulk_gen() -> Gen<Bulk> {
    r#gen::tuple((
        r#gen::tuple((
            r#gen::u64_range(1..=u64::MAX),
            id_gen(),
            id_gen(),
            r#gen::bool(),
            id_gen(),
        )),
        r#gen::tuple((
            r#gen::u32_range(0..=u32::MAX),
            id_gen(),
            kind_gen(),
            r#gen::u32_range(0..=u32::MAX),
        )),
    ))
    .flat_map(
        |((epoch, run, offer, paired, attempt), (ordinal, transfer_id, kind, index))| {
            r#gen::u32_range(1..=kind.len_cap()).map(move |len| Bulk {
                epoch,
                run,
                offer,
                attempt: paired.then_some(attempt),
                ordinal: paired.then_some(ordinal),
                transfer_id,
                kind,
                index,
                len,
                sha256: [1; 32],
                blake3: [2; 32],
            })
        },
    )
}

fn epoch_for(msg: &Message) -> u64 {
    match msg {
        Message::Pair { .. } | Message::Resume { .. } => 0,
        _ => 9,
    }
}

fn reader_for(msg: &Message) -> Reader {
    let mut reader = Reader::new();
    if !matches!(msg, Message::Pair { .. } | Message::Resume { .. }) {
        reader.set_epoch(9);
    }
    reader
}

fn encode(msg: &Message) -> Vec<u8> {
    let mut writer = Writer::new();
    writer.set_epoch(epoch_for(msg));
    let mut bytes = Vec::new();
    assert_eq!(
        tear_pbt::block_on(writer.send(&mut bytes, msg)).expect("encode"),
        1
    );
    bytes
}

fn decode(msg: &Message, bytes: &[u8]) -> Result<Message, String> {
    let mut reader = reader_for(msg);
    let mut cursor = Cursor::new(bytes.to_vec());
    tear_pbt::block_on(reader.recv(&mut cursor))
        .map(|(seq, got)| {
            assert_eq!(seq, 1);
            got
        })
        .map_err(|e| e.to_string())
}

#[derive(Clone, Debug)]
enum FrameFault {
    Truncate(usize),
    Length(u32),
    Tag(u8),
    Version(u8),
    Duplicate,
}

fn fault_gen() -> Gen<FrameFault> {
    r#gen::frequency(vec![
        (4, r#gen::usize_range(0..=4096).map(FrameFault::Truncate)),
        (
            1,
            r#gen::constant_from(vec![
                FrameFault::Length(0),
                FrameFault::Length(MAX_CONTROL_FRAME as u32 + 1),
            ]),
        ),
        (
            1,
            r#gen::constant_from(vec![
                FrameFault::Tag(0),
                FrameFault::Tag(9),
                FrameFault::Tag(30),
            ]),
        ),
        (
            1,
            r#gen::constant_from(vec![FrameFault::Version(0), FrameFault::Version(2)]),
        ),
        (1, r#gen::constant(FrameFault::Duplicate)),
    ])
}

#[tear_pbt::test(profile = "pr")]
fn p_farm_1_frames_and_manifests() {
    property(
        r#gen::tuple((message_gen(), fault_gen())),
        |cx, (msg, fault)| {
            cx.collect(msg.name());
            let bytes = encode(&msg);
            let len = u32::from_be_bytes(bytes[..4].try_into().expect("prefix")) as usize;
            assert_eq!(len + 4, bytes.len(), "P-FARM-1: length prefix");
            assert_eq!(bytes[4], VERSION, "P-FARM-1: version byte");
            assert_eq!(bytes[5], msg.tag(), "P-FARM-1: tag byte");
            assert!((FRAME_HEADER_LEN..=MAX_CONTROL_FRAME).contains(&len));
            assert_eq!(decode(&msg, &bytes).expect("roundtrip"), msg);

            match fault {
                FrameFault::Truncate(at) => {
                    let cut = at % bytes.len();
                    assert!(
                        decode(&msg, &bytes[..cut]).is_err(),
                        "P-FARM-1: short frame {cut}"
                    );
                }
                FrameFault::Length(bad) => {
                    let mut changed = bytes.clone();
                    changed[..4].copy_from_slice(&bad.to_be_bytes());
                    assert!(decode(&msg, &changed).is_err(), "P-FARM-1: length {bad}");
                }
                FrameFault::Tag(tag) => {
                    let mut changed = bytes.clone();
                    changed[5] = tag;
                    assert!(decode(&msg, &changed).is_err(), "P-FARM-1: tag {tag}");
                }
                FrameFault::Version(version) => {
                    let mut changed = bytes.clone();
                    changed[4] = version;
                    assert!(
                        decode(&msg, &changed).is_err(),
                        "P-FARM-1: version {version}"
                    );
                }
                FrameFault::Duplicate => {
                    let mut reader = reader_for(&msg);
                    let mut cursor = Cursor::new(bytes.repeat(2));
                    assert!(tear_pbt::block_on(reader.recv(&mut cursor)).is_ok());
                    assert!(
                        tear_pbt::block_on(reader.recv(&mut cursor)).is_err(),
                        "P-FARM-1: repeated seq"
                    );
                }
            }
        },
    )
    .seed(0x4641_524d_0101)
    .property_id("P-FARM-1")
    .title("control frames round-trip and reject damaged input")
    .check();

    property(bulk_gen(), |cx, bulk| {
        cx.collect(match bulk.kind {
            Kind::Manifest => "manifest",
            Kind::Input => "input",
            Kind::Table => "table",
            Kind::Output => "output",
        });
        let mut bytes = Vec::new();
        tear_pbt::block_on(write_bulk_header(&mut bytes, &bulk)).expect("write bulk header");
        let got =
            tear_pbt::block_on(read_bulk_header(&mut Cursor::new(bytes))).expect("read header");
        assert_eq!(got, bulk, "P-FARM-1: bulk roundtrip");
        for invalid in [
            Bulk { len: 0, ..bulk },
            Bulk {
                len: bulk.kind.len_cap() + 1,
                ..bulk
            },
            Bulk {
                attempt: Some([3; 16]),
                ordinal: None,
                ..bulk
            },
            Bulk {
                attempt: None,
                ordinal: Some(1),
                ..bulk
            },
        ] {
            let mut sink = Vec::new();
            assert!(
                tear_pbt::block_on(write_bulk_header(&mut sink, &invalid)).is_err(),
                "P-FARM-1: invalid bulk header written"
            );
        }
    })
    .seed(0x4641_524d_0102)
    .property_id("P-FARM-1")
    .title("bulk headers round-trip and reject out-of-range fields")
    .check();

    #[derive(Clone, Debug)]
    struct Case {
        len: usize,
        seed: u32,
        recipe: Recipe,
        action: u8,
        at: usize,
    }
    let case = r#gen::tuple((
        r#gen::frequency(vec![
            (6, r#gen::usize_range(1..=4096)),
            (3, r#gen::usize_range(32_769..=70_000)),
            (
                1,
                r#gen::usize_range(CHUNK_SIZE as usize + 1..=CHUNK_SIZE as usize + 4096),
            ),
        ]),
        r#gen::u32_range(0..=u32::MAX),
        recipe_gen(),
        r#gen::u8_range(0..=5),
        r#gen::usize_range(0..=100_000),
    ))
    .map(|(len, seed, recipe, action, at)| Case {
        len,
        seed,
        recipe,
        action,
        at,
    });

    property(case, |cx, case| {
        cx.collect(match case.action {
            1 => "flip",
            2 => "insert",
            3 => "truncate",
            4 => "trailing",
            5 => "descriptor-cut",
            _ => "roundtrip",
        });
        let mut data = Vec::with_capacity(case.len);
        let mut state = case.seed | 1;
        for _ in 0..case.len {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            data.push(state as u8);
        }
        let manifest = Manifest::from_bytes(&data, case.recipe).expect("manifest");
        assert_eq!(
            manifest.len as usize,
            data.len(),
            "P-FARM-1: manifest length"
        );
        assert!(manifest.chunks.len() <= ba_farm::manifest::MAX_CHUNKS);
        assert_eq!(
            manifest.chunks.last().expect("chunks").len as usize,
            case.len - (manifest.chunks.len() - 1) * manifest.chunks[0].len as usize
        );
        let encoded = manifest.encode().expect("encode");
        assert_eq!(encoded[0], 1, "P-FARM-1: manifest version");
        assert!(encoded.len() <= MAX_DESCRIPTOR);
        let decoded = Manifest::decode(&encoded).expect("decode");
        assert_eq!(decoded.encode().expect("re-encode"), encoded);
        assert_eq!(decoded.recipe_hash(), manifest.recipe_hash());
        decoded.verify(&data).expect("verify");
        for index in 0..manifest.chunks.len() {
            let chunk = manifest.chunk(index as u32, &data).expect("chunk slice");
            manifest.chunks[index].check(chunk).expect("chunk check");
        }

        let at = case.at % case.len;
        match case.action {
            1 => {
                let mut changed = data.clone();
                changed[at] ^= 1;
                assert!(
                    manifest.verify(&changed).is_err(),
                    "P-FARM-1: byte flip accepted"
                );
            }
            2 => {
                let mut changed = data.clone();
                changed.insert(at, 0);
                assert!(
                    manifest.verify(&changed).is_err(),
                    "P-FARM-1: insertion accepted"
                );
            }
            3 => {
                let changed = &data[..data.len() - 1];
                assert!(
                    manifest.verify(changed).is_err(),
                    "P-FARM-1: truncation accepted"
                );
            }
            4 => {
                let mut changed = encoded.clone();
                changed.push(0);
                assert!(
                    Manifest::decode(&changed).is_err(),
                    "P-FARM-1: trailing byte accepted"
                );
            }
            5 => {
                assert!(
                    Manifest::decode(&encoded[..encoded.len() - 1]).is_err(),
                    "P-FARM-1: cut accepted"
                );
            }
            _ => {
                assert_eq!(decoded.chunks.len(), manifest.chunks.len());
            }
        }
    })
    .seed(0x4641_524d_0103)
    .property_id("P-FARM-1")
    .title("manifests are canonical and reject any changed payload")
    .check();
}
#[derive(Clone, Debug)]
struct Step {
    op: u8,
    owner: u8,
    lease: u8,
    unit: u8,
    advance: u32,
    ready: u8,
}

fn step_gen() -> Gen<Step> {
    r#gen::tuple((
        r#gen::u8_range(0..=6),
        r#gen::u8_range(0..=3),
        r#gen::u8_range(0..=u8::MAX),
        r#gen::u8_range(0..=u8::MAX),
        r#gen::u32_range(0..=20_000),
        r#gen::u8_range(1..=4),
    ))
    .map(|(op, owner, lease, unit, advance, ready)| Step {
        op,
        owner,
        lease,
        unit,
        advance,
        ready,
    })
}

fn trace_gen() -> Gen<(Vec<i32>, u32, Vec<Step>, bool)> {
    r#gen::tuple((
        r#gen::i32_range(-9..=9),
        r#gen::i32_range(1..=3),
        r#gen::usize_range(1..=30),
        r#gen::u32_range(1..=8),
        r#gen::vec(step_gen(), 1..=35),
        r#gen::bool(),
    ))
    .map(|(start, delta, frames, chunk, steps, cancel)| {
        let frames = (0..frames).map(|i| start + delta * i as i32).collect();
        (frames, chunk, steps, cancel)
    })
}

fn is_reject<T>(result: &anyhow::Result<T>, want: Reject) -> bool {
    result
        .as_ref()
        .err()
        .and_then(|error| error.downcast_ref::<Reject>())
        == Some(&want)
}

#[tear_pbt::test(profile = "pr")]
fn p_farm_2_lease_traces_and_fences() {
    property(trace_gen(), |cx, (frames, chunk, steps, cancel)| {
        let mut scheduler = Scheduler::new(&frames, chunk).expect("valid run");
        let owners = [
            Owner::HOME,
            Owner::new([1; 32], 1),
            Owner::new([1; 32], 2),
            Owner::new([2; 32], 1),
        ];
        let mut leases = Vec::new();
        let mut done: BTreeMap<u32, Hash> = BTreeMap::new();
        let mut now = Instant::now();

        for step in &steps {
            let index = step.owner as usize % owners.len();
            let owner = owners[index];
            match step.op {
                0 => {
                    if let Some(lease) = scheduler.pull(owner, step.ready as usize, now) {
                        assert!(!lease.units.is_empty() && lease.units.len() <= MAX_UNITS);
                        assert!(lease.units.len() <= chunk.min(64) as usize);
                        assert_eq!(lease.expires, now + LEASE_TTL);
                        for unit in &lease.units {
                            assert!(
                                !done.contains_key(&unit.ordinal),
                                "P-FARM-2: verified unit reissued"
                            );
                            assert!(scheduler.current(owner, lease.attempt, unit.ordinal, now));
                        }
                        for pair in lease.units.windows(2) {
                            assert_eq!(pair[1].ordinal, pair[0].ordinal + 1);
                            assert!(pair[1].frame > pair[0].frame);
                        }
                        // P-FARM-3: no other peer/epoch, attempt or ordinal may use this grant.
                        let other = owners[(index + 1) % owners.len()];
                        let last = lease.units.last().expect("units").ordinal;
                        let mut wrong_attempt = lease.attempt;
                        wrong_attempt[0] ^= 1;
                        assert!(!scheduler.current(other, lease.attempt, last, now));
                        assert!(!scheduler.current(owner, wrong_attempt, last, now));
                        assert!(!scheduler.current(owner, lease.attempt, last + 1, now));
                        if scheduler.is_cold(owner) {
                            assert_eq!(
                                lease.units.len(),
                                1,
                                "P-FARM-2: cold lane must measure one unit"
                            );
                        }
                        leases.push(lease);
                    }
                }
                1 | 2 => {
                    let Some(lease) = leases
                        .get(step.lease as usize % leases.len().max(1))
                        .cloned()
                    else {
                        continue;
                    };
                    let ordinal = lease.units[step.unit as usize % lease.units.len()].ordinal;
                    let hash = if step.op == 2 {
                        sha256(&[ordinal as u8, 1])
                    } else {
                        sha256(&ordinal.to_le_bytes())
                    };
                    let held_by = if step.op == 2 {
                        owners[(index + 1) % owners.len()]
                    } else {
                        lease.owner
                    };
                    let live = scheduler.deadline(lease.attempt).is_some_and(|d| d > now)
                        && lease.owner == held_by;
                    let outcome = scheduler.commit(held_by, lease.attempt, ordinal, hash, 9, now);
                    if let Some(accepted) = done.get(&ordinal).copied() {
                        if accepted == hash {
                            assert!(
                                !outcome.expect("retransmitted ACK"),
                                "P-FARM-2: double commit"
                            );
                        } else {
                            assert!(
                                is_reject(&outcome, Reject::Conflict),
                                "P-FARM-2: changed hash"
                            );
                        }
                    } else if scheduler.cancelled() {
                        assert!(is_reject(&outcome, Reject::Cancelled));
                    } else {
                        if live {
                            assert!(
                                outcome.expect("live commit"),
                                "P-FARM-2: live commit refused"
                            );
                            done.insert(ordinal, hash);
                        } else {
                            assert!(
                                is_reject(&outcome, Reject::Stale),
                                "P-FARM-2: stale commit accepted"
                            );
                        }
                    }
                }
                3 | 4 => {
                    let Some(lease) = leases
                        .get(step.lease as usize % leases.len().max(1))
                        .cloned()
                    else {
                        continue;
                    };
                    let held_by = if step.op == 4 {
                        owners[(index + 1) % owners.len()]
                    } else {
                        lease.owner
                    };
                    let live = scheduler.deadline(lease.attempt);
                    let renewed = scheduler.renew(held_by, lease.attempt, now);
                    match live {
                        Some(deadline) if deadline > now && held_by == lease.owner => {
                            assert!(renewed, "P-FARM-3: live matching grant did not renew");
                            assert_eq!(scheduler.deadline(lease.attempt), Some(now + LEASE_TTL));
                        }
                        _ => assert!(!renewed, "P-FARM-3: stale or foreign grant renewed"),
                    }
                }
                5 => {
                    now += Duration::from_millis(step.advance as u64);
                    let lost = scheduler.expire(now);
                    let mut seen = Vec::new();
                    for lost_owner in lost {
                        assert!(
                            !seen.contains(&lost_owner),
                            "P-FARM-2: owner reported twice"
                        );
                        seen.push(lost_owner);
                    }
                    for lease in &leases {
                        if let Some(deadline) = scheduler.deadline(lease.attempt) {
                            assert!(deadline > now, "P-FARM-2: expired grant still live");
                        }
                    }
                }
                _ => {
                    scheduler.release(owner);
                    assert!(
                        scheduler.held_by(owner).is_empty(),
                        "P-FARM-2: release left a unit"
                    );
                }
            }

            let mut held = BTreeMap::new();
            for lane in owners {
                for ordinal in scheduler.held_by(lane) {
                    assert!(
                        held.insert(ordinal, lane).is_none(),
                        "P-FARM-2: duplicate live unit"
                    );
                }
            }
            assert_eq!(scheduler.in_flight(), held.len());
            assert_eq!(scheduler.verified(), done.len());
            assert!(
                scheduler.verified() + scheduler.pending() + scheduler.in_flight()
                    <= scheduler.total()
            );
            assert!(scheduler.retries() <= scheduler.total() * MAX_ATTEMPTS as usize);
            if scheduler.complete() {
                assert_eq!(scheduler.verified(), scheduler.total());
                assert_eq!(scheduler.pending(), 0);
            }
        }
        if cancel {
            scheduler.cancel();
            assert!(scheduler.pull(owners[0], 1, now).is_none());
            assert_eq!(
                scheduler.in_flight(),
                0,
                "P-FARM-2: cancel left a live grant"
            );
            for lease in &leases {
                for unit in &lease.units {
                    assert!(!scheduler.current(lease.owner, lease.attempt, unit.ordinal, now));
                }
            }
        }
        cx.collect(if scheduler.complete() {
            "complete"
        } else if cancel {
            "cancelled"
        } else {
            "partial"
        });
    })
    .seed(0x4641_524d_0203)
    .property_id("P-FARM-2..3")
    .title("scheduler traces keep verified work unique, grants fenced and counters exact")
    .check();
}
