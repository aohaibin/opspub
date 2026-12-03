# Runs the previously accepted Windows-2 NSIS fixture under the Windows-3A launcher.
[CmdletBinding()]
param([switch]$CredentialIsolation, [switch]$NetworkIsolation)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ($CredentialIsolation -and $NetworkIsolation) {
    throw 'Select only one isolation test.'
}

$repo = Split-Path -Parent $PSScriptRoot
$product = 'OpsPubDbAgentCandidate36B2Fixture'
$candidate = Join-Path $repo 'src-tauri/target/db-agent-candidate'
$bundle = Join-Path $candidate 'nsis-verification-rework-1/x86_64-pc-windows-msvc/release'
$package = Join-Path $bundle "bundle/nsis/${product}_0.1.1_x64-setup.exe"
$installerScript = Join-Path $bundle 'nsis/x64/installer.nsi'
$stagedHelper = Join-Path $candidate 'opspub-db-agent-x86_64-pc-windows-msvc.exe'
$packageHash = '047139318183C96DD2D955BACA85C6534D84A47F01913E49B4F9598B4AA97986'
$helperHash = '9A63F06101180ABC6132495C9EA1A7C792457A106D9189D17C97F3C758B1DA80'
$mainHash = '2FB372E3D6201F4941F3483BC6DC7F97DF6105F47C977A5BBC0553365B40EF9E'
$scriptHash = 'DC0D14F0114534D58C4C0FE03A03AFEEC7332164EFAAA4856856CD8C87764AC9'
$user = [Security.Principal.WindowsIdentity]::GetCurrent()
if ([Security.Principal.WindowsPrincipal]::new($user).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Use a non-elevated PowerShell session.'
}
$userSid = $user.User.Value
$icacls = Join-Path ([Environment]::SystemDirectory) 'icacls.exe'

function Assert-Hash([string]$Path, [string]$Expected, [string]$Label) {
    $actual = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash
    if ($actual -ne $Expected) { throw "$Label SHA-256 mismatch: $actual" }
    Write-Output "${Label}_sha256=$actual"
}

function Assert-UserAcl([string]$Path, [bool]$Protected) {
    $acl = Get-Acl -LiteralPath $Path
    $sidType = [Security.Principal.SecurityIdentifier]
    $rules = $acl.GetAccessRules($true, $true, $sidType)
    if ($acl.GetOwner($sidType).Value -ne $userSid -or $acl.AreAccessRulesProtected -ne $Protected -or
        $rules.Count -ne 1 -or $rules[0].IdentityReference.Value -ne $userSid -or
        $rules[0].IsInherited -eq $Protected -or $rules[0].AccessControlType -ne 'Allow' -or
        $rules[0].FileSystemRights -ne [Security.AccessControl.FileSystemRights]::FullControl) {
        throw "Unexpected user-only ACL for $Path"
    }
    Write-Output "acl_checked=true protected=$Protected path=$Path"
}

function Invoke-Nsis([string]$Path, [string]$Arguments, [string]$Label) {
    $process = Start-Process -FilePath $Path -ArgumentList $Arguments -WindowStyle Hidden -PassThru -Wait
    Write-Output "${Label}_exit_code=$($process.ExitCode)"
    if ($process.ExitCode -ne 0) { throw "$Label failed with exit code $($process.ExitCode)" }
}

$productSubkey = "Software\opsentr\$product"
$regProduct = "HKCU:\$productSubkey"
$regUninstall = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$product"
$desktop = [Environment]::GetFolderPath([Environment+SpecialFolder]::DesktopDirectory)
$programs = [Environment]::GetFolderPath([Environment+SpecialFolder]::Programs)
$shortcuts = @((Join-Path $desktop "$product.lnk"), (Join-Path $programs "$product.lnk"))
$mutex = [Threading.Mutex]::new($false, "Local\$product-36B3B-$userSid")
if (-not $mutex.WaitOne(0)) {
    $mutex.Dispose()
    throw 'Another installed fixture verification is active.'
}

