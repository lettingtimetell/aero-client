# Regenerate the boat differential fixture.
#
#   powershell -ExecutionPolicy Bypass -File crates/mc-client/javaref/generate-boat-diff.ps1 -Jdk <a JDK 8> [-Work <dir>] [-Filter <name>] [-Out <file>]
#
# BoatDiffRef plays its scenarios in MovementDiffRef's headless client, so this needs what
# generate-movement-diff.ps1 needs (see there for the LWJGL stubs and the classpath's order): the
# recompiled vanilla classes in MCP-919-main/bin/minecraft and the jars. It writes
# crates/mc-client/tests/fixtures/h1_movement/boat_diff.bin, which `src/app/h1_boat_oracle.rs`
# replays through the Rust client.
#
# Java 8 with -Xint: a boat is steered with Math.sin and Math.cos, whose last bit is different in
# the interpreter, in compiled code and in newer versions of Java. With -Xint two runs write the
# same file, byte for byte.

param(
    # The JDK's folder (the one with bin\javac.exe). Without it, javac and java from PATH.
    [string]$Jdk = '',
    [string]$Work = (Join-Path $env:TEMP 'mc-rs-h1-boat-diff'),
    # Only the scenarios whose name contains this text (use with -Out: a filtered run is not
    # the committed fixture). Set H1_DEBUG=1 to print every frame.
    [string]$Filter = '',
    [string]$Out = ''
)

$ErrorActionPreference = 'Stop'

$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$repo = (Resolve-Path (Join-Path $here '..\..\..\..')).Path
$mcp = Join-Path $repo 'MCP-919-main'
$javac = if ($Jdk) { Join-Path $Jdk 'bin\javac.exe' } else { 'javac' }
$java = if ($Jdk) { Join-Path $Jdk 'bin\java.exe' } else { 'java' }

if (-not (Test-Path (Join-Path $mcp 'bin\minecraft\net\minecraft\entity\Entity.class'))) {
    throw "Missing recompiled vanilla classes at $mcp\bin\minecraft. Run recompile.bat in MCP-919-main first."
}

$lwjglJar = Get-ChildItem (Join-Path $mcp 'jars\libraries\org\lwjgl\lwjgl\lwjgl') -Recurse -Filter 'lwjgl-*.jar' |
    Select-Object -First 1
if (-not $lwjglJar) { throw 'LWJGL jar not found under jars\libraries\org\lwjgl\lwjgl\lwjgl' }

$libs = (Get-ChildItem (Join-Path $mcp 'jars\libraries') -Recurse -Filter *.jar |
    Where-Object { $_.FullName -ne $lwjglJar.FullName } |
    ForEach-Object { $_.FullName }) -join ';'

New-Item -ItemType Directory -Force -Path $Work | Out-Null
$lwjgl = Join-Path $Work 'lwjgl-unsealed'
$classes = Join-Path $Work 'classes'
if (Test-Path $lwjgl) { Remove-Item -Recurse -Force $lwjgl }
New-Item -ItemType Directory -Force -Path $lwjgl, $classes | Out-Null

Write-Host "== unsealed LWJGL copy -> $lwjgl =="
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip = [System.IO.Compression.ZipFile]::OpenRead($lwjglJar.FullName)
try {
    foreach ($entry in $zip.Entries) {
        if ($entry.FullName.EndsWith('/') -or $entry.FullName.StartsWith('META-INF/')) { continue }
        $dest = Join-Path $lwjgl ($entry.FullName -replace '/', '\')
        New-Item -ItemType Directory -Force -Path (Split-Path -Parent $dest) | Out-Null
        [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $dest, $true)
    }
} finally {
    $zip.Dispose()
}

Write-Host '== javac stubs (over the extracted originals) =='
$stubs = Get-ChildItem (Join-Path $here 'h1stubs') -Recurse -Filter *.java | ForEach-Object { $_.FullName }
& $javac -nowarn -encoding UTF-8 -d $lwjgl @stubs
if ($LASTEXITCODE -ne 0) { throw 'javac (stubs) failed' }

$cp = @(
    (Join-Path $mcp 'bin\minecraft'),
    $lwjgl,
    $libs,
    (Join-Path $mcp 'jars\versions\1.8.9\1.8.9.jar')
) -join ';'

Write-Host '== javac MovementDiffRef BoatDiffRef =='
& $javac -nowarn -encoding UTF-8 -cp $cp -d $classes (Join-Path $here 'MovementDiffRef.java') (Join-Path $here 'BoatDiffRef.java')
if ($LASTEXITCODE -ne 0) { throw 'javac failed' }

$out = if ($Out) { $Out } else { Join-Path (Split-Path -Parent $here) 'tests\fixtures\h1_movement\boat_diff.bin' }
Write-Host "== BoatDiffRef -> $out =="
Push-Location $Work
try {
    if ($Filter) {
        & $java -Xint -cp "$classes;$cp" BoatDiffRef $out $Filter
    } else {
        & $java -Xint -cp "$classes;$cp" BoatDiffRef $out
    }
    if ($LASTEXITCODE -ne 0) { throw 'BoatDiffRef failed' }
} finally {
    Pop-Location
}
Write-Host 'ok'
