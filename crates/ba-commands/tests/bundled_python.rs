//! The lib ships no CPython at all: no interpreter directory, no libpython, and no Python C API
//! symbol in libbaku or in the OpenUSD it loads. Nothing in Baku runs Python, so the exporters
//! that Blender writes in Python are native here (asset.export's glTF and FBX crates), and this
//! test proves they work with zero CPython present. GPU-free.
#![cfg(all(unix, feature = "script"))]

use ba_commands::{HandlerRegistry, SessionState};
use ba_protocol::BaConfig;
use ba_spec::SpecRegistry;
use blender_sys::BlenderEngine;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The lib tree the loaded library sits in.
fn lib_dir() -> PathBuf {
    blender_sys::loaded_lib_path()
        .parent()
        .expect("lib dir")
        .to_path_buf()
}

/// Every file under `dir` whose name matches `wanted`.
fn files_named(dir: &Path, wanted: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(path) = todo.pop() {
        for entry in std::fs::read_dir(&path).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                todo.push(path);
            } else if path
                .file_name()
                .is_some_and(|name| wanted(&name.to_string_lossy()))
            {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// The dynamic symbol table of an ELF/Mach-O file, through the platform's `nm`.
fn dynamic_symbols(path: &Path) -> String {
    let mut args: Vec<&str> = Vec::new();
    if cfg!(target_os = "macos") {
        // -g: external symbols only; -U suppresses imports on Mach-O, so it is not used.
        args.push("-g");
    } else {
        // Dynamic table only: the CPython C API is what the loader can resolve.
        args.push("-D");
    }
    let output = Command::new("nm")
        .args(&args)
        .arg(path)
        .output()
        .unwrap_or_else(|e| panic!("run nm on {}: {e}", path.display()));
    assert!(
        output.status.success(),
        "nm {} failed: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Whether a symbol name is part of the CPython C API (or boost::python), not ordinary C++.
fn is_cpython_symbol(name: &str) -> bool {
    let name = name.split('@').next().unwrap_or(name);
    const PREFIXES: &[&str] = &[
        "Py_",
        "PyInit_",
        "_Py",
        "PyObject",
        "PyType_",
        "PyUnicode_",
        "PyLong_",
        "PyDict_",
        "PyList_",
        "PyTuple_",
        "PyBytes_",
        "PyFloat_",
        "PyBool_",
        "PySlice_",
        "PyNumber_",
        "PySequence_",
        "PyMapping_",
        "PyBuffer_",
        "PyCodec_",
        "PyComplex_",
        "PyWeakref_",
        "PySet_",
        "PyMem_",
        "PySys_",
        "PyErr_",
        "PyEval_",
        "PyRun_",
        "PyImport_",
        "PyCapsule_",
        "PyGILState_",
        "PyThreadState_",
        "PyInterpreterState_",
        "PyModule_",
        "PyFPE_",
        "BPY_",
    ];
    PREFIXES.iter().any(|prefix| name.starts_with(prefix))
}

/// Every CPython C API symbol `file` imports or exports, from its dynamic symbol table.
fn cpython_symbols(path: &Path) -> Vec<String> {
    dynamic_symbols(path)
        .lines()
        .filter_map(|line| line.split_whitespace().last())
        .filter(|name| is_cpython_symbol(name))
        .map(str::to_string)
        .collect()
}

/// The library search path `file` records for the loader: DT_RUNPATH/DT_RPATH on Linux,
/// LC_RPATH on macOS. Each entry must be relative to the file's own install location.
fn library_search_path(path: &Path) -> Vec<String> {
    let (program, args): (&str, Vec<&str>) = if cfg!(target_os = "macos") {
        ("otool", vec!["-l"])
    } else {
        ("readelf", vec!["-d"])
    };
    let output = Command::new(program)
        .args(&args)
        .arg(path)
        .output()
        .unwrap_or_else(|e| panic!("run {program} on {}: {e}", path.display()));
    assert!(
        output.status.success(),
        "{program} {} failed: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    let mut entries = Vec::new();
    if cfg!(target_os = "macos") {
        for line in text.lines() {
            if let Some(path) = line.trim().strip_prefix("path ") {
                entries.push(path.trim().to_string());
            }
        }
    } else {
        for line in text.lines() {
            if (line.contains("(RUNPATH)") || line.contains("(RPATH)"))
                && let Some(list) = line.split('[').nth(1)
                && let Some(list) = list.split(']').next()
            {
                entries.extend(list.split(':').map(str::to_string));
            }
        }
    }
    entries
}

#[test]
fn the_lib_ships_no_cpython_and_the_exporters_are_native() {
    let lib_dir = lib_dir();

    // No bundled interpreter, at any of the paths Blender's own install would use.
    let python = lib_dir.join("5.4/python");
    assert!(
        !python.exists(),
        "{} exists: the lib must carry no CPython",
        python.display()
    );

    // No libpython anywhere in the tree, static or shared.
    let libpythons: Vec<_> = files_named(&lib_dir, |name| {
        name.starts_with("libpython") || name.starts_with("python3")
    });
    assert_eq!(
        libpythons,
        Vec::<PathBuf>::new(),
        "libpython in {}",
        lib_dir.display()
    );

    // No Python sources either: not one .py file is installed (the Cycles kernels are .cubin/.ptx).
    let python_sources = files_named(&lib_dir, |name| name.ends_with(".py"));
    assert_eq!(
        python_sources,
        Vec::<PathBuf>::new(),
        "Python sources in {}",
        lib_dir.display()
    );

    // The KTX2 bridge is a required library, not an optional extra: the glTF reader and writer
    // call its five C entry points, so its absence turns every KTX2 texture into a runtime
    // failure. Inspect the installed file rather than trusting the build configuration.
    let bridge = lib_dir.join("lib").join(format!(
        "{}bf_intern_ktx_bridge.{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_EXTENSION
    ));
    assert!(
        bridge.is_file(),
        "the KTX2 bridge is missing: {}",
        bridge.display()
    );
    let bridge_symbols = dynamic_symbols(&bridge);
    for needed in [
        "decodeFromFile",
        "destroyTexture",
        "encodeToFile",
        "getImageDataFloat",
        "getImageInfo",
    ] {
        assert!(
            bridge_symbols.lines().any(|line| {
                line.split_whitespace()
                    .last()
                    .is_some_and(|sym| sym == needed || sym.strip_prefix('_') == Some(needed))
            }),
            "{} does not export {needed}",
            bridge.display()
        );
    }

    // The library and the OpenUSD it loads import and export no Python C API symbol, and do not
    // link a libpython. Each check first proves the file carries symbol names at all.
    let usd = files_named(&lib_dir, |name| name.starts_with("libusd_ms."));
    assert_eq!(usd.len(), 1, "libusd_ms under {}", lib_dir.display());
    let lib = blender_sys::loaded_lib_path();
    for (path, known) in [(lib.clone(), "ba_init"), (usd[0].clone(), "UsdStage")] {
        let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert!(
            contains(&bytes, known.as_bytes()),
            "{} carries no symbol names to check",
            path.display()
        );
        for needle in ["Py_Initialize", "PyRun_", "PyEval_", "libpython"] {
            assert!(
                !contains(&bytes, needle.as_bytes()),
                "{} carries {needle}",
                path.display()
            );
        }
        let found = cpython_symbols(&path);
        assert!(
            found.is_empty(),
            "{} imports or exports {} CPython C API symbol(s), e.g. {:?}",
            path.display(),
            found.len(),
            found.iter().take(8).collect::<Vec<_>>()
        );
    }

    // The OpenUSD library must be relocatable: every loader search path is relative to the
    // installed file, so a copied lib runs and leaks no developer's home directory.
    let search = library_search_path(&usd[0]);
    assert!(
        !search.is_empty(),
        "{} records no library search path, so a relocated copy cannot find its dependencies",
        usd[0].display()
    );
    for entry in &search {
        assert!(
            entry.starts_with("$ORIGIN")
                || entry.starts_with("@loader_path")
                || entry.starts_with("@executable_path"),
            "{} has a non-relative search path entry {entry:?}",
            usd[0].display()
        );
        assert!(
            !entry.contains("/home/") && !entry.contains("/Users/"),
            "{} leaks a developer home path in its search path: {entry:?}",
            usd[0].display()
        );
    }

    // Blender's Python exporters are native crates here: a triangle exports as GLB and FBX with
    // no interpreter to run them.
    let eng = BlenderEngine::init_default(false).expect("ba_init failed");
    let handlers = HandlerRegistry::new();
    let specs = SpecRegistry::load_all();
    let mut state = SessionState::new("test-bundled-python");
    let mut cfg = BaConfig::default();
    let root = std::env::temp_dir().join(format!("ba-bundled-python-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let params = json!({"code": "await ba.session.reset({});
const me = D.meshes.new('M');
me.from_pydata([[0,0,0],[1,0,0],[0,1,0]], [], [[0,1,2]]);
C.scene.collection.objects.link(D.objects.new('Tri', me));
await ba.asset.export({path: params.dir + '/tri.glb', objects: ['Tri']});
await ba.asset.export({path: params.dir + '/tri.fbx', objects: ['Tri']});
return null;",
        "params": {"dir": root}});
    handlers
        .dispatch("script.run", &params, &eng, &mut state, &mut cfg, &specs)
        .unwrap_or_else(|e| panic!("{e:?}"));
    let glb: Vec<u8> = std::fs::read(root.join("tri.glb")).unwrap();
    let fbx: Vec<u8> = std::fs::read(root.join("tri.fbx")).unwrap();
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(&glb[..4], b"glTF", "GLB magic");
    assert!(fbx.starts_with(b"Kaydara FBX Binary"), "FBX header");
}
