# Build the same pinned Blender/Cycles library as build-blender.sh, using VS 2022 x64.
#
# The library is Blender 5.4.0 alpha built as baku.dll with:
# - WITH_BAKU_LIB=ON (exports the ba_* C ABI symbols)
# - WITH_PYTHON=OFF: no CPython in the package. Scene scripts run in the confined Psychoscript VM
#   (script.run), the operators and exporters Blender writes in Python are native crates (bl_ops,
#   glTF, FBX, Cycles registration, Mantaflow, Freestyle style modules), and USD is the
#   Python/GL/Vulkan-free OpenUSD 26.08 under BLENDER_LIBDIR.
# - USD, Alembic, OpenVDB, OpenSubdiv, OIDN, MaterialX, Fluid, Freestyle and Jolt all ON. KTX is ON
#   as well: the patch no longer ties WITH_KTX to WITH_PYTHON, so bf_intern_ktx_bridge builds
#   without an interpreter (the glTF exporter needs it for KTX2 textures).
# - WITH_HEADLESS=ON (no windowing system, no audio; GHOST's headless system gives the offscreen
#   GPU context), WITH_CODEC_FFMPEG/AUDASPACE/SNDFILE=ON as stock, EEVEE on Vulkan, Cycles on CUDA
#   and OptiX.
#
# Blender's stock usd_ms.dll links python313.dll. When LIBDIR's USD does, this script runs
# tools/build-usd-nopy.ps1 and links against its libdir-nopy-windows_x64 overlay instead. After the
# install it runs a fail-closed PE gate: baku.dll, usd_ms.dll and bf_intern_ktx_bridge.dll must be
# non-empty PE images exporting their ABI symbols, no .dll/.exe anywhere may import python3*.dll or
# export a CPython/boost::python symbol, and no .py/.pyc/.pyo/5.4\python/__pycache__ may exist
# (only the SPDX Python-2.0.txt license text is exempt). BAKU_SCAN_ONLY=1 runs that gate alone,
# read-only, against the existing install.
#
# For Cargo tests, prepend BAKU_LIB_DIR to PATH in the invoking shell.
[CmdletBinding()]
param(
    [int]$Jobs = [Math]::Min(6, [Environment]::ProcessorCount),
    [switch]$ConfigureOnly
)
$ErrorActionPreference = 'Stop'
function Invoke-Checked($Program, [string[]]$Arguments) {
    & $Program @Arguments
    if ($LASTEXITCODE) { throw "$Program failed ($LASTEXITCODE)" }
}
function Location-Or($Override, $Default) {
    if ($Override) { return $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Override) }
    return $Default
}
$root = Location-Or $env:BLENDER_SRC_ROOT "$HOME\src"
$src = Location-Or $env:BLENDER_DIR "$root\blender"
$libs = Location-Or $env:BLENDER_LIBDIR "$src\lib\windows_x64"
$build = Location-Or $env:BLENDER_BUILD_DIR "$root\build-baku"
$optix = "$root\optix-dev"
$prefix = Location-Or $env:BAKU_LIB_DIR "$HOME\opt\baku\lib"
$patch = Location-Or $env:BAKU_PATCH "$PSScriptRoot\..\patches\blender-5.4-ba-lib.patch"
$usdWork = Location-Or $env:BAKU_USD_WORKDIR "$root\usd-nopy-windows_x64"
$usdOverlay = Location-Or $env:BAKU_USD_OVERLAY "$root\libdir-nopy-windows_x64"
if ($Jobs -lt 1) { throw 'Jobs must be positive' }

. "$PSScriptRoot\msvc.ps1"

