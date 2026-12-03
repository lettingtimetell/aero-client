# Regenerate the vanilla deadmau5 ears table.
#
#   powershell -ExecutionPolicy Bypass -File crates/mc-client/javaref/generate-deadmau5-ears.ps1 [-Vanilla <folder>]
#
# Requires a JDK (javac/java on PATH, or -Jdk <bin dir>) and the recompiled vanilla classes in
# MCP-919-main/bin/minecraft and the jars in MCP-919-main/jars (with -Vanilla, the same two in
# <folder>).
# No GL: Deadmau5EarsRef runs the real LayerDeadmau5Head.doRenderLayer,
# ModelPlayer.setRotationAngles / renderDeadmau5Head and ModelRenderer.render against the software
# GlStateManager in deadmau5-gl-stub, which is put ahead of the recompiled classes, and prints the
# JAVA_EARS table of crates/mc-render/tests/deadmau5_ears_java_parity.rs (splice it in place of
# the existing table).
#
# Classpath order: the stub classes first, then the recompiled classes, the libraries, and the
# vanilla jar last so it can never shadow the deobfuscated classes.

param(
    [string]$Vanilla = '',
    [string]$Jdk = ''
)

$here = Split-Path -Parent $MyInvocation.MyCommand.Path
if (-not $Vanilla) {
    $repo = (Resolve-Path (Join-Path $here '..\..\..\..')).Path
    $Vanilla = Join-Path $repo 'MCP-919-main'
}
if (-not (Test-Path (Join-Path $Vanilla 'bin\minecraft\net\minecraft\client\renderer\entity\layers\LayerDeadmau5Head.class'))) {
    throw "Missing recompiled vanilla classes at $Vanilla\bin\minecraft. Run recompile.bat in that folder first."
}
$javac = if ($Jdk) { Join-Path $Jdk 'javac.exe' } else { 'javac' }
$java = if ($Jdk) { Join-Path $Jdk 'java.exe' } else { 'java' }

$libs = (Get-ChildItem (Join-Path $Vanilla 'jars\libraries') -Recurse -Filter *.jar | ForEach-Object { $_.FullName }) -join ';'
$classes = Join-Path $env:TEMP 'mc-rs-deadmau5-ears'
New-Item -ItemType Directory -Force -Path $classes | Out-Null
$cp = @(
    $classes,
    (Join-Path $Vanilla 'bin\minecraft'),
    $libs,
    (Join-Path $Vanilla 'jars\versions\1.8.9\1.8.9.jar')
) -join ';'

$stub = Join-Path $here 'deadmau5-gl-stub'
$sources = @(Get-ChildItem $stub -Recurse -Filter *.java | ForEach-Object { $_.FullName })
$sources += (Join-Path $here 'Deadmau5EarsRef.java')

Write-Host '== javac =='
& $javac -nowarn -encoding UTF-8 -cp $cp -d $classes $sources
if ($LASTEXITCODE -ne 0) { throw 'javac failed' }

Write-Host '== Deadmau5EarsRef (deadmau5_ears_java_parity.rs JAVA_EARS) =='
# Run from the class folder: log4j may create `logs/` in the working directory.
Push-Location $classes
try {
    & $java -cp $cp Deadmau5EarsRef |
        Where-Object { $_ -notmatch '^\[\d\d:\d\d:\d\d\] \[' }
    if ($LASTEXITCODE -ne 0) { throw 'Deadmau5EarsRef failed' }
} finally {
    Pop-Location
}
