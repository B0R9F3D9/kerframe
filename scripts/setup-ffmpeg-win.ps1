<#
.SYNOPSIS
    Installs a pinned GPL-shared FFmpeg 8.x build for Kerframe (rsmpeg 0.18 /
    rusty_ffmpeg 0.16.7) on Windows x64.

.DESCRIPTION
    rsmpeg 0.18 links against FFmpeg 8.x through rusty_ffmpeg 0.16.7. This script
    downloads the pinned BtbN FFmpeg-Builds GPL shared win64 archive for the
    requested FFmpeg 8.x release line (8.0 or 8.1; never FFmpeg master, 7.x or
    9.x), verifies the archive size and SHA-256, validates its FFmpeg artifacts,
    installs it safely (staging + backup + rollback), and configures the
    following environment variables for the current session and persistently for
    the current user:

      FFMPEG_LIBS_DIR    = <InstallDir>\lib
      FFMPEG_INCLUDE_DIR = <InstallDir>\include
      FFMPEG_LINK_MODE   = dynamic
      LIBCLANG_PATH      = directory containing libclang.dll
      PATH               = <InstallDir>\bin and the libclang directory prepended

    On Windows, rusty_ffmpeg 0.16.7 ignores FFMPEG_PKG_CONFIG_PATH and
    PKG_CONFIG_PATH and only supports FFMPEG_LIBS_DIR + FFMPEG_INCLUDE_DIR +
    FFMPEG_LINK_MODE (static|dynamic) or vcpkg. This script therefore does not
    set pkg-config variables on Windows; lib\pkgconfig in the archive is
    optional and only used by the pkg-config path on Linux/macOS (where Kerframe
    enables link_system_ffmpeg). FFMPEG_LINK_MODE=dynamic links against the
    shared archive import libraries (avcodec.lib / libavcodec.dll.a, etc.) and
    the runtime DLLs (avcodec-*.dll, etc.) are loaded from <InstallDir>\bin via
    PATH.

    bindgen (used by rusty_ffmpeg) requires libclang; this script locates an x64
    LLVM/libclang.dll installation, exports LIBCLANG_PATH, and prepends the
    LLVM bin directory to PATH.

    Required artifacts validated both in the downloaded archive and after
    installation: bin\ffmpeg.exe, bin\ffprobe.exe, the 7 shared DLLs
    (avcodec, avdevice, avfilter, avformat, avutil, swresample, swscale) in bin,
    include\libavcodec\avcodec.h, and the 7 import libraries (avcodec.lib or
    libavcodec.dll.a and equivalents) in lib. lib\pkgconfig is optional.

    This script requires 64-bit Windows on x64/AMD64 and x64 libclang. It does
    not support ARM64 or non-Windows hosts.

.PARAMETER Version
    FFmpeg 8.x version to install. Defaults to "8.0". Accepted forms: "8"
    (normalized to "8.0"), "8.0", "8.0.1", "8.1", "8.1.4", and other patch
    versions within the pinned 8.0 or 8.1 release lines. PATCH VERSIONS ARE NOT
    MATCHED EXACTLY: the requested minor line selects the pinned archive for
    that line (8.0 -> ffmpeg-n8.0.1-66-g27b8d1a017-win64-gpl-shared-8.0.zip;
    8.1 -> ffmpeg-n8.1.4-54-gc9f829d653-win64-gpl-shared-8.1.zip), so for example "8.1.999"
    installs the pinned 8.1.4 archive. Non-8 majors (7.x, 9.x), unsupported
    minor lines (for example 8.2), "master", "latest" and invalid strings are
    rejected with an error. Existing-installation reuse also compares the 8.x
    release line (major.minor), not the patch version.

.PARAMETER InstallDir
    Destination directory. Defaults to %LOCALAPPDATA%\kerframe\ffmpeg8 when
    omitted or empty. Environment variables and a leading "~\" / "~/" are
    expanded. Dangerous locations are rejected: drive/UNC roots, USERPROFILE,
    HOME, WINDIR/SystemRoot, ProgramFiles, ProgramFiles(x86), ProgramData,
    LOCALAPPDATA, APPDATA, the current directory, and ancestors of those paths.
    Existing installations are replaced through a staging directory and backup
    with rollback; the old directory is moved to a backup and restored if the
    swap or post-install validation fails.

.PARAMETER Force
    Re-download and reinstall even if a valid FFmpeg 8.x installation is already
    present in InstallDir. Without -Force, an existing installation of a
    different 8.x release line is an error (use -Force or a matching -Version),
    and a non-empty directory with an incomplete/invalid installation is an
    error (use -Force to replace it).

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File scripts\setup-ffmpeg-win.ps1

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File scripts\setup-ffmpeg-win.ps1 -Version 8.1 -InstallDir D:\tools\ffmpeg8 -Force

.NOTES
    Run from a 64-bit Windows PowerShell 5.1 (or newer) prompt. Restart your
    terminal/IDE after the script finishes so the persistent user PATH,
    FFMPEG_LIBS_DIR, FFMPEG_INCLUDE_DIR, FFMPEG_LINK_MODE and LIBCLANG_PATH are
    inherited.
