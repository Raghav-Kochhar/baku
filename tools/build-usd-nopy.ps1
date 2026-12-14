#Requires -Version 5.1
<#
.SYNOPSIS
Builds a Python-, GL-, Vulkan- and Metal-free OpenUSD 26.08 (usd_ms.dll) for Baku on Windows x64.

.DESCRIPTION
Blender 5.3 ships a Python-, GL- and Vulkan-enabled USD in its dependency tree. A no-Python Baku
needs neither (and must not carry) python3*.dll, boost::python, OPENGL32.dll or vulkan-1.dll, and
it must not require an interpreter at build or run time. This script rebuilds USD 26.08 from the
same pinned upstream tarball, with the same Blender patches, the same internal namespace
(pxrBlender_v26_08), the same compiler (MSVC 19.4x, /MD) and the same dependency tree as Blender's
Windows build, with every optional backend that pulls in Python, GL, Vulkan or Metal disabled.

It is the Windows counterpart of tools/build-usd-nopy.sh and mirrors it step for step: overlay,
prepared source, configure, build, install, verify. Only the parts that are platform-specific by
nature differ (junctions instead of symlinks, dumpbin instead of nm/readelf/otool, no RPATH).

Result (the ABI surface of Blender's USD, so both can coexist in one process because the internal
namespace is distinct):

    $WorkDir\install\lib\usd_ms.dll                    the monolithic library
    $WorkDir\install\lib\usd_ms.lib                    its import library
    $WorkDir\install\include\pxr\...                   headers (namespace-rewritten)
    $WorkDir\install\lib\usd\*\plugInfo.json           plugin descriptors
    $WorkDir\install\plugin\...                        plugin registry

The build uses an *overlay* dependency directory whose entries are junctions to every subdirectory
of Blender's read-only lib dir except `usd`, which points at this build's install prefix. Nothing in
Blender's tree is written to.

.PARAMETER Clean
Remove the extracted source tree and the CMake build tree first.

.PARAMETER NoVerify
Report verification failures as warnings instead of failing the script.

.PARAMETER ConfigureOnly
Stop after CMake configure (used to check the option set without a full build).

.PARAMETER Jobs
Parallel compile jobs. Default: min(8, logical processors).

.NOTES
Environment (explicit paths are never guessed; see the fallbacks below):
  USD_TARBALL      upstream tarball. Default: $WorkDir\usd-v26.08.tar.gz, then
                   $HOME\work\no-python\usd-v26.08.tar.gz; otherwise fetched from GitHub. Its
                   SHA-256 is pinned below and checked before any archive is extracted.
  BLENDER_LIBDIR   Blender 5.3 prebuilt deps (read only), e.g. C:\Users\me\bl. BASE_LIBDIR is
                   accepted as an alias. An explicit path that is not a complete lib dir fails
                   immediately instead of falling back to another tree.
  BLENDER_SRC      Blender source tree, used to find the USD patches when PATCHDIR is not set.
  PATCHDIR         Blender's build_files\build_environment\patches (required: USD must be built
                   without Boost, exactly like Blender's copy).
  WORKDIR          build root. Default: $HOME\work\no-python\usd-nopy.
  PREFIX           install prefix. Default: $WorkDir\install.
  LIBDIR_OVERLAY   drop-in lib dir with `usd` -> $PREFIX. OVERLAY_DIR is accepted as an alias.
                   Default: <parent of WORKDIR>\libdir-nopy-windows_x64.
  JOBS             parallel compile jobs (same as -Jobs).

Reproducibility notes:
  * Source is the pristine Pixar tarball, verified against the pinned SHA-256 before it is
    extracted; patched with the same seven patches Blender applies, in the same order, including
    Blender's removal of vk_mem_alloc.h after usd_no_vulkan_sdk.diff.
  * Build type Release with the exact MSVC flags Blender's build environment uses for
    lib\windows_x64 (/MD, /O2 /Ob2 /DNDEBUG, PLATFORM_WINDOWS, PSAPI, tinyformat), C++20,
    monolithic, shared.
  * The full cmake command line is echoed and stored in $WorkDir\build-report.txt.

Known upstream behaviour (USD 26.08, not a bug in this recipe): with GL, Metal and Vulkan all OFF,
USD sets PXR_BUILD_GPU_SUPPORT=OFF (cmake\defaults\Options.cmake), and two plugins return early on
that: pxr\imaging\plugin\hioOiio and pxr\imaging\hioOpenVDB. PXR_BUILD_OPENIMAGEIO_PLUGIN=ON and
PXR_ENABLE_OPENVDB_SUPPORT=ON are still passed (they keep the option set identical to Blender's
USD), but in a GPU-free build neither file-format plugin is produced. Blender's own GL-free spike
has exactly the same content.

Using the result:
  CMake:  set(CMAKE_PREFIX_PATH "$PREFIX;$BLENDER_LIBDIR\tbb;$BLENDER_LIBDIR\imath;$BLENDER_LIBDIR\MaterialX")
          find_package(pxr REQUIRED)
          target_link_libraries(app PRIVATE usd_ms)
  Runtime: usd_ms.dll depends only on its Blender siblings (tbb12.dll, MaterialX*.dll) plus the
          MSVC runtime; Windows resolves them from the directory holding the executable, so ship
          usd_ms.dll beside the binary that loads it.
#>
[CmdletBinding()]
param(
    [switch] $Clean,
    [switch] $NoVerify,
    [switch] $ConfigureOnly,
    [int] $Jobs = 0
)

