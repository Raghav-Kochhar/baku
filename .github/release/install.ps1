# install.ps1 - installs @NAME@ (@CLI@ and the Blender library it drives) on Windows x64 from
# Anomaly's release service.
#
#   irm @SERVICE@/cli/stable/install-ps1 | iex
#
# To uninstall:
#
#   & ([scriptblock]::Create((irm @SERVICE@/cli/stable/install-ps1))) -Uninstall
#
# (cli/dev/install-ps1 until there is a stable release.)
#
# Use -NoPath for an isolated install without a user PATH change.
# Environment variables, or the same-named parameter:
#   BAKU_CHANNEL          stable or dev (the newest dev build); unset: stable, or dev while there
#                         is no stable release yet
#   BAKU_INSTALL_VERSION  a stable version to install instead, from its GitHub release
#                         (-Version <version>)
#   BAKU_PREFIX           where @NAME@ goes: %LOCALAPPDATA%\@APP@ by default, holding
#                         versions\<version>\ (bin, lib, skills), current (a junction to the
#                         current version) and install.json, the receipt an update reads
#   BAKU_INSTALL          the folder that holds the @CLI@.cmd link: %LOCALAPPDATA%\@APP@\bin by
#                         default, added to the user PATH (-InstallDir <folder>)
#   BAKU_RELEASE_URL      a folder or URL holding a release's files and SHA256SUMS, instead of the
#                         release service: a mirror, a local build, or a GitHub release fetched
#                         with `gh release download` (-ReleaseUrl <folder-or-url>)
#
# Every download must match the release's SHA256SUMS, and SHA256SUMS must carry the release key's
# ed25519 signature, checked with ssh-keygen -Y verify (OpenSSH 8.1 or later) or OpenSSL 3. If
# neither is there, nothing is installed: there is no switch or variable that skips a check.
#
# An update unpacks the new version beside the running one and moves current to it, so a daemon
# still running the previous version keeps its files: the previous version stays until the next
# install, which removes it.
#
# On Windows Baku's state folder is %LOCALAPPDATA%\@APP@ too (crates/ba-protocol's platform.rs),
# beside versions\, so uninstall removes only versions\, current, install.json and the link and
# leaves anything else in there alone.
#
# Windows 10 1809 or later, or Windows 11, on x64, with PowerShell 5.1 (Windows PowerShell) or
# PowerShell 7 (pwsh). Verifying the release needs the OpenSSH Client optional feature, or OpenSSL 3
# (Git for Windows has both).
param(
    [switch]$Uninstall,
    [switch]$NoPath,
    [string]$Channel = '',
    [string]$Version = '',
    [string]$Prefix = '',
    [string]$InstallDir = '',
    [string]$ReleaseUrl = ''
)

