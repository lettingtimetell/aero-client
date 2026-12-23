# Regenerate the recording of the world's list of entities.
#
#   powershell -ExecutionPolicy Bypass -File crates/mc-client/javaref/generate-entity-list.ps1 [-Jdk <dir>] [-Workspace <dir>] [-Work <dir>] [-Out <file>]
#
# EntityListRef plays its scenarios in MovementDiffRef's headless client, so this needs what
# generate-movement-diff.ps1 needs (see there for the LWJGL stubs and the classpath's order). It writes
# crates/mc-client/tests/fixtures/entity_list.txt, which `src/sync/entities/world_list_parity.rs`
# replays through the Rust client. Two runs write the same file, byte for byte.

param(
    # The JDK's folder (the one with bin\javac.exe). Without it, javac and java from PATH.
    [string]$Jdk = '',
    # The 1.8.9 workspace with the recompiled classes (bin\minecraft) and jars\. Default:
    # MCP-919-main next to the repository.
    [string]$Workspace = '',
    [string]$Work = (Join-Path $env:TEMP 'mc-rs-entity-list'),
    [string]$Out = '',
    # More of them than the committed file has, for a wider check (use with -Out).
    [int]$Scenarios = 24
)

$ErrorActionPreference = 'Stop'

$here = Split-Path -Parent $MyInvocation.MyCommand.Path
if (-not $Workspace) {
    $Workspace = Join-Path (Resolve-Path (Join-Path $here '..\..\..\..')).Path 'MCP-919-main'
}
$javac = if ($Jdk) { Join-Path $Jdk 'bin\javac.exe' } else { 'javac' }
$java = if ($Jdk) { Join-Path $Jdk 'bin\java.exe' } else { 'java' }

if (-not (Test-Path (Join-Path $Workspace 'bin\minecraft\net\minecraft\entity\Entity.class'))) {
    throw "Missing recompiled vanilla classes at $Workspace\bin\minecraft. Run recompile.bat there first."
}

$lwjglJar = Get-ChildItem (Join-Path $Workspace 'jars\libraries\org\lwjgl\lwjgl\lwjgl') -Recurse -Filter 'lwjgl-*.jar' |
    Select-Object -First 1
if (-not $lwjglJar) { throw 'LWJGL jar not found under jars\libraries\org\lwjgl\lwjgl\lwjgl' }

$libs = (Get-ChildItem (Join-Path $Workspace 'jars\libraries') -Recurse -Filter *.jar |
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
    (Join-Path $Workspace 'bin\minecraft'),
    $lwjgl,
    $libs,
    (Join-Path $Workspace 'jars\versions\1.8.9\1.8.9.jar')
) -join ';'

Write-Host '== javac MovementDiffRef EntityListRef =='
& $javac -nowarn -encoding UTF-8 -cp $cp -d $classes (Join-Path $here 'MovementDiffRef.java') (Join-Path $here 'EntityListRef.java')
if ($LASTEXITCODE -ne 0) { throw 'javac failed' }

$file = if ($Out) { $Out } else { Join-Path (Split-Path -Parent $here) 'tests\fixtures\entity_list.txt' }
Write-Host "== EntityListRef -> $file =="
Push-Location $Work
try {
    & $java -cp "$classes;$cp" EntityListRef $file $Scenarios
    if ($LASTEXITCODE -ne 0) { throw 'EntityListRef failed' }
} finally {
    Pop-Location
}
Write-Host 'ok'
