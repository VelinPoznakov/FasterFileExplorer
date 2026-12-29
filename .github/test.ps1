# Runs all tests. Failures become annotations, which can be read without opening the log.
$ErrorActionPreference = 'Continue'
cargo test --workspace --locked --no-fail-fast 2>&1 | ForEach-Object { "$_" } | Tee-Object -FilePath test.log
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
    $all = ($text -join "`n")
    for ($at = 0; $at -lt $all.Length -and $at -lt 30000; $at += 3500) {
        $part = $all.Substring($at, [math]::Min(3500, $all.Length - $at))
        '::error title=Failed tests::' + $part.Replace('%', '%25').Replace("`r", '').Replace("`n", '%0A')
    }
}
exit $code
