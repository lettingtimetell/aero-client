# Regenerate the held sword's Java trace: a block-hit while the sword's durability changes.
#
#   powershell -ExecutionPolicy Bypass -File crates/mc-client/javaref/generate-sword-durability-trace.ps1 [-Workspace <dir>] [-Work <dir>]
#
# The same harness as generate-interaction-diff.ps1 (the real `Minecraft.runTick()` headless, LWJGL
# stubbed by javaref/h1stubs over an unsealed copy of the LWJGL jar): SwordDurabilityTraceRef.java
# only adds timelines and reuses MovementDiffRef's and InteractionDiffRef's classes, so the three
# files compile together. Writes the JAVA_TRACES table of
# crates/mc-client/src/app/held_item_fix_tests.rs to <Work>\table.rs (splice it in between the
# table's two markers).
#
#   -Workspace   the 1.8.9 workspace with recompiled classes (bin/minecraft) and jars/. Default:
#          MCP-919-main next to the repository.
#
# Requires a JDK. Java runs from the work directory, never from inside `crates/` (log4j creates a
# `logs` folder in the working directory, and `crates/logs` breaks every cargo command).

param(
    [string]$Workspace = '',
    [string]$Work = (Join-Path $env:TEMP 'mc-rs-sword-durability-trace')
)

$ErrorActionPreference = 'Stop'

$here = Split-Path -Parent $MyInvocation.MyCommand.Path
if (-not $Workspace) {
    $Workspace = Join-Path (Resolve-Path (Join-Path $here '..\..\..\..')).Path 'MCP-919-main'
}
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
if (Test-Path $classes) { Remove-Item -Recurse -Force $classes }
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
& javac -nowarn -encoding UTF-8 -d $lwjgl @stubs
if ($LASTEXITCODE -ne 0) { throw 'javac (stubs) failed' }

$cp = @(
    (Join-Path $Workspace 'bin\minecraft'),
    $lwjgl,
    $libs,
    (Join-Path $Workspace 'jars\versions\1.8.9\1.8.9.jar')
) -join ';'

Write-Host '== javac MovementDiffRef + InteractionDiffRef + SwordDurabilityTraceRef =='
& javac -nowarn -encoding UTF-8 -cp $cp -d $classes (Join-Path $here 'MovementDiffRef.java') (Join-Path $here 'InteractionDiffRef.java') (Join-Path $here 'SwordDurabilityTraceRef.java')
if ($LASTEXITCODE -ne 0) { throw 'javac failed' }

# Run the `java` of the JDK whose `javac` compiled the classes: a different `java` earlier on PATH
# (an old runtime) cannot load them.
$java = Join-Path (Split-Path -Parent (Get-Command javac).Source) 'java.exe'
if (-not (Test-Path $java)) { $java = 'java' }
$table = Join-Path $Work 'table.rs'
Write-Host "== SwordDurabilityTraceRef -> $table ($java) =="
Push-Location $Work
try {
    # The game logs to standard output too: the table is what follows its marker line.
    $lines = & $java -cp "$classes;$cp" SwordDurabilityTraceRef
    if ($LASTEXITCODE -ne 0) { throw 'SwordDurabilityTraceRef failed' }
} finally {
    Pop-Location
}
$start = [array]::IndexOf($lines, '==TABLE==')
if ($start -lt 0) { throw 'no table in the output' }
$rows = @('const JAVA_TRACES: &[JavaTrace] = &[') + $lines[($start + 1)..($lines.Length - 1)] + '];'
[System.IO.File]::WriteAllText($table, (($rows -join "`n") + "`n"), (New-Object System.Text.UTF8Encoding($false)))
Write-Host 'ok'