# ---- The Python-free gate ----------------------------------------------------------------------
# Windows ships the flat WITH_BAKU_LIB layout: everything the loader needs is beside baku.dll.
$RequiredBinaries = @(
    @{ Name = 'baku.dll'; Exports = @('ba_init', 'ba_abi_manifest') },
    @{ Name = 'usd_ms.dll'; Exports = @('UsdStage') },
    @{ Name = 'bf_intern_ktx_bridge.dll'; Exports = @('decodeFromFile', 'encodeToFile') }
)
# MSVC mangles a boost::python symbol as ?arg_to_python_base@...@python@pxr_boost@... (hence
# @python@), and the CPython C API keeps its C linkage and is exported undecorated. Neither a bare
# `python` substring nor a bare `py_` is used: they flag USD's own Python-free ABI stubs
# (TfPyObjWrapper, VtValue::_GetPythonObject) and GARCH_GL_ARB_copy_buffer.
$PyExportPattern = '(?i)^(Py_|_Py[A-Z_]|PyObject|PyInit_|PyType_|PyLong_|PyErr_|PyGIL|BPY_)|@python@|boost.*python'
$PyDependentPattern = '(?i)^python[0-9]*\.dll$'

# A PE image is a non-empty regular file with an MZ header whose e_lfanew points at a PE\0\0
# signature; a zero-byte or text file with the right name is not one.
function Test-PeImage([string] $Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return $false }
    $length = (Get-Item -LiteralPath $Path).Length
    if ($length -lt 0x40) { return $false }
    $stream = [IO.File]::Open($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::ReadWrite)
    try {
        $reader = [System.IO.BinaryReader]::new($stream)
        if ($reader.ReadByte() -ne 0x4D -or $reader.ReadByte() -ne 0x5A) { return $false }
        $stream.Position = 0x3C
        $offset = $reader.ReadInt32()
        if ($offset -lt 0x40 -or $offset -gt ($length - 4)) { return $false }
        $stream.Position = $offset
        $signature = $reader.ReadBytes(4)
        return ($signature.Length -eq 4 -and $signature[0] -eq 0x50 -and $signature[1] -eq 0x45 -and
            $signature[2] -eq 0 -and $signature[3] -eq 0)
    } finally {
        $stream.Dispose()
    }
}

# dumpbin's output is captured first and its exit status checked on its own: a failed dump is a
# failed gate, never "no symbols".
function Invoke-Dumpbin([string] $Argument, [string] $Path) {
    # dumpbin takes /dependents and /exports with the slash; a bare word is read as an input file.
    $output = & dumpbin.exe /nologo "/$Argument" $Path 2>&1
    if ($LASTEXITCODE -ne 0) { throw "dumpbin /$Argument failed on $Path (exit $LASTEXITCODE)" }
    return $output
}

