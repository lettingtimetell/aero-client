# Regenerate 1.8.9's compressed serverbound frames, for mc-protocol's tests.
#
#   powershell -ExecutionPolicy Bypass -File crates/mc-protocol/javaref/generate-compression18.ps1 `
#       [-Mcp189 <dir>] [-Jdk <dir>]
#
# Runs CompressionRef18.java on the real 1.8.9 client classes: NettyCompressionEncoder.encode on
# packet frames built by the 1.8.9 packet classes, at thresholds 256, 64 and 0. Writes
# crates/mc-protocol/javaref/compression18_ref.txt, which `tests/compression_java18.rs` reads.
#
#   -Mcp189  the 1.8.9 reference workspace (the recompiled client classes in bin\minecraft and the
#            libraries in jars\libraries, as the other 1.8.9 generators use). Default:
#            $env:MC189_DIR, else MCP-919-main beside or inside the repository root.
#   -Jdk     a JDK home (developed against a JDK 8); default $env:JAVA_HOME, else PATH.
#
# Java runs from a temp directory, never from inside `crates/`: log4j creates a `logs` folder in
# the working directory, and `crates/logs` breaks every cargo command.

param(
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

function Test-Workspace([string]$dir) {
    return $dir -and (Test-Path (Join-Path $dir 'bin\minecraft\net\minecraft\network\NettyCompressionEncoder.class'))
}

if (-not $Mcp189) {
    foreach ($candidate in @((Join-Path $repo 'MCP-919-main'), (Join-Path $repo '..\MCP-919-main'))) {
        if (Test-Workspace $candidate) { $Mcp189 = $candidate; break }
    }
}
if (-not (Test-Workspace $Mcp189)) {
    throw "Cannot find the recompiled 1.8.9 classes (-Mcp189 <dir holding bin\minecraft and jars\libraries>)"
}

$javac = Find-Tool 'javac'
$java = Find-Tool 'java'

$libs = Get-ChildItem (Join-Path $Mcp189 'jars\libraries') -Recurse -Filter *.jar |
    Sort-Object FullName | ForEach-Object { $_.FullName }
$cp = (@((Join-Path $Mcp189 'bin\minecraft')) + $libs) -join ';'

$work = Join-Path $env:TEMP 'mc-rs-compression18'
$classes = Join-Path $work 'classes'
New-Item -ItemType Directory -Force -Path $classes | Out-Null

Write-Host '== javac =='
& $javac -nowarn -encoding UTF-8 -cp $cp -d $classes (Join-Path $here 'CompressionRef18.java')
if ($LASTEXITCODE -ne 0) { throw 'javac failed' }

$out = Join-Path $here 'compression18_ref.txt'
Write-Host "== CompressionRef18 -> $out =="
Push-Location $work
try {
    & $java -cp "$classes;$cp" CompressionRef18 $out
    if ($LASTEXITCODE -ne 0) { throw 'CompressionRef18 failed' }
} finally {
    Pop-Location
}
