$ErrorActionPreference = "Stop"
$install = Get-Content "$PSScriptRoot/../../m5stack-pc-bridge/install.ps1" -Raw -Encoding UTF8
$start = $install.IndexOf('$firewallRuleName =')
$end = $install.IndexOf('$binaryPathName =', $start)
$configure = [scriptblock]::Create($install.Substring($start, $end - $start))

$port = 1234
$prefix = "m5stack-pc-bridge inbound "
$rules = @(
    @{ Name = "old"; DisplayName = "${prefix}1233" }
    @{ Name = "custom"; DisplayName = "${prefix}1233 custom" }
    @{ Name = "invalid"; DisplayName = "${prefix}99999" }
    @{ Name = "other"; DisplayName = "other inbound 1233" }
)

function Get-NetFirewallRule($DisplayName) {
    $rules | Where-Object { $_.DisplayName -like $DisplayName }
}

function New-NetFirewallRule($DisplayName, $LocalPort) {
    if ($failCreation) { throw [InvalidOperationException]::new() }
    if ($LocalPort -ne $port) { throw "wrong port" }
    $script:rules += @{ Name = "current"; DisplayName = $DisplayName }
}

function Remove-NetFirewallRule($Name) {
    if (-not (Get-NetFirewallRule "$prefix$port")) { throw "removed before creation" }
    if ($Name -ne "old") { throw "unexpected removal: $Name" }
    $script:rules = @($rules | Where-Object { $_.Name -ne $Name })
}

$failCreation = $true
try {
    & $configure
    throw "expected creation failure"
} catch [InvalidOperationException] {
    if ($rules.Name -notcontains "old") { throw "lost old rule" }
}

$failCreation = $false
& $configure
if ($rules.Name -contains "old") { throw "old rule remains" }
$rules += @{ Name = "old"; DisplayName = "${prefix}1232" }
& $configure
if ($rules.Name -contains "old") { throw "old rule remains on reinstall" }
