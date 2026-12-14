//! Cycles on Metal renders a hair (curves) object whose material uses random-walk subsurface
//! scattering. Metal's local intersection used to read a curve object's hit as a triangle: the
//! curve-segment index read a garbage shader id out of bounds, and when that shader's flags
//! asked for the raytrace kernel (which a scene without a Raytrace node never compiles) the
//! render waited for it forever. Every frame must now render, and a hang fails at the deadline.
//!
//! Run with: cargo test -p ba-daemon --test metal_local_curves -- --ignored

#![cfg(target_os = "macos")]

use ba_protocol::{Request, Response, write_frame};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

mod common;

const FRAMES: u64 = 30;

/// Three hair objects in front of a mesh, all with a random-walk subsurface Principled BSDF, and
/// no Raytrace node anywhere. Each hair object has few, long curves: 40 curves of 2000 points, so
/// its primitive offset (a curve-segment offset) lies far past the end of the curves array and
/// every local hit on it was read out of bounds.
const SCENE: &str = "const s = C.scene;\n\
    s.render.engine = 'CYCLES';\n\
    s.cycles.device = 'GPU';\n\
    s.cycles.samples = 16;\n\
    s.cycles.use_animated_seed = true;\n\
    s.cycles.use_denoising = false;\n\
    s.cycles.use_adaptive_sampling = false;\n\
    s.render.resolution_x = 96;\n\
    s.render.resolution_y = 96;\n\
    s.render.resolution_percentage = 100;\n\
    function sss(name) {\n\
      const m = D.materials.new(name);\n\
      m.use_nodes = true;\n\
      const p = m.node_tree.nodes.get('Principled BSDF');\n\
      p.subsurface_method = 'RANDOM_WALK';\n\
      p.inputs.get('Subsurface Weight').default_value = 1.0;\n\
      p.inputs.get('Subsurface Scale').default_value = 0.3;\n\
      return m;\n\
    }\n\
    function place(name, data, material) {\n\
      data.materials.append(material);\n\
      const o = D.objects.new(name, data);\n\
      s.collection.objects.link(o);\n\
      return o;\n\
    }\n\
    const CURVES = 40, POINTS = 2000;\n\
    for (let h = 0; h < 3; h++) {\n\
      const cv = D.hair_curves.new('A Hair ' + h);\n\
      cv.add_curves(new Array(CURVES).fill(POINTS));\n\
      const pos = new Float32Array(CURVES * POINTS * 3);\n\
      for (let c = 0; c < CURVES; c++) {\n\
        for (let k = 0; k < POINTS; k++) {\n\
          const i = (c * POINTS + k) * 3, t = k / (POINTS - 1);\n\
          pos[i] = -1.4 + 2.8 * t;\n\
          pos[i + 1] = -0.4 - 0.15 * h - 0.05 * Math.sin(k * 0.21 + c);\n\
          pos[i + 2] = -1.3 + 2.6 * (c + 0.5) / CURVES + 0.08 * Math.sin(k * 0.37 + c * 1.7 + h);\n\
        }\n\
      }\n\
      cv.position_data.foreach_set('vector', pos);\n\
      const radius = cv.attributes.new('radius', 'FLOAT', 'POINT');\n\
      radius.data.foreach_set('value', new Float32Array(CURVES * POINTS).fill(0.015));\n\
      place('A Hair ' + h, cv, sss('Hair SSS ' + h));\n\
    }\n\
    const verts = [], faces = [], N = 32, M = 16;\n\
    for (let j = 0; j <= M; j++) {\n\
      const t = Math.PI * j / M;\n\
      for (let i = 0; i < N; i++) {\n\
        const p = 2 * Math.PI * i / N;\n\
        verts.push([Math.sin(t) * Math.cos(p), Math.sin(t) * Math.sin(p) + 0.3, Math.cos(t)]);\n\
      }\n\
    }\n\
    for (let j = 0; j < M; j++) {\n\
      for (let i = 0; i < N; i++) {\n\
        const a = j * N + i, b = j * N + (i + 1) % N;\n\
        faces.push([a, b, b + N, a + N]);\n\
      }\n\
    }\n\
    const skin = D.meshes.new('Skin');\n\
    skin.from_pydata(verts, [], faces);\n\
    skin.shade_smooth();\n\
    place('Z Skin', skin, sss('Skin SSS'));\n\
    const cam = D.objects.new('Cam', D.cameras.new('Cam'));\n\
    s.collection.objects.link(cam);\n\
    cam.location = [0, -4, 0];\n\
    cam.rotation_euler = [Math.PI / 2, 0, 0];\n\
    cam.data.lens = 40;\n\
    s.camera = cam;\n\
    const sun = D.objects.new('Sun', D.lights.new('Sun', 'SUN'));\n\
    s.collection.objects.link(sun);\n\
    sun.rotation_euler = [1.1, 0.2, 0.4];\n\
    sun.data.energy = 3;\n\
    return D.objects.length;";

