$ErrorActionPreference = 'Stop'
$bridge = Join-Path $PSScriptRoot '../../m5stack-pc-bridge'
$install = Get-Content "$bridge/install.ps1" -Raw -Encoding UTF8
$start = $install.IndexOf('$binaryPathName =')
$end = $install.IndexOf('if ($Start)', $start)
$configure = [scriptblock]::Create($install.Substring($start, $end - $start).Replace('$PSScriptRoot', '$bridge'))
$ServiceName = 'TestBridge'

function Get-Service { $installed }
function New-Service { $calls.Add('new') }
function Stop-Service { throw 'unexpected stop' }
function Start-Service { throw 'unexpected start' }
function sc.exe {
    if ($args[1] -ne 'TestBridge') { throw 'wrong service' }
    $calls.Add($args[0])
    if ($args[0] -eq 'failure' -and $args[-1] -notmatch '^restart/[1-9][0-9]*') {
        throw 'no delayed restart'
    }
    if ($args[0] -eq 'failureflag' -and $args[2] -ne '1') { throw 'flag disabled' }
    $global:LASTEXITCODE = [int]($args[0] -eq $failure)
}

foreach ($apply in @(
    { $installed = $false; & $configure }
    { $installed = $true; & $configure }
    { & "$bridge/update-bridge.ps1" -RecoveryOnly -ServiceName $ServiceName }
)) {
    foreach ($failure in @('', 'failure', 'failureflag')) {
        $calls = [System.Collections.Generic.List[string]]::new()
        $failed = $false
        try {
            & $apply
        } catch {
            if (-not $failure -or $calls[-1] -ne $failure) { throw }
            $failed = $true
        }
        if ($failed -ne [bool]$failure) { throw "unexpected result for failure=$failure" }
        if (-not $failure -and ($calls -notcontains 'failure' -or $calls -notcontains 'failureflag')) {
            throw 'missing service recovery setting'
        }
    }
}
