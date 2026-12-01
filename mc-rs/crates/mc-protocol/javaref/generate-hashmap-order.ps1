# Regenerate the java.util.HashMap iteration orders for mc-protocol's tests.
#
#   powershell -ExecutionPolicy Bypass -File crates/mc-protocol/javaref/generate-hashmap-order.ps1 [-Jdk <dir>]
#
# Runs HashMapOrderRef.java on the JDK alone (no game classes): seeded collision-heavy key sets put
# into a java.util.HashMap, and the order it iterates them in. Writes
# crates/mc-protocol/javaref/hashmap_order_ref.txt, which `tests/hashmap_order_java.rs` reads.
#
#   -Jdk  a JDK 8 home (the HashMap vanilla runs on); default $env:JAVA_HOME, else PATH.

param(
    [string]$Jdk = $env:JAVA_HOME
)

$ErrorActionPreference = 'Stop'

$here = Split-Path -Parent $MyInvocation.MyCommand.Path

function Find-Tool([string]$name) {
    if ($Jdk) {
        $tool = Join-Path $Jdk "bin\$name.exe"
        if (Test-Path $tool) { return $tool }
        throw "No $name in $Jdk\bin"
    }
    return (Get-Command $name).Source
}

$javac = Find-Tool 'javac'
$java = Find-Tool 'java'

$work = Join-Path $env:TEMP 'mc-rs-hashmap-order'
$classes = Join-Path $work 'classes'
New-Item -ItemType Directory -Force -Path $classes | Out-Null

Write-Host '== javac =='
& $javac -nowarn -encoding UTF-8 -d $classes (Join-Path $here 'HashMapOrderRef.java')
if ($LASTEXITCODE -ne 0) { throw 'javac failed' }

$out = Join-Path $here 'hashmap_order_ref.txt'
Write-Host "== HashMapOrderRef -> $out =="
Push-Location $work
try {
    & $java -cp $classes HashMapOrderRef $out
    if ($LASTEXITCODE -ne 0) { throw 'HashMapOrderRef failed' }
} finally {
    Pop-Location
}
