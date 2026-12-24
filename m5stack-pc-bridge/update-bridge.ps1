param(
    [switch]$RecoveryOnly,
    [string]$ServiceName = 'M5StackPcBridge'
)

$ErrorActionPreference = 'Stop'

if (-not $RecoveryOnly) {
    $exe = Join-Path $env:ProgramData 'm5stack-pc-bridge\m5stack-pc-bridge.exe'
    $new = "$exe.new"
    $bak = "$exe.bak"
    if (-not (Test-Path $new)) {
        Write-Output 'NO-NEW-EXE'
        exit 1
    }
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = [Security.Principal.WindowsPrincipal]::new($identity)
}

# 通常の差し替えはサービスの開始・停止権限だけでも実行できる。
if ($RecoveryOnly -or $principal.IsInRole([Security.Principal.WindowsBuiltinRole]::Administrator)) {
    sc.exe failure $ServiceName reset= 86400 actions= restart/5000/restart/5000/restart/5000 | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "sc.exe failure failed: $LASTEXITCODE" }
    # bridge は起動失敗時にも Stopped を非ゼロの終了コードとともに報告する。
    sc.exe failureflag $ServiceName 1 | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "sc.exe failureflag failed: $LASTEXITCODE" }
    if ($RecoveryOnly) { return }
} else {
    Write-Warning '復旧設定の変更には管理者として update-bridge.ps1 -RecoveryOnly を実行してください。'
}

Stop-Service $ServiceName
Copy-Item $exe $bak -Force
Move-Item $new $exe -Force
try {
    Start-Service $ServiceName
    Start-Sleep -Seconds 3
    if ((Get-Service $ServiceName).Status -ne 'Running') { throw 'not running' }
    Remove-Item $bak -Force
    Write-Output 'UPDATED-OK'
} catch {
    Write-Output "ROLLBACK: $_"
    Stop-Service $ServiceName -ErrorAction SilentlyContinue
    Move-Item $bak $exe -Force
    Start-Service $ServiceName
    exit 1
}
