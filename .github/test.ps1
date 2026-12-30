# Runs all tests, or those of the named packages. Failures become annotations, which can be read without opening the log.
param([string[]]$Packages)
$ErrorActionPreference = 'Continue'
$what = @(if ($Packages) { $Packages | ForEach-Object { '-p', $_ } } else { '--workspace' })
cargo test @what --locked --no-fail-fast 2>&1 | ForEach-Object { "$_" } | Tee-Object -FilePath test.log
$code = $LASTEXITCODE
if ($code -ne 0) {
    $lines = Get-Content test.log
    $failed = $lines | Where-Object { $_ -match '^test .* FAILED$|^error' } | Select-Object -Unique
    $text = @($failed)
    for ($i = 0; $i -lt $lines.Count; $i++) {
        if ($lines[$i] -match 'panicked at') {
            $text += ($lines[$i..([math]::Min($i + 5, $lines.Count - 1))] | Where-Object { $_.Trim() }) -join ' | '
        }
    }
    if (-not ($failed -match '^test ')) {
        # No test has failed, so a test program has crashed. One test at a time, the last line tells which.
        cargo test @what --locked --no-fail-fast -- --test-threads=1 2>&1 | ForEach-Object { "$_" } | Tee-Object -FilePath again.log
        $lines = Get-Content again.log
        for ($i = 0; $i -lt $lines.Count; $i++) {
            if ($lines[$i] -match '^error') { $text += $lines[([math]::Max($i - 12, 0))..([math]::Min($i + 6, $lines.Count - 1))] }
        }
    }
    $all = ($text -join "`n")
    for ($at = 0; $at -lt $all.Length -and $at -lt 30000; $at += 3500) {
        $part = $all.Substring($at, [math]::Min(3500, $all.Length - $at))
        '::error title=Failed tests::' + $part.Replace('%', '%25').Replace("`r", '').Replace("`n", '%0A')
    }
}
exit $code
