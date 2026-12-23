# Regenerate the held-item equip-animation Java trace.
#
#   powershell -ExecutionPolicy Bypass -File crates/mc-client/javaref/generate-held-equip-trace.ps1 [-Workspace <dir>]
#
# Requires a JDK (developed against Temurin 21) and the recompiled vanilla classes in
# MCP-919-main/bin/minecraft. No GL is used: HeldEquipTraceRef drives the real
# ItemRenderer.updateEquippedItem / resetEquippedProgress(2) over real ItemStack objects and prints
# the JAVA_TRACES table of crates/mc-client/src/app/first_person_equip.rs (splice it in place of the
# existing table).
#
#   -Workspace   the workspace with recompiled classes (bin/minecraft) and jars/. Default: the 1.8.9 one,
#          MCP-919-main next to the repository. The 1.7.10 one prints JAVA17_TRACES.
#
# Classpath order matches the other generators: recompiled classes first, libraries next, and the
# vanilla jar LAST so it can never shadow the deobfuscated classes.

param([string]$Workspace = '')

$here = Split-Path -Parent $MyInvocation.MyCommand.Path
if (-not $Workspace) {
    $Workspace = Join-Path (Resolve-Path (Join-Path $here '..\..\..\..')).Path 'MCP-919-main'
}

if (-not (Test-Path (Join-Path $Workspace 'bin\minecraft\net\minecraft\client\renderer\ItemRenderer.class'))) {
    throw "Missing recompiled vanilla classes at $Workspace\bin\minecraft. Run recompile.bat in MCP-919-main first."
}

$libs = (Get-ChildItem (Join-Path $Workspace 'jars\libraries') -Recurse -Filter *.jar | ForEach-Object { $_.FullName }) -join ';'
$jar = Get-ChildItem (Join-Path $Workspace 'jars\versions') -Recurse -Filter '1.*.jar' | Select-Object -First 1
$cp = @((Join-Path $Workspace 'bin\minecraft'), $libs, $jar.FullName) -join ';'

$classes = Join-Path $env:TEMP 'mc-rs-held-equip-trace'
New-Item -ItemType Directory -Force -Path $classes | Out-Null

Write-Host '== javac =='
& javac -nowarn -encoding UTF-8 -cp $cp -d $classes (Join-Path $here 'HeldEquipTraceRef.java')
if ($LASTEXITCODE -ne 0) { throw 'javac failed' }

# Run the `java` of the JDK whose `javac` compiled the classes: a different `java` earlier on PATH
# (an old runtime) cannot load them.
$java = Join-Path (Split-Path -Parent (Get-Command javac).Source) 'java.exe'
if (-not (Test-Path $java)) { $java = 'java' }

Write-Host '== HeldEquipTraceRef (first_person_equip.rs JAVA_TRACES) =='
& $java -cp "$classes;$cp" HeldEquipTraceRef |
    Where-Object { $_ -notmatch '^\[\d\d:\d\d:\d\d\] \[' }
if ($LASTEXITCODE -ne 0) { throw 'HeldEquipTraceRef failed' }
