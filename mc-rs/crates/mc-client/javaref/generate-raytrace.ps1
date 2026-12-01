# Regenerate the expectations of the projectile trace tests: the bit patterns in
# src/sync/entities/projectile_v5.rs (both versions) and in the arrow tests of
# src/sync/entities.rs (soul sand, the zero-distance intercept).
#
#   powershell -ExecutionPolicy Bypass -File crates/mc-client/javaref/generate-raytrace.ps1 `
#       -Vanilla17 <dir> -Src17 <dir> [-Mcp189 <dir>] [-Work <dir>] [-Rebuild] [-Jdk <dir>]
#
# RayTraceV17Ref.java runs the 1.7.10 client classes, compiled by this script from the
# deobfuscated 1.7.10 sources against Mojang's 1.7.10 libraries (as generate-v17-oracle.ps1
# compiles them, into the same <Work>/mc17-classes: a work directory shared with that script
# compiles them once). RayTraceV18Ref.java runs the recompiled 1.8.9 classes of the 1.8.9
# workspace, with the 1.8.9 jar last on the classpath so it never shadows them. Both print TRACE,
# TICK and BOX lines of IEEE-754 bit patterns (see their headers); this script prints them and
# writes them to <Work>/raytrace17.txt and <Work>/raytrace18.txt. Nothing is written inside the
# repository.
#
#   -Vanilla17   Mojang's 1.7.10 files in launcher layout (versions/1.7.10/1.7.10.jar and
#                libraries/). Required: this or $env:V17_VANILLA.
#   -Src17       the deobfuscated 1.7.10 client sources: a folder holding src/minecraft/net/...
#                Required: this or $env:V17_SRC.
#   -Mcp189      the 1.8.9 workspace with recompiled classes (bin/minecraft) and jars/. Default:
#                MCP-919-main next to or above the repository.
#   -Work        the work directory (class files and the two outputs). Default: a folder in TEMP.
#   -Rebuild     recompile the 1.7.10 sources (otherwise reused from the work directory).
#   -Jdk         a JDK home (developed against Temurin 8); default $env:JAVA_HOME, else PATH.
#
# Java runs from the work directory, never from inside `crates/`: log4j creates a `logs` folder in
# the working directory, and `crates/logs` breaks every cargo command.

param(
    [string]$Vanilla17 = $env:V17_VANILLA,
    [string]$Src17 = $env:V17_SRC,
    [string]$Mcp189 = '',
    [string]$Work = (Join-Path $env:TEMP 'mc-rs-raytrace'),
    [switch]$Rebuild,
    [string]$Jdk = $env:JAVA_HOME
)

$ErrorActionPreference = 'Stop'

$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$repo = (Resolve-Path (Join-Path $here '..\..\..\..')).Path

function Find-Tool([string]$name) {
    if ($Jdk) {
        $tool = Join-Path $Jdk "bin\$name.exe"
        if (Test-Path $tool) { return $tool }
        throw "No $name in $Jdk\bin"
    }
    return (Get-Command $name).Source
}

function Find-Dir([string]$given, [string[]]$candidates, [string]$probe, [string]$what) {
    $all = @()
    if ($given) { $all += $given }
    $all += $candidates
    if ($all.Count -eq 0) {
        throw "Missing input: $what (see the parameters at the top of this script)"
    }
    foreach ($c in $all) {
        if ($c -and (Test-Path (Join-Path $c $probe))) { return (Resolve-Path $c).Path }
    }
    throw "Cannot find $what (looked for $probe under: $($all -join ', '))"
}

# javac reads @argfiles in the platform encoding; quoted, forward-slashed paths survive spaces.
function Write-ArgFile([string]$path, [string[]]$files) {
    $lines = $files | ForEach-Object { '"' + ($_ -replace '\\', '/') + '"' }
    [System.IO.File]::WriteAllLines($path, [string[]]$lines, (New-Object System.Text.ASCIIEncoding))
}

function Invoke-Checked([string]$what, [scriptblock]$block) {
    & $block
    if ($LASTEXITCODE -ne 0) { throw "$what failed (exit $LASTEXITCODE)" }
}

