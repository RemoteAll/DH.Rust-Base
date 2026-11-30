# dhrust 一键回归：lib 单测 -> doctest -> 汇总报告（退出码 0/1，可直接接 CI）。
#
# - 阈值内置且**只能抬高**：`-MinTests` 默认等于当前基线，通过数低于基线即判 FAIL；
# - 默认只跑 `cargo test --lib`（`--all-features` 会拉起网络/数据库类用例，需要时用 -ExtraFeatureArgs 显式传）；
# - 报告落 `artifacts/regression/report-<时间戳>.txt`，原始输出同目录另存；
# - stdout / stderr 分开重定向（PS 管道会把 stderr 包成 ErrorRecord 并截断内容）。
param(
    [int]$MinTests = 403,
    [string[]]$ExtraFeatureArgs = @()
)

$ErrorActionPreference = 'Continue'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$ts = Get-Date -Format 'yyyyMMdd-HHmmss'
$reportDir = Join-Path $root 'artifacts\regression'
New-Item -ItemType Directory -Force -Path $reportDir | Out-Null
$report = Join-Path $reportDir "report-$ts.txt"

function Log([string]$line) {
    $line | Tee-Object -FilePath $report -Append | Out-Host
}

$fails = 0
Log "== dhrust 回归 @ $ts =="
Log "root     : $root"
Log "minTests : $MinTests"
if ($ExtraFeatureArgs.Count -gt 0) { Log "extraArgs: $($ExtraFeatureArgs -join ' ')" }
Log ""

# 1) lib 单测
$outLog = Join-Path $reportDir "cargo-lib-$ts.stdout.log"
$errLog = Join-Path $reportDir "cargo-lib-$ts.stderr.log"
$libArgs = @('test', '--lib') + $ExtraFeatureArgs
$proc = Start-Process -FilePath 'cargo' -ArgumentList $libArgs `
    -NoNewWindow -Wait -PassThru -RedirectStandardOutput $outLog -RedirectStandardError $errLog
$libCode = $proc.ExitCode
$text = ''
if (Test-Path $outLog) { $text += (Get-Content $outLog -Encoding UTF8 -Raw) }
if (Test-Path $errLog) { $text += "`n" + (Get-Content $errLog -Encoding UTF8 -Raw) }

$ms = [regex]::Matches($text, 'test result: ok\. (\d+) passed; (\d+) failed')
if ($libCode -ne 0 -or $ms.Count -eq 0) {
    Log "[FAIL] cargo test --lib（exit $libCode）"
    Log "       输出：$outLog / $errLog"
    $fails++
}
else {
    $r = $ms[$ms.Count - 1]
    $passed = [int]$r.Groups[1].Value
    $failed = [int]$r.Groups[2].Value
    if ($failed -ne 0 -or $passed -lt $MinTests) {
        Log "[FAIL] lib 单测：$passed passed / $failed failed（基线 $MinTests，失败须为 0）"
        $fails++
    }
    else {
        Log "[PASS] cargo test --lib：$passed passed / 0 failed（基线 $MinTests）"
    }
}

# 2) doctest
$docOut = Join-Path $reportDir "cargo-doc-$ts.stdout.log"
$docErr = Join-Path $reportDir "cargo-doc-$ts.stderr.log"
$docProc = Start-Process -FilePath 'cargo' -ArgumentList @('test', '--doc') `
    -NoNewWindow -Wait -PassThru -RedirectStandardOutput $docOut -RedirectStandardError $docErr
if ($docProc.ExitCode -eq 0) {
    Log "[PASS] cargo test --doc"
}
else {
    Log "[FAIL] cargo test --doc（exit $($docProc.ExitCode)）"
    Log "       输出：$docOut / $docErr"
    $fails++
}

Log ""
if ($fails -eq 0) {
    Log "RESULT: PASS（0 失败）"
    Log "报告：$report"
    exit 0
}
Log "RESULT: FAIL（$fails 项失败）"
Log "报告：$report"
exit 1
