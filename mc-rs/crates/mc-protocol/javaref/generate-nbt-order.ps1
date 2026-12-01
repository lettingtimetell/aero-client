# Regenerate the NBT key-order references (1.7.10 and 1.8.9), for mc-protocol's tests.
#
#   powershell -ExecutionPolicy Bypass -File crates/mc-protocol/javaref/generate-nbt-order.ps1 `
#       -Classes17 <dir> -Vanilla17 <dir> [-Mcp189 <dir>] [-Jdk <dir>]
#
# Compiles NbtOrderRef.java against each version's client classes and runs it: compounds built
# with the real NBTTagCompound in a known insertion order, written by CompressedStreamTools.write,
# and C0E/C10 frames carrying such tags. Writes crates/mc-protocol/javaref/nbt_order_ref17.txt and
# nbt_order_ref18.txt, which `tests/nbt_order_java.rs` reads.
#
#   -Classes17  the 1.7.10 client classes compiled from the deobfuscated sources (the
#               mc17-classes folder generate-v17-oracle.ps1 builds). Default: $env:V17_CLASSES.
#   -Vanilla17  Mojang's 1.7.10 files in launcher layout (libraries/). Default: $env:V17_VANILLA.
#   -Mcp189     the 1.8.9 reference workspace (bin\minecraft, jars\libraries). Default:
#               $env:MC189_DIR, else MCP-919-main beside or inside the repository root.
#   -Jdk        a JDK home (developed against a JDK 8); default $env:JAVA_HOME, else PATH.
#
# Java runs from a temp directory, never from inside `crates/`: log4j creates a `logs` folder in
# the working directory, and `crates/logs` breaks every cargo command.

param(
    [string]$Classes17 = $env:V17_CLASSES,
    [string]$Vanilla17 = $env:V17_VANILLA,
    [string]$Mcp189 = $env:MC189_DIR,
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

function Test-Mcp189([string]$dir) {
    return $dir -and (Test-Path (Join-Path $dir 'bin\minecraft\net\minecraft\nbt\NBTTagCompound.class'))
}

if (-not $Classes17 -or -not (Test-Path (Join-Path $Classes17 'net\minecraft\nbt\NBTTagCompound.class'))) {
    throw "No compiled 1.7.10 classes (-Classes17; generate-v17-oracle.ps1 builds them)"
}
if (-not $Vanilla17 -or -not (Test-Path (Join-Path $Vanilla17 'libraries'))) {
    throw "Cannot find the 1.7.10 libraries (-Vanilla17 <dir holding libraries\>)"
}
if (-not $Mcp189) {
    foreach ($candidate in @((Join-Path $repo 'MCP-919-main'), (Join-Path $repo '..\MCP-919-main'))) {
        if (Test-Mcp189 $candidate) { $Mcp189 = $candidate; break }
    }
}
if (-not (Test-Mcp189 $Mcp189)) {
    throw "Cannot find the recompiled 1.8.9 classes (-Mcp189 <dir holding bin\minecraft and jars\libraries>)"
}

$javac = Find-Tool 'javac'
$java = Find-Tool 'java'

$libs17 = Get-ChildItem (Join-Path $Vanilla17 'libraries') -Recurse -Filter *.jar |
    Where-Object { $_.Name -notmatch 'natives' } | Sort-Object FullName | ForEach-Object { $_.FullName }
$libs18 = Get-ChildItem (Join-Path $Mcp189 'jars\libraries') -Recurse -Filter *.jar |
    Sort-Object FullName | ForEach-Object { $_.FullName }
$versions = @(
    @{ Name = '17'; Cp = (@((Resolve-Path $Classes17).Path) + $libs17) -join ';' },
    @{ Name = '18'; Cp = (@((Join-Path $Mcp189 'bin\minecraft')) + $libs18) -join ';' }
)

$work = Join-Path $env:TEMP 'mc-rs-nbt-order'
foreach ($v in $versions) {
    $classes = Join-Path $work ('classes' + $v.Name)
    New-Item -ItemType Directory -Force -Path $classes | Out-Null
    Write-Host "== javac ($($v.Name)) =="
    & $javac -nowarn -encoding UTF-8 -cp $v.Cp -d $classes (Join-Path $here 'NbtOrderRef.java')
    if ($LASTEXITCODE -ne 0) { throw 'javac failed' }
    $out = Join-Path $here ('nbt_order_ref' + $v.Name + '.txt')
    Write-Host "== NbtOrderRef -> $out =="
    Push-Location $work
    try {
        & $java -cp "$classes;$($v.Cp)" NbtOrderRef $out
        if ($LASTEXITCODE -ne 0) { throw 'NbtOrderRef failed' }
    } finally {
        Pop-Location
    }
}
