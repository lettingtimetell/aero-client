# Regenerate the 1.8.9 anvil oracle fixture.
#
#   powershell -ExecutionPolicy Bypass -File crates/mc-ui/tests/javaref/generate-anvil.ps1 `
#       -Classes18 <dir> -Libraries18 <classpath file> -Jar18 <1.8.9.jar> [-Jdk <dir>] [-Work <dir>]
#
# Compiles AnvilRef.java against the deobfuscated 1.8.9 client classes and runs it: the real
# `ContainerRepair.updateRepairOutput` on the cases listed in the Java file. The output is
# crates/mc-ui/tests/fixtures/anvil/anvil_1_8_9.txt, which mc-ui's anvil tests read.
#
#   -Classes18    the deobfuscated 1.8.9 classes (javac output of the 1.8.9 client sources).
#                 Default: $env:V18_CLASSES.
#   -Libraries18  a file holding Mojang's 1.8.9 libraries as one `;`-separated classpath.
#                 Default: $env:V18_LIBRARIES.
#   -Jar18        Mojang's 1.8.9 client jar, last on the classpath, for its language files (item
#                 names). Default: $env:V18_JAR.
#   -Jdk          a JDK home (developed against Temurin 8); default $env:JAVA_HOME, else PATH.
#
# Java runs from the work directory, never from inside `crates/`.

param(
    [string]$Classes18 = $env:V18_CLASSES,
    [string]$Libraries18 = $env:V18_LIBRARIES,
    [string]$Jar18 = $env:V18_JAR,
    [string]$Jdk = $env:JAVA_HOME,
    [string]$Work = (Join-Path $env:TEMP 'mc-rs-anvil-oracle')
)

$ErrorActionPreference = 'Stop'

$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$crate = Split-Path -Parent (Split-Path -Parent $here)
$fixtures = Join-Path $crate 'tests\fixtures\anvil'

function Find-Tool([string]$name) {
    if ($Jdk) {
        $tool = Join-Path $Jdk "bin\$name.exe"
        if (Test-Path $tool) { return $tool }
        throw "No $name in $Jdk\bin"
    }
    return (Get-Command $name).Source
}

foreach ($required in @($Classes18, $Libraries18, $Jar18)) {
    if (-not $required -or -not (Test-Path $required)) {
        throw "Missing input: '$required' (see the parameters at the top of this script)"
    }
}

$javac = Find-Tool 'javac'
$java = Find-Tool 'java'
$classpath = @($Classes18, (Get-Content -Raw $Libraries18).Trim(), $Jar18) -join ';'
$classes = Join-Path $Work 'classes18'
New-Item -ItemType Directory -Force -Path $classes, $fixtures | Out-Null

Push-Location $Work
try {
    & $javac -nowarn -encoding UTF-8 -d $classes -cp $classpath (Join-Path $here 'AnvilRef.java')
    if ($LASTEXITCODE -ne 0) { throw "javac failed ($LASTEXITCODE)" }
    & $java -cp "$classes;$classpath" AnvilRef (Join-Path $fixtures 'anvil_1_8_9.txt')
    if ($LASTEXITCODE -ne 0) { throw "AnvilRef failed ($LASTEXITCODE)" }
} finally {
    Pop-Location
}
Write-Host "wrote $fixtures"
