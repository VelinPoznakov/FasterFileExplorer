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
        # No test has failed, so a test program has crashed. One test at a time, the last line tells which; then the others.
        $skip = @()
        foreach ($attempt in 1..5) {
            cargo test @what --locked --no-fail-fast -- --test-threads=1 @skip 2>&1 | ForEach-Object { "$_" } | Tee-Object -FilePath again.log
            $lines = Get-Content again.log
            $text += $lines | Where-Object { $_ -match '^test .* FAILED$|panicked at' }
            $crashed = $lines | Where-Object { $_ -match '^test (\S+) \.\.\. (?!ok|ignored|FAILED)' } | ForEach-Object { ($_ -split ' ')[1] }
            if (-not $crashed) { break }
            $programs = $lines | Where-Object { $_ -match "process didn't exit successfully: ``(.+?) --test-threads" } |
                ForEach-Object { if ($_ -match '`(.+?) --test-threads') { $Matches[1] } }
            foreach ($name in $crashed) {
                $text += "crashed: $name"
                $skip += '--skip', $name
                if ($IsMacOS) {
                    foreach ($program in $programs) {
                        $trace = lldb --batch -o run -k 'bt 14' -k quit -- $program --exact $name --test-threads=1 2>&1 | ForEach-Object { "$_" }
                        $text += $trace | Where-Object { $_ -match 'stop reason|frame #|error:' } | Select-Object -Unique -First 18
                    }
                }
            }
        }
    }
    $all = ($text -join "`n")
    for ($at = 0; $at -lt $all.Length -and $at -lt 30000; $at += 3500) {
        $part = $all.Substring($at, [math]::Min(3500, $all.Length - $at))
        '::error title=Failed tests::' + $part.Replace('%', '%25').Replace("`r", '').Replace("`n", '%0A')
    }
}
exit $code
