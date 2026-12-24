# Install Limpid on Windows from this checkout, into $Prefix\bin
# (default %USERPROFILE%\.local\bin). The Windows twin of install.sh.
#
#   .\install.ps1              build and install limpid, limpid-core and
#                              limpid-view, put the folder on your PATH and
#                              add Limpid to the Start menu
#   .\install.ps1 -DryRun      print what would run, change nothing
#   .\install.ps1 -NoPath      leave PATH alone
#   .\install.ps1 -NoStartMenu leave the Start menu alone
#   .\install.ps1 -Prefix D:\tools\limpid
#
# Needs Rust (https://rustup.rs) with the MSVC toolchain. Nothing here needs
# an administrator: the files go under your profile and PATH is your own.
[CmdletBinding()]
param(
    [string]$Prefix = $(if ($env:PREFIX) { $env:PREFIX } else { Join-Path $env:USERPROFILE '.local' }),
    [switch]$DryRun,
    [switch]$NoPath,
    [switch]$NoStartMenu
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $MyInvocation.MyCommand.Path
# Path.Combine, not Join-Path: Join-Path fails on a drive that is not there yet.
$bin = [System.IO.Path]::Combine($Prefix, 'bin')

# Run a program, or print it on a dry run. A failing program stops the install.
function Invoke-Step {
    param([string]$Program, [string[]]$Arguments)
    if ($DryRun) {
        $quoted = $Arguments | ForEach-Object { if ($_ -match '\s') { '"' + $_ + '"' } else { $_ } }
        Write-Output ("+ $Program " + ($quoted -join ' '))
        return
    }
    & $Program @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "install: $Program failed with exit code $LASTEXITCODE"
    }
}

# Whether $Directory is one of the entries of a PATH value. Compared without
# case and without a trailing backslash, as Windows compares them.
function Test-OnPath {
    param([string]$PathValue, [string]$Directory)
    if (-not $PathValue) { return $false }
    $wanted = $Directory.TrimEnd('\')
    foreach ($entry in $PathValue.Split(';')) {
        if ($entry.Trim().TrimEnd('\') -ieq $wanted) { return $true }
    }
    return $false
}

if (-not $DryRun -and -not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    Write-Error 'install: Rust/Cargo is required (https://rustup.rs)'
    exit 1
}

foreach ($crate in 'limpid-core', 'limpid-view', 'limpid') {
    $path = Join-Path (Join-Path $root 'crates') $crate
    Invoke-Step 'cargo' @('install', '--path', $path, '--root', $Prefix, '--locked', '--force')
}

# The user's own PATH, in the registry; never the machine's.
if (-not $NoPath) {
    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    if (Test-OnPath $userPath $bin) {
        Write-Output "$bin is already on your PATH"
    }
    elseif ($DryRun) {
        Write-Output "+ add $bin to your user PATH"
    }
    else {
        $joined = if ($userPath) { $userPath.TrimEnd(';') + ';' + $bin } else { $bin }
        [Environment]::SetEnvironmentVariable('Path', $joined, 'User')
        Write-Output "Added $bin to your PATH; open a new terminal to use it"
    }
}

# The Start menu entry: its name and icon are what search and the taskbar show.
if (-not $NoStartMenu) {
    $viewer = [System.IO.Path]::Combine($bin, 'limpid-view.exe')
    $shortcut = [System.IO.Path]::Combine([Environment]::GetFolderPath('Programs'), 'Limpid.lnk')
    if ($DryRun) {
        Write-Output "+ add $shortcut for $viewer"
    }
    else {
        # Limpid works without the entry, so a failure here is only a warning.
        try {
            $link = (New-Object -ComObject WScript.Shell).CreateShortcut($shortcut)
            # A shortcut to some other program is the user's own.
            if ($link.TargetPath -and (Split-Path -Leaf $link.TargetPath) -ine 'limpid-view.exe') {
                Write-Output "Kept your own Start menu entry, $shortcut"
            }
            else {
                $link.TargetPath = $viewer
                $link.WorkingDirectory = $env:USERPROFILE
                $link.IconLocation = "$viewer,0"
                $link.Description = 'Keyboard-driven reader for Markdown and agent responses'
                $link.Save()
                Write-Output "Added Limpid to the Start menu ($shortcut)"
            }
        }
        catch {
            Write-Warning "install: could not add Limpid to the Start menu: $_"
        }
    }
}

# Grammars need a C compiler; without one, code is shown without colours.
if ($DryRun) {
    Invoke-Step ([System.IO.Path]::Combine($bin, 'limpid-core.exe')) @('grammars', 'sync')
    Write-Output 'Dry run: nothing was installed'
    exit 0
}
& ([System.IO.Path]::Combine($bin, 'limpid-core.exe')) grammars sync
if ($LASTEXITCODE -ne 0) {
    Write-Warning 'install: could not build the syntax grammars; code blocks stay uncoloured. Run "limpid-core grammars sync" again once a C compiler is installed.'
}
Write-Output "Installed Limpid in $bin"
