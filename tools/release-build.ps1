#Requires -Version 5.1
<#
.SYNOPSIS
Builds ba and ba-daemon for Windows x64 against the lib in BAKU_LIB_DIR, stamped with
RELEASE_VERSION (BAKU_VERSION), and packs them with the lib as one prefix:

  bin/ba.exe, bin/ba-daemon.exe   executables; they find baku.dll and its runtime DLLs beside
                                  them, wherever the prefix is unpacked (Windows has no rpath)
  bin/baku.dll, bin/*.dll         the library and every runtime DLL from the lib's root
  bin/usd_ms.dll                  the Python/GL/Vulkan-free OpenUSD the library loads
  bin/bf_intern_ktx_bridge.dll    the native KTX bridge the glTF path loads at runtime
  bin/usd/, bin/materialx/        the USD and MaterialX resource trees those DLLs load
  lib/5.4/                        Blender's data dir (datafiles, Cycles kernels; no Python)
  lib/license/                    third-party attribution, including the vendored ufbx license
  skills/baku/                    the agent skill (.opencode/skills/baku), which the README's
                                  setup has agents copy

into <out>/baku-<version>-windows-x64.zip.

It refuses the package when a required file, the skill, the vendored ufbx license or the
USD/MaterialX trees are missing, when a PE file in bin/ is not x64, when an executable's transitive
imports name an absolute path or a DLL that is neither in bin/ nor on Windows, when the Cycles
kernels are missing, and when the package carries CPython at all: baku.dll, usd_ms.dll and
bf_intern_ktx_bridge.dll must be non-empty PE images (beside each other, the flat Windows runtime
layout) exporting ba_init/ba_abi_manifest, UsdStage and decodeFromFile/encodeToFile; no .dll or
.exe anywhere in the package may import python3*.dll or export a CPython/boost::python symbol; and
no .py, .pyc, .pyo, 5.4\python or __pycache__ may exist (only the SPDX Python-2.0.txt license text
is exempt). Nothing inspected never passes: fewer than the five required PE files is a failure.
It runs the staged ba and ba-daemon (whose imports load baku.dll) with PATH reduced to the system
directories, so only the package's own copies resolve, and checks the version they report.

Every dumpbin call captures its output first and checks the producer's exit status on its own: a
failed dump is a failed gate, never "no symbols". -VerifyGates [known-python-dll] runs the gate's
own positive and negative controls: the positive proves the Python detections fire (a stock,
Python-linked usd_ms.dll must be caught; pass one, or BA_PYTHON_CONTROL, or let it use
$HOME\bl\usd\lib\usd_ms.dll), the negative proves three 0-byte files named baku.dll, usd_ms.dll and
bf_intern_ktx_bridge.dll are refused instead of passing as "present libraries", and the tree-scan
control proves a .py/__pycache__/python3*.dll payload is flagged while Python-2.0.txt is exempt.
Both halves have to hold for -VerifyGates to exit 0.

CI signs between building and packing: -StageOnly leaves <out>/stage/<name>/ unsigned and
prints it; sign the staged files that need it (bin/ba.exe, bin/ba-daemon.exe, bin/baku.dll),
then -Pack re-verifies and zips the tree. A plain run does both, staging in a temp dir. Works in
Windows PowerShell 5.1 and pwsh 7.

.PARAMETER Out
Output directory (created if missing).

.PARAMETER Version
Release version; defaults to RELEASE_VERSION.

.PARAMETER LibDir
The lib this build links against; defaults to BAKU_LIB_DIR, else $HOME\opt\baku\lib.

.PARAMETER Platform
windows-x64 (default); any other value is refused.

.PARAMETER StageOnly
Build, stage into <out>/stage/<name>, verify, and stop.

.PARAMETER Pack
Verify and zip an already staged <out>/stage/<name> (after signing).

.PARAMETER VerifyGates
Run the gate's positive and negative controls instead of building. With a value, that DLL is the
known-Python control; without one, BA_PYTHON_CONTROL, else $HOME\bl\usd\lib\usd_ms.dll.

.EXAMPLE
tools/release-build.ps1 C:\dist

.EXAMPLE
tools/release-build.ps1 C:\dist -StageOnly
# sign C:\dist\stage\baku-0.4.30-windows-x64\bin\ba.exe, ba-daemon.exe and baku.dll
tools/release-build.ps1 C:\dist -Pack

.EXAMPLE
tools/release-build.ps1 -VerifyGates C:\Users\me\bl\usd\lib\usd_ms.dll
#>
[CmdletBinding()]
param(
    [string] $Out,

    [string] $Version = $env:RELEASE_VERSION,

    [string] $LibDir = $env:BAKU_LIB_DIR,

    [string] $Platform = 'windows-x64',

    [switch] $StageOnly,

    [switch] $Pack,

    [switch] $VerifyGates
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

trap {
    [Console]::Error.WriteLine("release-build: $($_.Exception.Message)")
    exit 1
}

function Stop-Build([string] $Message) {
    [Console]::Error.WriteLine("release-build: $Message")
    exit 1
}

. "$PSScriptRoot\msvc.ps1"

# A DLL the loader finds without the package: System32, its downlevel folder, or an API set
# (a virtual DLL name the loader maps through the schema, with no file of its own).
function Test-SystemDll([string] $Name) {
    if ($Name -match '^(api|ext)-ms-') { return $true }
    $system32 = [IO.Path]::Combine($env:SystemRoot, 'System32')
    if (Test-Path -LiteralPath ([IO.Path]::Combine($system32, $Name)) -PathType Leaf) { return $true }
    if (Test-Path -LiteralPath ([IO.Path]::Combine($system32, 'downlevel', $Name)) -PathType Leaf) {
        return $true
    }
    return $false
}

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
        $evidence.Add(("{0} exports {1} CPython/boost::python symbol(s), e.g. {2}" -f $leaf, $hits.Count, $hits[0]))
    }
    return , $evidence
}

# The required binaries as the exact runtime files, not as names that exist: a non-empty PE image
# exporting the symbols it is loaded for. A 0-byte decoy with the right name is a finding.
function Get-RequiredFindings([string] $Dir, [System.Collections.Generic.List[string]] $Findings) {
    foreach ($required in $RequiredBinaries) {
        $path = [IO.Path]::Combine($Dir, $required.Name)
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { $Findings.Add("no $($required.Name)"); continue }
        if ((Get-Item -LiteralPath $path).Length -eq 0) { $Findings.Add("$($required.Name) is empty (0 bytes)"); continue }
        if (-not (Test-PeImage $path)) { $Findings.Add("$($required.Name) is not a PE image"); continue }
        $exports = Get-PeExports $path
        foreach ($symbol in $required.Exports) {
            if (@($exports | Where-Object { $_ -eq $symbol -or $_.Contains($symbol) }).Count -eq 0) {
                $Findings.Add("$($required.Name) does not export $symbol")
            }
        }
    }
}

# Every .dll/.exe in the package, wherever it is: no python3*.dll import, no CPython/boost::python
# export. Returns how many PE files were inspected so that "nothing inspected" can never pass.
function Get-BinaryFindings([string] $Package, [System.Collections.Generic.List[string]] $Findings) {
    $checked = 0
    $binaries = @(Get-ChildItem -LiteralPath $Package -Recurse -File -Force -ErrorAction SilentlyContinue |
        Where-Object { $_.Extension -eq '.dll' -or $_.Extension -eq '.exe' })
    foreach ($file in $binaries) {
        $relative = $file.FullName.Substring($Package.Length + 1)
        $checked++
        if (-not (Test-PeImage $file.FullName)) { $Findings.Add("$relative is not a PE image"); continue }
        foreach ($dependent in (Get-PeDependents $file.FullName)) {
            if ($dependent -match $PyDependentPattern) { $Findings.Add("$relative imports $dependent") }
        }
        $hits = @((Get-PeExports $file.FullName) | Where-Object { $_ -match $PyExportPattern })
        if ($hits.Count -gt 0) {
            $Findings.Add(("{0} exports {1} CPython/boost::python symbol(s), e.g. {2}" -f $relative, $hits.Count, $hits[0]))
        }
    }
    return $checked
}

# No Python payload anywhere: no interpreter tree, no Python source or caches. The single exemption
# is Blender's own SPDX license text.
function Get-PayloadFindings([string] $Package, [System.Collections.Generic.List[string]] $Findings) {
    foreach ($tree in @('lib\5.4\python', '5.4\python')) {
        if (Test-Path -LiteralPath ([IO.Path]::Combine($Package, $tree))) {
            $Findings.Add("$($tree.Replace('\', '/')) in the package: the lib ships a Python interpreter")
        }
    }
    $payload = @(Get-ChildItem -LiteralPath $Package -Recurse -Force -ErrorAction SilentlyContinue | Where-Object {
            $relative = $_.FullName.Substring($Package.Length + 1)
            if ($relative -eq 'lib\license\spdx\Python-2.0.txt' -or $relative -eq 'license\spdx\Python-2.0.txt') {
                return $false
            }
            return ($_.Extension -eq '.py' -or $_.Extension -eq '.pyc' -or $_.Extension -eq '.pyo' -or
                $_.Name -eq '__pycache__' -or $_.Name -like 'python3*' -or $_.Name -like 'libpython*')
        })
    foreach ($item in $payload) {
        $Findings.Add("Python payload in the package: $($item.FullName.Substring($Package.Length + 1))")
    }
}

# ---- Verification -----------------------------------------------------------------------------

# The gates: required files and the skill, the vendored ufbx license, Cycles kernels, the transitive
# imports of ba.exe and ba-daemon.exe (present in bin/ or on Windows, never a path, and the MSVC
# runtime app-local), the Python-free gate over the whole package, and the version both binaries
# report when only the system directories are on PATH.
function Test-Package([string] $Package, [string] $Version) {
    $bin = [IO.Path]::Combine($Package, 'bin')
    $bad = New-Object System.Collections.Generic.List[string]

    foreach ($relative in @('LICENSE', 'bin/ba.exe', 'bin/ba-daemon.exe', 'bin/baku.dll',
            'bin/usd_ms.dll', 'bin/bf_intern_ktx_bridge.dll',
            'lib/license/ufbx-write-LICENSE.txt', 'skills/baku/SKILL.md')) {
        if (-not (Test-Path -LiteralPath ([IO.Path]::Combine($Package, $relative)) -PathType Leaf)) {
            $bad.Add("no $relative")
        }
    }
    foreach ($relative in @('bin/usd', 'bin/materialx', 'lib/5.4')) {
        if (-not (Test-Path -LiteralPath ([IO.Path]::Combine($Package, $relative)) -PathType Container)) {
            $bad.Add("no $relative")
        }
    }
    # The flat Windows runtime layout: the KTX bridge the glTF path loads at runtime sits beside
    # the library that binds it, never in a subdirectory the loader would not search.
    if ((Test-Path -LiteralPath ([IO.Path]::Combine($bin, 'baku.dll')) -PathType Leaf) -and
        -not (Test-Path -LiteralPath ([IO.Path]::Combine($bin, 'bf_intern_ktx_bridge.dll')) -PathType Leaf)) {
        $bad.Add('no bin/bf_intern_ktx_bridge.dll beside bin/baku.dll (flat Windows runtime layout)')
    }

    $kernels = [IO.Path]::Combine($Package, 'lib', '5.4', 'scripts', 'addons_core', 'cycles', 'lib')
    $kernelCount = 0
    foreach ($pattern in @('kernel_sm_*.cubin.zst', 'kernel_compute_*.ptx.zst', 'kernel_optix*.ptx.zst')) {
        $found = @(Get-ChildItem -LiteralPath $kernels -Filter $pattern -File -ErrorAction SilentlyContinue)
        if ($found.Count -eq 0) {
            $bad.Add("no Cycles kernels $pattern in lib/5.4/scripts/addons_core/cycles/lib")
        }
        $kernelCount += $found.Count
    }

    # MSVC reports both regular and delay-load imports. Check every shipped binary
    # in bin, including libraries loaded at runtime rather than through the import table.
    $binaries = @(Get-ChildItem -LiteralPath $bin -File | Where-Object { $_.Extension -in '.exe', '.dll' })
    $checked = 0
    foreach ($file in $binaries) {
        $headers = & dumpbin.exe /nologo /headers /dependents $file.FullName
        if ($LASTEXITCODE -or !($headers -match '^\s*8664 machine ')) {
            $bad.Add("$($file.Name) is not a readable x64 PE file")
            continue
        }
        $checked++
        foreach ($line in $headers) {
            $import = $line.Trim()
            if ($import -match '^Dump of file ' -or $import -notmatch '\.dll$') { continue }
            # Only optional GPU plugins import a display driver's API, loaded dynamically on
            # machines with that GPU, never on CPU: OIDN's NVIDIA denoiser (the CUDA driver API)
            # and the Unified Runtime's Intel Level Zero adapter (the Level Zero loader).
            if ($file.Name -eq 'OpenImageDenoise_device_cuda.dll' -and $import -eq 'nvcuda.dll') { continue }
            if ($file.Name -match '^ur_adapter_level_zero(_v2)?\.dll$' -and $import -eq 'ze_loader.dll') { continue }
            if ($import -match '[\\/:]') {
                $bad.Add("$($file.Name) imports a path: $import")
            } elseif (!(Test-Path -LiteralPath "$bin\$import" -PathType Leaf) -and
                    ($import -match '^(vcruntime|msvcp|concrt|vccorlib|vcomp)\d' -or !(Test-SystemDll $import))) {
                $bad.Add("$($file.Name) needs $import in bin/")
            }
        }
    }

    # The Python-free gate: required binaries, every PE file in the package, the whole tree.
    Get-RequiredFindings $bin $bad
    $peChecked = Get-BinaryFindings $Package $bad
    Get-PayloadFindings $Package $bad
    if ($peChecked -lt 5) {
        $bad.Add("only $peChecked PE file(s) inspected in the package (at least 5 required: ba.exe, ba-daemon.exe, baku.dll, usd_ms.dll, bf_intern_ktx_bridge.dll)")
    }

    $problems = $bad.ToArray()
    if ($problems.Count -gt 0) {
        $first = $problems | Select-Object -Unique | Select-Object -First 40
        Stop-Build ("the package is not complete, relocatable or portable:`n  " + ($first -join "`n  "))
    }

    Write-Output ("Checked {0} PE files in bin/: x64, imports resolve to bin/ or Windows (optional nvcuda.dll and ze_loader.dll from GPU drivers), none absolute." -f $checked)
    Write-Output ("Cycles kernels: {0} files in lib/5.4/scripts/addons_core/cycles/lib." -f $kernelCount)
    Write-Output ("No CPython: {0} PE files inspected in the package; baku.dll, usd_ms.dll and bf_intern_ktx_bridge.dll are PE images beside each other with their ABI exports; no python3*.dll import, no CPython/boost::python export, no .py/.pyc/.pyo/5.4\python/__pycache__." -f $peChecked)
    Write-Output "Vendored licenses: lib/license/ufbx-write-LICENSE.txt."

    # The packed binaries, with only the system directories on PATH: the loader must find baku.dll
    # and its dependencies in bin/ itself. ba-daemon --help loads baku.dll but starts nothing.
    $savedPath = $env:PATH
    try {
        $env:PATH = [IO.Path]::Combine($env:SystemRoot, 'System32')
        $reported = (& ([IO.Path]::Combine($bin, 'ba.exe')) --version | Out-String).Trim()
        if ($LASTEXITCODE -ne 0) { Stop-Build "packed ba --version exited $LASTEXITCODE" }
        $daemon = (& ([IO.Path]::Combine($bin, 'ba-daemon.exe')) --help | Out-String).Trim()
        if ($LASTEXITCODE -ne 0) { Stop-Build "packed ba-daemon --help exited $LASTEXITCODE" }
    } finally {
        $env:PATH = $savedPath
    }
    if ($reported -ne "ba $Version" -and -not $reported.StartsWith("ba $Version ")) {
        Stop-Build "ba --version says '$reported', not ba $Version"
    }
    $daemonFirst = ($daemon -split "`r?`n")[0]
    if ($daemonFirst -ne "ba-daemon $Version") {
        Stop-Build "ba-daemon --help says '$daemonFirst', not ba-daemon $Version"
    }
    Write-Output $reported
}

# ---- Positive and negative controls for the gate itself ---------------------------------------

function Invoke-VerifyGates([string] $Control) {
    $failures = 0
    Write-Output "release-build -VerifyGates: controls for the Python-free gate (windows-x64)"

    # The PE check itself, against a text file: the required-binary control below must fail because
    # the files are empty images, never because the check cannot read anything at all.
    $peOk = Test-PeImage ([IO.Path]::Combine($PSScriptRoot, 'msvc.ps1'))
    if (-not $peOk) {
        Write-Output '  ok: the PE check rejects a text file with a .ps1 name'
    } else {
        Write-Output '  FAILED: the PE check accepted a text file'
        $failures++
    }

    # Negative control: the three required binaries as 0-byte files with the right names, in a bin/
    # directory. The name-only check this replaces inspected 0 PE files and passed exactly such a
    # tree ("baku.dll, usd_ms.dll and bf_intern_ktx_bridge.dll present").
    $fake = [IO.Path]::Combine([IO.Path]::GetTempPath(), "baku-gate-$([guid]::NewGuid().ToString('N'))")
    $fakeBin = [IO.Path]::Combine($fake, 'bin')
    New-Item -ItemType Directory -Force -Path $fakeBin | Out-Null
    try {
        foreach ($name in @('baku.dll', 'usd_ms.dll', 'bf_intern_ktx_bridge.dll', 'ba.exe', 'ba-daemon.exe')) {
            [IO.File]::WriteAllBytes([IO.Path]::Combine($fakeBin, $name), [byte[]] @())
        }
        $findings = New-Object System.Collections.Generic.List[string]
        Get-RequiredFindings $fakeBin $findings
        if ($findings.Count -lt 3) {
            Write-Output ("  FAILED: three 0-byte fake libraries produced only {0}/3 required-binary finding(s)" -f $findings.Count)
            $failures++
        } else {
            Write-Output ("  ok: 0-byte fake baku.dll, usd_ms.dll and bf_intern_ktx_bridge.dll rejected ({0} required-binary finding(s))" -f $findings.Count)
        }
    } finally {
        Remove-Item -LiteralPath $fake -Recurse -Force -ErrorAction SilentlyContinue
    }

    # Tree-scan control: a Python payload must be flagged, and the SPDX license text exempt.
    $tree = [IO.Path]::Combine([IO.Path]::GetTempPath(), "baku-tree-$([guid]::NewGuid().ToString('N'))")
    try {
        foreach ($dir in @('lib\5.4\python', 'lib\5.4\__pycache__', 'lib\license\spdx')) {
            New-Item -ItemType Directory -Force -Path ([IO.Path]::Combine($tree, $dir)) | Out-Null
        }
        $fixture = @{
            'lib\mod.py' = ''
            'lib\5.4\__pycache__\mod.cpython-313.pyc' = ''
            'lib\5.4\python\python3.dll' = ''
            'lib\license\spdx\Python-2.0.txt' = ''
        }
        foreach ($relative in $fixture.Keys) {
            [IO.File]::WriteAllText([IO.Path]::Combine($tree, $relative), $fixture[$relative])
        }
        $findings = New-Object System.Collections.Generic.List[string]
        Get-PayloadFindings $tree $findings
        if ($findings.Count -lt 4) {
            Write-Output ("  FAILED: the tree scan found {0}/4 expected Python payload findings" -f $findings.Count)
            $failures++
        } else {
            Write-Output ("  ok: the tree scan flags {0} Python payloads (interpreter tree, .py, .pyc, __pycache__)" -f $findings.Count)
        }
        if (@($findings | Where-Object { $_ -match 'Python-2\.0\.txt' }).Count -gt 0) {
            Write-Output '  FAILED: the tree scan flagged the exempt SPDX license text'
            $failures++
        } else {
            Write-Output '  ok: the tree scan exempts lib/license/spdx/Python-2.0.txt'
        }
    } finally {
        Remove-Item -LiteralPath $tree -Recurse -Force -ErrorAction SilentlyContinue
    }

    # Symbol matcher controls: known Python names must be caught, lookalikes must not.
    $pythonNames = @('Py_Initialize', '_PyImport_ImportModule', 'PyInit__foo', 'BPY_app_agent',
        'boost_python_module_init', '?arg_to_python_base@detail@converter@python@pxr_boost@@QEAA@XZ')
    $caught = @($pythonNames | Where-Object { $_ -match $PyExportPattern })
    if ($caught.Count -lt $pythonNames.Count) {
        Write-Output ("  FAILED: the symbol matcher caught {0}/{1} known Python/boost::python names" -f $caught.Count, $pythonNames.Count)
        $failures++
    } else {
        Write-Output ("  ok: the symbol matcher flags all {0} known CPython/boost::python names" -f $pythonNames.Count)
    }
    $lookalikes = @('GARCH_GL_ARB_copy_buffer', 'copy_buffer_get', 'numpy_init', '?GetStage@UsdStage@@QEAA@XZ')
    $flagged = @($lookalikes | Where-Object { $_ -match $PyExportPattern })
    if ($flagged.Count -gt 0) {
        Write-Output ("  FAILED: the symbol matcher flagged {0} non-Python name(s): {1}" -f $flagged.Count, ($flagged -join ', '))
        $failures++
    } else {
        Write-Output '  ok: the symbol matcher leaves non-Python names alone (copy_buffer, numpy_init, UsdStage)'
    }

    # Positive control: a real, stock, Python-linked usd_ms.dll. Both halves must hold: it is a
    # valid PE image (so the control is about Python, not about a broken file), and the gate
    # reports Python in it.
    if ([string]::IsNullOrWhiteSpace($Control)) {
        if ($env:BA_PYTHON_CONTROL) { $Control = $env:BA_PYTHON_CONTROL }
        elseif ($HOME) { $Control = [IO.Path]::Combine($HOME, 'bl', 'usd', 'lib', 'usd_ms.dll') }
    }
    if ([string]::IsNullOrWhiteSpace($Control)) {
        Write-Output '  FAILED: pass a known-Python DLL (or set BA_PYTHON_CONTROL) for the positive control'
        $failures++
    } elseif (-not (Test-Path -LiteralPath $Control -PathType Leaf)) {
        Write-Output "  FAILED: the positive control $Control does not exist"
        $failures++
    } elseif (-not (Test-PeImage $Control)) {
        Write-Output "  FAILED: the positive control $Control is not a PE image"
        $failures++
    } else {
        $evidence = Get-PythonEvidence $Control
        $deps = @($evidence | Where-Object { $_ -match ' imports python' })
        $syms = @($evidence | Where-Object { $_ -match 'exports' })
        if ($evidence.Count -eq 0) {
            Write-Output "  FAILED: the gate passed the known-Python control $Control (it must fail closed)"
            $failures++
        } else {
            Write-Output ("  ok: positive control {0} caught ({1} Python dependenc(ies), {2} symbol finding(s))" -f $Control, $deps.Count, $syms.Count)
            Write-Output ("      {0}" -f ($evidence -join '; '))
        }
    }

    if ($failures -ne 0) {
        Stop-Build "-VerifyGates: $failures control(s) FAILED"
    }
    Write-Output 'release-build -VerifyGates: all controls passed; the gate fails closed'
}

# ---- Archive ----------------------------------------------------------------------------------

function New-Archive([string] $Package, [string] $Out) {
    Add-Type -AssemblyName System.IO.Compression
    Add-Type -AssemblyName System.IO.Compression.FileSystem

    $name = Split-Path -Leaf $Package
    $archive = [IO.Path]::Combine($Out, "$name.zip")
    if (Test-Path -LiteralPath $archive) { Remove-Item -LiteralPath $archive -Force }

    $files = @(Get-ChildItem -LiteralPath $Package -Recurse -File -Force |
        Sort-Object -Property FullName)
    $zip = [IO.Compression.ZipFile]::Open($archive, [IO.Compression.ZipArchiveMode]::Create)
    try {
        foreach ($file in $files) {
            $relative = $file.FullName.Substring($Package.Length + 1).Replace('\', '/')
            [void] [IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
                $zip, $file.FullName, $relative, [IO.Compression.CompressionLevel]::Optimal)
        }
    } finally {
        $zip.Dispose()
    }
    return $archive
}

# ---- Main -------------------------------------------------------------------------------------

if ($StageOnly -and $Pack) {
    [Console]::Error.WriteLine('usage: use -StageOnly or -Pack, not both')
    exit 2
}
if ([Environment]::OSVersion.Platform -ne [System.PlatformID]::Win32NT) {
    Stop-Build "build $Platform on Windows"
}
if ($Platform -ne 'windows-x64') {
    Stop-Build "unknown platform $Platform (only windows-x64)"
}
if (-not ([Environment]::Is64BitOperatingSystem -and [Environment]::Is64BitProcess)) {
    Stop-Build 'run 64-bit PowerShell on 64-bit Windows'
}
if ([string]::IsNullOrWhiteSpace($env:SystemRoot)) {
    Stop-Build 'SystemRoot is not set'
}

if ($VerifyGates) {
    # The value of -VerifyGates lands in the first positional parameter, so `-VerifyGates <dll>`
    # and a bare `-VerifyGates` both work.
    $control = $Out
    if ($control -and $control -notmatch '\.dll$') { $control = '' }
    Invoke-VerifyGates $control
    exit 0
}

if ([string]::IsNullOrWhiteSpace($Out)) {
    [Console]::Error.WriteLine('usage: tools/release-build.ps1 <out> [-StageOnly | -Pack]')
    [Console]::Error.WriteLine('       tools/release-build.ps1 -VerifyGates [known-python-dll]')
    exit 2
}
if ([string]::IsNullOrWhiteSpace($Version)) {
    Stop-Build 'set RELEASE_VERSION'
}
if ($Version -notmatch '^[0-9A-Za-z][0-9A-Za-z.-]*$') {
    Stop-Build "version '$Version' has characters a file name cannot hold"
}

$Out = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Out)
New-Item -ItemType Directory -Force -Path $Out | Out-Null

$root = Split-Path -Parent $PSScriptRoot
$name = "baku-$Version-$Platform"
$stage = [IO.Path]::Combine($Out, 'stage', $name)
$temporary = $null

try {
    if (-not $Pack) {
        # Only a stage needs the lib; -Pack works on a runner that has just the staged tree.
        if ([string]::IsNullOrWhiteSpace($LibDir)) {
            if ([string]::IsNullOrWhiteSpace($HOME)) {
                Stop-Build 'set BAKU_LIB_DIR (no HOME for the default)'
            }
            $LibDir = [IO.Path]::Combine($HOME, 'opt', 'baku', 'lib')
        }
        $LibDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($LibDir)
        foreach ($file in @('baku.dll', 'baku.lib', 'usd_ms.dll', 'bf_intern_ktx_bridge.dll')) {
            if (-not (Test-Path -LiteralPath ([IO.Path]::Combine($LibDir, $file)) -PathType Leaf)) {
                Stop-Build "no $file in $LibDir (set BAKU_LIB_DIR)"
            }
        }
        # The lib must hold the USD the loader resolves beside the executable, and it must be a real
        # image: a 0-byte decoy is not "present" and would ship a package that cannot open a stage.
        if (-not (Test-PeImage ([IO.Path]::Combine($LibDir, 'usd_ms.dll')))) {
            Stop-Build "the usd_ms.dll in $LibDir is empty or not a PE image"
        }
        foreach ($dir in @('5.4', 'usd', 'materialx')) {
            if (-not (Test-Path -LiteralPath ([IO.Path]::Combine($LibDir, $dir)) -PathType Container)) {
                Stop-Build "no $dir/ in $LibDir (set BAKU_LIB_DIR)"
            }
        }

        $skill = [IO.Path]::Combine($root, '.opencode', 'skills', 'baku')
        if (-not (Test-Path -LiteralPath ([IO.Path]::Combine($skill, 'SKILL.md')) -PathType Leaf)) {
            Stop-Build "no .opencode/skills/baku/SKILL.md in $root"
        }
        # Vendored third-party attribution ships with every archive.
        $ufbxLicense = [IO.Path]::Combine($root, 'crates', 'ufbx-write', 'vendor', 'LICENSE')
        if (-not (Test-Path -LiteralPath $ufbxLicense -PathType Leaf)) {
            Stop-Build 'vendored ufbx license missing: crates/ufbx-write/vendor/LICENSE'
        }

        Push-Location -Path $root
        try {
            # Stamps both binaries without touching Cargo.toml, as the shell script does, and
            # links the same lib this run stages (build.rs reads BAKU_LIB_DIR).
            $env:BAKU_VERSION = $Version
            $env:BAKU_LIB_DIR = $LibDir
            & cargo build --release --locked -p ba-cli -p ba-daemon
            if ($LASTEXITCODE -ne 0) { Stop-Build "cargo build failed (exit $LASTEXITCODE)" }
        } finally {
            Pop-Location
        }

        $targetRoot = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else {
            [IO.Path]::Combine($root, 'target')
        }
        if (-not [IO.Path]::IsPathRooted($targetRoot)) {
            $targetRoot = [IO.Path]::Combine($root, $targetRoot)
        }
        $target = [IO.Path]::Combine($targetRoot, 'release')
        foreach ($exe in @('ba.exe', 'ba-daemon.exe')) {
            if (-not (Test-Path -LiteralPath ([IO.Path]::Combine($target, $exe)) -PathType Leaf)) {
                Stop-Build "cargo built no $exe in $target"
            }
        }

        $stageParent = if ($StageOnly) { [IO.Path]::Combine($Out, 'stage') } else {
            [IO.Path]::Combine([IO.Path]::GetTempPath(), "baku-release-$([guid]::NewGuid().ToString('N'))")
        }
        if (-not $StageOnly) { $temporary = $stageParent }
        New-Item -ItemType Directory -Force -Path $stageParent | Out-Null

        $package = [IO.Path]::Combine($stageParent, $name)
        if (Test-Path -LiteralPath $package) { Remove-Item -LiteralPath $package -Recurse -Force }
        foreach ($dir in @('bin', 'lib', 'skills')) {
            New-Item -ItemType Directory -Force -Path ([IO.Path]::Combine($package, $dir)) | Out-Null
        }

        foreach ($exe in @('ba.exe', 'ba-daemon.exe')) {
            $program = [IO.Path]::Combine($target, $exe)
            Copy-Item -LiteralPath $program -Destination ([IO.Path]::Combine($package, 'bin')) -Force
        }
        # baku.dll and Blender's runtime DLLs, all flat beside the executable as the loader needs,
        # with the USD and MaterialX trees the DLLs load from the same directory.
        Get-ChildItem -LiteralPath $LibDir -File -Filter '*.dll' | ForEach-Object {
            Copy-Item -LiteralPath $_.FullName -Destination ([IO.Path]::Combine($package, 'bin')) -Force
        }
        foreach ($dir in @('usd', 'materialx')) {
            $tree = [IO.Path]::Combine($LibDir, $dir)
            Copy-Item -LiteralPath $tree -Destination ([IO.Path]::Combine($package, 'bin')) -Recurse -Force
        }
        $data = [IO.Path]::Combine($LibDir, '5.4')
        Copy-Item -LiteralPath $data -Destination ([IO.Path]::Combine($package, 'lib')) -Recurse -Force
        Copy-Item -LiteralPath ([IO.Path]::Combine($root, 'LICENSE')) -Destination $package -Force
        Copy-Item -LiteralPath $skill -Destination ([IO.Path]::Combine($package, 'skills')) -Recurse -Force
        # Vendored third-party attribution, beside the SPDX licenses Blender's install carries.
        $licenseDir = [IO.Path]::Combine($package, 'lib', 'license')
        New-Item -ItemType Directory -Force -Path $licenseDir | Out-Null
        Copy-Item -LiteralPath $ufbxLicense -Destination ([IO.Path]::Combine($licenseDir, 'ufbx-write-LICENSE.txt')) -Force

        Get-ChildItem -LiteralPath "$package\lib\5.4" -Filter '__pycache__' -Recurse -Directory |
            Remove-Item -Recurse -Force
        Test-Package $package $Version
        if ($StageOnly) {
            Write-Output "Staged $package"
            return
        }
    } else {
        $package = $stage
        if (-not (Test-Path -LiteralPath $package -PathType Container)) {
            Stop-Build "no staged package at $package (run -StageOnly first)"
        }
        if ((Split-Path -Leaf $package) -ne $name) {
            Stop-Build "staged package is $(Split-Path -Leaf $package), not $name"
        }
        Test-Package $package $Version
    }

    $archive = New-Archive $package $Out
    $zipLength = (Get-Item -LiteralPath $archive).Length
    $unpacked = (Get-ChildItem -LiteralPath $package -Recurse -File -Force |
        Measure-Object -Property Length -Sum).Sum
    Write-Output ("{0}: {1:N1} MB ({2:N1} MB unpacked)" -f $archive, ($zipLength / 1MB), ($unpacked / 1MB))
} finally {
    if ($temporary -and (Test-Path -LiteralPath $temporary)) {
        Remove-Item -LiteralPath $temporary -Recurse -Force
    }
}