try {
    if (Test-Path -LiteralPath $regUninstall) { throw 'The isolated NSIS product is already installed.' }
    $shortcutState = @($shortcuts | ForEach-Object { Test-Path -LiteralPath $_ })
    if ($shortcutState -contains $true) { throw 'An isolated fixture shortcut already exists.' }

    # Silent uninstall can retain the fixture's default install path. Preserve a prior value verbatim.
    $productExisted = Test-Path -LiteralPath $regProduct
    $previousValue = $null
    if ($productExisted) {
        $key = Get-Item -LiteralPath $regProduct
        if ($key.GetSubKeyNames().Count -ne 0 -or $key.GetValueNames().Count -ne 1 -or
            $key.GetValueNames()[0] -ne '' -or $key.GetValueKind('') -ne 'String') {
            throw 'Unexpected isolated fixture registry state.'
        }
        $previousValue = $key.GetValue('')
        if ($previousValue -and (Test-Path -LiteralPath $previousValue)) {
            throw 'The previously recorded fixture installation still exists.'
        }
    }

    Assert-Hash $package $packageHash 'accepted_nsis'
    Assert-Hash $installerScript $scriptHash 'accepted_nsis_script'
    Assert-Hash $stagedHelper $helperHash 'accepted_staged_helper'
    $manifest = Join-Path $repo 'src-tauri/db-agent-candidate/windows-launcher/Cargo.toml'
    $targetDir = Join-Path $repo 'src-tauri/target/db-agent-windows-launcher'
    $fixtureArgs = @()
    $probeBuildArgs = @()
    if ($CredentialIsolation) {
        $fixtureArgs = @('credential-isolation')
        $probeBuildArgs = @('--example', 'credential_read_probe')
    } elseif ($NetworkIsolation) {
        $fixtureArgs = @('network-isolation')
        $probeBuildArgs = @('--example', 'network_connect_probe')
    }
    & cargo build --quiet --locked --offline --manifest-path $manifest --target-dir $targetDir --example installed_fixture @probeBuildArgs
    $buildExit = $LASTEXITCODE
    Write-Output "fixture_build_exit_code=$buildExit"
    if ($buildExit -ne 0) { throw 'Failed to build the standalone fixture.' }
    $runner = Join-Path $targetDir 'debug/examples/installed_fixture.exe'

    $id = [Guid]::NewGuid().ToString('N')
    $temp = [IO.Path]::GetTempPath()
    $root = Join-Path $temp "opspub-db36b3b-$id"
    $install = Join-Path $root 'fixture app'
    $packageCopy = Join-Path $root 'fixture-setup.exe'
    $helper = Join-Path $install 'opspub-db-agent.exe'
    $uninstaller = Join-Path $install 'uninstall.exe'
    $networkFailures = [System.Collections.Generic.List[string]]::new()
    [void](New-Item -Path $root -ItemType Directory)
    Write-Output "fixture_install=$install"

    try {
        & $icacls $root /inheritance:r /grant:r "*${userSid}:(OI)(CI)F" | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'Failed to protect the isolated root ACL.' }
        Assert-UserAcl $root $true
        Copy-Item -LiteralPath $package -Destination $packageCopy
        Assert-Hash $packageCopy $packageHash 'nsis_run_copy'
        # NSIS parses /D as the final, unquoted argument, including embedded spaces.
        Invoke-Nsis $packageCopy "/S /NS /D=$install" 'nsis_install'
        $ownedLocation = (Get-Item -LiteralPath $regUninstall).GetValue('InstallLocation').Trim('"')
        if ($ownedLocation -ne $install) { throw 'Uninstall registration does not name the fixture path.' }
        $entries = @(Get-ChildItem -LiteralPath $install -Force)
        $expected = @("$product.exe", 'opspub-db-agent.exe', 'uninstall.exe')
        if ($entries.Count -ne $expected.Count -or (Compare-Object $expected $entries.Name) -or
            ($entries | Where-Object { $_.PSIsContainer -or $_.Attributes -band [IO.FileAttributes]::ReparsePoint })) {
            throw 'Unexpected NSIS payload inventory.'
        }
        Assert-UserAcl $install $false
        foreach ($entry in $entries) { Assert-UserAcl $entry.FullName $false }
        Assert-Hash (Join-Path $install "$product.exe") $mainHash 'installed_inert_main'
        Assert-Hash $helper $helperHash 'installed_helper_before'
        Write-Output "installed_uninstaller_sha256=$((Get-FileHash -LiteralPath $uninstaller -Algorithm SHA256).Hash)"

        try {
            & $runner $id @fixtureArgs
            $runnerExit = $LASTEXITCODE
            Write-Output "fixture_runner_exit_code=$runnerExit"
            if ($runnerExit -ne 0) { throw "Installed helper verification failed (exit $runnerExit)." }
        } catch {
            if (-not $NetworkIsolation) { throw }
            $networkFailures.Add($_.Exception.Message)
        }

        if ($NetworkIsolation) {
            # A failed observation still has an installed payload to inspect before uninstall.
            $failedChecks = 0
            foreach ($check in @(
                { Assert-Hash $helper $helperHash 'installed_helper_after' }
                { Assert-UserAcl $root $true }
                { Assert-UserAcl $install $false }
                { Assert-UserAcl $helper $false }
            )) {
                try { & $check } catch {
                    $failedChecks++
                    $networkFailures.Add($_.Exception.Message)
                    Write-Output "network_pre_uninstall_check_failed=$($_.Exception.Message)"
                }
            }
            Write-Output "network_pre_uninstall_failed_checks=$failedChecks"
        } else {
            Assert-Hash $helper $helperHash 'installed_helper_after'
            Assert-UserAcl $root $true
            Assert-UserAcl $install $false
            Assert-UserAcl $helper $false
        }
    } finally {
        try {
            if (Test-Path -LiteralPath $uninstaller -PathType Leaf) {
                Invoke-Nsis $uninstaller '/S' 'nsis_uninstall'
            }
            if ((Test-Path -LiteralPath $install) -or (Test-Path -LiteralPath $regUninstall)) {
                throw 'NSIS left an installation directory or registration.'
            }
            Write-Output 'install_directory_absent=true uninstall_registration_absent=true'
        } finally {
            try {
                $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($productSubkey, $true)
                if ($null -ne $key) {
                    try {
                        $owned = $key.GetValue('') -eq $install -and
                            $key.GetValueNames().Count -eq 1 -and $key.GetSubKeyNames().Count -eq 0
                        if ($owned -and $productExisted) {
                            $key.SetValue('', $previousValue, [Microsoft.Win32.RegistryValueKind]::String)
                        }
                    } finally { $key.Dispose() }
                    if ($owned -and -not $productExisted) {
                        Remove-Item -LiteralPath $regProduct
                    }
                }
            } finally {
                if (Test-Path -LiteralPath $packageCopy) { Remove-Item -LiteralPath $packageCopy }
                # Nonrecursive deletion surfaces any leftover fixture files without removing them.
                [IO.Directory]::Delete($root)
                Write-Output 'temporary_root_absent=true'
            }
        }
    }

    if ($productExisted) {
        if ((Get-Item -LiteralPath $regProduct).GetValue('') -ne $previousValue) {
            throw 'The original fixture registry value was not restored.'
        }
    } elseif (Test-Path -LiteralPath $regProduct) {
        throw 'The temporary fixture registry key remains.'
    }
    foreach ($shortcut in $shortcuts) {
        if (Test-Path -LiteralPath $shortcut) { throw "Fixture shortcut remains: $shortcut" }
    }
    Assert-Hash $package $packageHash 'accepted_nsis_after'
    Assert-Hash $stagedHelper $helperHash 'accepted_staged_helper_after'
    Write-Output 'fixture_registry_restored=true shortcuts_absent=true'
    if ($networkFailures.Count -gt 0) {
        throw ($networkFailures -join ' | ')
    }
} finally {
    $mutex.ReleaseMutex()
    $mutex.Dispose()
}
