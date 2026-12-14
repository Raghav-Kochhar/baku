//! Darwin worker containment is installed by Apple's Seatbelt launcher before
//! the dynamic loader sees the renderer. Only its installed runtime, one
//! immutable input and one private output tree cross this boundary.
use super::{Device, MAX_OUTPUT_BYTES};
use anyhow::{Context, Result, ensure};
use std::{
    ffi::{CString, c_char},
    fs, io,
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const EXEC: &str = "/usr/bin/sandbox-exec";
const BASE: &str = include_str!("macos.sb");
const METAL: &str = include_str!("metal.sb");

pub(super) fn available(device: Device) -> bool {
    matches!(device, Device::Cpu | Device::Metal)
        && fs::symlink_metadata(EXEC)
            .is_ok_and(|m| m.is_file() && m.uid() == 0 && m.mode() & 0o022 == 0)
}

pub(super) fn command(
    exe: &Path,
    lib: &Path,
    scene: &Path,
    output: &Path,
    device: Device,
) -> Result<Command> {
    ensure!(
        exe.file_name().is_some_and(|n| n == "ba-daemon"),
        "expected installed renderer"
    );
    ensure!(
        lib.join("libbaku.dylib").is_file() && lib.join("5.4").is_dir(),
        "missing Blender runtime"
    );
    let mut cmd = launch(exe, lib, scene, output, device)?;
    cmd.arg("--render-child");
    Ok(cmd)
}

fn launch(exe: &Path, lib: &Path, scene: &Path, output: &Path, device: Device) -> Result<Command> {
    ensure!(available(device), "no verified Seatbelt launcher");
    for path in [exe, lib, scene, output] {
        ensure!(
            path.is_absolute() && !path.is_symlink(),
            "invalid sandbox path"
        );
    }
    let scene = scene.canonicalize()?;
    let lib = lib.canonicalize()?;
    let exe = exe.canonicalize()?;
    let input = fs::symlink_metadata(&scene)?;
    ensure!(
        exe.is_file()
            && lib.is_dir()
            && input.is_file()
            && input.nlink() == 1
            && (1..=crate::MAX_SCENE as u64).contains(&input.len()),
        "invalid sandbox input"
    );
    let parent = scene.parent().context("private job directory")?;
    ensure!(
        scene.file_name().is_some_and(|n| n == "scene.blend")
            && output.file_name().is_some_and(|n| n == "out")
            && output.parent().context("output parent")?.canonicalize()? == parent
            && !output.exists()
            && !parent.starts_with(&lib)
            && !exe.starts_with(parent),
        "job must be a fresh private sibling of the sealed input"
    );
    let out = parent.join("out");
    fs::DirBuilder::new().mode(0o700).create(&out)?;
    let rpath = exe
        .parent()
        .and_then(Path::parent)
        .context("install layout")?
        .join("lib");
    let mut cmd = Command::new(EXEC);
    for (key, path) in [
        ("EXEC", &exe),
        ("LIB", &lib),
        ("INPUT", &scene),
        ("OUT", &out),
        ("RPATH", &rpath),
    ] {
        cmd.arg("-D").arg(format!(
            "{key}={}",
            path.to_str().context("non-UTF8 trusted path")?
        ));
    }
    let mut profile = BASE.to_owned();
    if device == Device::Metal {
        profile.push_str(METAL);
    }
    cmd.arg("-p")
        .arg(profile)
        .arg(&exe)
        .env_clear()
        .current_dir(&out);
    for (var, sub) in [
        ("HOME", "home"),
        ("TMPDIR", "tmp"),
        ("XDG_CACHE_HOME", "cache"),
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_RUNTIME_DIR", "run"),
    ] {
        let dir = out.join(sub);
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        cmd.env(var, &dir);
    }
    // Metal's binary-archive path uses the account-wide Darwin cache even
    // with TMPDIR and CFFIXED_USER_HOME redirected. Disable only that cache
    // rather than granting a renderer access to another job's GPU archives.
    cmd.env("CYCLES_METAL_DISABLE_BINARY_ARCHIVES", "1")
        .env("CFFIXED_USER_HOME", out.join("home"))
        .env("USER", "renderer")
        .env("LOGNAME", "renderer")
        .env("LANG", "en_US.UTF-8")
        .env("TZ", "UTC")
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    // SAFETY: only async-signal-safe operations between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            libc::umask(0o077);
            let max = libc::getdtablesize();
            if max < 3 {
                return Err(io::Error::last_os_error());
            }
            for fd in 3..max {
                if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) == -1
                    && io::Error::last_os_error().raw_os_error() != Some(libc::EBADF)
                {
                    return Err(io::Error::last_os_error());
                }
            }
            for (kind, cap) in [
                (libc::RLIMIT_FSIZE, MAX_OUTPUT_BYTES),
                (libc::RLIMIT_CORE, 0),
                (libc::RLIMIT_CPU, super::CPU_TIME_LIMIT_SECS),
            ] {
                let limit = libc::rlimit {
                    rlim_cur: cap,
                    rlim_max: cap,
                };
                if libc::setrlimit(kind, &limit) != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    Ok(cmd)
}

unsafe extern "C" {
    fn sandbox_check(
        pid: libc::pid_t,
        operation: *const c_char,
        filter: libc::c_int,
        ...
    ) -> libc::c_int;
}

fn permission(operation: &std::ffi::CStr, path: &Path, allow: bool) -> Result<()> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: SANDBOX_FILTER_PATH (1) takes one NUL-terminated C path.
    let result = unsafe { sandbox_check(libc::getpid(), operation.as_ptr(), 1, path.as_ptr()) };
    ensure!(
        result == i32::from(!allow),
        "unexpected file policy for {} (expected allow={allow}, observed {result})",
        operation.to_string_lossy()
    );
    Ok(())
}