#>
[CmdletBinding()]
param(
    [string]$Version = "8.0",
    [string]$InstallDir = "",
    [switch]$Force
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

# Pinned BtbN/FFmpeg-Builds Windows x64 GPL-shared archives for FFmpeg 8.x
# release lines. Every download is pinned to a concrete release tag, an 8.x
# asset, an exact byte size and a SHA-256 digest; add new 8.x lines explicitly
# rather than falling back to rolling/master builds.
#
# Patch versions in -Version select a release line; they are not matched to an
# exact archive patch (for example, -Version 8.1.999 selects the pinned 8.1.4
# archive for line 8.1).
$PinnedArchives = @{
    "8.0" = @{
        Tag    = "autobuild-2026-02-28-12-59"
        Asset  = "ffmpeg-n8.0.1-66-g27b8d1a017-win64-gpl-shared-8.0.zip"
        Size   = 92335263
        Sha256 = "8b90cd275b3502ba0e16ef00f3bf1844130a8340ea63831eab3398d1907b38d1"
    }
    "8.1" = @{
        Tag    = "autobuild-2026-12-31-12-43"
        Asset  = "ffmpeg-n8.1.4-54-gc9f829d653-win64-gpl-shared-8.1.zip"
        Size   = 92843539
        Sha256 = "db6107430089b8c09ba0b1ea90a92e866d14b86b74e7b1065103f8c37545b3c6"
    }
}
$ReleaseBaseUrl = "https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download"

# The 7 FFmpeg libraries referenced by rusty_ffmpeg 0.16.7 (build.rs LIBS).
$RequiredLibraryNames = @(
    "avcodec",
    "avdevice",
    "avfilter",
    "avformat",
    "avutil",
    "swresample",
    "swscale"
)

function ConvertTo-UnquotedValue {
    param([AllowNull()][AllowEmptyString()][string]$Value)
    if ($null -eq $Value) { return "" }
    $trimmed = $Value.Trim()
    if ($trimmed.Length -ge 2 -and $trimmed.StartsWith('"') -and $trimmed.EndsWith('"')) {
        $trimmed = $trimmed.Substring(1, $trimmed.Length - 2).Trim()
    }
    return $trimmed
}

function Remove-TrailingPathSeparators {
    param([AllowNull()][AllowEmptyString()][string]$PathValue)
    if ($null -eq $PathValue) { return "" }
    $value = $PathValue.Trim()
    if ($value.Length -eq 0) { return "" }
    # Preserve drive roots such as C:\ (and normalize C:/ or C:\\ to C:\).
    if ($value -match '^[A-Za-z]:[\\/]+$') {
        return ($value.Substring(0, 2) + "\")
    }
    while ($value.Length -gt 1 -and ($value.EndsWith("\") -or $value.EndsWith("/"))) {
        if ($value -match '^[A-Za-z]:$') { break }
        $value = $value.Substring(0, $value.Length - 1)
    }
    return $value
}

function ConvertTo-NormalizedPathEntry {
    param([AllowNull()][AllowEmptyString()][string]$Entry)
    $value = ConvertTo-UnquotedValue -Value $Entry
    if ($value.Length -eq 0) { return "" }
    return (Remove-TrailingPathSeparators -PathValue $value)
}

function Add-PathEntry {
    param(
        [AllowNull()][AllowEmptyString()][string]$CurrentValue,
        [Parameter(Mandatory = $true)][string]$Entry
    )
    $normalizedEntry = ConvertTo-NormalizedPathEntry -Entry $Entry
    if ($normalizedEntry.Length -eq 0) {
        throw "Cannot add an empty entry to PATH."
    }
    $result = New-Object System.Collections.Generic.List[string]
    # Prepend the new entry first so it takes precedence, then preserve existing
    # entries in order while deduplicating case-insensitively.
    $result.Add($normalizedEntry)
    if (-not [string]::IsNullOrWhiteSpace($CurrentValue)) {
        foreach ($part in ($CurrentValue -split ";")) {
            $normalizedPart = ConvertTo-NormalizedPathEntry -Entry $part
            if ($normalizedPart.Length -eq 0) { continue }
            $duplicate = $false
            foreach ($existing in $result) {
                if ($existing -ieq $normalizedPart) {
                    $duplicate = $true
                    break
                }
            }
            if (-not $duplicate) {
                $result.Add($normalizedPart)
            }
        }
    }
    return ($result.ToArray() -join ";")
}

function Invoke-CapturedCommand {
    param(
        [Parameter(Mandatory = $true)][string]$FilePath,
        [string[]]$Arguments = @()
    )
    if ([string]::IsNullOrWhiteSpace($FilePath)) {
        return [PSCustomObject]@{
            ExitCode = -1
            Output   = ""
            Error    = "Empty command path."
        }
    }
    if ([System.IO.Path]::IsPathRooted($FilePath)) {
        if (-not (Test-Path -LiteralPath $FilePath -PathType Leaf)) {
            return [PSCustomObject]@{
                ExitCode = -1
                Output   = ""
                Error    = "Executable not found: '$FilePath'."
            }
        }
    } else {
        $commandInfo = Get-Command -Name $FilePath -CommandType Application -ErrorAction SilentlyContinue |
            Select-Object -First 1
        if (-not [bool]$commandInfo) {
            return [PSCustomObject]@{
                ExitCode = -1
                Output   = ""
                Error    = "Command not found on PATH: '$FilePath'."
            }
        }
    }
    $previousPreference = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        $rawOutput = @(& $FilePath @Arguments 2>&1)
        $nativeExitCode = $LASTEXITCODE
        $lines = New-Object System.Collections.Generic.List[string]
        foreach ($item in $rawOutput) {
            if ($null -ne $item) {
                $lines.Add([string]$item)
            }
        }
        return [PSCustomObject]@{
            ExitCode = [int]$nativeExitCode
            Output   = ($lines.ToArray() -join "`n")
            Error    = ""
        }
    } catch {
        return [PSCustomObject]@{
            ExitCode = -1
            Output   = ""
            Error    = $_.Exception.Message
        }
    } finally {
        $ErrorActionPreference = $previousPreference
    }
}

function Get-FfmpegVersionInfo {
    param([Parameter(Mandatory = $true)][string]$FfmpegExe)
    $result = Invoke-CapturedCommand -FilePath $FfmpegExe -Arguments @("-version")
    if ($result.ExitCode -ne 0) { return $null }
    $lines = @($result.Output -split "`r?`n")
    $firstLine = ""
    if ($lines.Count -gt 0) {
        $firstLine = [string]$lines[0]
    }
    $match = [regex]::Match($result.Output, 'ffmpeg version\s+n?([0-9]+)\.([0-9]+)(?:\.([0-9]+))?')
    if (-not $match.Success) { return $null }
    $major = [int]$match.Groups[1].Value
    $minor = [int]$match.Groups[2].Value
    $patch = $null
    if ($match.Groups[3].Success) {
        $patch = [int]$match.Groups[3].Value
    }
    return [PSCustomObject]@{
        VersionLine = $firstLine
        Major       = $major
        Minor       = $minor
        Patch       = $patch
        ReleaseLine = ("{0}.{1}" -f $major, $minor)
    }
}

function Get-InstallationProblems {
    param([Parameter(Mandatory = $true)][string]$Root)
    $problems = New-Object System.Collections.Generic.List[string]
    $requiredRelativeFiles = @(
        "bin\ffmpeg.exe",
        "bin\ffprobe.exe",
        "include\libavcodec\avcodec.h"
    )
    foreach ($relativePath in $requiredRelativeFiles) {
        $fullPath = Join-Path -Path $Root -ChildPath $relativePath
        if (-not (Test-Path -LiteralPath $fullPath -PathType Leaf)) {
            $problems.Add("missing file: $relativePath")
        }
    }

    $binDir = Join-Path -Path $Root -ChildPath "bin"
    if (Test-Path -LiteralPath $binDir -PathType Container) {
        foreach ($libName in $RequiredLibraryNames) {
            $foundDll = $false
            $versionedDlls = @(Get-ChildItem -LiteralPath $binDir -File -Filter "${libName}-*.dll" -ErrorAction SilentlyContinue)
            if ($versionedDlls.Count -gt 0) { $foundDll = $true }
            if (-not $foundDll) {
                $plainDlls = @(Get-ChildItem -LiteralPath $binDir -File -Filter "${libName}.dll" -ErrorAction SilentlyContinue)
                if ($plainDlls.Count -gt 0) { $foundDll = $true }
            }
            if (-not $foundDll) {
                $problems.Add("missing shared DLL: bin\${libName}-*.dll (or bin\${libName}.dll)")
            }
        }
    } else {
        $problems.Add("missing directory: bin")
    }

    $libDir = Join-Path -Path $Root -ChildPath "lib"
    if (Test-Path -LiteralPath $libDir -PathType Container) {
        foreach ($libName in $RequiredLibraryNames) {
            $msvcImportLib = Join-Path -Path $libDir -ChildPath "${libName}.lib"
            $mingwImportLib = Join-Path -Path $libDir -ChildPath "lib${libName}.dll.a"
            $hasImportLib = (Test-Path -LiteralPath $msvcImportLib -PathType Leaf) -or
                (Test-Path -LiteralPath $mingwImportLib -PathType Leaf)
            if (-not $hasImportLib) {
                $problems.Add("missing import library: lib\${libName}.lib or lib\lib${libName}.dll.a")
            }
        }
    } else {
        $problems.Add("missing directory: lib")
    }

    $includeDir = Join-Path -Path $Root -ChildPath "include"
    if (-not (Test-Path -LiteralPath $includeDir -PathType Container)) {
        $problems.Add("missing directory: include")
    }
    $ffmpeg = Join-Path $Root "bin\ffmpeg.exe"
    if ($problems.Count -eq 0) {
        $build = Invoke-CapturedCommand $ffmpeg @("-version")
        if ($build.ExitCode -ne 0 -or $build.Output -match '--enable-(nonfree|libfdk-aac)') {
            $problems.Add("invalid or nonredistributable FFmpeg build")
        }
        foreach ($flag in @("gpl", "version3", "shared", "libx264", "libx265", "libsvtav1", "libvidstab", "librubberband")) {
            if ($build.Output -notmatch "--enable-$flag\b") { $problems.Add("missing --enable-$flag") }
        }
        $encoders = Invoke-CapturedCommand $ffmpeg @("-hide_banner", "-encoders")
        foreach ($encoder in @("libx264", "libx265", "libsvtav1")) {
            if ($encoders.ExitCode -ne 0 -or $encoders.Output -notmatch "\s$encoder\s") {
                $problems.Add("missing encoder $encoder")
            }
        }
    }
    return $problems.ToArray()
}

function Get-PkgConfigStatus {
    param([Parameter(Mandatory = $true)][string]$Root)
    $pkgConfigDir = Join-Path -Path $Root -ChildPath "lib\pkgconfig"
    $present = New-Object System.Collections.Generic.List[string]
    $missing = New-Object System.Collections.Generic.List[string]
    foreach ($libName in $RequiredLibraryNames) {
        $pcName = "lib${libName}.pc"
        $pcPath = Join-Path -Path $pkgConfigDir -ChildPath $pcName
        if (Test-Path -LiteralPath $pcPath -PathType Leaf) {
            $present.Add($pcName)
        } else {
            $missing.Add($pcName)
        }
    }
    return [PSCustomObject]@{
        Present = @($present.ToArray())
        Missing = @($missing.ToArray())
    }
}

function Get-ExistingInstallationState {
    param(
        [Parameter(Mandatory = $true)][string]$Root,
        [Parameter(Mandatory = $true)][string]$ExpectedReleaseLine
    )
    if (-not (Test-Path -LiteralPath $Root)) {
        return [PSCustomObject]@{
            State       = "Absent"
            Problems    = @()
            VersionInfo = $null
            ReleaseLine = $null
            VersionLine = ""
        }
    }
    if (-not (Test-Path -LiteralPath $Root -PathType Container)) {
        return [PSCustomObject]@{
            State       = "NotDirectory"
            Problems    = @()
            VersionInfo = $null
            ReleaseLine = $null
            VersionLine = ""
        }
    }
    $existingChildren = @(Get-ChildItem -LiteralPath $Root -Force)
    if ($existingChildren.Count -eq 0) {
        return [PSCustomObject]@{
            State       = "Empty"
            Problems    = @()
            VersionInfo = $null
            ReleaseLine = $null
            VersionLine = ""
        }
    }

    $problems = New-Object System.Collections.Generic.List[string]
    foreach ($problem in @(Get-InstallationProblems -Root $Root)) {
        $problems.Add([string]$problem)
    }

    $ffmpegExe = Join-Path -Path $Root -ChildPath "bin\ffmpeg.exe"
    $ffprobeExe = Join-Path -Path $Root -ChildPath "bin\ffprobe.exe"
    $versionInfo = $null
    $versionLine = ""

    if (Test-Path -LiteralPath $ffmpegExe -PathType Leaf) {
        $versionInfo = Get-FfmpegVersionInfo -FfmpegExe $ffmpegExe
        if ($null -ne $versionInfo) {
            $versionLine = $versionInfo.VersionLine
        } else {
            $problems.Add("could not run or parse 'bin\ffmpeg.exe -version'")
        }
    }
    if (Test-Path -LiteralPath $ffprobeExe -PathType Leaf) {
        $probeResult = Invoke-CapturedCommand -FilePath $ffprobeExe -Arguments @("-version")
        if ($probeResult.ExitCode -ne 0) {
            $problems.Add("'bin\ffprobe.exe -version' failed with exit code $($probeResult.ExitCode)")
        }
    }

    $problemArray = @($problems.ToArray())
    if ($problemArray.Count -gt 0 -or $null -eq $versionInfo) {
        return [PSCustomObject]@{
            State       = "Invalid"
            Problems    = $problemArray
            VersionInfo = $versionInfo
            ReleaseLine = $null
            VersionLine = $versionLine
        }
    }
    if ($versionInfo.Major -ne 8) {
        return [PSCustomObject]@{
            State       = "WrongMajor"
            Problems    = @()
            VersionInfo = $versionInfo
            ReleaseLine = $versionInfo.ReleaseLine
            VersionLine = $versionLine
        }
    }
    if ($versionInfo.ReleaseLine -ne $ExpectedReleaseLine) {
        return [PSCustomObject]@{
            State       = "Mismatch"
            Problems    = @()
            VersionInfo = $versionInfo
            ReleaseLine = $versionInfo.ReleaseLine
            VersionLine = $versionLine
        }
    }
    return [PSCustomObject]@{
        State       = "Valid"
        Problems    = @()
        VersionInfo = $versionInfo
        ReleaseLine = $versionInfo.ReleaseLine
        VersionLine = $versionLine
    }
}

function Resolve-LibClangDir {
    $rawCandidates = New-Object System.Collections.Generic.List[string]

    $processLibClang = [Environment]::GetEnvironmentVariable("LIBCLANG_PATH", "Process")
    if (-not [string]::IsNullOrWhiteSpace($processLibClang)) {
        $rawCandidates.Add($processLibClang)
    }

    $whereExe = "where.exe"
    $systemRoot = [Environment]::GetEnvironmentVariable("SystemRoot", "Process")
    if (-not [string]::IsNullOrWhiteSpace($systemRoot)) {
        $systemWhere = Join-Path -Path $systemRoot -ChildPath "System32\where.exe"
        if (Test-Path -LiteralPath $systemWhere -PathType Leaf) {
            $whereExe = $systemWhere
        }
    }

    $whereLibClang = Invoke-CapturedCommand -FilePath $whereExe -Arguments @("libclang.dll")
    if ($whereLibClang.ExitCode -eq 0 -and -not [string]::IsNullOrWhiteSpace($whereLibClang.Output)) {
        foreach ($line in @($whereLibClang.Output -split "`r?`n")) {
            $trimmedLine = $line.Trim()
            if ($trimmedLine.Length -gt 0) {
                $rawCandidates.Add((Split-Path -Parent $trimmedLine))
            }
        }
    }

    $whereClang = Invoke-CapturedCommand -FilePath $whereExe -Arguments @("clang.exe")
    if ($whereClang.ExitCode -eq 0 -and -not [string]::IsNullOrWhiteSpace($whereClang.Output)) {
        foreach ($line in @($whereClang.Output -split "`r?`n")) {
            $trimmedLine = $line.Trim()
            if ($trimmedLine.Length -gt 0) {
                $rawCandidates.Add((Split-Path -Parent $trimmedLine))
            }
        }
    }

    $programFiles = [Environment]::GetEnvironmentVariable("ProgramFiles", "Process")
    if (-not [string]::IsNullOrWhiteSpace($programFiles)) {
        $rawCandidates.Add((Join-Path -Path $programFiles -ChildPath "LLVM\bin"))
    }
    $programFilesX86 = [Environment]::GetEnvironmentVariable("ProgramFiles(x86)", "Process")
    if (-not [string]::IsNullOrWhiteSpace($programFilesX86)) {
        $rawCandidates.Add((Join-Path -Path $programFilesX86 -ChildPath "LLVM\bin"))
    }

    foreach ($candidate in $rawCandidates) {
        if ([string]::IsNullOrWhiteSpace($candidate)) { continue }
        $directoryCandidate = ConvertTo-UnquotedValue -Value $candidate
        if ($directoryCandidate.Length -eq 0) { continue }
        # Accept LIBCLANG_PATH pointing directly at libclang.dll as well as a directory.
        if ($directoryCandidate.EndsWith("libclang.dll", [System.StringComparison]::OrdinalIgnoreCase)) {
            $parent = Split-Path -Parent $directoryCandidate
            if ([string]::IsNullOrWhiteSpace($parent)) { continue }
            $directoryCandidate = $parent
        }
        try {
            $directoryCandidate = [System.IO.Path]::GetFullPath($directoryCandidate)
        } catch {
            continue
        }
        $dllPath = Join-Path -Path $directoryCandidate -ChildPath "libclang.dll"
        if (Test-Path -LiteralPath $dllPath -PathType Leaf) {
            return (Remove-TrailingPathSeparators -PathValue $directoryCandidate)
        }
    }
    return $null
}

function Resolve-InstallDirPath {
    param([AllowNull()][AllowEmptyString()][string]$RawInstallDir)
    $value = ""
    if (-not [string]::IsNullOrWhiteSpace($RawInstallDir)) {
        $value = ConvertTo-UnquotedValue -Value $RawInstallDir
    }
    if ($value.Length -eq 0) {
        $localAppData = [Environment]::GetEnvironmentVariable("LOCALAPPDATA", "Process")
        if ([string]::IsNullOrWhiteSpace($localAppData)) {
            throw "LOCALAPPDATA is not set in this environment, so the default -InstallDir cannot be resolved. Pass -InstallDir explicitly (for example -InstallDir `$env:USERPROFILE\kerframe\ffmpeg8)."
        }
        $value = Join-Path -Path $localAppData -ChildPath "kerframe\ffmpeg8"
    }
    $expanded = [Environment]::ExpandEnvironmentVariables($value)
    if ($expanded -eq "~" -or $expanded.StartsWith("~\") -or $expanded.StartsWith("~/")) {
        $userProfile = [Environment]::GetEnvironmentVariable("USERPROFILE", "Process")
        if ([string]::IsNullOrWhiteSpace($userProfile)) {
            $userProfile = [Environment]::GetFolderPath("UserProfile")
        }
        if ([string]::IsNullOrWhiteSpace($userProfile)) {
            throw "Cannot expand '~' in -InstallDir because USERPROFILE is not set."
        }
        if ($expanded.Length -le 1) {
            $expanded = $userProfile
        } else {
            $remainder = $expanded.Substring(2)
            while ($remainder.StartsWith("\") -or $remainder.StartsWith("/")) {
                $remainder = $remainder.Substring(1)
            }
            if ($remainder.Length -eq 0) {
                $expanded = $userProfile
            } else {
                $expanded = Join-Path -Path $userProfile -ChildPath $remainder
            }
        }
    }
    try {
        $fullPath = $expanded
        if (-not [System.IO.Path]::IsPathRooted($fullPath)) {
            $currentLocation = (Get-Location).ProviderPath
            $fullPath = Join-Path -Path $currentLocation -ChildPath $fullPath
        }
        $fullPath = [System.IO.Path]::GetFullPath($fullPath)
    } catch {
        throw "Invalid -InstallDir '$RawInstallDir': $($_.Exception.Message)"
    }
    $fullPath = Remove-TrailingPathSeparators -PathValue $fullPath
    if ($fullPath.Length -eq 0) {
        throw "Invalid -InstallDir: resolved path is empty."
    }
    return $fullPath
}

function Assert-SafeInstallDir {
    param([Parameter(Mandatory = $true)][string]$PathValue)
    $full = Remove-TrailingPathSeparators -PathValue $PathValue
    if ($full.Length -eq 0) {
        throw "Refusing empty -InstallDir. Choose a dedicated subdirectory such as %LOCALAPPDATA%\kerframe\ffmpeg8."
    }
    if ($full -match '^[A-Za-z]:\\$' -or $full -match '^\\\\[^\\]+\\[^\\]+$') {
        throw "Refusing unsafe -InstallDir '$full': it is a drive or network share root. Choose a dedicated subdirectory such as %LOCALAPPDATA%\kerframe\ffmpeg8."
    }
    try {
        $pathRoot = [System.IO.Path]::GetPathRoot($full)
    } catch {
        $pathRoot = ""
    }
    if (-not [string]::IsNullOrEmpty($pathRoot)) {
        $normalizedRoot = Remove-TrailingPathSeparators -PathValue $pathRoot
        if ($full -ieq $normalizedRoot) {
            throw "Refusing unsafe -InstallDir '$full': it is a drive or network share root. Choose a dedicated subdirectory such as %LOCALAPPDATA%\kerframe\ffmpeg8."
        }
    }

    $protectedTargets = New-Object System.Collections.Generic.List[string]
    $candidateTargets = @(
        [Environment]::GetEnvironmentVariable("USERPROFILE", "Process"),
        [Environment]::GetEnvironmentVariable("HOME", "Process"),
        [Environment]::GetEnvironmentVariable("WINDIR", "Process"),
        [Environment]::GetEnvironmentVariable("SystemRoot", "Process"),
        [Environment]::GetEnvironmentVariable("ProgramFiles", "Process"),
        [Environment]::GetEnvironmentVariable("ProgramFiles(x86)", "Process"),
        [Environment]::GetEnvironmentVariable("ProgramData", "Process"),
        [Environment]::GetEnvironmentVariable("LOCALAPPDATA", "Process"),
        [Environment]::GetEnvironmentVariable("APPDATA", "Process")
    )
    foreach ($target in $candidateTargets) {
        if (-not [string]::IsNullOrWhiteSpace($target)) {
            $protectedTargets.Add($target)
        }
    }
    $userProfileFolder = [Environment]::GetFolderPath("UserProfile")
    if (-not [string]::IsNullOrWhiteSpace($userProfileFolder)) {
        $protectedTargets.Add($userProfileFolder)
    }
    try {
        $currentLocation = (Get-Location).ProviderPath
        if (-not [string]::IsNullOrWhiteSpace($currentLocation)) {
            $protectedTargets.Add($currentLocation)
        }
    } catch {
        # Ignore; current directory is still rejected if it is not a filesystem path.
    }

    foreach ($target in $protectedTargets) {
        try {
            $normalizedTarget = Remove-TrailingPathSeparators -PathValue ([System.IO.Path]::GetFullPath($target))
        } catch {
            continue
        }
        if ($normalizedTarget.Length -eq 0) { continue }
        if ($full -ieq $normalizedTarget) {
            throw "Refusing unsafe -InstallDir '$full': it is a protected system/user directory ('$normalizedTarget'). Choose a dedicated subdirectory such as %LOCALAPPDATA%\kerframe\ffmpeg8."
        }
        $targetPrefix = $normalizedTarget
        if (-not $targetPrefix.EndsWith("\")) {
            $targetPrefix = $targetPrefix + "\"
        }
        $candidatePrefix = $full
        if (-not $candidatePrefix.EndsWith("\")) {
            $candidatePrefix = $candidatePrefix + "\"
        }
        if ($targetPrefix.StartsWith($candidatePrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
            throw "Refusing unsafe -InstallDir '$full': it is a parent of protected directory '$normalizedTarget'. Choose a dedicated subdirectory such as $normalizedTarget\kerframe\ffmpeg8."
        }
    }
}

function Assert-InstallationValid {
    param(
        [Parameter(Mandatory = $true)][string]$Root,
        [Parameter(Mandatory = $true)][string]$ExpectedReleaseLine,
        [Parameter(Mandatory = $true)][string]$Label
    )
    $problems = @(Get-InstallationProblems -Root $Root)
    if ($problems.Count -gt 0) {
        throw "$Label at '$Root' is missing required FFmpeg artifacts: $($problems -join '; ')."
    }
    $ffmpegExe = Join-Path -Path $Root -ChildPath "bin\ffmpeg.exe"
    $ffprobeExe = Join-Path -Path $Root -ChildPath "bin\ffprobe.exe"
    $versionInfo = Get-FfmpegVersionInfo -FfmpegExe $ffmpegExe
    if ($null -eq $versionInfo) {
        throw "$Label at '$Root': could not run or parse 'bin\ffmpeg.exe -version'."
    }
    if ($versionInfo.Major -ne 8) {
        throw "$Label at '$Root' reports '$($versionInfo.VersionLine)' (major $($versionInfo.Major)); FFmpeg 8.x is required by rsmpeg 0.18."
    }
    if ($versionInfo.ReleaseLine -ne $ExpectedReleaseLine) {
        throw "$Label at '$Root' reports '$($versionInfo.VersionLine)' (release line $($versionInfo.ReleaseLine)), but release line $ExpectedReleaseLine was expected."
    }
    $ffprobeResult = Invoke-CapturedCommand -FilePath $ffprobeExe -Arguments @("-version")
    if ($ffprobeResult.ExitCode -ne 0) {
        throw "$Label at '$Root': 'bin\ffprobe.exe -version' failed with exit code $($ffprobeResult.ExitCode) ($($ffprobeResult.Error))."
    }
    return $versionInfo
}

$exitCode = 0
$stagingDir = $null
$backupDir = $null
$installedValidation = $null
$createdParentDirs = New-Object System.Collections.Generic.List[string]
try {
    Write-Host "Kerframe FFmpeg 8.x setup (Windows x64, GPL shared)" -ForegroundColor Cyan

    # OS and architecture checks: only 64-bit Windows on x64/AMD64 is supported.
    $osPlatform = [System.Environment]::OSVersion.Platform
    if ($osPlatform -ne [System.PlatformID]::Win32NT) {
        throw "This script only supports Windows x64 (AMD64). It uses Windows-specific FFMPEG_LIBS_DIR/FFMPEG_INCLUDE_DIR/FFMPEG_LINK_MODE linking settings for rusty_ffmpeg 0.16.7 and a win64 archive; on Linux/macOS use pkg-config with FFmpeg 8.x instead."
    }
    $is64BitOs = $false
    try {
        $is64BitOs = [System.Runtime.InteropServices.RuntimeInformation]::Is64BitOperatingSystem
    } catch {
        $is64BitOs = [System.Environment]::Is64BitOperatingSystem
    }
    if (-not $is64BitOs) {
        throw "This script requires a 64-bit Windows OS. The pinned FFmpeg archive and libclang requirement are Windows x64 (AMD64) only."
    }
    $processorArchitecture = [Environment]::GetEnvironmentVariable("PROCESSOR_ARCHITECTURE", "Process")
    $processorArchitectureW6432 = [Environment]::GetEnvironmentVariable("PROCESSOR_ARCHITEW6432", "Process")
    if ([string]::IsNullOrWhiteSpace($processorArchitecture)) {
        if (-not [string]::IsNullOrWhiteSpace($processorArchitectureW6432)) {
            $processorArchitecture = $processorArchitectureW6432
        }
    }
    if ([string]::IsNullOrWhiteSpace($processorArchitecture)) {
        throw "Could not determine the processor architecture (PROCESSOR_ARCHITECTURE is empty). Windows x64 (AMD64) is required."
    }
    if ($processorArchitecture -ine "AMD64") {
        if ($processorArchitecture -ieq "x86" -and $processorArchitectureW6432 -ieq "AMD64") {
            throw "Detected 32-bit PowerShell on x64 Windows (PROCESSOR_ARCHITECTURE=x86, PROCESSOR_ARCHITEW6432=AMD64). Re-run this script from 64-bit Windows PowerShell (for example C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe)."
        }
        throw "Unsupported processor architecture '$processorArchitecture'. This script installs the pinned win64 x64 (AMD64) FFmpeg archive and requires x64 LLVM/libclang; ARM64, x86 and other architectures are not supported."
    }

    # Parse and validate -Version. Patch versions map to the pinned archive for
    # their 8.x release line and are not matched to an exact patch archive.
    $versionRaw = ""
    if ($null -ne $Version) {
        $versionRaw = $Version.Trim()
    }
    if ($versionRaw.Length -eq 0) {
        throw "Invalid -Version ''. Pass an FFmpeg 8.x release such as 8, 8.0, 8.0.1, 8.1 or 8.1.4."
    }
    $major = 0
    $minor = 0
    $singleMatch = [regex]::Match($versionRaw, '^([0-9]+)$')
    if ($singleMatch.Success) {
        $major = [int]$singleMatch.Groups[1].Value
        $minor = 0
    } else {
        $versionMatch = [regex]::Match($versionRaw, '^([0-9]+)\.([0-9]+)(?:\.([0-9]+))?$')
        if (-not $versionMatch.Success) {
            throw "Invalid -Version '$Version'. Use an FFmpeg 8.x release such as 8 (normalized to 8.0), 8.0, 8.0.1, 8.1 or 8.1.4. 'master', 'latest' and malformed values are rejected."
        }
        $major = [int]$versionMatch.Groups[1].Value
        $minor = [int]$versionMatch.Groups[2].Value
    }
    if ($major -ne 8) {
        throw "Unsupported FFmpeg version '$Version': major version must be 8 for rsmpeg 0.18 / rusty_ffmpeg 0.16.7 (FFmpeg 9.x, 7.x and other majors are not supported). Use 8, 8.0, 8.0.1, 8.1 or 8.1.4."
    }
    $releaseLine = ("8.{0}" -f $minor)
    if (-not $PinnedArchives.ContainsKey($releaseLine)) {
        $supportedLines = (@($PinnedArchives.Keys | Sort-Object) -join ", ")
        throw "No pinned FFmpeg archive is configured for release line '$releaseLine' (requested '$Version'). Supported pinned release lines: $supportedLines. Add a concrete BtbN tag, asset, size and SHA-256 to `$PinnedArchives to enable another 8.x line."
    }
    $archiveInfo = $PinnedArchives[$releaseLine]
    $tag = [string]$archiveInfo["Tag"]
    $assetName = [string]$archiveInfo["Asset"]
    $archiveSize = [int64]$archiveInfo["Size"]
    $archiveSha256 = ([string]$archiveInfo["Sha256"]).ToLowerInvariant()
    $downloadUrl = "$ReleaseBaseUrl/$tag/$assetName"
    Write-Host "Requested FFmpeg version: $Version (release line $releaseLine; patch versions map to the pinned archive for that line)"
    Write-Host "Pinned archive: $assetName (tag: $tag, size: $archiveSize bytes, SHA-256: $archiveSha256)"

    # Locate and validate libclang (bindgen requirement).
    $libclangDir = Resolve-LibClangDir
    if ($null -eq $libclangDir) {
        throw "libclang.dll was not found, but rsmpeg 0.18 (rusty_ffmpeg 0.16.7) needs bindgen and x64 LLVM/libclang. Install 64-bit LLVM for Windows (for example 'winget install LLVM.LLVM' or from https://releases.llvm.org/), make sure clang.exe and libclang.dll are on PATH (check with 'where.exe libclang.dll'), or set LIBCLANG_PATH to the LLVM bin directory, then re-run this script."
    }
    $libclangDll = Join-Path -Path $libclangDir -ChildPath "libclang.dll"
    if (-not (Test-Path -LiteralPath $libclangDll -PathType Leaf)) {
        throw "Resolved libclang directory '$libclangDir' does not contain libclang.dll."
    }
    Write-Host "Found libclang at: $libclangDir (x64 LLVM is required)"

    # Resolve and sanity-check destination paths.
    $resolvedInstallDir = Resolve-InstallDirPath -RawInstallDir $InstallDir
    Assert-SafeInstallDir -PathValue $resolvedInstallDir
    $InstallDir = $resolvedInstallDir
    $parentDir = Split-Path -Parent $InstallDir
    if ([string]::IsNullOrWhiteSpace($parentDir)) {
        throw "Could not determine the parent directory of InstallDir '$InstallDir'."
    }
    $binDir = Join-Path -Path $InstallDir -ChildPath "bin"
    $libDir = Join-Path -Path $InstallDir -ChildPath "lib"
    $includeDir = Join-Path -Path $InstallDir -ChildPath "include"
    $avcodecHeader = Join-Path -Path $includeDir -ChildPath "libavcodec\avcodec.h"

    $needInstall = $true
    if (-not $Force) {
        $existingState = Get-ExistingInstallationState -Root $InstallDir -ExpectedReleaseLine $releaseLine
        switch ($existingState.State) {
            "Absent" {
                $needInstall = $true
            }
            "Empty" {
                $needInstall = $true
            }
            "Valid" {
                Write-Host "Found an existing valid FFmpeg 8.x installation in $InstallDir; reusing it (use -Force to reinstall)."
                Write-Host "Existing version: $($existingState.VersionLine)"
                $installedValidation = Assert-InstallationValid -Root $InstallDir -ExpectedReleaseLine $releaseLine -Label "installed FFmpeg"
                $needInstall = $false
            }
            "Mismatch" {
                throw "Existing FFmpeg installation in '$InstallDir' is release line $($existingState.ReleaseLine) ('$($existingState.VersionLine)'), but -Version $Version requests release line $releaseLine. Use -Version $($existingState.ReleaseLine) to reuse it, add -Force to replace it, or choose a different -InstallDir."
            }
            "WrongMajor" {
                throw "Existing FFmpeg installation in '$InstallDir' reports '$($existingState.VersionLine)' (major $($existingState.VersionInfo.Major)), which is not FFmpeg 8.x required by rsmpeg 0.18. Add -Force to replace it or choose a different -InstallDir."
            }
            "Invalid" {
                $problemText = (@($existingState.Problems) -join "; ")
                if ($problemText.Length -eq 0) { $problemText = "installation is incomplete or could not be verified" }
                throw "Existing directory '$InstallDir' is not a complete valid FFmpeg $releaseLine installation ($problemText). Add -Force to replace it, or choose a different -InstallDir."
            }
            "NotDirectory" {
                throw "InstallDir '$InstallDir' exists but is not a directory. Choose a different -InstallDir."
            }
            default {
                throw "Unexpected existing installation state '$($existingState.State)'."
            }
        }
    } else {
        Write-Host "-Force specified: downloading and reinstalling."
    }

    if ($needInstall) {
        if (Test-Path -LiteralPath $InstallDir) {
            if (-not (Test-Path -LiteralPath $InstallDir -PathType Container)) {
                throw "InstallDir '$InstallDir' exists but is not a directory. Choose a different -InstallDir."
            }
            Write-Host "Existing directory '$InstallDir' will be moved to a backup during replacement and restored on failure."
        }
        if (Test-Path -LiteralPath $parentDir) {
            if (-not (Test-Path -LiteralPath $parentDir -PathType Container)) {
                throw "Parent path '$parentDir' exists but is not a directory."
            }
        } else {
            $missingDirs = New-Object System.Collections.Generic.List[string]
            $cursor = $parentDir
            while ((-not [string]::IsNullOrWhiteSpace($cursor)) -and (-not (Test-Path -LiteralPath $cursor))) {
                $missingDirs.Add($cursor)
                $nextParent = Split-Path -Parent $cursor
                if ([string]::IsNullOrWhiteSpace($nextParent) -or ($nextParent -eq $cursor)) { break }
                $cursor = $nextParent
            }
            $toCreate = @($missingDirs.ToArray())
            if ($toCreate.Count -gt 0) {
                [array]::Reverse($toCreate)
            }
            foreach ($dirToCreate in $toCreate) {
                $null = New-Item -ItemType Directory -Path $dirToCreate -Force
                $createdParentDirs.Add($dirToCreate)
            }
        }

        $stagingDir = Join-Path -Path $parentDir -ChildPath (".kerframe-ffmpeg-staging-" + [Guid]::NewGuid().ToString("N"))
        $extractDir = Join-Path -Path $stagingDir -ChildPath "extract"
        $zipPath = Join-Path -Path $stagingDir -ChildPath "ffmpeg-8x.zip"
        $null = New-Item -ItemType Directory -Path $extractDir -Force

        Write-Host "Downloading $downloadUrl ..."
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
        $previousProgress = $ProgressPreference
        $ProgressPreference = "SilentlyContinue"
        $downloadSucceeded = $false
        $downloadError = ""
        try {
            for ($attempt = 1; $attempt -le 3; $attempt++) {
                if (Test-Path -LiteralPath $zipPath) {
                    Remove-Item -LiteralPath $zipPath -Force -ErrorAction SilentlyContinue
                }
                try {
                    Invoke-WebRequest -Uri $downloadUrl -OutFile $zipPath -UseBasicParsing -TimeoutSec 120
                    $downloadSucceeded = $true
                    break
                } catch {
                    $downloadError = $_.Exception.Message
                    if ($attempt -lt 3) {
                        Write-Host "Download attempt $attempt failed: $downloadError. Retrying..." -ForegroundColor Yellow
                        Start-Sleep -Seconds 2
                    }
                }
            }
        } finally {
            $ProgressPreference = $previousProgress
        }
        if (-not $downloadSucceeded) {
            if (Test-Path -LiteralPath $zipPath) {
                Remove-Item -LiteralPath $zipPath -Force -ErrorAction SilentlyContinue
            }
            throw "Failed to download '$downloadUrl' after 3 attempts: $downloadError. If this pinned BtbN archive is no longer published, try another supported FFmpeg 8.x release line with -Version (for example -Version 8.1)."
        }

        # Verify exact size and SHA-256 before trusting or extracting the archive.
        $zipItem = Get-Item -LiteralPath $zipPath
        $actualSize = [int64]$zipItem.Length
        if ($actualSize -ne $archiveSize) {
            Remove-Item -LiteralPath $zipPath -Force -ErrorAction SilentlyContinue
            throw "Downloaded archive size mismatch for '$assetName': expected $archiveSize bytes, got $actualSize bytes. Deleted the download and aborted before extraction."
        }
        $actualHash = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actualHash -ne $archiveSha256) {
            Remove-Item -LiteralPath $zipPath -Force -ErrorAction SilentlyContinue
            throw "SHA-256 mismatch for '$assetName': expected $archiveSha256, got $actualHash. Deleted the download and aborted before extraction."
        }
        Write-Host "Verified download: $actualSize bytes, SHA-256 $actualHash"

        Write-Host "Extracting archive..."
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        try {
            [System.IO.Compression.ZipFile]::ExtractToDirectory($zipPath, $extractDir)
        } catch {
            throw "Failed to extract '$assetName': $($_.Exception.Message)"
        }

        $ffmpegFound = Get-ChildItem -LiteralPath $extractDir -Recurse -File -Filter "ffmpeg.exe" |
            Where-Object { $_.Directory.Name -eq "bin" } |
            Select-Object -First 1
        if ($null -eq $ffmpegFound) {
            throw "The downloaded archive does not contain bin\ffmpeg.exe."
        }
        $archiveRoot = Split-Path -Parent $ffmpegFound.Directory.FullName

        $archiveProblems = @(Get-InstallationProblems -Root $archiveRoot)
        if ($archiveProblems.Count -gt 0) {
            throw "The downloaded archive is incomplete or not a GPL shared FFmpeg 8.x build: $($archiveProblems -join '; ')."
        }
        $stagedValidation = Assert-InstallationValid -Root $archiveRoot -ExpectedReleaseLine $releaseLine -Label "downloaded archive"
        Write-Host "Validated staged archive: $($stagedValidation.VersionLine)"

        # Swap into place with backup + rollback. The existing installation is
        # only moved aside after the new archive has been fully validated.
        if (Test-Path -LiteralPath $InstallDir) {
            $backupDir = Join-Path -Path $parentDir -ChildPath (".kerframe-ffmpeg-backup-" + [Guid]::NewGuid().ToString("N"))
            $movedExisting = $false
            $movedNew = $false
            try {
                Move-Item -LiteralPath $InstallDir -Destination $backupDir
                $movedExisting = $true
                Move-Item -LiteralPath $archiveRoot -Destination $InstallDir
                $movedNew = $true
                $installedValidation = Assert-InstallationValid -Root $InstallDir -ExpectedReleaseLine $releaseLine -Label "installed FFmpeg"
                try {
                    Remove-Item -LiteralPath $backupDir -Recurse -Force
                } catch {
                    Write-Warning "New FFmpeg installation is valid, but the old backup at '$backupDir' could not be removed: $($_.Exception.Message). Delete it manually."
                }
            } catch {
                $swapError = $_.Exception.Message
                if (-not $movedExisting -and -not $movedNew) {
                    throw "Replacing '$InstallDir' failed before changing it: $swapError"
                }
                $rollbackErrors = New-Object System.Collections.Generic.List[string]
                if ($movedNew -and (Test-Path -LiteralPath $InstallDir)) {
                    try {
                        Remove-Item -LiteralPath $InstallDir -Recurse -Force
                    } catch {
                        $rollbackErrors.Add($_.Exception.Message)
                    }
                }
                if ($movedExisting -and (Test-Path -LiteralPath $backupDir)) {
                    try {
                        if (Test-Path -LiteralPath $InstallDir) {
                            Remove-Item -LiteralPath $InstallDir -Recurse -Force
                        }
                        Move-Item -LiteralPath $backupDir -Destination $InstallDir
                    } catch {
                        $rollbackErrors.Add($_.Exception.Message)
                    }
                }
                if ($rollbackErrors.Count -gt 0) {
                    throw "Replacing '$InstallDir' failed: $swapError. Automatic rollback also failed ($($rollbackErrors -join '; ')); previous contents remain at '$backupDir' if present. Restore them manually."
                }
                throw "Replacing '$InstallDir' failed and was rolled back: $swapError"
            }
        } else {
            Move-Item -LiteralPath $archiveRoot -Destination $InstallDir
            try {
                $installedValidation = Assert-InstallationValid -Root $InstallDir -ExpectedReleaseLine $releaseLine -Label "installed FFmpeg"
            } catch {
                if (Test-Path -LiteralPath $InstallDir) {
                    Remove-Item -LiteralPath $InstallDir -Recurse -Force -ErrorAction SilentlyContinue
                }
                throw
            }
        }
    }

    if ($null -eq $installedValidation) {
        throw "Internal error: installation validation did not run."
    }
    Write-Host "Verified installed FFmpeg: $($installedValidation.VersionLine)"

    # Verify the directories/files that the Windows linking environment points
    # at actually exist before persisting any variables.
    if (-not (Test-Path -LiteralPath $libDir -PathType Container)) {
        throw "FFmpeg library directory not found at '$libDir'."
    }
    if (-not (Test-Path -LiteralPath $includeDir -PathType Container)) {
        throw "FFmpeg include directory not found at '$includeDir'."
    }
    if (-not (Test-Path -LiteralPath $avcodecHeader -PathType Leaf)) {
        throw "FFmpeg header not found at '$avcodecHeader'."
    }
    foreach ($libName in $RequiredLibraryNames) {
        $msvcLib = Join-Path -Path $libDir -ChildPath "${libName}.lib"
        $mingwLib = Join-Path -Path $libDir -ChildPath "lib${libName}.dll.a"
        if (-not ((Test-Path -LiteralPath $msvcLib -PathType Leaf) -or (Test-Path -LiteralPath $mingwLib -PathType Leaf))) {
            throw "FFmpeg import library not found for '$libName' in '$libDir' ($libName.lib or lib$libName.dll.a)."
        }
    }
    if (-not (Test-Path -LiteralPath (Join-Path -Path $libclangDir -ChildPath "libclang.dll") -PathType Leaf)) {
        throw "libclang.dll not found in '$libclangDir'."
    }

    # Build idempotent PATH updates: prepend libclang dir, then ffmpeg bin dir so
    # the FFmpeg runtime DLL directory has highest precedence.
    $sessionPathBefore = [Environment]::GetEnvironmentVariable("Path", "Process")
    $userPathBefore = [Environment]::GetEnvironmentVariable("Path", "User")
    $sessionPath = Add-PathEntry -CurrentValue $sessionPathBefore -Entry $libclangDir
    $sessionPath = Add-PathEntry -CurrentValue $sessionPath -Entry $binDir
    $newUserPath = Add-PathEntry -CurrentValue $userPathBefore -Entry $libclangDir
    $newUserPath = Add-PathEntry -CurrentValue $newUserPath -Entry $binDir

    # Report prior FFMPEG_LIBS_DIR / PATH entries left behind when changing InstallDir.
    $previousUserLibsDir = [Environment]::GetEnvironmentVariable("FFMPEG_LIBS_DIR", "User")
    $previousSessionLibsDir = [Environment]::GetEnvironmentVariable("FFMPEG_LIBS_DIR", "Process")
    $previousLibsDir = $previousUserLibsDir
    if ([string]::IsNullOrWhiteSpace($previousLibsDir)) {
        $previousLibsDir = $previousSessionLibsDir
    }
    if (-not [string]::IsNullOrWhiteSpace($previousLibsDir)) {
        $normalizedPreviousLibs = Remove-TrailingPathSeparators -PathValue (ConvertTo-UnquotedValue -Value $previousLibsDir)
        if ($normalizedPreviousLibs -ine $libDir) {
            $leftoverNote = ""
            if ($normalizedPreviousLibs.EndsWith("\lib", [System.StringComparison]::OrdinalIgnoreCase)) {
                $previousRoot = $normalizedPreviousLibs.Substring(0, $normalizedPreviousLibs.Length - 4)
                if ($previousRoot.EndsWith(":")) {
                    $previousRoot = $previousRoot + "\"
                }
                if ($previousRoot.Length -gt 0) {
                    $previousBin = Remove-TrailingPathSeparators -PathValue (Join-Path -Path $previousRoot -ChildPath "bin")
                    $oldBinInUserPath = $false
                    $oldBinInSessionPath = $false
                    foreach ($entry in @(([string]$userPathBefore) -split ";")) {
                        if ((ConvertTo-NormalizedPathEntry -Entry $entry) -ieq $previousBin) { $oldBinInUserPath = $true }
                    }
                    foreach ($entry in @(([string]$sessionPathBefore) -split ";")) {
                        if ((ConvertTo-NormalizedPathEntry -Entry $entry) -ieq $previousBin) { $oldBinInSessionPath = $true }
                    }
                    if ($oldBinInUserPath -or $oldBinInSessionPath) {
                        $leftoverNote = " Previous PATH entries for '$previousBin' are left unchanged; only '$binDir' is prepended."
                    }
                }
            }
            Write-Host "Note: replacing previous FFMPEG_LIBS_DIR '$previousLibsDir' with '$libDir'.$leftoverNote"
        }
    }

    # Configure environment for the current session and persistently for the current user.
    $env:FFMPEG_LIBS_DIR = $libDir
    $env:FFMPEG_INCLUDE_DIR = $includeDir
    $env:FFMPEG_LINK_MODE = "dynamic"
    $env:LIBCLANG_PATH = $libclangDir
    $env:Path = $sessionPath
    [Environment]::SetEnvironmentVariable("FFMPEG_LIBS_DIR", $libDir, "User")
    [Environment]::SetEnvironmentVariable("FFMPEG_INCLUDE_DIR", $includeDir, "User")
    [Environment]::SetEnvironmentVariable("FFMPEG_LINK_MODE", "dynamic", "User")
    [Environment]::SetEnvironmentVariable("LIBCLANG_PATH", $libclangDir, "User")
    [Environment]::SetEnvironmentVariable("Path", $newUserPath, "User")

    # Verify session and persisted environment values.
    if ($env:FFMPEG_LIBS_DIR -ne $libDir) { throw "Failed to set session FFMPEG_LIBS_DIR." }
    if ($env:FFMPEG_INCLUDE_DIR -ne $includeDir) { throw "Failed to set session FFMPEG_INCLUDE_DIR." }
    if ($env:FFMPEG_LINK_MODE -ne "dynamic") { throw "Failed to set session FFMPEG_LINK_MODE." }
    if ($env:LIBCLANG_PATH -ne $libclangDir) { throw "Failed to set session LIBCLANG_PATH." }
    if ([Environment]::GetEnvironmentVariable("FFMPEG_LIBS_DIR", "User") -ne $libDir) { throw "Failed to persist user FFMPEG_LIBS_DIR." }
    if ([Environment]::GetEnvironmentVariable("FFMPEG_INCLUDE_DIR", "User") -ne $includeDir) { throw "Failed to persist user FFMPEG_INCLUDE_DIR." }
    if ([Environment]::GetEnvironmentVariable("FFMPEG_LINK_MODE", "User") -ne "dynamic") { throw "Failed to persist user FFMPEG_LINK_MODE." }
    if ([Environment]::GetEnvironmentVariable("LIBCLANG_PATH", "User") -ne $libclangDir) { throw "Failed to persist user LIBCLANG_PATH." }

    $persistedUserPath = [Environment]::GetEnvironmentVariable("Path", "User")
    $persistedSessionPath = [Environment]::GetEnvironmentVariable("Path", "Process")
    if ([string]::IsNullOrWhiteSpace($persistedUserPath)) { throw "Failed to persist user PATH." }
    if ([string]::IsNullOrWhiteSpace($persistedSessionPath)) { throw "Failed to update session PATH." }
    $foundBinInUserPath = $false
    $foundLibClangInUserPath = $false
    foreach ($entry in @($persistedUserPath -split ";")) {
        $normalizedEntry = ConvertTo-NormalizedPathEntry -Entry $entry
        if ($normalizedEntry -ieq $binDir) { $foundBinInUserPath = $true }
        if ($normalizedEntry -ieq $libclangDir) { $foundLibClangInUserPath = $true }
    }
    if (-not ($foundBinInUserPath -and $foundLibClangInUserPath)) {
        throw "Failed to persist both '$binDir' and '$libclangDir' in user PATH."
    }
    $foundBinInSessionPath = $false
    $foundLibClangInSessionPath = $false
    foreach ($entry in @($persistedSessionPath -split ";")) {
        $normalizedEntry = ConvertTo-NormalizedPathEntry -Entry $entry
        if ($normalizedEntry -ieq $binDir) { $foundBinInSessionPath = $true }
        if ($normalizedEntry -ieq $libclangDir) { $foundLibClangInSessionPath = $true }
    }
    if (-not ($foundBinInSessionPath -and $foundLibClangInSessionPath)) {
        throw "Failed to update session PATH with '$binDir' and '$libclangDir'."
    }

    $pkgConfigStatus = Get-PkgConfigStatus -Root $InstallDir
    $presentPcNames = @($pkgConfigStatus.Present)
    $missingPcNames = @($pkgConfigStatus.Missing)
    $pcNames = "(optional; none of the 7 .pc files present)"
    if ($presentPcNames.Count -gt 0 -and $missingPcNames.Count -eq 0) {
        $pcNames = "all 7 present: $($presentPcNames -join ', ')"
    } elseif ($presentPcNames.Count -gt 0) {
        $pcNames = "present: $($presentPcNames -join ', '); optional missing: $($missingPcNames -join ', ')"
    }

    Write-Host ""
    Write-Host "FFmpeg 8.x (GPL shared, dynamic linking) installed at: $InstallDir"
    Write-Host "  version:            $($installedValidation.VersionLine)"
    Write-Host "  FFMPEG_LIBS_DIR:    $libDir"
    Write-Host "  FFMPEG_INCLUDE_DIR: $includeDir"
    Write-Host "  FFMPEG_LINK_MODE:   dynamic"
    Write-Host "  shared DLLs:        bin\avcodec*.dll, avformat*.dll, avutil*.dll, swscale*.dll, swresample*.dll, avfilter*.dll, avdevice*.dll"
    Write-Host "  import libs:        lib\*.lib or lib\lib*.dll.a (all 7 libraries validated)"
    Write-Host "  pkg-config files:   $pcNames (optional; not used by rusty_ffmpeg on Windows)"
    Write-Host ""
    Write-Host "Environment configured (current session and persisted for current user):"
    Write-Host "  FFMPEG_LIBS_DIR     = $libDir"
    Write-Host "  FFMPEG_INCLUDE_DIR  = $includeDir"
    Write-Host "  FFMPEG_LINK_MODE    = dynamic"
    Write-Host "  LIBCLANG_PATH       = $libclangDir"
    Write-Host "  PATH                = $binDir (prepended), $libclangDir (prepended)"
    Write-Host "  FFMPEG_LIBS_DIR / FFMPEG_INCLUDE_DIR / FFMPEG_LINK_MODE / LIBCLANG_PATH verified for session and user."
    Write-Host ""
    Write-Host "Notes for building Kerframe (rsmpeg 0.18 / rusty_ffmpeg 0.16.7 on Windows):"
    Write-Host "  - rusty_ffmpeg on Windows uses FFMPEG_LIBS_DIR, FFMPEG_INCLUDE_DIR and"
    Write-Host "    FFMPEG_LINK_MODE=dynamic to link the import libraries (.lib or .dll.a)."
    Write-Host "  - FFMPEG_PKG_CONFIG_PATH and PKG_CONFIG_PATH are ignored by rusty_ffmpeg"
    Write-Host "    on Windows and are not set by this script; Linux/macOS use pkg-config"
    Write-Host "    with link_system_ffmpeg instead."
    Write-Host "  - FFmpeg runtime DLLs (avcodec-*.dll, etc.) are loaded from: $binDir"
    Write-Host "  - bindgen uses libclang.dll from LIBCLANG_PATH; x64 LLVM is required."
    Write-Host "  - Restart your terminal/IDE so the persistent user PATH, FFMPEG_LIBS_DIR,"
    Write-Host "    FFMPEG_INCLUDE_DIR, FFMPEG_LINK_MODE and LIBCLANG_PATH are inherited."
    Write-Host ""
    Write-Host "Verify the installation (in a new terminal):"
    Write-Host "  ffmpeg -version"
    Write-Host "  ffprobe -version"
    Write-Host "  `$env:FFMPEG_LIBS_DIR; `$env:FFMPEG_INCLUDE_DIR; `$env:FFMPEG_LINK_MODE; `$env:LIBCLANG_PATH"
    Write-Host "  Get-ChildItem '$libDir' | Select-Object Name"
    Write-Host ""
    Write-Host "FFmpeg 8.x (GPL shared) is ready." -ForegroundColor Green
} catch {
    Write-Host ""
    Write-Host "ERROR: $($_.Exception.Message)" -ForegroundColor Red
    $exitCode = 1
} finally {
    if (-not [string]::IsNullOrWhiteSpace($stagingDir) -and (Test-Path -LiteralPath $stagingDir)) {
        Remove-Item -LiteralPath $stagingDir -Recurse -Force -ErrorAction SilentlyContinue
    }
    if ($exitCode -ne 0 -and $createdParentDirs.Count -gt 0) {
        for ($idx = $createdParentDirs.Count - 1; $idx -ge 0; $idx--) {
            $createdDir = $createdParentDirs[$idx]
            if (Test-Path -LiteralPath $createdDir -PathType Container) {
                $remaining = @(Get-ChildItem -LiteralPath $createdDir -Force -ErrorAction SilentlyContinue)
                if ($remaining.Count -eq 0) {
                    Remove-Item -LiteralPath $createdDir -Force -ErrorAction SilentlyContinue
                }
            }
        }
    }
}
exit $exitCode