# A failure is thrown, never exit: piped into iex, exit would close the caller's session, while
# powershell -File ends with exit code 1 on an uncaught error anyway.
& {
    $ErrorActionPreference = 'Stop'
    Set-StrictMode -Version 2

    # ---- Names. .github/release/render-install.sh fills the tokens in when a release is
    # assembled; an unrendered copy (a local build) falls back to them, and still installs
    # nothing, since it carries no release key.
    function Get-Template([string]$Value, [string]$Default) {
        if ($Value -match '@[A-Z_]+@') { return $Default }
        return $Value
    }
    $name = Get-Template '@NAME@' 'Baku'
    $app = Get-Template '@APP@' 'baku'
    $id = Get-Template '@ID@' 'anomaly.baku'
    $cli = Get-Template '@CLI@' 'ba'
    $repo = Get-Template '@REPO@' 'anomalyco/baku'
    $service = (Get-Template '@SERVICE@' 'https://anoma.ly/release/baku').TrimEnd('/')
    $signingKey = Get-Template '@SIGNING_KEY@' 'MCowBQYDK2VwAyEAAt8jJobLcHiZpA1WliDab0u/OZu5Zi4y8ojh+4AwpPs='
    $sshKey = Get-Template '@SSH_KEY@' 'AAAAC3NzaC1lZDI1NTE5AAAAIALfIyaGy3B4maQNVpYg2m9LvzmbuWYuMvKI4fuAMKT7'

    try {
        function Fail([string]$Message) { throw "${cli}: $Message" }

        # ---- Helpers ---------------------------------------------------------------------------

        function Get-FullPath([string]$Path) {
            if (-not [IO.Path]::IsPathRooted($Path)) { $Path = Join-Path (Get-Location).Path $Path }
            return [IO.Path]::GetFullPath($Path).TrimEnd('\', '/')
        }

        # Download <Url> to <Path>. WebClient streams to disk, where Invoke-WebRequest in Windows
        # PowerShell holds the whole file in memory.
        function Save-Url([string]$Url, [string]$Path) {
            $client = New-Object System.Net.WebClient
            try { $client.DownloadFile($Url, $Path) } finally { $client.Dispose() }
        }

        function Format-Error($ErrorRecord) {
            $exception = $ErrorRecord.Exception
            while ($exception.InnerException) { $exception = $exception.InnerException }
            if ($exception -isnot [Net.WebException]) { return $exception.Message }
            $response = $exception.Response
            if ($response) {
                $code = [int]$response.StatusCode
                $reason = ''
                try { $reason = $response.StatusDescription } catch { }
                if ($reason) { return "HTTP $code $reason" }
                return "HTTP $code"
            }
            return $ErrorRecord.Exception.Message
        }

        # Run a native program and return its output and exit code; Windows PowerShell turns a
        # native program's stderr into a terminating error while ErrorActionPreference is Stop.
        function Invoke-Native([string]$File, [string[]]$Arguments) {
            $previous = $ErrorActionPreference
            $ErrorActionPreference = 'Continue'
            try {
                $output = & $File @Arguments 2>&1 | Out-String
                $code = $global:LASTEXITCODE
            } finally {
                $ErrorActionPreference = $previous
            }
            return @{ output = $output; code = $code }
        }

        # The URL of a file the release manifest names: a path on the release service's host.
        function Get-ManifestTarget([string]$ManifestPath, [string]$Target) {
            $manifest = Get-Content -LiteralPath $ManifestPath -Raw | ConvertFrom-Json
            $targets = $manifest.release.targets
            if (-not $targets) { return '' }
            $property = $targets.PSObject.Properties[$Target]
            if (-not $property) { return '' }
            $url = $property.Value.url
            if (-not $url) { return '' }
            if ($url -match '^[A-Za-z][A-Za-z0-9+.-]*://') { return $url }
            return ($service -replace '/release/.*$', '') + $url
        }

        # Get one of the release's files: from $base (BAKU_RELEASE_URL or a GitHub release), else
        # from the release service. False when the release has no such file.
        function Try-Fetch([string]$Target, [string]$FileName) {
            if ($base) {
                $url = "$base/$FileName"
            } else {
                try { $url = Get-ManifestTarget $manifest $Target }
                catch { Fail "could not read the release manifest at $manifest ($(Format-Error $_))" }
                if (-not $url) { return $false }
            }
            try { Save-Url $url (Join-Path $temp $FileName) }
            catch { return $false }
            return $true
        }

        function Fetch([string]$Target, [string]$FileName) {
            if (-not (Try-Fetch $Target $FileName)) { Fail "the release at $where has no $FileName" }
        }

        # A junction is a link an ordinary user can make. Nothing here follows or recurses into
        # one, so removing a link never removes its target's files.
        function Get-LinkState([string]$Path) {
            try { $attributes = [IO.File]::GetAttributes($Path) } catch { return 'none' }
            if ($attributes -band [IO.FileAttributes]::ReparsePoint) { return 'link' }
            return 'other'
        }

        function Get-LinkTarget([string]$Path) {
            $item = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
            if (-not $item) { return '' }
            $property = $item.PSObject.Properties['Target']
            if (-not $property) { return '' }
            $target = @($property.Value)[0]
            if (-not $target) { return '' }
            return ([string]$target).TrimEnd('\', '/')
        }

        # ssh-keygen -Y verify (OpenSSH 8.1 or later) over SHA256SUMS.sshsig: 'ok', 'bad', or
        # 'old' when this ssh-keygen predates -Y.
        function Test-SshSignature([string]$Keygen, [string]$Signers, [string]$Signature, [string]$Sums) {
            # Redirect the file itself. Windows PowerShell's Process.StandardInput
            # can prepend a UTF-8 BOM even when writing directly to its BaseStream.
            $arguments = "-Y verify -f `"$Signers`" -I release -n `"$id`" -s `"$Signature`""
            $errors = Join-Path $temp 'verify.err'
            $process = Start-Process -FilePath $Keygen -ArgumentList $arguments -NoNewWindow -Wait -PassThru `
                -RedirectStandardInput $Sums -RedirectStandardError $errors `
                -RedirectStandardOutput (Join-Path $temp 'verify.out')
            if ($process.ExitCode -eq 0) { return 'ok' }
            $stderr = [IO.File]::ReadAllText($errors)
            if ($stderr -match 'illegal option|unknown option|unsupported') { return 'old' }
            return 'bad'
        }

        # OpenSSL 3 checks ed25519 with pkeyutl -rawin. Git for Windows' OpenSSL and RHEL's
        # openssl3 do; LibreSSL and OpenSSL 1.1.1 do not.
        function Find-OpenSsl3 {
            foreach ($candidate in @('openssl', 'openssl3', "$env:ProgramFiles\Git\usr\bin\openssl.exe")) {
                # The same program can be on PATH twice (Windows: System32\OpenSSH and Git's
                # usr\bin), so take the first.
                $command = @(Get-Command -Name $candidate -CommandType Application -ErrorAction SilentlyContinue) | Select-Object -First 1
                if (-not $command) { continue }
                $result = Invoke-Native $command.Source @('pkeyutl', '-help')
                if ($result.output -match '-rawin') { return $command.Source }
            }
            return ''
        }

        # The ba.cmd in the PATH folder: it runs the current version's executable, so updating
        # never rewrites it, and passes the exit code through.
        function Get-ShimText {
            # %~dp0 avoids embedding a non-ASCII profile name in a batch file.
            if ($shimDir -eq (Join-Path $prefix 'bin')) {
                $exe = "%~dp0..\current\bin\$cli.exe"
            } else {
                $exe = "$prefix\current\bin\$cli.exe".Replace('%', '%%')
                if ($exe -match '[^\x00-\x7f]') { Fail 'Use the default InstallDir with a non-ASCII prefix' }
            }
            return (@(
                '@echo off'
                '"' + $exe + '" %*'
                'exit /b %ERRORLEVEL%'
            ) -join "`r`n") + "`r`n"
        }

        # Add <Folder> to the user PATH, which shells started later inherit. The value is written
        # back with its own registry kind, so %VARS% in it stay unexpanded.
        function Add-UserPath([string]$Folder) {
            $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
            if (-not $key) { $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment') }
            try {
                $kind = [Microsoft.Win32.RegistryValueKind]::ExpandString
                $value = ''
                if ($key.GetValueNames() -contains 'Path') {
                    $value = [string]$key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
                    $kind = $key.GetValueKind('Path')
                }
                $entries = @()
                if ($value) { $entries = @($value -split ';' | Where-Object { $_ -ne '' }) }
                foreach ($entry in $entries) {
                    if ($entry.TrimEnd('\', '/') -ieq $Folder) { return 'present' }
                }
                $key.SetValue('Path', (@($entries) + $Folder) -join ';', $kind)
                return 'added'
            } finally {
                $key.Dispose()
            }
        }

        function Invoke-Uninstall {
            if (!(Test-Path -LiteralPath $receipt)) {
                Write-Host "There is no $name install at $prefix."
                return
            }
            if ((Get-LinkState $shim) -eq 'link') {
                Write-Warning "$shim is a link, not the file this installer writes; leaving it."
            } elseif (Test-Path -LiteralPath $shim -PathType Leaf) {
                if ((Get-Content -LiteralPath $shim -Raw) -eq (Get-ShimText)) {
                    Remove-Item -LiteralPath $shim -Force
                    Write-Host "Removed $shim"
                } else {
                    Write-Warning "$shim was not written by this installer; leaving it."
                }
            }
            if ((Get-LinkState $current) -eq 'link') {
                [IO.Directory]::Delete($current, $false)
            } elseif ((Get-LinkState $current) -eq 'other') {
                Write-Warning "$current is not a link this installer made; leaving it."
            }
            if (Test-Path -LiteralPath $versions) {
                foreach ($entry in @(Get-ChildItem -LiteralPath $versions -Force)) {
                    if ($entry.Attributes -band [IO.FileAttributes]::ReparsePoint) { continue }
                    if (!(Test-Path -LiteralPath "$($entry.FullName)\bin\baku.dll")) { continue }
                    try { Remove-Item -LiteralPath $entry.FullName -Recurse -Force }
                    catch { Write-Warning "could not remove $($entry.FullName): $($_.Exception.Message)" }
                }
                Remove-Item -LiteralPath $versions -Force -ErrorAction SilentlyContinue
            }
            if (Test-Path -LiteralPath $receipt) { Remove-Item -LiteralPath $receipt -Force }
            if ($shimDir.StartsWith($prefix + [IO.Path]::DirectorySeparatorChar, 'OrdinalIgnoreCase')) {
                $entries = @(Get-ChildItem -LiteralPath $shimDir -Force -ErrorAction SilentlyContinue)
                if ($entries.Count -eq 0) { Remove-Item -LiteralPath $shimDir -Force -ErrorAction SilentlyContinue }
            }
            $left = @(Get-ChildItem -LiteralPath $prefix -Force -ErrorAction SilentlyContinue)
            if ($left.Count -eq 0) {
                Remove-Item -LiteralPath $prefix -Force -ErrorAction SilentlyContinue
                Write-Host "Removed $prefix"
            } else {
                # Baku keeps its state in this folder too: only the install's files go.
                Write-Host "Removed the install from $prefix"
            }
            Write-Host "Settings and sessions stay in $env:APPDATA\$app and $env:USERPROFILE\.$app."
            Write-Host "Remove $shimDir from your PATH if it is there and nothing else uses it."
        }

        # ---- What this system is ---------------------------------------------------------------

        if ($PSVersionTable.PSVersion -lt [version]'5.1') {
            Fail "PowerShell 5.1 or later is required; this is $($PSVersionTable.PSVersion)"
        }
        if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT) {
            Fail "this installs $name on Windows x64; on Linux or macOS use: curl -fsSL $service/cli/stable/install | sh"
        }
        if ($env:PROCESSOR_ARCHITECTURE -ne 'AMD64') {
            Fail "there is no $name build for Windows $($env:PROCESSOR_ARCHITECTURE); there is one for Windows x64"
        }
        if (-not [Environment]::Is64BitProcess) {
            Fail 'run 64-bit PowerShell: the Windows x64 build needs it'
        }

        # ---- What this run installs, and where -------------------------------------------------

        $channel = $Channel
        if (-not $channel) { $channel = $env:BAKU_CHANNEL }
        $installVersion = $Version
        if (-not $installVersion) { $installVersion = $env:BAKU_INSTALL_VERSION }
        $releaseUrl = $ReleaseUrl
        if (-not $releaseUrl) { $releaseUrl = $env:BAKU_RELEASE_URL }
        $prefix = $Prefix
        if (-not $prefix) { $prefix = $env:BAKU_PREFIX }
        if (-not $prefix) {
            if (-not $env:LOCALAPPDATA) { Fail 'LOCALAPPDATA is not set; set BAKU_PREFIX to the folder Baku should install into' }
            $prefix = Join-Path $env:LOCALAPPDATA $app
        }
        $shimDir = $InstallDir
        if (-not $shimDir) { $shimDir = $env:BAKU_INSTALL }
        if (-not $shimDir) { $shimDir = Join-Path $prefix 'bin' }
        $prefix = Get-FullPath $prefix
        $shimDir = Get-FullPath $shimDir
        if ([IO.Path]::GetPathRoot($prefix).TrimEnd('\', '/') -eq $prefix) {
            Fail "BAKU_PREFIX must not be a drive root, and not '$prefix'"
        }
        $platform = 'windows-x64'
        $versions = Join-Path $prefix 'versions'
        $current = Join-Path $prefix 'current'
        $receipt = Join-Path $prefix 'install.json'
        $shim = Join-Path $shimDir "$cli.cmd"

        if (Test-Path -LiteralPath $receipt) {
            $existing = $null
            try { $existing = Get-Content -LiteralPath $receipt -Raw | ConvertFrom-Json }
            catch { Fail "$receipt is not JSON; remove it, or set BAKU_PREFIX to another folder" }
            if (-not $existing -or $existing.app -ne $app) {
                Fail "$prefix holds another program's install ($receipt); remove it, or set BAKU_PREFIX to another folder"
            }
        }

        if ((Get-LinkState $versions) -eq 'link') { Fail "$versions must be a real directory" }
        if ($Uninstall) {
            Invoke-Uninstall
            return
        }
        if (!(Test-Path -LiteralPath $receipt) -and
            ((Get-LinkState $current) -ne 'none' -or
             ((Test-Path -LiteralPath $versions) -and @(Get-ChildItem -LiteralPath $versions -Force).Count))) {
            Fail "$prefix has no $name receipt; refusing to replace an existing installation"
        }
        $shimText = Get-ShimText
        if ((Get-LinkState $shim) -ne 'none' -and
            ((Get-LinkState $shim) -eq 'link' -or (Get-Content -LiteralPath $shim -Raw) -ne $shimText)) {
            Fail "$shim already exists and is not this installer's shim"
        }
        New-Item -ItemType Directory -Force -Path $versions | Out-Null
        $temp = Join-Path $versions ('.install.' + [guid]::NewGuid().ToString('N').Substring(0, 8))
        New-Item -ItemType Directory -Path $temp | Out-Null
        try {
            $base = ''
            $manifest = ''
            if ($releaseUrl) {
                if ($releaseUrl -match '^[A-Za-z][A-Za-z0-9+.-]*://') {
                    $base = $releaseUrl.TrimEnd('/')
                } else {
                    if (-not (Test-Path -LiteralPath $releaseUrl -PathType Container)) {
                        Fail "BAKU_RELEASE_URL is not a folder or URL: $releaseUrl"
                    }
                    $resolved = [string](Resolve-Path -LiteralPath $releaseUrl).Path
                    # A rooted Windows path is already a file URI; a rooted Unix path is not.
                    $base = ([uri]$resolved).AbsoluteUri
                    if (-not $base) { $base = 'file://' + $resolved }
                    $base = $base.TrimEnd('/')
                }
                if (-not $channel) { $channel = 'local' }
            } elseif ($installVersion) {
                # It goes into a URL, so it must be a SemVer version, v?X.Y.Z[-prerelease], and
                # nothing that could point the download elsewhere.
                $semver = $installVersion
                if ($semver.StartsWith('v')) { $semver = $semver.Substring(1) }
                $core = $semver
                $pre = ''
                $dash = $semver.IndexOf('-')
                if ($dash -ge 0) {
                    $core = $semver.Substring(0, $dash)
                    $pre = $semver.Substring($dash + 1)
                }
                if ($core -notmatch '^\d+\.\d+\.\d+$' -or ($dash -ge 0 -and ($pre -notmatch '^[0-9A-Za-z][0-9A-Za-z.-]*$' -or $pre.Contains('..')))) {
                    Fail "-Version must be a version like 1.2.3 or 1.2.3-beta.1, not '$installVersion'"
                }
                $channel = 'stable'
                $base = "https://github.com/$repo/releases/download/v$semver"
            } else {
                if ($channel -and $channel -notin @('stable', 'dev')) {
                    Fail "BAKU_CHANNEL must be stable or dev, not $channel"
                }
                if (-not $channel) {
                    $probe = Join-Path $temp 'stable.json'
                    try {
                        Save-Url "$service/cli/stable.json" $probe
                        $channel = 'stable'
                    } catch {
                        if ((Format-Error $_) -like 'HTTP 404*') {
                            Write-Host "$name has no stable release yet; installing the newest dev build (BAKU_CHANNEL=stable requires stable)."
                            $channel = 'dev'
                        } else {
                            Fail "could not read $service/cli/stable.json ($(Format-Error $_))"
                        }
                    }
                }
                if ($channel -eq 'stable') {
                    $manifest = Join-Path $temp 'stable.json'
                    if (-not (Test-Path -LiteralPath $manifest)) {
                        try { Save-Url "$service/cli/stable.json" $manifest }
                        catch {
                            if ((Format-Error $_) -like 'HTTP 404*') { Fail "no stable release at $service yet" }
                            Fail "could not read $service/cli/stable.json ($(Format-Error $_))"
                        }
                    }
                } else {
                    $manifest = Join-Path $temp 'dev.json'
                    try { Save-Url "$service/cli/dev.json" $manifest }
                    catch { Fail "could not read $service/cli/dev.json ($(Format-Error $_))" }
                }
            }
            if ($base) { $where = $base } else { $where = "$service/cli/$channel.json" }

            # SHA256SUMS names every file of the release and carries the release key's signature;
            # with it checked, the files' names are the release's, and are only checked for shape
            # before one names a folder or a URL.
            $sums = Join-Path $temp 'SHA256SUMS'
            Fetch 'sha256sums' 'SHA256SUMS'
            $sshsig = ''
            $rawsig = ''
            if ($sshKey -and (Try-Fetch 'sha256sums-sshsig' 'SHA256SUMS.sshsig')) { $sshsig = Join-Path $temp 'SHA256SUMS.sshsig' }
            if ($signingKey -and (Try-Fetch 'sha256sums-sig' 'SHA256SUMS.sig')) { $rawsig = Join-Path $temp 'SHA256SUMS.sig' }
            $verified = ''
            $keygen = @(Get-Command -Name 'ssh-keygen' -CommandType Application -ErrorAction SilentlyContinue) | Select-Object -First 1
            if ($sshsig -and $keygen) {
                $signers = Join-Path $temp 'signers'
                [IO.File]::WriteAllText($signers, "release namespaces=`"$id`" ssh-ed25519 $sshKey`n", [System.Text.Encoding]::ASCII)
                $state = Test-SshSignature $keygen.Source $signers $sshsig $sums
                if ($state -eq 'ok') { $verified = 'ssh-keygen' }
                elseif ($state -eq 'bad') { Fail "SHA256SUMS does not carry the release key's signature; refusing to install" }
                # 'old': this ssh-keygen predates -Y, so OpenSSL below gets its turn.
            }
            if (-not $verified -and $rawsig) {
                $openssl = Find-OpenSsl3
                if ($openssl) {
                    $public = Join-Path $temp 'release.pub'
                    [IO.File]::WriteAllText($public, "-----BEGIN PUBLIC KEY-----`n$signingKey`n-----END PUBLIC KEY-----`n", [System.Text.Encoding]::ASCII)
                    $check = Invoke-Native $openssl @('pkeyutl', '-verify', '-pubin', '-inkey', $public, '-rawin', '-in', $sums, '-sigfile', $rawsig)
                    if ($check.code -ne 0) { Fail "SHA256SUMS does not carry the release key's signature; refusing to install" }
                    $verified = 'openssl'
                }
            }
            if (-not $verified) {
                if (-not $signingKey -and -not $sshKey) {
                    Fail "this install script carries no release key, so it can't verify a release"
                }
                if (-not $sshsig -and -not $rawsig) {
                    Fail "the release at $where is not signed (no SHA256SUMS.sig or SHA256SUMS.sshsig); refusing to install"
                }
                Fail "can't check the release's signature: it needs ssh-keygen from OpenSSH 8.1 or later, or OpenSSL 3.`nWindows: Settings > Apps > Optional features > OpenSSH Client, then run this again.`nOr install Git for Windows, which brings its own OpenSSL 3."
            }
            Write-Host "Verified the release's signature ($verified)."

            $archive = ''
            $expected = ''
            $pattern = '^' + [regex]::Escape($app) + '-.+-' + [regex]::Escape($platform) + '\.zip$'
            foreach ($line in [IO.File]::ReadAllLines($sums)) {
                $parts = @($line -split '\s+', 2)
                if ($parts.Count -ne 2) { continue }
                if ($parts[0] -notmatch '^[0-9A-Fa-f]{64}$') { continue }
                $file = $parts[1].Trim().TrimStart('*')
                if ($file -match $pattern) { $archive = $file; $expected = $parts[0]; break }
            }
            if (-not $archive) { Fail "the release at $where has no $platform build" }
            if ($archive -match '[\\/]') { Fail "the release at $where names an unexpected file '$archive'" }
            $version = $archive.Substring($app.Length + 1)
            $suffix = "-$platform.zip"
            $version = $version.Substring(0, $version.Length - $suffix.Length)
            if ($version -notmatch '^[0-9A-Za-z][0-9A-Za-z.-]*$' -or $version.Contains('..')) {
                Fail "the release at $where has an unexpected version '$version'"
            }
            $target = Join-Path $versions $version
            $previous = ''
            $oldTarget = Get-LinkTarget $current
            if ($oldTarget) {
                $leaf = Split-Path -Leaf $oldTarget
                if ($leaf -match '^[0-9A-Za-z][0-9A-Za-z.-]*$') { $previous = $leaf }
            }
            if ($installVersion -and !$releaseUrl -and $version -ne $semver) {
                Fail "requested $semver but the signed archive is $version"
            }
            if ($oldTarget -eq $target -and (Test-Path -LiteralPath (Join-Path (Join-Path $target 'bin') "$cli.exe"))) {
                Write-Host "$name $version is already installed and current."
                return
            }

            if ($base) { $url = "$base/$archive" } else { $url = "$service/files/$expected/$archive" }
            Write-Host "Downloading $name $version ($channel) for $platform..."
            $zip = Join-Path $temp $archive
            try { Save-Url $url $zip }
            catch { Fail "could not download $url ($(Format-Error $_))" }
            $actual = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($actual -ne $expected.ToLowerInvariant()) {
                Fail "checksum mismatch for $archive (expected $expected, got $actual)"
            }

            # An archive holds the install's tree at its root or in one folder named after it.
            $unpacked = Join-Path $temp 'unpacked'
            New-Item -ItemType Directory -Path $unpacked | Out-Null
            try { Add-Type -AssemblyName System.IO.Compression.FileSystem -ErrorAction Stop } catch { }
            try {
                $zipFile = 'System.IO.Compression.ZipFile' -as [type]
                if ($zipFile) { $zipFile::ExtractToDirectory($zip, $unpacked) }
                else { Expand-Archive -LiteralPath $zip -DestinationPath $unpacked -Force }
            } catch { Fail "$archive could not be unpacked: $($_.Exception.Message)" }
            Remove-Item -LiteralPath $zip -Force
            $package = ''
            if (Test-Path -LiteralPath (Join-Path (Join-Path $unpacked 'bin') "$cli.exe")) {
                $package = $unpacked
            } else {
                $candidates = @(Get-ChildItem -LiteralPath $unpacked -Directory |
                    Where-Object { Test-Path -LiteralPath (Join-Path (Join-Path $_.FullName 'bin') "$cli.exe") })
                if ($candidates.Count -eq 1) { $package = $candidates[0].FullName }
            }
            if (-not $package) { Fail "$archive is not a $name $platform build: it has no bin\$cli.exe" }
            foreach ($file in @("$cli.exe", "$cli-daemon.exe", 'baku.dll')) {
                if (-not (Test-Path -LiteralPath (Join-Path (Join-Path $package 'bin') $file))) {
                    Fail "$archive is not a $name $platform build: bin\$file is missing"
                }
            }
            if (-not (Test-Path -LiteralPath (Join-Path (Join-Path $package 'lib') '5.3') -PathType Container)) {
                Fail "$archive is not a $name $platform build: lib\5.3 is missing"
            }
            if (-not (Test-Path -LiteralPath (Join-Path (Join-Path (Join-Path $package 'skills') 'baku') 'SKILL.md'))) {
                Fail "$archive is not a $name $platform build: skills\baku\SKILL.md is missing"
            }
            if (-not (Test-Path -LiteralPath (Join-Path $package 'LICENSE'))) {
                Fail "$archive is not a $name $platform build: LICENSE is missing"
            }
            # It runs, and it is this version: the archive is whole before current names it.
            $start = Invoke-Native (Join-Path (Join-Path $package 'bin') "$cli.exe") @('--version')
            if ($start.code -ne 0) {
                Fail "$cli --version from $archive failed (exit $($start.code)): $($start.output.Trim())"
            }
            $reported = ($start.output.Trim() -split "`r?`n")[0]
            if ($reported -ne "$cli $version" -and -not $reported.StartsWith("$cli $version ")) {
                Fail "$cli --version from $archive says '$reported', not '$cli $version'"
            }

            # A copy of this version that is not current (a failed or older install) is replaced.
            if ((Get-LinkState $target) -ne 'none') {
                if ((Get-LinkState $target) -eq 'link' -or !(Test-Path -LiteralPath "$target\bin\baku.dll")) {
                    Fail "$target exists and is not a Baku version"
                }
                Remove-Item -LiteralPath $target -Recurse -Force
            }
            Move-Item -LiteralPath $package -Destination $target
            if ((Get-LinkState $current) -eq 'other') {
                Fail "$current exists and is not a link; remove it, or set BAKU_PREFIX to another folder"
            }
            # The new link is made first; then the old one goes and the new one takes its name.
            $newLink = Join-Path $temp 'current'
            New-Item -ItemType Junction -Path $newLink -Value $target | Out-Null
            $backup = Join-Path $temp 'previous'
            if ((Get-LinkState $current) -eq 'link') { [IO.Directory]::Move($current, $backup) }
            try { [IO.Directory]::Move($newLink, $current) }
            catch {
                if ((Get-LinkState $backup) -eq 'link') { [IO.Directory]::Move($backup, $current) }
                throw
            } finally {
                foreach ($link in $newLink, $backup) {
                    if ((Get-LinkState $link) -eq 'link') { [IO.Directory]::Delete($link, $false) }
                }
            }

            # The receipt: only an install from a channel updates itself; one from elsewhere
            # (BAKU_RELEASE_URL without a channel) has none.
            if ($channel -eq 'stable' -or $channel -eq 'dev') {
                $data = [ordered]@{ app = $app; artifact = 'cli'; channel = $channel; method = 'direct'; root = $prefix }
            } else {
                $data = [ordered]@{ app = $app; artifact = 'cli'; method = 'direct'; root = $prefix }
            }
            $receiptTemp = Join-Path $temp 'install.json'
            [IO.File]::WriteAllText($receiptTemp, ($data | ConvertTo-Json -Compress) + "`n", (New-Object System.Text.UTF8Encoding($false)))
            Move-Item -LiteralPath $receiptTemp -Destination $receipt -Force

            # Keep the current version and the one before it, which a session may still be running.
            $removed = @()
            foreach ($dir in @(Get-ChildItem -LiteralPath $versions -Directory -Force)) {
                if ($dir.Name.StartsWith('.') -or ($dir.Attributes -band [IO.FileAttributes]::ReparsePoint)) { continue }
                if (!(Test-Path -LiteralPath "$($dir.FullName)\bin\baku.dll")) { continue }
                if ($dir.Name -eq $version) { continue }
                if ($previous -and $dir.Name -eq $previous) { continue }
                try { Remove-Item -LiteralPath $dir.FullName -Recurse -Force; $removed += $dir.Name }
                catch { Write-Warning "left $($dir.FullName) in place: $($_.Exception.Message)" }
            }

            New-Item -ItemType Directory -Force -Path $shimDir | Out-Null
            $shimTemp = Join-Path $temp "$cli.cmd"
            [IO.File]::WriteAllText($shimTemp, $shimText, [System.Text.Encoding]::ASCII)
            Move-Item -LiteralPath $shimTemp -Destination $shim -Force
            $pathState = 'failed'
            if ($NoPath) { $pathState = 'skip' }
            else {
                try { $pathState = Add-UserPath $shimDir }
                catch { Write-Warning "could not add $shimDir to PATH: $($_.Exception.Message)" }
            }

            $installed = Join-Path (Join-Path (Join-Path $prefix 'current') 'bin') "$cli.exe"
            $check = Invoke-Native $installed @('--version')
            if ($check.code -ne 0) {
                Fail "installed $version to $target, but $installed --version failed (exit $($check.code)): $($check.output.Trim())"
            }
            Write-Host "Installed $name $version ($channel) to $target"
            Write-Host "  $installed"
            Write-Host "  $shim"
            if (Test-Path -LiteralPath "$current\skills\baku" -PathType Container) {
                Write-Host "Bundled baku skill: $current\skills\baku"
                Write-Host "Copy or symlink it to ~/.config/opencode/skills/baku or ~/.claude/skills/baku, then run $cli guide."
            }
            if ($removed.Count -gt 0) { Write-Host "Removed $($removed -join ', ')." }
            if ($pathState -eq 'added') {
                Write-Host "Added $shimDir to your PATH; open a new terminal to run $cli."
            } elseif ($pathState -eq 'present') {
                Write-Host "$shimDir is on your PATH; open a new terminal if $cli is not found."
            } elseif ($pathState -eq 'failed') {
                Write-Host "Could not add $shimDir to your PATH; add it in System Properties > Environment Variables to run $cli."
            }
            if ($previous -and $previous -ne $version) {
                Write-Host "A session already running keeps $previous until: $cli session.save, then $cli session.shutdown."
            }
        } finally {
            Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue
        }
    } catch {
        $message = $_.Exception.Message
        if (-not $message.StartsWith("${cli}: ")) { $message = "${cli}: $message" }
        throw $message
    }
}
