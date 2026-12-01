# Regenerate what the JDK's own deflate writes, for mc-zlib's tests.
#
#   powershell -ExecutionPolicy Bypass -File crates/mc-zlib/javaref/generate-java-deflater.ps1 [-Jdk <dir>]
#
# Runs JavaDeflaterRef.java on the JDK alone (no game classes): GZIPOutputStream's deflate data
# and 1.8.9's NettyCompressionEncoder loop on Deflater, for every generator case. Writes
# crates/mc-zlib/javaref/java_deflater_ref.txt, which `tests/java_deflater.rs` reads.
#
#   -Jdk  a JDK home (developed against a JDK 8, as vanilla 1.7.10 and 1.8.9 run on; JDKs 8 to 21
#         write the same deflate data); default $env:JAVA_HOME, else PATH.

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

$work = Join-Path $env:TEMP 'mc-rs-java-deflater'
$classes = Join-Path $work 'classes'
New-Item -ItemType Directory -Force -Path $classes | Out-Null

Write-Host '== javac =='
& $javac -nowarn -encoding UTF-8 -d $classes (Join-Path $here 'JavaDeflaterRef.java')
if ($LASTEXITCODE -ne 0) { throw 'javac failed' }

$out = Join-Path $here 'java_deflater_ref.txt'
Write-Host "== JavaDeflaterRef -> $out =="
Push-Location $work
try {
    & $java -cp $classes JavaDeflaterRef $out
    if ($LASTEXITCODE -ne 0) { throw 'JavaDeflaterRef failed' }
} finally {
    Pop-Location
}