$ErrorActionPreference = 'Stop'

function Write-Step([string] $Message) {
    Write-Host ("[{0}] {1}" -f (Get-Date -Format 'HH:mm:ss'), $Message)
}
function Write-Note([string] $Message) {
    Write-Host ("[{0}] warning: {1}" -f (Get-Date -Format 'HH:mm:ss'), $Message)
}
function Stop-Build([string] $Message) {
    throw "build-usd-nopy: $Message"
}

# ---------------------------------------------------------------------------
# constants: the same version, tarball, patches and namespace as build-usd-nopy.sh
# ---------------------------------------------------------------------------
$UsdVersion = '26.08'
# SHA-256 of https://github.com/PixarAnimationStudios/OpenUSD/archive/v26.08.tar.gz (the tarball
# Blender 5.3 builds from; its MD5 is 333b9530b83bf74036af45d25bdaa4a0). Checked before ANY cached
# or freshly downloaded archive is extracted: a different source can change hunk counts or the ABI.
$UsdSha256 = '4bccbb95cddda1dbeef2f74a08b9456352f2aa91bfd4578c0c613009c7950149'
$UsdUri = "https://github.com/PixarAnimationStudios/OpenUSD/archive/v$UsdVersion.tar.gz"
# pxrBlender_v26_08: identical to Blender's USD_NAMESPACE
# (build_files\build_environment\cmake\usd.cmake).
$UsdNamespace = 'pxrBlender_v' + ($UsdVersion -replace '\.', '_')

# Blender 5.3 applies these to USD 26.08 in exactly this order (usd.cmake, PATCH_COMMAND).
$Patches = @(
    'usd.diff',
    'usd_core_profile.diff',
    'usd_ctor.diff',
    'usd_noboost.diff',
    'usd_no_vulkan_sdk.diff',
    'usd_storm_vulkan.diff',
    'usd_vulkan_headless_3931.diff'
)
# usd.cmake deletes this header right after usd_no_vulkan_sdk.diff: the Vulkan patches only empty it and
# an empty file would shadow the real vma header.
$RemoveAfterPatch = @{ 'usd_no_vulkan_sdk.diff' = 'pxr/imaging/hgiVulkan/vk_mem_alloc.h' }

$PlatformLibs = 'windows_x64'

# The exact MSVC Release flags from Blender's build_files\build_environment\cmake\options.cmake
# (COMMON_MSVC_FLAGS plus the WIN32 C/CXX release lines), so the library has the same runtime,
# optimisation level and the same PLATFORM_WINDOWS / PSAPI / tinyformat definitions as Blender's.
$CommonMsvcFlags = '/Wv:18 /bigobj /experimental:deterministic /utf-8 /arch:SSE4.2 /cgthreads1'
$CFlagsRelease = "/MD $CommonMsvcFlags /O2 /Ob2 /DNDEBUG /DPSAPI_VERSION=2 /DTINYFORMAT_ALLOW_WCHAR_STRINGS"
$CxxFlagsRelease = "/MD $CommonMsvcFlags /D_SILENCE_ALL_CXX17_DEPRECATION_WARNINGS /O2 /Ob2 /D NDEBUG /D PLATFORM_WINDOWS /DPSAPI_VERSION=2 /DTINYFORMAT_ALLOW_WCHAR_STRINGS"
# usd.cmake: OIIO and OSL are statically linked for us, but USD doesn't know.
$CxxFlags = '/DOIIO_STATIC_DEFINE /DOSL_STATIC_DEFINE'

# ---------------------------------------------------------------------------
# helpers
# ---------------------------------------------------------------------------
function Resolve-PathArgument([string] $Path) {
    return $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Path)
}

function Get-RealPath([string] $Path) {
    $full = [IO.Path]::GetFullPath($Path)
    if ($full.Length -gt 3 -and $full.EndsWith('\')) { $full = $full.Substring(0, $full.Length - 1) }
    return $full
}

function Get-FileSha256([string] $Path) {
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Get-TextSha256([string] $Text) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $bytes = [System.Text.Encoding]::UTF8.GetBytes($Text)
        $hash = $sha.ComputeHash($bytes)
        return -join ($hash | ForEach-Object { $_.ToString('x2') })
    }
    finally {
        $sha.Dispose()
    }
}

# A PE image is a non-empty regular file with an MZ header whose e_lfanew points at a PE\0\0
# signature. A zero-byte or text file with the right name is not one, and the gate below refuses it.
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
    }
    finally {
        $stream.Dispose()
    }
}

function Invoke-Dumpbin([string] $Argument, [string] $Path) {
    # dumpbin takes /dependents and /exports with the slash; a bare word is read as an input file
    # and fails with LNK1181 ("cannot open input file 'dependents'").
    $output = & dumpbin.exe /nologo "/$Argument" $Path 2>&1
    if ($LASTEXITCODE -ne 0) {
        Stop-Build "dumpbin /$Argument failed on $Path (exit $LASTEXITCODE)"
    }
    return $output
}