/// Check the effective kernel policy, not a marker or an environment claim.
/// Only the broker selects the CWD. No path arrives over the task pipe.
pub fn child_paths() -> Result<(PathBuf, PathBuf)> {
    // SAFETY: a null operation asks whether the current process is sandboxed.
    ensure!(
        unsafe { sandbox_check(libc::getpid(), std::ptr::null(), 0) } == 1,
        "missing Seatbelt"
    );
    let out = std::env::current_dir()?;
    ensure!(
        out.file_name().is_some_and(|n| n == "out") && !out.is_symlink(),
        "invalid job directory"
    );
    let root = out.parent().context("job root")?;
    let scene = root.join("scene.blend");
    permission(c"file-read-data", &scene, true)?;
    permission(c"file-write-data", &scene, false)?;
    permission(c"file-read-data", &root.join("unrelated"), false)?;
    permission(c"file-write-create", &root.join("unrelated"), false)?;
    let probe = out.join(".write-test");
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)?;
    permission(c"file-write-data", &probe, true)?;
    fs::remove_file(probe)?;
    for operation in [c"network-outbound", c"network-inbound", c"process-fork"] {
        // SAFETY: filter zero takes no variadic arguments.
        ensure!(
            unsafe { sandbox_check(libc::getpid(), operation.as_ptr(), 0) } == 1,
            "missing {}",
            operation.to_string_lossy()
        );
    }
    let m = fs::symlink_metadata(&scene)?;
    ensure!(
        m.is_file() && m.nlink() == 1 && (1..=crate::MAX_SCENE as u64).contains(&m.len()),
        "invalid sealed input"
    );
    Ok((scene, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "only invoked inside the Seatbelt test launcher"]
    fn sentinel() {
        let (input, out) = child_paths().unwrap();
        assert_eq!(fs::read(input).unwrap(), b"input");
        let outside = out.parent().unwrap().join("unrelated");
        assert!(fs::read(&outside).is_err());
        assert!(fs::write(&outside, b"overwrite").is_err());
        for link in ["absolute", "relative"] {
            assert!(fs::read(out.join(link)).is_err());
            assert!(fs::write(out.join(link), b"overwrite").is_err());
        }
        assert!(fs::hard_link(&outside, out.join("alias")).is_err());
        assert!(fs::read(out.join("../unrelated")).is_err());
        assert!(std::env::var_os("BAKU_TOKEN").is_none());
        assert!(fs::write(out.parent().unwrap().join("scene.blend"), b"overwrite").is_err());
        assert!(std::net::TcpListener::bind(("127.0.0.1", 0)).is_err());
        assert!(Command::new("/usr/bin/true").status().is_err());
        let port = fs::read_to_string(out.join("port")).unwrap();
        assert!(std::net::TcpStream::connect(("127.0.0.1", port.parse::<u16>().unwrap())).is_err());
        fs::write(out.join("frame.png"), b"ok").unwrap();
    }

    #[test]
    fn seatbelt_denies_sibling_network_and_exec() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let scene = root.join("scene.blend");
        let outside = root.join("unrelated");
        fs::write(&scene, b"input").unwrap();
        fs::write(&outside, b"outside").unwrap();
        let exe = std::env::current_exe().unwrap();
        let lib = root.join("lib");
        fs::create_dir(&lib).unwrap();
        for device in [Device::Cpu, Device::Metal] {
            let out = root.join("out");
            let mut cmd = launch(&exe, &lib, &scene, &out, device).unwrap();
            std::os::unix::fs::symlink(&outside, out.join("absolute")).unwrap();
            std::os::unix::fs::symlink("../unrelated", out.join("relative")).unwrap();
            fs::write(
                out.join("port"),
                listener.local_addr().unwrap().port().to_string(),
            )
            .unwrap();
            let result = cmd
                .args([
                    "--ignored",
                    "--exact",
                    "sandbox::macos::tests::sentinel",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{:?} {}: {} {}",
                device,
                result.status,
                String::from_utf8_lossy(&result.stderr),
                String::from_utf8_lossy(&result.stdout)
            );
            assert_eq!(fs::read(out.join("frame.png")).unwrap(), b"ok");
            assert_eq!(fs::read(&outside).unwrap(), b"outside");
            fs::remove_dir_all(&out).unwrap();
        }
        assert!(child_paths().is_err());
    }
}