function Get-PeDependents([string] $Path) {
    $names = New-Object System.Collections.Generic.List[string]
    foreach ($line in (Invoke-Dumpbin 'dependents' $Path)) {
        $text = ([string] $line).Trim()
        if ($text -match '^Dump of file') { continue }
        if ($text -match '^(.+\.dll)$') {
            $name = $Matches[1]
            if ($name -match '[\\/]') { $name = $name.Substring($name.LastIndexOfAny([char[]] @('\', '/')) + 1) }
            $names.Add($name)
        }
    }
    return , $names
}

function Get-PeExports([string] $Path) {
    $names = New-Object System.Collections.Generic.List[string]
    foreach ($line in (Invoke-Dumpbin 'exports' $Path)) {
        if (([string] $line) -match '^\s+\d+\s+[0-9A-Fa-f]+\s+[0-9A-Fa-f]+\s+(\S+)\s*$') {
            $names.Add($Matches[1])
        }
    }
    return , $names
}

function Get-PythonEvidence([string] $Path) {
    $evidence = New-Object System.Collections.Generic.List[string]
    $leaf = Split-Path -Leaf $Path
    foreach ($dependent in (Get-PeDependents $Path)) {
        if ($dependent -match $PyDependentPattern) { $evidence.Add("$leaf imports $dependent") }
    }
    $hits = @((Get-PeExports $Path) | Where-Object { $_ -match $PyExportPattern })
    if ($hits.Count -gt 0) {
        $evidence.Add(("{0} exports {1} CPython/boost::python symbol(s): {2}" -f $leaf, $hits.Count, ($hits | Select-Object -First 3) -join ', '))
    }
    return , $evidence
}

# Nothing inspected never passes: the three required binaries are the floor this gate is meaningful
# at, and each is checked as the exact runtime file (non-empty PE, actual ABI exports), not just as
# a name that exists.
function Test-NoPythonInstall([string] $InstallDir) {
    $bad = New-Object System.Collections.Generic.List[string]
    $checked = 0

    if (-not (Test-Path -LiteralPath $InstallDir -PathType Container)) {
        throw "the install dir $InstallDir does not exist"
    }
    foreach ($required in $RequiredBinaries) {
        $path = Join-Path $InstallDir $required.Name
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { $bad.Add("no $($required.Name)"); continue }
        if ((Get-Item -LiteralPath $path).Length -eq 0) { $bad.Add("$($required.Name) is empty (0 bytes)"); continue }
        if (-not (Test-PeImage $path)) { $bad.Add("$($required.Name) is not a PE image"); continue }
        $exports = Get-PeExports $path
        foreach ($symbol in $required.Exports) {
            if (@($exports | Where-Object { $_ -eq $symbol -or $_.Contains($symbol) }).Count -eq 0) {
                $bad.Add("$($required.Name) does not export $symbol")
            }
        }
    }

    $binaries = @(Get-ChildItem -LiteralPath $InstallDir -Recurse -File -Force -ErrorAction SilentlyContinue |
        Where-Object { $_.Extension -eq '.dll' -or $_.Extension -eq '.exe' })
    foreach ($file in $binaries) {
        $relative = $file.FullName.Substring($InstallDir.Length + 1)
        $checked++
        if (-not (Test-PeImage $file.FullName)) {
            $bad.Add("$relative is not a PE image")
            continue
        }
        foreach ($dependent in (Get-PeDependents $file.FullName)) {
            if ($dependent -match $PyDependentPattern) { $bad.Add("$relative imports $dependent") }
        }
        $hits = @((Get-PeExports $file.FullName) | Where-Object { $_ -match $PyExportPattern })
        if ($hits.Count -gt 0) {
            $bad.Add(("{0} exports {1} CPython/boost::python symbol(s), e.g. {2}" -f $relative, $hits.Count, $hits[0]))
        }
    }

    # No Python payload anywhere: no interpreter tree, no Python source or caches. The single
    # exemption is Blender's own SPDX license text.
    if (Test-Path -LiteralPath (Join-Path $InstallDir '5.4\python')) {
        $bad.Add('5.4\python exists: the lib ships an interpreter')
    }
    $payload = @(Get-ChildItem -LiteralPath $InstallDir -Recurse -Force -ErrorAction SilentlyContinue | Where-Object {
            $relative = $_.FullName.Substring($InstallDir.Length + 1)
            if ($relative -eq 'license\spdx\Python-2.0.txt' -or $relative -eq 'lib\license\spdx\Python-2.0.txt') {
                return $false
            }
            return ($_.Extension -eq '.py' -or $_.Extension -eq '.pyc' -or $_.Extension -eq '.pyo' -or
                $_.Name -eq '__pycache__' -or $_.Name -like 'python3*' -or $_.Name -like 'libpython*')
        })
    foreach ($item in $payload) { $bad.Add("Python payload in the install: $($item.FullName.Substring($InstallDir.Length + 1))") }

    if ($checked -lt 3) {
        $bad.Add("only $checked PE file(s) found under ${InstallDir}: at least the 3 required binaries must be inspected")
    }
    if ($bad.Count -gt 0) {
        $first = ($bad | Select-Object -Unique | Select-Object -First 40) -join "`n  "
        throw ("the install failed the Python-free gate ($($bad.Count) finding(s), $checked PE file(s) checked):`n  " + $first)
    }
    Write-Host ("No CPython: {0} PE file(s) checked; baku.dll, usd_ms.dll and bf_intern_ktx_bridge.dll present as PE images with their ABI exports; no python3*.dll import, no CPython/boost::python export, no .py payload." -f $checked)
}

if ($env:BAKU_SCAN_ONLY -eq '1') {
    # Maintainer hook: run only the fail-closed gate against the existing install (used by the
    # gate's own positive and negative controls). Strictly read-only: nothing is built, installed
    # or pruned, so pointing it at a real install cannot change the target.
    Write-Host "build-blender -scan-only: Python-free gate on $prefix"
    Test-NoPythonInstall $prefix
    return
}

function Checkout($Dir, $Url, $Ref) {
    if (!(Test-Path "$Dir\.git")) {
        Invoke-Checked git @('clone', '-c', 'core.autocrlf=false', '--depth', '1', '--branch', $Ref, $Url, $Dir)
    }
}
$blenderCommit = '19b49268ac05cb5f3acdecb16927c0342a6836f8'
if (!(Test-Path "$src\.git")) {
    Invoke-Checked git @('init', '-q', $src)
    Invoke-Checked git @('-C', $src, 'remote', 'add', 'origin', 'https://projects.blender.org/blender/blender.git')
    Invoke-Checked git @('-C', $src, 'fetch', '--depth', '1', 'origin', $blenderCommit)
    Invoke-Checked git @('-C', $src, 'lfs', 'install', '--local')
    Invoke-Checked git @('-C', $src, '-c', 'core.autocrlf=false', '-c', 'lfs.fetchexclude=tests/**', 'checkout', '-q', 'FETCH_HEAD')
    Invoke-Checked git @('-C', $src, 'lfs', 'pull', '--exclude=tests/**')
}
if ((Invoke-Checked git @('-C', $src, 'rev-parse', 'HEAD')) -ne $blenderCommit) {
    throw "Expected Blender 5.4.0 alpha (19b49268) in $src"
}
# Fetch Blender's exact submodule revision, including Git LFS payloads. A prepared lib dir (a lane's
# overlay, a Python-free OpenUSD) carries no .git and is used as it is.
$libCommit = '877c39f494ea17402a1d9ce8cc078bddb754cc74'
$gitItem = Get-Item -LiteralPath "$libs\.git" -Force -ErrorAction SilentlyContinue
$isOverlay = $null -ne $gitItem -and ($gitItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0
if ($isOverlay) {
    Write-Host "Prepared lib overlay $libs (.git is a junction): skipping git lfs pull"
} elseif (Test-Path "$libs\.git") {
    if ((Invoke-Checked git @('-C', $libs, 'rev-parse', 'HEAD')) -ne $libCommit) { throw "Wrong Blender 5.4 Windows libraries in $libs" }
    Invoke-Checked git @('-C', $libs, 'lfs', 'install', '--local')
    Invoke-Checked git @('-C', $libs, 'lfs', 'pull')
} elseif (!(Test-Path "$libs\imath") -or !(Test-Path "$libs\tbb")) {
    Invoke-Checked git @('init', '-q', $libs)
    Invoke-Checked git @('-C', $libs, 'remote', 'add', 'origin', 'https://projects.blender.org/blender/lib-windows_x64.git')
    Invoke-Checked git @('-C', $libs, 'fetch', '--depth', '1', 'origin', $libCommit)
    Invoke-Checked git @('-C', $libs, '-c', 'core.autocrlf=false', 'checkout', '-q', 'FETCH_HEAD')
    if ((Invoke-Checked git @('-C', $libs, 'rev-parse', 'HEAD')) -ne $libCommit) { throw "Wrong Blender 5.4 Windows libraries in $libs" }
    Invoke-Checked git @('-C', $libs, 'lfs', 'install', '--local')
    Invoke-Checked git @('-C', $libs, 'lfs', 'pull')
} else {
    Write-Host "Prepared lib dir $libs (no .git): used as it is"
}
Checkout $optix https://github.com/NVIDIA/optix-dev.git v8.1.0
if ((Invoke-Checked git @('-C', $optix, 'rev-parse', 'HEAD')) -ne '50021ea0af6d41609a97777ceebbdf1e1d34efe7') { throw "Expected OptiX v8.1.0 in $optix" }
if (Test-Path "$src\source\creator\ba_shim.h") {
    Invoke-Checked git @('-C', $src, 'apply', '--reverse', '--check', $patch)
} else {
    Invoke-Checked git @('-C', $src, 'apply', $patch)
}

# Blender's stock usd_ms.dll links python313.dll and exports boost::python. WITH_PYTHON=OFF must not
# ship that, so build the Python-free OpenUSD overlay with tools/build-usd-nopy.ps1 and link against
# it. The probe is fail-closed: a missing, empty or non-PE USD is an error, never "it doesn't need
# replacing" (which would silently link the build against whatever nameless file was found).
$usdLibrary = Join-Path $libs 'usd\lib\usd_ms.dll'
if (-not (Test-Path -LiteralPath $usdLibrary -PathType Leaf)) { throw "no usd_ms.dll in $libs (set BLENDER_LIBDIR to Blender's lib\windows_x64)" }
if ((Get-Item -LiteralPath $usdLibrary).Length -eq 0) { throw "$usdLibrary is empty (0 bytes)" }
if (-not (Test-PeImage $usdLibrary)) { throw "$usdLibrary is not a PE image" }
$evidence = Get-PythonEvidence $usdLibrary
if ($evidence.Count -gt 0) {
    Write-Host "The OpenUSD in $libs links Python:"
    foreach ($line in $evidence) { Write-Host "  $line" }
    Write-Host "Building the Python-free OpenUSD overlay (tools/build-usd-nopy.ps1) ..."
    $saved = @{}
    foreach ($name in @('WORKDIR', 'PREFIX', 'LIBDIR_OVERLAY', 'BLENDER_LIBDIR', 'PATCHDIR', 'JOBS', 'USD_TARBALL')) {
        $saved[$name] = [Environment]::GetEnvironmentVariable($name)
    }
    try {
        [Environment]::SetEnvironmentVariable('WORKDIR', $usdWork)
        [Environment]::SetEnvironmentVariable('PREFIX', $null)
        [Environment]::SetEnvironmentVariable('LIBDIR_OVERLAY', $usdOverlay)
        [Environment]::SetEnvironmentVariable('BLENDER_LIBDIR', $libs)
        [Environment]::SetEnvironmentVariable('PATCHDIR', (Join-Path $src 'build_files\build_environment\patches'))
        [Environment]::SetEnvironmentVariable('JOBS', "$Jobs")
        & (Join-Path $PSScriptRoot 'build-usd-nopy.ps1')
    } finally {
        foreach ($name in $saved.Keys) {
            $value = $saved[$name]
            if ([string]::IsNullOrEmpty($value)) { [Environment]::SetEnvironmentVariable($name, $null) }
            else { [Environment]::SetEnvironmentVariable($name, $value) }
        }
    }
    # The builder wrote the overlay the library links against. Refuse to run CMake unless the
    # Python-free USD is actually there: a missing or stale overlay must not fall through into a
    # build against stock (Python-linked) USD.
    $overlayUsd = Join-Path $usdOverlay 'usd\lib\usd_ms.dll'
    if (-not (Test-Path -LiteralPath $overlayUsd -PathType Leaf)) { throw "build-usd-nopy.ps1 left no usd_ms.dll at $overlayUsd" }
    if (-not (Test-PeImage $overlayUsd)) { throw "$overlayUsd is empty or not a PE image" }
    $remaining = Get-PythonEvidence $overlayUsd
    if ($remaining.Count -gt 0) { throw ("the overlay USD still carries Python: " + ($remaining -join '; ')) }
    $libs = $usdOverlay
    Write-Host "USD overlay: $libs"
}

# The patch hash is built into the library (ba_lib_patch() reports it), so it is computed here,
# after the shim patch above is known to be the one the tree carries.
$hash = (Get-FileHash -LiteralPath $patch -Algorithm SHA256).Hash.ToLowerInvariant()

# BAKU_SCCACHE=1 (CI): Blender's own sccache switch (/Z7), without precompiled headers, which
# sccache cannot cache.
$cache = @()
if ($env:BAKU_SCCACHE -eq '1') { $cache = @('-DWITH_WINDOWS_SCCACHE=ON', '-DWITH_COMPILER_PRECOMPILED_HEADERS=OFF') }
$configure = @(
    '-S', $src, '-B', $build, '-G', 'Ninja',
    '-C', "$src\build_files\cmake\config\blender_headless.cmake",
    '-DCMAKE_BUILD_TYPE=Release', "-DCMAKE_INSTALL_PREFIX=$prefix", "-DLIBDIR:PATH=$libs",
    '-DWITH_INSTALL_PORTABLE=ON', '-DWITH_BAKU_LIB=ON', "-DBAKU_LIB_PATCH=$hash",
    '-DWITH_HEADLESS=ON', '-DWITH_CODEC_FFMPEG=ON', '-DWITH_AUDASPACE=ON', '-DWITH_CODEC_SNDFILE=ON',
    # No CPython: the interpreter, its stdlib and its site-packages would all ship, and USD, the
    # glTF exporter's KTX bridge, Mantaflow and Freestyle are native without it.
    '-DWITH_PYTHON=OFF', '-DWITH_PYTHON_INSTALL=OFF', '-DWITH_CYCLES=ON',
    '-DWITH_MOD_FLUID=ON', '-DWITH_FREESTYLE=ON', '-DWITH_USD=ON', '-DWITH_HYDRA=OFF',
    '-DWITH_DRACO=OFF', '-DWITH_MESHOPTIMIZER=OFF', '-DWITH_KTX=ON',
    '-DWITH_CYCLES_DEVICE_HIP=OFF', '-DWITH_CYCLES_DEVICE_ONEAPI=OFF', '-DWITH_XR_OPENXR=OFF',
    '-DWITH_SDL=OFF', '-DWITH_BLENDER_THUMBNAILER=OFF', '-DWITH_CPU_CHECK=OFF',
    '-DWITH_VULKAN_BACKEND=ON', '-DWITH_OPENGL_BACKEND=OFF',
    '-DWITH_CYCLES_DEVICE_CUDA=ON', '-DWITH_CYCLES_DEVICE_OPTIX=ON', '-DWITH_CYCLES_CUDA_BINARIES=OFF',
    '-DWITH_CUDA_DYNLOAD=ON', "-DOPTIX_ROOT_DIR:PATH=$optix",
    '-DWITH_WINDOWS_BUNDLE_CRT=OFF', '-DWITH_WINDOWS_RELEASE_PDB=OFF'
) + $cache
Invoke-Checked cmake $configure
if ($ConfigureOnly) { return }
Invoke-Checked ninja @('-C', $build, '-j', $Jobs, 'install')

# MSVC's app-local redistributable, without Blender.exe's side-by-side manifest.
$crt = Join-Path $env:VCToolsRedistDir 'x64\Microsoft.VC143.CRT'
Copy-Item "$crt\*.dll" -Destination $prefix
foreach ($file in 'baku.dll','baku.lib','include\ba_shim.h','include\ba_shim_freestyle.h','msvcp140.dll','usd_ms.dll','bf_intern_ktx_bridge.dll') {
    if (!(Test-Path -LiteralPath "$prefix\$file" -PathType Leaf)) { throw "Missing $prefix\$file" }
}

# MaterialX libraries installed from a junctioned overlay may arrive as a directory symlink, which
# breaks PowerShell 5.1 Copy-Item -Recurse during release staging. Materialize a real directory.
$mxLibs = Join-Path $prefix 'materialx\libraries'
$mxItem = Get-Item -LiteralPath $mxLibs -Force -ErrorAction SilentlyContinue
if ($null -ne $mxItem -and ($mxItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
    $mxTarget = $mxItem.Target
    if ($mxTarget -is [array]) { $mxTarget = $mxTarget[0] }
    $mxTmp = "$mxLibs.real"
    if (Test-Path -LiteralPath $mxTmp) { Remove-Item -LiteralPath $mxTmp -Recurse -Force }
    Copy-Item -LiteralPath $mxTarget -Destination $mxTmp -Recurse -Force
    [System.IO.Directory]::Delete($mxLibs, $false)
    Move-Item -LiteralPath $mxTmp -Destination $mxLibs
}

# Blender installs every prebuilt OIDN backend. Match the Cycles devices enabled above: HIP and
# oneAPI need driver runtimes which the Windows build does not use.
function Remove-Bundled($Dir, [string[]]$Names) {
    if (!(Test-Path -LiteralPath $Dir -PathType Container)) { return }
    Get-ChildItem -LiteralPath $Dir -Force | Where-Object {
        foreach ($pattern in $Names) { if ($_.Name -like $pattern) { return $true } }
    } | Remove-Item -Recurse -Force
}
Remove-Bundled $prefix @('OpenImageDenoise_device_hip.dll', 'OpenImageDenoise_device_sycl.dll')

# OpenUSD's schema-codegen templates are for usdGenSchema, a Python tool this package does not
# ship: the plugin data the library needs does not include them. This is part of the install, not
# of the gate: the gate itself (including BAKU_SCAN_ONLY=1) only ever reads the install.
foreach ($templates in @("$prefix\usd\usd\resources\codegenTemplates", "$prefix\lib\usd\usd\resources\codegenTemplates")) {
    if (Test-Path -LiteralPath $templates) { Remove-Item -LiteralPath $templates -Recurse -Force }
}

# Keep the verified stock build for parity tests; install only its CUDA and OptiX kernels.
$patterns = 'kernel_sm_*.cubin.zst','kernel_compute_*.ptx.zst','kernel_optix*.ptx.zst'
$relative = '5.4/scripts/addons_core/cycles/lib'
$portable = Location-Or $env:PORTABLE_BLENDER_DIR "$root\blender-portable-19b49268ac05"
if (!$env:PORTABLE_BLENDER_DIR -and !(Test-Path "$portable/blender.exe")) {
    $zip = Join-Path $build 'blender-5.4.0-windows-x64.zip'
    try {
        Invoke-Checked curl.exe @('-fsSL', '--retry', '3', '-o', $zip,
            'https://cdn.builder.blender.org/download/daily/blender-5.4.0-alpha+main.19b49268ac05-windows.amd64-release.zip')
        if ((Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash -ne 'c277c3086a1681ae5d065253a942c0a779a21335622a81cc0b52430efbf38bb2') {
            throw 'Blender Windows distribution checksum mismatch'
        }
        New-Item -ItemType Directory -Force -Path $portable | Out-Null
        Invoke-Checked tar.exe @('-xf', $zip, '-C', $portable, '--strip-components', '1')
    } finally {
        if (Test-Path -LiteralPath $zip) { Remove-Item -LiteralPath $zip }
    }
}
New-Item -ItemType Directory -Force -Path "$prefix/$relative" | Out-Null
foreach ($pattern in $patterns) {
    $files = Get-ChildItem -LiteralPath "$portable/$relative" -File -Filter $pattern
    if (!$files) { throw "Missing Cycles kernels: $portable/$relative/$pattern" }
    $files | Copy-Item -Destination "$prefix/$relative"
}

$header = (Get-Content -Raw -LiteralPath "$prefix\include\ba_shim.h") + "`n" +
    (Get-Content -Raw -LiteralPath "$prefix\include\ba_shim_freestyle.h")
$expected = [regex]::Matches($header, '(?m)^BA_API[^\r\n(]*\b(ba_\w+)\(') | ForEach-Object { $_.Groups[1].Value }
$symbols = Invoke-Checked dumpbin.exe @('/nologo', '/exports', "$prefix\baku.dll")
$exported = foreach ($line in $symbols) {
    if ($line -match '\s(ba_\w+)\s*$') { $Matches[1] }
}
if (!$expected -or !$exported) { throw 'Missing Baku ABI' }
$diff = Compare-Object $expected $exported
if ($diff) { throw "DLL/header ABI mismatch: $($diff | Out-String)" }

# The package must carry no CPython: interpreter DLL, boost::python export, or Python source file.
Test-NoPythonInstall $prefix
Write-Host "Installed $prefix\baku.dll ($($expected.Count) ba_* exports); patch $hash"