fn connect(socket: &Path) -> ba_protocol::transport::Stream {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match ba_protocol::transport::connect(socket) {
            Ok(stream) => return stream,
            Err(error) => {
                assert!(Instant::now() < deadline, "daemon never listened: {error}");
                thread::sleep(Duration::from_millis(25));
            }
        }
    }
}

fn ok(stream: &mut ba_protocol::transport::Stream, cmd: &str, params: Value) -> Value {
    let request = Request {
        id: Some(cmd.to_string()),
        cmd: cmd.to_string(),
        params: params.clone(),
        token: None,
        extensions: None,
        protocol: ba_protocol::PROTOCOL_VERSION,
    };
    write_frame(stream, &request).expect("write request");
    let response = Response::read(stream, &mut |_| {})
        .expect("read response")
        .expect("daemon closed the connection");
    assert!(response.ok, "{cmd} {params}: {:?}", response.error);
    response.result.unwrap_or(Value::Null)
}

fn client_scenario(socket: &Path, root: &Path) -> Value {
    let mut stream = connect(socket);
    ok(&mut stream, "session.reset", json!({}));
    ok(&mut stream, "script.run", json!({"code": SCENE}));
    let out = root.join("frames");
    ok(
        &mut stream,
        "render.sequence",
        json!({"out_dir": out, "frame_start": 1, "frame_end": FRAMES, "device": "GPU"}),
    )
}

#[test]
#[ignore = "needs Metal"]
fn hair_with_random_walk_subsurface_renders_every_frame_on_metal() {
    let root = common::root("metal-curves");
    let socket = root.join("ba.sock");
    let config_path = root.join("config.json");
    fs::write(
        &config_path,
        json!({
            "gpu": true,
            "gpu_slots": 1,
            "gpu_min_free_mib": 0,
            "gpu_slot_prefix": root.join("slot"),
        })
        .to_string(),
    )
    .expect("write config");

    let mut daemon = std::process::Command::new(env!("CARGO_BIN_EXE_ba-daemon"))
        .args(["--gpu", "--session", "metal-curves", "--socket"])
        .arg(&socket)
        .env("BAKU_RUNTIME_DIR", &root)
        .env("BAKU_CONFIG", &config_path)
        .env_remove("BAKU_GPU_SLOT_PREFIX")
        .env_remove("BAKU_TOKEN")
        .spawn()
        .unwrap();
    // The hang left the renderer waiting with no CPU or GPU work, so a deadline is what fails it.
    // Kernel compilation for a cold shader cache is the slow part.
    let (tx, rx) = mpsc::channel();
    let (client_socket, client_root): (PathBuf, PathBuf) = (socket.clone(), root.clone());
    thread::spawn(move || {
        let result = std::panic::catch_unwind(|| client_scenario(&client_socket, &client_root));
        let _ = tx.send(result);
    });
    let outcome = rx.recv_timeout(Duration::from_secs(600));
    if let Ok(mut stream) = ba_protocol::transport::connect(&socket) {
        let _ = write_frame(&mut stream, &Request::new("session.shutdown", json!({})));
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    while daemon.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = daemon.kill();
            let _ = daemon.wait();
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let frames: Vec<_> = fs::read_dir(root.join("frames"))
        .map(|dir| {
            dir.flatten()
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "png"))
                .collect()
        })
        .unwrap_or_default();
    let _ = fs::remove_dir_all(&root);

    let sequence = match outcome {
        Ok(Ok(sequence)) => sequence,
        Ok(Err(panic)) => std::panic::resume_unwind(panic),
        Err(_) => panic!(
            "the render hung: {} of {FRAMES} frames after 600 s",
            frames.len()
        ),
    };
    assert_eq!(sequence["device"], "METAL", "{sequence}");
    assert_eq!(sequence["frames_rendered"], FRAMES, "{sequence}");
    assert_eq!(frames.len() as u64, FRAMES, "{frames:?}");
}
