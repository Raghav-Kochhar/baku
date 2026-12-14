# Windows x64

## Install a release

PowerShell 5.1 or 7 on Windows 10 1809+ or Windows 11, x64:

```powershell
irm https://anoma.ly/release/baku/cli/stable/install-ps1 | iex
```

The installer verifies the signed release, installs under
`%LOCALAPPDATA%\baku\versions\<version>` with `current` pointing at it, and
links `%LOCALAPPDATA%\baku\bin\ba.cmd` on the user PATH. Open a new terminal to
run `ba`. Git Bash does not execute `.cmd` shims by bare name: use `ba.cmd`,
or add a wrapper for `%LOCALAPPDATA%\baku\current\bin\ba.exe`. In OpenCode, use
`%LOCALAPPDATA%\baku\current\bin\ba.exe` as the MCP command if the service
cannot resolve `ba` on PATH. The bundled skill is under
`%LOCALAPPDATA%\baku\current\skills\baku`; see the
[README](../README.md#set-up-your-agent) for agent setup.

The rest of this page covers building from source.

## Build from source

Use 64-bit PowerShell 5.1 or 7, Git with Git LFS, stable Rust (`x86_64-pc-windows-msvc`),
and VS 2022 Build Tools with Desktop development with C++, Windows SDK and CMake tools
(includes Ninja). The scripts import `vcvars64.bat` automatically. Use a short local
NTFS path for the checkout and Blender build. Clone `dev` with `--depth 1`.

```powershell
$env:BLENDER_SRC_ROOT = "$HOME\bsrc"
$env:BAKU_LIB_DIR = "$HOME\opt\baku\lib"
.\tools\build-blender.ps1 -Jobs 6
$env:Path = "$env:BAKU_LIB_DIR;$env:Path"
$env:BA_STOCK_BLENDER = "$env:BLENDER_SRC_ROOT\blender-portable\blender.exe"
cargo build --locked --release -p ba-cli -p ba-daemon
cargo test --locked --workspace
cargo check --manifest-path tear/Cargo.toml --locked --all-targets
.\target\release\ba.exe --version
.\target\release\ba.exe describe script.run
```

`build-blender.ps1` checks out Blender 5.3.0, its Windows x64 libraries and the OptiX
headers, applies the Baku patch, and runs a Release Ninja install. Use `-ConfigureOnly`
to stop before compilation. Use a clean source tree when the patch changes. To reuse a
checkout, set `BLENDER_DIR`, `BLENDER_LIBDIR` or `BLENDER_BUILD_DIR`. The official Blender
Windows zip supplies CUDA and OptiX kernels; `PORTABLE_BLENDER_DIR` can point at an
already verified Blender 5.3.0 distribution. Set `BA_STOCK_BLENDER` to its `blender.exe`
for the stock comparison tests. Cycles CPU needs no NVIDIA driver.

MSVC links `baku.lib`. During development use the PATH above so Cargo's test executables
can load `baku.dll` and its dependencies. The release puts the DLLs next to `ba-daemon.exe`
and the data under `lib\5.3`, relative to the install, so it needs no build-time PATH.

Sessions use native Windows AF_UNIX (Windows 10 1803 or later). Keep `BAKU_RUNTIME_DIR`
(default `%USERPROFILE%\.baku`) on a private local drive. Winsock limits a socket path
to 107 UTF-8 bytes. Use a short runtime directory if the path is too long.

## Package and install

```powershell
$env:RELEASE_VERSION = '0.4.30'  # replace with the release version
.\tools\release-build.ps1 .\dist
```

For signing, run with `-StageOnly`, sign `ba.exe`, `ba-daemon.exe` and `baku.dll` under
`dist\stage\baku-<version>-windows-x64\bin`, then run with `-Pack`. The resulting
`baku-<version>-windows-x64.zip` is portable. Unpack it and run `bin\ba.exe` directly
for a local build.

`.\.github\release\install.ps1 -ReleaseUrl <signed-release-directory>` requires `SHA256SUMS` and the
release key's signature (`SHA256SUMS.sshsig` via OpenSSH 8.1+ or `SHA256SUMS.sig` via
OpenSSL 3). It installs under `%LOCALAPPDATA%\baku\versions\<version>`, switches the
`current` junction and adds a `bin\ba.cmd` shim to the user PATH. Open a new terminal
to use `ba`. Use `-NoPath` for an isolated installation, `-Uninstall` to remove it.