# The DLLs the loader imports by name (the import table and the delay-load table).
function Get-PeDependents([string] $Path) {
    $lines = Invoke-Dumpbin 'dependents' $Path
    $names = New-Object System.Collections.Generic.List[string]
    foreach ($line in $lines) {
        $text = ([string] $line).Trim()
        if ($text -match '^Dump of file') { continue }
        if ($text -match '^(.+\.dll)$') {
            $name = $Matches[1]
            if ($name -match '[\\/]') {
                $name = $name.Substring($name.LastIndexOfAny([char[]] @('\', '/')) + 1)
            }
            $names.Add($name)
        }
    }
    return , $names
}

# The exported names of a PE image. With a 23548-entry export table (usd_ms.dll) this is the only
# affordable way to look for CPython and boost::python: nothing is ever demangled.
function Get-PeExports([string] $Path) {
    $lines = Invoke-Dumpbin 'exports' $Path
    $names = New-Object System.Collections.Generic.List[string]
    foreach ($line in $lines) {
        $text = [string] $line
        if ($text -match '^\s+\d+\s+[0-9A-Fa-f]+\s+[0-9A-Fa-f]+\s+(\S+)\s*$') {
            $names.Add($Matches[1])
        }
    }
    return , $names
}

# A CPython or boost::python export. MSVC mangles a boost::python symbol as
# ?arg_to_python_base@...@python@pxr_boost@... (hence @python@, plus boost.*python for the Itanium
# form), and the CPython C API keeps its C linkage and is exported undecorated (Py_Initialize,
# PyObject_*, PyInit_*); BPY_* is Blender's. Neither a bare `python` substring nor a bare `py_` is
# used: they flag USD's own Python-free ABI stubs (TfPyObjWrapper, VtValue::_GetPythonObject) and
# GARCH_GL_ARB_copy_buffer, which a build that imports no Python at all still carries.
$PyExportPattern = '(?i)^(Py_|_Py[A-Z_]|PyObject|PyInit_|PyType_|PyLong_|PyErr_|PyGIL|BPY_)|@python@|boost.*python'
$PyDependentPattern = '(?i)^python[0-9]*\.dll$'

function Get-PythonEvidence([string] $Path) {
    $evidence = New-Object System.Collections.Generic.List[string]
    $leaf = Split-Path -Leaf $Path
    foreach ($dependent in (Get-PeDependents $Path)) {
        if ($dependent -match $PyDependentPattern) {
            $evidence.Add("$leaf imports $dependent")
        }
    }
    $hits = New-Object System.Collections.Generic.List[string]
    foreach ($export in (Get-PeExports $Path)) {
        if ($export -match $PyExportPattern) { $hits.Add($export) }
    }
    if ($hits.Count -gt 0) {
        $sample = ($hits | Select-Object -First 3) -join ', '
        $evidence.Add(("{0} exports {1} CPython/boost::python symbol(s): {2}" -f $leaf, $hits.Count, $sample))
    }
    return , $evidence
}

# ---------------------------------------------------------------------------
# platform
# ---------------------------------------------------------------------------
if ([Environment]::OSVersion.Platform -ne [System.PlatformID]::Win32NT) {
    Stop-Build 'this script builds on Windows x64 only (use tools/build-usd-nopy.sh elsewhere)'
}
if (-not [Environment]::Is64BitOperatingSystem) { Stop-Build '64-bit Windows is required' }
if ([System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ne 'X64') {
    Stop-Build ("x64 Windows is required, this is {0}" -f [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture)
}

# Import the VS 2022 x64 toolchain (cl, link, dumpbin, cmake, ninja) into this process.
$msvc = Join-Path $PSScriptRoot 'msvc.ps1'
if (-not (Test-Path -LiteralPath $msvc -PathType Leaf)) { Stop-Build "missing $msvc" }
. $msvc
foreach ($tool in @('cmake.exe', 'ninja.exe', 'dumpbin.exe', 'tar.exe')) {
    if (-not (Get-Command $tool -ErrorAction SilentlyContinue)) {
        Stop-Build "$tool not found after importing the MSVC environment (install VS 2022 C++ x64 Build Tools with CMake and Ninja)"
    }
}

# ---------------------------------------------------------------------------
# directories
# ---------------------------------------------------------------------------
if ($env:WORKDIR) { $WorkDir = Resolve-PathArgument $env:WORKDIR }
else { $WorkDir = Join-Path $HOME 'work\no-python\usd-nopy' }
$WorkDir = Get-RealPath $WorkDir
New-Item -ItemType Directory -Force -Path $WorkDir | Out-Null
if ($env:PREFIX) { $Prefix = Get-RealPath (Resolve-PathArgument $env:PREFIX) }
else { $Prefix = Join-Path $WorkDir 'install' }
$SrcDir = Join-Path $WorkDir 'src'
$BuildDir = Join-Path $WorkDir 'build'
if ($env:LIBDIR_OVERLAY) { $OverlayArgument = $env:LIBDIR_OVERLAY }
elseif ($env:OVERLAY_DIR) { $OverlayArgument = $env:OVERLAY_DIR }
else { $OverlayArgument = Join-Path (Split-Path -Parent $WorkDir) "libdir-nopy-$PlatformLibs" }
$Overlay = Get-RealPath (Resolve-PathArgument $OverlayArgument)
$Report = Join-Path $WorkDir 'build-report.txt'
if ($Jobs -lt 1) { $Jobs = [Math]::Min(8, [Environment]::ProcessorCount) }

# ---------------------------------------------------------------------------
# locate Blender's read-only dependency tree
# ---------------------------------------------------------------------------
# An explicit path is authoritative: it is checked for the subdirectories the CMake below reads.
# No other tree is tried when one was given, so a typo fails here instead of half way through a
# build against the wrong dependencies.
function Test-BlenderLibDir([string] $Dir) {
    if (-not (Test-Path -LiteralPath $Dir -PathType Container)) { return $false }
    foreach ($sub in @('openimageio', 'materialx', 'openvdb', 'tbb', 'imath')) {
        if (-not (Test-Path -LiteralPath (Join-Path $Dir $sub) -PathType Container)) { return $false }
    }
    return $true
}

$explicitLibDir = if ($env:BLENDER_LIBDIR) { $env:BLENDER_LIBDIR } else { $env:BASE_LIBDIR }
if ($explicitLibDir) {
    $candidate = Resolve-PathArgument $explicitLibDir
    if (-not (Test-Path -LiteralPath $candidate -PathType Container)) {
        Stop-Build "BLENDER_LIBDIR/BASE_LIBDIR is not a directory: $candidate"
    }
    if (-not (Test-BlenderLibDir $candidate)) {
        Stop-Build ("incomplete Blender lib dir {0}: expected openimageio\, MaterialX\, openvdb\, tbb\ and imath\ inside it (pass BLENDER_LIBDIR=<blender source>\lib\windows_x64)" -f $candidate)
    }
    $BlenderLibDir = Get-RealPath $candidate
}
else {
    $BlenderLibDir = $null
    foreach ($candidate in @(
            (Join-Path $HOME 'src\blender\lib\windows_x64'),
            (Join-Path $HOME 'bl'),
            (Join-Path $HOME 'src\lib\windows_x64'),
            (Join-Path $HOME 'work\blender\lib\windows_x64'))) {
        if (Test-BlenderLibDir $candidate) { $BlenderLibDir = Get-RealPath $candidate; break }
    }
    if (-not $BlenderLibDir) { Stop-Build 'cannot find Blender''s lib\windows_x64 (set BLENDER_LIBDIR)' }
}

# USD must be built without Boost: none ships in Blender's Windows lib dir, and usd_noboost.diff is
# what removes the requirement. Without the patch dir there is no build.
$PatchDir = $null
if ($env:PATCHDIR) {
    $candidate = Resolve-PathArgument $env:PATCHDIR
    if (-not (Test-Path -LiteralPath (Join-Path $candidate 'usd_noboost.diff') -PathType Leaf)) {
        Stop-Build "PATCHDIR=$candidate does not contain usd_noboost.diff"
    }
    $PatchDir = Get-RealPath $candidate
}
else {
    $candidates = New-Object System.Collections.Generic.List[string]
    if ($env:BLENDER_SRC) {
        $candidates.Add((Join-Path (Resolve-PathArgument $env:BLENDER_SRC) 'build_files\build_environment\patches'))
    }
    $candidates.Add((Join-Path $HOME 'bs\build_files\build_environment\patches'))
    $candidates.Add((Join-Path $HOME 'src\blender\build_files\build_environment\patches'))
    foreach ($candidate in $candidates) {
        if (Test-Path -LiteralPath (Join-Path $candidate 'usd_noboost.diff') -PathType Leaf) {
            $PatchDir = Get-RealPath $candidate
            break
        }
    }
    if (-not $PatchDir) { Stop-Build 'Blender''s USD patches not found (set PATCHDIR or BLENDER_SRC)' }
}

# ---------------------------------------------------------------------------
# the prepared-source input identity
# ---------------------------------------------------------------------------
# Everything that can change the prepared tree goes into the marker: the script itself, the pinned
# tarball, every Blender patch, the platform and the ABI namespace. A stale marker then re-prepares
# instead of reusing a tree that no longer matches the recipe.
$patchSignature = ''
foreach ($patch in $Patches) {
    $patchPath = Join-Path $PatchDir $patch
    if (-not (Test-Path -LiteralPath $patchPath -PathType Leaf)) { Stop-Build "missing patch: $patchPath" }
    $patchSignature += " $patch=$(Get-FileSha256 $patchPath)"
}
$inputsSha256 = Get-TextSha256 (@(
        "usd_version=$UsdVersion",
        "usd_sha256=$UsdSha256",
        "platform=windows/$PlatformLibs",
        "namespace=$UsdNamespace",
        "script=$(Get-FileSha256 $PSCommandPath)",
        "patches=$patchSignature") -join "`n")
$marker = Join-Path $SrcDir '.usd-nopy-prepared'

function Get-MarkerValue([string] $Key) {
    if (-not (Test-Path -LiteralPath $marker -PathType Leaf)) { return $null }
    foreach ($line in (Get-Content -LiteralPath $marker)) {
        if ($line.StartsWith("$Key=")) { return $line.Substring($Key.Length + 1) }
    }
    return $null
}

function Test-PreparedSource {
    if (-not (Test-Path -LiteralPath $marker -PathType Leaf)) { return $false }
    if (-not (Test-Path -LiteralPath (Join-Path $SrcDir 'pxr') -PathType Container)) {
        Write-Note "marker present but $SrcDir\pxr is missing: re-preparing"
        return $false
    }
    $recorded = Get-MarkerValue 'inputs_sha256'
    if (-not $recorded) { Write-Note 'marker has no inputs_sha256: re-preparing'; return $false }
    if ($recorded -ne $inputsSha256) {
        Write-Note 'prepared source inputs changed (script, patches, tarball, platform or namespace): re-preparing'
        return $false
    }
    return $true
}

# ---------------------------------------------------------------------------
# locate the source tarball: verify what we have, never re-download it
# ---------------------------------------------------------------------------
function Assert-Tarball([string] $Path) {
    $actual = Get-FileSha256 $Path
    if ($actual -ne $UsdSha256) {
        Stop-Build "OpenUSD tarball $Path has SHA-256 $actual, expected ${UsdSha256}: remove it and rerun to download the verified archive"
    }
}

function Resolve-Tarball {
    $resolved = $null
    if ($env:USD_TARBALL) {
        $resolved = Resolve-PathArgument $env:USD_TARBALL
        if (-not (Test-Path -LiteralPath $resolved -PathType Leaf)) {
            Stop-Build "USD_TARBALL is not a regular file: $resolved"
        }
    }
    else {
        foreach ($candidate in @(
                (Join-Path $WorkDir "usd-v$UsdVersion.tar.gz"),
                (Join-Path $HOME "work\no-python\usd-v$UsdVersion.tar.gz"))) {
            if (Test-Path -LiteralPath $candidate -PathType Leaf) { $resolved = $candidate; break }
        }
    }
    if (-not $resolved -or -not (Test-Path -LiteralPath $resolved -PathType Leaf)) {
        $resolved = Join-Path $WorkDir "usd-v$UsdVersion.tar.gz"
        $partial = "$resolved.part"
        Write-Step "downloading $UsdUri"
        & curl.exe -fL --retry 3 -o $partial $UsdUri
        if ($LASTEXITCODE -ne 0) { Stop-Build "curl failed to download $UsdUri (exit $LASTEXITCODE)" }
        Move-Item -LiteralPath $partial -Destination $resolved -Force
    }
    Assert-Tarball $resolved
    return $resolved
}

# ---------------------------------------------------------------------------
# overlay and patch helpers
# ---------------------------------------------------------------------------
function Get-PatchTool {
    # Prefer Git for Windows: Strawberry Perl's patch 2.5.9 on the CI PATH crashes on usd.diff.
    $candidates = @()
    if ($env:ProgramFiles) { $candidates += (Join-Path $env:ProgramFiles 'Git\usr\bin\patch.exe') }
    if (${env:ProgramFiles(x86)}) { $candidates += (Join-Path ${env:ProgramFiles(x86)} 'Git\usr\bin\patch.exe') }
    foreach ($candidate in $candidates) {
        if (Test-Path -LiteralPath $candidate -PathType Leaf) { return $candidate }
    }
    $command = Get-Command patch.exe -ErrorAction SilentlyContinue
    if ($command) { return $command.Source }
    Stop-Build 'patch.exe not found (install Git for Windows, or put GNU patch on PATH)'
}

function Set-OverlayLink([string] $LinkPath, [string] $Target) {
    # A junction is a directory reparse point: it needs no administrator rights, unlike a symlink,
    # and it is what makes the overlay a drop-in lib dir without copying Blender's tree.
    if (Test-Path -LiteralPath $LinkPath) {
        $item = Get-Item -LiteralPath $LinkPath -Force
        if ($null -ne $item.LinkType) {
            $current = @($item.Target)[0] -replace '^(\\\?\?\\|\\\\\?\\)', ''
            if ($current -and -not [IO.Path]::IsPathRooted($current)) {
                $current = Join-Path (Split-Path -Parent $LinkPath) $current
            }
            if ($current -and ((Get-RealPath $current) -eq (Get-RealPath $Target))) { return }
            # Delete the reparse point itself; never recurse into what it points at.
            [IO.Directory]::Delete((Get-RealPath $LinkPath))
        }
        else {
            Stop-Build "$LinkPath exists and is not a junction; refusing to replace a real directory"
        }
    }
    New-Item -ItemType Junction -Path $LinkPath -Target $Target | Out-Null
}

Write-Step "platform       : windows ($PlatformLibs)"
Write-Step "blender libdir : $BlenderLibDir"
Write-Step "patches        : $PatchDir"
Write-Step "workdir        : $WorkDir"
Write-Step "prefix         : $Prefix"
Write-Step "jobs           : $Jobs"
Write-Step "namespace      : $UsdNamespace"
Write-Step "libdir overlay : $Overlay"

# ---------------------------------------------------------------------------
# 1/6. overlay dependency dir: every Blender dep as a junction, `usd` -> our install
# ---------------------------------------------------------------------------
Write-Step "step 1/6: overlay libdir $Overlay"
New-Item -ItemType Directory -Force -Path $Overlay | Out-Null
New-Item -ItemType Directory -Force -Path $Prefix | Out-Null

# MaterialX's package config insists that <prefix>\resources exists (set_and_check, unconditionally).
# Blender's build environment harvests resources\README.md for exactly that reason ("We do not need
# anything from the resources folder, but the MaterialX config..." in materialx.cmake), but the
# packaged lib\windows_x64 lost it, so a rebuild against it stops in find_package(MaterialX). When
# that is the case, the overlay presents MaterialX as a directory of junctions to Blender's
# subdirectories plus that README, and the CMake below points MaterialX_DIR at it. Nothing in
# Blender's tree is written to, and the block is idempotent: it owns exactly that one path.
$blenderMaterialX = Get-ChildItem -LiteralPath $BlenderLibDir -Force -Directory |
    Where-Object { $_.Name -ieq 'materialx' } | Select-Object -First 1
$materialXNeedsStub = ($null -ne $blenderMaterialX) -and
    -not (Test-Path -LiteralPath (Join-Path $blenderMaterialX.FullName 'resources'))
$MaterialXRoot = Join-Path $Overlay 'MaterialX'

foreach ($entry in (Get-ChildItem -LiteralPath $BlenderLibDir -Force -Directory)) {
    if ($entry.Name -ieq 'usd') { continue }
    # MaterialX is the one entry the block below may own; skip it here so the two never collide.
    if ($materialXNeedsStub -and $entry.Name -ieq 'materialx') { continue }
    Set-OverlayLink (Join-Path $Overlay $entry.Name) $entry.FullName
}

if ($materialXNeedsStub) {
    Write-Step "  MaterialX: presenting $($blenderMaterialX.FullName) with resources\README.md (its package config requires it)"
    if (Test-Path -LiteralPath $MaterialXRoot) {
        $item = Get-Item -LiteralPath $MaterialXRoot -Force
        if ($null -ne $item.LinkType) {
            [IO.Directory]::Delete((Get-RealPath $MaterialXRoot))
        }
        elseif (-not (Test-Path -LiteralPath (Join-Path $MaterialXRoot 'resources\README.md') -PathType Leaf)) {
            # A real directory that holds no README this script writes is someone else's: leave it.
            Stop-Build "$MaterialXRoot exists and is not a junction or this script's MaterialX prefix; refusing to replace it"
        }
    }
    New-Item -ItemType Directory -Force -Path $MaterialXRoot | Out-Null
    foreach ($child in (Get-ChildItem -LiteralPath $blenderMaterialX.FullName -Force)) {
        if ($child.Name -ieq 'resources') { continue }
        Set-OverlayLink (Join-Path $MaterialXRoot $child.Name) $child.FullName
    }
    $resources = Join-Path $MaterialXRoot 'resources'
    New-Item -ItemType Directory -Force -Path $resources | Out-Null
    Set-Content -LiteralPath (Join-Path $resources 'README.md') -Encoding ASCII -Value @(
        '# MaterialX resources (placeholder)'
        ''
        'MaterialXConfig.cmake requires this directory to exist (set_and_check) even though OpenUSD'
        'reads nothing from it. Blender''s build environment harvests this same README for the same'
        'reason; the packaged lib\windows_x64 omits it. Created by tools/build-usd-nopy.ps1 in the'
        'libdir overlay, never in Blender''s tree.'
    )
}

Set-OverlayLink (Join-Path $Overlay 'usd') $Prefix

# ---------------------------------------------------------------------------
# 2/6. source tree + Blender patches
# ---------------------------------------------------------------------------
if ($Clean) {
    Write-Step "removing $SrcDir and $BuildDir (-Clean)"
    foreach ($dir in @($SrcDir, $BuildDir)) {
        if (Test-Path -LiteralPath $dir) { Remove-Item -LiteralPath $dir -Recurse -Force }
    }
}

$Tarball = $null
if (Test-PreparedSource) {
    Write-Step ("step 2/6: reusing prepared source tree {0} (inputs {1})" -f $SrcDir, $inputsSha256.Substring(0, 16))
    $Tarball = Get-MarkerValue 'tarball'
}
else {
    $Tarball = Resolve-Tarball
    Write-Step "step 2/6: extracting $Tarball -> $SrcDir"
    if (Test-Path -LiteralPath $SrcDir) { Remove-Item -LiteralPath $SrcDir -Recurse -Force }
    New-Item -ItemType Directory -Force -Path $SrcDir | Out-Null
    & tar.exe -xzf $Tarball -C $SrcDir --strip-components 1
    if ($LASTEXITCODE -ne 0) { Stop-Build "tar.exe failed to extract $Tarball (exit $LASTEXITCODE)" }

    # The archive is the pinned, verified upstream tree, so every patch must apply cleanly: a
    # reject is fatal rather than "already applied" or ignored.
    $patchTool = Get-PatchTool
    foreach ($patch in $Patches) {
        $patchPath = Join-Path $PatchDir $patch
        Write-Step "  patch -p1 < $patch"
        & $patchTool -p1 -d $SrcDir --batch --no-backup-if-mismatch --input $patchPath
        if ($LASTEXITCODE -ne 0) {
            Stop-Build "patch $patch did not apply to the verified OpenUSD $UsdVersion source tree (see the .rej files under $SrcDir)"
        }
        $remove = $RemoveAfterPatch[$patch]
        if ($remove) {
            $removed = Join-Path $SrcDir $remove
            if (Test-Path -LiteralPath $removed) { Remove-Item -LiteralPath $removed -Force }
        }
    }
    $rejected = Get-ChildItem -LiteralPath $SrcDir -Recurse -Filter '*.rej' -File -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if ($rejected) { Stop-Build "patch left a reject file: $($rejected.FullName)" }

    @(
        "inputs_sha256=$inputsSha256",
        "tarball=$Tarball",
        "tarball_sha256=$UsdSha256",
        "patches=$patchSignature") | Set-Content -LiteralPath $marker -Encoding ASCII
}

# ---------------------------------------------------------------------------
# 2b/6. install RPATH: not applicable on Windows
# ---------------------------------------------------------------------------
# build-usd-nopy.sh rewrites cmake/macros/Private.cmake so the installed ELF/Mach-O image carries
# only $ORIGIN/@loader_path. Windows has no RPATH: the loader searches the directory of the
# executable that loaded the DLL, which is why the release ships usd_ms.dll beside baku.dll. The
# source tree is left exactly as Blender's patches leave it, like Blender's own Windows build.
Write-Step 'step 2b/6: no RPATH edit on Windows (the loader searches the executable directory)'

# ---------------------------------------------------------------------------
# 3/6. configure
# ---------------------------------------------------------------------------
$arguments = @(
    '-G', 'Ninja',
    '-Wno-dev',
    '-DCMAKE_BUILD_TYPE=Release',
    "-DCMAKE_C_FLAGS_RELEASE=$CFlagsRelease",
    "-DCMAKE_CXX_FLAGS_RELEASE=$CxxFlagsRelease",
    '-DCMAKE_CXX_STANDARD=20',
    "-DCMAKE_INSTALL_PREFIX=$Prefix",
    "-DCMAKE_CXX_FLAGS=$CxxFlags",
    # usd.cmake: TBB's import library is not found by the linker otherwise.
    "-DCMAKE_SHARED_LINKER_FLAGS_INIT=/LIBPATH:$BlenderLibDir\tbb\lib",
    '-DBUILD_SHARED_LIBS=ON',
    '-DCMAKE_DEBUG_POSTFIX=_d',

    # ---- the point of this build -------------------------------------------
    '-DPXR_BUILD_MONOLITHIC=ON',
    '-DPXR_ENABLE_PYTHON_SUPPORT=OFF',
    '-DPXR_ENABLE_GL_SUPPORT=OFF',
    '-DPXR_ENABLE_VULKAN_SUPPORT=OFF',
    '-DPXR_ENABLE_METAL_SUPPORT=OFF',

    # ---- ABI: match Blender 5.3's bundled USD ------------------------------
    "-DPXR_SET_INTERNAL_NAMESPACE=$UsdNamespace",

    # ---- features we keep ---------------------------------------------------
    '-DPXR_ENABLE_MATERIALX_SUPPORT=ON',
    '-DPXR_ENABLE_OPENVDB_SUPPORT=ON',
    '-DPXR_BUILD_OPENIMAGEIO_PLUGIN=ON',
    '-DPXR_BUILD_IMAGING=ON',
    '-DPXR_BUILD_USD_IMAGING=ON',
    '-DPXR_BUILD_USD_VALIDATION=ON',

    # ---- features we drop ---------------------------------------------------
    '-DPXR_BUILD_TESTS=OFF',
    '-DPXR_BUILD_EXAMPLES=OFF',
    '-DPXR_BUILD_TUTORIALS=OFF',
    '-DPXR_BUILD_USDVIEW=OFF',
    '-DPXR_BUILD_USD_TOOLS=OFF',
    '-DPXR_BUILD_DOCUMENTATION=OFF',
    '-DPXR_BUILD_PYTHON_DOCUMENTATION=OFF',
    '-DPXR_BUILD_ALEMBIC_PLUGIN=OFF',
    '-DPXR_BUILD_DRACO_PLUGIN=OFF',
    '-DPXR_BUILD_EMBREE_PLUGIN=OFF',
    '-DPXR_BUILD_OPENCOLORIO_PLUGIN=OFF',
    '-DPXR_BUILD_PRMAN_PLUGIN=OFF',
    '-DPXR_ENABLE_HDF5_SUPPORT=OFF',
    '-DPXR_ENABLE_OSL_SUPPORT=OFF',
    '-DPXR_ENABLE_PTEX_SUPPORT=OFF',

    # ---- Blender's dependency tree (read only, via the overlay) ------------
    "-DOPENSUBDIV_ROOT_DIR=$BlenderLibDir\opensubdiv",
    "-DOpenSubdiv_ROOT_DIR=$BlenderLibDir\opensubdiv",
    "-DOpenImageIO_ROOT=$BlenderLibDir\openimageio",
    # The overlay's MaterialX prefix: Blender's packaged copy has no resources (see step 1/6), and
    # MaterialX_DIR pins the config this build uses so a stale CMakeCache cannot pick the other one.
    "-DMaterialX_ROOT=$Overlay\MaterialX",
    "-DMaterialX_DIR=$Overlay\MaterialX\lib\cmake\MaterialX",
    "-DOPENVDB_LOCATION=$BlenderLibDir\openvdb",
    "-DOPENEXR_LIBRARIES=$BlenderLibDir\imath\lib\Imath.lib",
    "-DOPENEXR_INCLUDE_DIR=$BlenderLibDir\imath\include",
    "-DImath_DIR=$BlenderLibDir\imath\lib\cmake\Imath",
    "-DTBB_DIR=$BlenderLibDir\tbb\lib\cmake\TBB",
    "-DTBB_INCLUDE_DIRS=$BlenderLibDir\tbb\include",
    "-DTBB_LIBRARIES=$BlenderLibDir\tbb\lib\tbb.lib",
    "-DTBB_LIBRARIES_DEBUG=$BlenderLibDir\tbb\lib\tbb.lib",
    "-DTBB_LIBRARIES_RELEASE=$BlenderLibDir\tbb\lib\tbb.lib"
)

$imathLib = Join-Path $BlenderLibDir 'imath\lib\Imath.lib'
if (-not (Test-Path -LiteralPath $imathLib -PathType Leaf)) { Stop-Build "missing $imathLib" }

Write-Step 'step 3/6: cmake configure'
New-Item -ItemType Directory -Force -Path $BuildDir | Out-Null
Write-Step ("  cmake {0} -S {1} -B {2}" -f ($arguments -join ' '), $SrcDir, $BuildDir)
& cmake.exe @arguments -S $SrcDir -B $BuildDir
if ($LASTEXITCODE -ne 0) { Stop-Build "cmake configure failed (exit $LASTEXITCODE)" }

if ($ConfigureOnly) {
    Write-Step '-ConfigureOnly: stopping after configure'
    return
}

# ---------------------------------------------------------------------------
# 4/6. build
# ---------------------------------------------------------------------------
Write-Step "step 4/6: build (-j$Jobs)"
$started = Get-Date
& cmake.exe --build $BuildDir --parallel $Jobs
if ($LASTEXITCODE -ne 0) { Stop-Build "cmake --build failed (exit $LASTEXITCODE)" }
$buildSeconds = [int] ((Get-Date) - $started).TotalSeconds
Write-Step "build finished in ${buildSeconds}s"

# ---------------------------------------------------------------------------
# 5/6. install
# ---------------------------------------------------------------------------
Write-Step "step 5/6: install -> $Prefix"
& cmake.exe --install $BuildDir
if ($LASTEXITCODE -ne 0) { Stop-Build "cmake --install failed (exit $LASTEXITCODE)" }

# The schema-codegen templates are for usdGenSchema, a Python tool this package does not ship:
# they hold an __init__.py and are not plugin data the library loads.
$templates = Join-Path $Prefix 'lib\usd\usd\resources\codegenTemplates'
if (Test-Path -LiteralPath $templates) {
    Write-Step "  removing $templates (usdGenSchema's Python templates)"
    Remove-Item -LiteralPath $templates -Recurse -Force
}

# ---------------------------------------------------------------------------
# 6/6. verify: the library is a real x64 PE, it imports no python3*.dll, exports no
#      CPython/boost::python symbol, and exports UsdStage
# ---------------------------------------------------------------------------
$library = Join-Path $Prefix 'lib\usd_ms.dll'
$importLibrary = Join-Path $Prefix 'lib\usd_ms.lib'
$status = 0

if (-not (Test-Path -LiteralPath $library -PathType Leaf)) { Stop-Build "expected $library was not installed" }
if (-not (Test-Path -LiteralPath $importLibrary -PathType Leaf)) {
    Write-Note "no import library $importLibrary"
    $status = 1
}
if (-not (Test-PeImage $library)) {
    Write-Note "$library is empty or not a PE image"
    $status = 1
}

$dependents = Get-PeDependents $library
$exports = Get-PeExports $library
$pythonDeps = @($dependents | Where-Object { $_ -match $PyDependentPattern })
$pythonExports = @($exports | Where-Object { $_ -match $PyExportPattern })
$stageExports = @($exports | Where-Object { $_ -match 'UsdStage' })
$plugins = @(Get-ChildItem -LiteralPath (Join-Path $Prefix 'lib\usd') -Recurse -Filter 'plugInfo.json' -File -ErrorAction SilentlyContinue)
$headers = @(Get-ChildItem -LiteralPath (Join-Path $Prefix 'include\pxr') -Recurse -Filter '*.h' -File -ErrorAction SilentlyContinue)
$sizeBytes = (Get-Item -LiteralPath $library).Length

foreach ($dependent in $pythonDeps) { Write-Note "$library imports $dependent" }
foreach ($export in ($pythonExports | Select-Object -First 3)) { Write-Note "Python symbol exported: $export" }
if ($pythonDeps.Count -ne 0) { $status = 1 }
if ($pythonExports.Count -ne 0) { $status = 1 }
if ($stageExports.Count -eq 0) { Write-Note "$library exports no UsdStage symbol"; $status = 1 }
if ($exports.Count -eq 0) { Write-Note "$library has an empty export table"; $status = 1 }
if ($plugins.Count -eq 0) { Write-Note "no plugin descriptors in $Prefix\lib\usd"; $status = 1 }
if ($headers.Count -eq 0) { Write-Note "no headers in $Prefix\include\pxr"; $status = 1 }

$cmakeVersion = (& cmake.exe --version) | Select-Object -First 1
$lines = @(
    "OpenUSD $UsdVersion - Python-free / GL-free / Vulkan-free / Metal-free / Boost-free"
    "platform        : windows (x64, MSVC 19.4x, /MD)"
    "library         : $library"
    ("size            : {0} bytes ({1:N1} MB)" -f $sizeBytes, ($sizeBytes / 1MB))
    "namespace       : $UsdNamespace"
    "prepared inputs : $inputsSha256"
    "build seconds   : $buildSeconds"
    "jobs            : $Jobs"
    ("imports         : {0} DLL(s): {1}" -f $dependents.Count, ($dependents -join ', '))
    ("exports         : {0} name(s)" -f $exports.Count)
    ("python imports  : {0}" -f $pythonDeps.Count)
    ("python exports  : {0}" -f $pythonExports.Count)
    ("UsdStage        : {0} export(s)" -f $stageExports.Count)
    "plugin descr.   : $($plugins.Count) plugInfo.json under lib\usd"
    "headers         : $($headers.Count) headers under include\pxr"
    "source tarball  : $Tarball"
    "tarball sha256  : $UsdSha256 (pinned)"
    "blender libdir  : $BlenderLibDir"
    "patches         : $PatchDir"
    "patched with    : $($Patches -join ' ')"
    "libdir overlay  : $Overlay"
    "cmake           : $cmakeVersion $($arguments -join ' ')"
)
[IO.File]::WriteAllText($Report, (($lines -join "`r`n") + "`r`n"))
Write-Host ($lines -join "`r`n")

if ($status -eq 0) {
    Write-Step ("step 6/6: verification passed - {0} imports, 0 python3*.dll, {1} exports, 0 Python symbols, UsdStage exported" -f $dependents.Count, $exports.Count)
}
elseif ($NoVerify) {
    Write-Note 'verification failed (ignored: -NoVerify)'
}
else {
    Stop-Build 'verification failed'
}

Write-Step "done: report written to $Report"