function New-CleanDir([string]$path) {
    if (Test-Path $path) { Remove-Item -Recurse -Force $path }
    New-Item -ItemType Directory -Force -Path $path | Out-Null
}

# Compiles one generator into its own class folder, runs it from the work directory, prints its
# lines and keeps them in $out.
function Invoke-Generator([string]$name, [string]$cp, [string]$out) {
    $classes = Join-Path $Work "$name-classes"
    New-CleanDir $classes
    Write-Host "== javac $name =="
    Invoke-Checked "javac ($name)" {
        & $javac -nowarn -encoding UTF-8 -cp $cp -d $classes (Join-Path $here "$name.java")
    }
    Write-Host "== $name -> $out =="
    Push-Location $Work
    try {
        $lines = & $java -cp "$classes;$cp" $name
        if ($LASTEXITCODE -ne 0) { throw "$name failed (exit $LASTEXITCODE)" }
    } finally {
        Pop-Location
    }
    [System.IO.File]::WriteAllLines($out, [string[]]$lines, (New-Object System.Text.ASCIIEncoding))
    $lines
}

$javac = Find-Tool 'javac'
$java = Find-Tool 'java'
$Vanilla17 = Find-Dir $Vanilla17 @() 'versions\1.7.10\1.7.10.jar' `
    'the 1.7.10 vanilla files (-Vanilla17 <dir> or $env:V17_VANILLA)'
$Src17 = Find-Dir $Src17 @() 'src\minecraft\net\minecraft\client\Minecraft.java' `
    'the 1.7.10 client sources (-Src17 <dir> or $env:V17_SRC)'
$Mcp189 = Find-Dir $Mcp189 @((Join-Path $repo 'MCP-919-main'), (Join-Path $repo '..\MCP-919-main')) `
    'bin\minecraft\net\minecraft\entity\Entity.class' 'the recompiled 1.8.9 classes (-Mcp189; run recompile.bat)'
New-Item -ItemType Directory -Force -Path $Work | Out-Null
$Work = (Resolve-Path $Work).Path

# ---------------------------------------------------------------- 1.7.10
$libs17 = Get-ChildItem (Join-Path $Vanilla17 'libraries') -Recurse -Filter *.jar |
    Where-Object { $_.Name -notlike '*natives*' } | ForEach-Object { $_.FullName }
$jar17 = Join-Path $Vanilla17 'versions\1.7.10\1.7.10.jar'

$mc17 = Join-Path $Work 'mc17-classes'
if ($Rebuild -or -not (Test-Path (Join-Path $mc17 'net\minecraft\client\Minecraft.class'))) {
    Write-Host "== javac the 1.7.10 client sources -> $mc17 =="
    New-CleanDir $mc17
    $sources = Get-ChildItem (Join-Path $Src17 'src\minecraft\net') -Recurse -Filter *.java |
        ForEach-Object { $_.FullName }
    $argfile = Join-Path $Work 'mc17-sources.txt'
    Write-ArgFile $argfile $sources
    $cp = $libs17 -join ';'
    Invoke-Checked 'javac (1.7.10 sources)' {
        & $javac -J-Xmx2g -nowarn -encoding UTF-8 -proc:none -cp $cp -d $mc17 "@$argfile"
    }
}
$cp17 = (@($mc17) + $libs17 + @($jar17)) -join ';'
Invoke-Generator 'RayTraceV17Ref' $cp17 (Join-Path $Work 'raytrace17.txt')

# ---------------------------------------------------------------- 1.8.9
$libs189 = Get-ChildItem (Join-Path $Mcp189 'jars\libraries') -Recurse -Filter *.jar |
    ForEach-Object { $_.FullName }
$jar189 = Join-Path $Mcp189 'jars\versions\1.8.9\1.8.9.jar'
$cp189 = (@((Join-Path $Mcp189 'bin\minecraft')) + $libs189 + @($jar189)) -join ';'
Invoke-Generator 'RayTraceV18Ref' $cp189 (Join-Path $Work 'raytrace18.txt')

Write-Host "ok: $(Join-Path $Work 'raytrace17.txt'), $(Join-Path $Work 'raytrace18.txt')"
