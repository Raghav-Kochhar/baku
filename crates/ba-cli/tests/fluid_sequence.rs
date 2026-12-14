//! The public, standalone CLI writes playable tracks rather than a single surface.
//! cargo test --release -p ba-cli --test fluid_sequence -- --ignored --nocapture

use ba_fluid_gpu::sequence::{Layer, MANIFEST, Sequence};
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::Command;

fn solve(dir: &Path, scene: &str, args: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_ba"))
        .args([
            "fluid",
            "solve",
            "--scene",
            scene,
            "--res",
            "48",
            "--particles",
            "40000",
            "--out-dir",
        ])
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{scene}: {} {}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn help_and_layer_errors_are_available_before_gpu_startup() {
    let ba = || Command::new(env!("CARGO_BIN_EXE_ba"));
    let help = ba().args(["fluid", "--help"]).output().unwrap();
    let text = String::from_utf8(help.stdout).unwrap();
    for word in [
        "--layers",
        "thin_film",
        "shallow_water",
        "import_sequence",
        "load_sequence_frame",
    ] {
        assert!(text.contains(word), "{word}");
    }
    for layers in ["liquid,waves", "shallow_water", "liquid,liquid", "vdb"] {
        let out = ba()
            .args([
                "fluid",
                "solve",
                "--scene",
                "wall_splat_rivulets",
                "--layers",
                layers,
            ])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{layers}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("layer"),
            "{out:?}"
        );
    }
}

#[test]
#[ignore = "real GPU fluid solver"]
fn wall_lake_swamp_and_smoke_export_their_own_frames() {
    let root = ba_test_support::test_root().join(format!("ba-cli-fluid-{}", std::process::id()));
    for (scene, grid, sidecar) in [
        ("wall_splat_rivulets", Layer::ThinFilm, "ply"),
        ("lake_splash", Layer::ShallowWater, "obj"),
        ("swamp_plunge", Layer::ShallowWater, "bfluid"),
    ] {
        let dir = root.join(scene);
        let receipt = solve(&dir, scene, &["--frames", "12", "--format", sidecar]);
        let seq = Sequence::open(&dir).unwrap();
        seq.verify(&dir, None).unwrap();
        if sidecar == "ply" {
            let ply = fs::read(dir.join("thin_film_0004.ply")).unwrap();
            let header = String::from_utf8_lossy(&ply[..512]);
            for name in ["thickness", "wet_mask"] {
                assert!(header.contains(&format!("property float {name}\n")));
            }
        }
        assert_eq!(
            seq.layers.keys().copied().collect::<Vec<_>>(),
            [Layer::Liquid, grid]
        );
        let mut binary_bytes = fs::metadata(dir.join(MANIFEST)).unwrap().len() as usize;
        let mut json_bytes = 0;
        for layer in [Layer::Liquid, grid] {
            assert_eq!(receipt["export"]["layers"][layer.name()]["frames"], 12);
            let mut previous = None;
            let mut changed = 0;
            for sample in &seq.layers[&layer] {
                let f = sample.frame;
                binary_bytes += sample.bytes;
                if sidecar != "bfluid" {
                    assert!(dir.join(layer.file(f)).with_extension(sidecar).is_file());
                }
                let surface = seq.load(&dir, layer, f).unwrap();
                let mesh = &surface.mesh;
                if mesh.is_empty() {
                    continue;
                }
                assert!(
                    mesh.normals
                        .iter()
                        .all(|n| (n.iter().map(|x| x * x).sum::<f32>() - 1.0).abs() < 0.001)
                );
                if previous.is_some_and(|p| p != mesh.positions) {
                    changed += 1;
                }
                if layer == Layer::ThinFilm {
                    assert_eq!(mesh.open_boundary_stats(), (0, 0));
                    assert!(surface.scalars[0].1.iter().any(|h| *h > 0.0));
                    assert!(surface.scalars[1].1.iter().any(|wet| *wet > 0.0));
                } else if layer == Layer::ShallowWater {
                    assert!(mesh.positions.iter().any(|p| p[2].abs() > 1e-4));
                    assert!(surface.scalars[1].1.iter().any(|foam| *foam > 0.0));
                }
                // Paired size control, never written to disk. The binary total
                // also pays for the manifest and liquid whitewater records.
                json_bytes += serde_json::to_vec(&(
                    mesh.positions.as_flattened(),
                    mesh.normals.as_flattened(),
                    mesh.velocities.as_flattened(),
                    &mesh.indices,
                    &surface.scalars,
                ))
                .unwrap()
                .len();
                previous = Some(surface.mesh.positions);
            }
            assert!(changed >= 2, "{scene} {layer:?}: only {changed} changes");
        }
        eprintln!(
            "{scene} {}: {binary_bytes} native vs {json_bytes} compact JSON bytes ({:.2}x)",
            receipt["adapter"],
            json_bytes as f64 / binary_bytes as f64
        );
    }
    let dir = root.join("smoke_plume");
    let out = solve(&dir, "smoke_plume", &["--layers", "vdb", "--frames", "2"]);
    assert_eq!(out["export"]["layers"]["vdb"]["frames"], 2);
    for f in 1..=2 {
        let bytes = fs::read(dir.join(Layer::Vdb.file(f))).unwrap();
        assert_eq!(&bytes[..8], &0x56444220u64.to_le_bytes());
    }
    fs::remove_dir_all(root).unwrap();
}
