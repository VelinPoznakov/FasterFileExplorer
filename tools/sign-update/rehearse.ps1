# Tries out an update with real windows: an old version, a new one, a test key and a web server on this PC.
# Every run makes a new folder below -Work and deletes nothing; remove -Work yourself when you have finished. The settings and
# the state of the installed program are not touched.
#   rehearse.ps1            the new version works
#   rehearse.ps1 -Broken    the new version ends at its start, so the old one has to come back
param(
    [string]$Work = (Join-Path $env:TEMP 'FasterFileExplorer-rehearsal'),
    [int]$Port = 8791,
    [string]$NewVersion = '0.2.99',
    [switch]$Broken,
    # Only build and sign.
    [switch]$NoStart
)
$ErrorActionPreference = 'Stop'
$project = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$target = Join-Path $Work 'target'
$run = Join-Path $Work (Get-Date -Format 'yyyyMMdd-HHmmss')
$app = Join-Path $run 'app'
$www = Join-Path $run 'www'
$source = Join-Path $run 'source'
$user = Join-Path $run 'profile'
$keys = Join-Path $Work 'keys'
$address = "http://127.0.0.1:$Port/"

function Invoke-Checked([scriptblock]$Command) {
    & $Command
    if ($LASTEXITCODE -ne 0) { throw "Failed with code ${LASTEXITCODE}: $Command" }
}
foreach ($folder in $app, $www, $source, $user) {
    New-Item -ItemType Directory $folder -ErrorAction Stop | Out-Null
}
$env:CARGO_TARGET_DIR = $target
$tool = Join-Path $project 'tools\sign-update\Cargo.toml'
if (-not (Test-Path (Join-Path $keys 'rehearsal.key'))) {
    Invoke-Checked { cargo run --release --locked --manifest-path $tool -- keygen rehearsal --store $keys }
}
$line = cargo run --release --locked --manifest-path $tool -- public rehearsal --store $keys
if ($line -notmatch '"rehearsal", "([^"]+)"') { throw 'No test key' }

$env:FFE_REHEARSAL_KEY = $Matches[1]
$env:FFE_REHEARSAL_PORT = "$Port"
$env:FFE_REHEARSAL_BREAK = $null
Push-Location $project
try { Invoke-Checked { cargo build --release --locked -p new_file_explorer --features fx_update/rehearsal } }
finally { Pop-Location }
$old = Join-Path $app 'FasterFileExplorer.exe'
Copy-Item (Join-Path $target 'release\FasterFileExplorer.exe') $old

# The new version differs only in its number.
foreach ($item in '.cargo', 'crates', 'Cargo.toml', 'Cargo.lock') {
    Copy-Item -Recurse (Join-Path $project $item) $source
}
$manifest = Join-Path $source 'Cargo.toml'
$text = [IO.File]::ReadAllText($manifest)
$changed = $text -replace '(?m)^version = "[^"]+"', "version = `"$NewVersion`""
[IO.File]::WriteAllText($manifest, $changed)
if ($Broken) { $env:FFE_REHEARSAL_BREAK = '1' }
Push-Location $source
try { Invoke-Checked { cargo build --release --offline -p new_file_explorer --features fx_update/rehearsal } }
finally { Pop-Location; $env:FFE_REHEARSAL_BREAK = $null }
$release = Join-Path $www "v$NewVersion"
New-Item -ItemType Directory -Force $release | Out-Null
$new = Join-Path $release 'FasterFileExplorer.exe'
Copy-Item (Join-Path $target 'release\FasterFileExplorer.exe') $new
Invoke-Checked {
    cargo run --release --locked --manifest-path $tool -- sign --store $keys --key rehearsal --exe $new --version $NewVersion `
        --out (Join-Path $www 'update.json') --downloads $address --note 'First note' --note 'Second note'
}
if ($NoStart) { return }

# Their own profile, so that settings and downloads of the real program stay as they are.
$env:APPDATA = Join-Path $user 'Roaming'
$env:LOCALAPPDATA = Join-Path $user 'Local'
$listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, $Port)
$listener.Start()
Start-Process $old
Write-Host ''
Write-Host "Started $old"
Write-Host '1. Wait about 10 seconds. Below, two requests appear: /update.json and the program.'
Write-Host '2. Settings (Ctrl+comma) > Updates now says that the new version is ready. "Check now" asks again.'
if ($Broken) {
    Write-Host "3. Close all its windows and start $old again: the OLD version opens and says that $NewVersion did not work properly."
    Write-Host '4. Start it once more: the old version, no message, only one .exe in the folder.'
} else {
    Write-Host "3. Close all its windows and start $old again: version $NewVersion opens with the message 'Updated to version ...'."
    Write-Host '4. Close it and start it once more: no message, and the .previous.exe disappears from the folder.'
}
Write-Host 'Ctrl+C ends the server.'
try {
    while ($true) {
        # Waiting in short steps, so that Ctrl+C works.
        if (-not $listener.Pending()) { Start-Sleep -Milliseconds 100; continue }
        $client = $listener.AcceptTcpClient()
        try {
            $stream = $client.GetStream()
            $stream.ReadTimeout = 5000
            $reader = [IO.StreamReader]::new($stream)
            $request = $reader.ReadLine()
            while ($reader.ReadLine()) { }
            $path = "$request".Split(' ')[1]
            Write-Host "$(Get-Date -Format T)  $request"
            $file = switch -Exact ($path) {
                '/update.json' { Join-Path $www 'update.json' }
                "/v$NewVersion/FasterFileExplorer.exe" { $new }
            }
            $status = if ($file) { '200 OK' } else { '404 Not Found' }
            $body = if ($file) { [IO.File]::ReadAllBytes($file) } else { [byte[]]@() }
            $head = [Text.Encoding]::ASCII.GetBytes("HTTP/1.1 $status`r`nContent-Length: $($body.Length)`r`n`r`n")
            $stream.Write($head, 0, $head.Length)
            $stream.Write($body, 0, $body.Length)
        } catch { Write-Host "  $_" } finally { $client.Dispose() }
    }
} finally { $listener.Stop() }
