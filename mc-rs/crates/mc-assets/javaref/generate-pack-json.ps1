# Regenerate the pack JSON fixture: what Gson 2.2.4's lenient reader accepts and reads.
#
#   powershell -ExecutionPolicy Bypass -File crates/mc-assets/javaref/generate-pack-json.ps1 [-GsonJar <path>]
#
# Requires a JDK and Gson 2.2.4, the version vanilla 1.8.9 ships. Without -GsonJar the jar is
# looked up in the reference workspace's libraries (MCP-919-main\jars\libraries). Writes
# crates/mc-assets/tests/fixtures/pack_json_ref.tsv, read by
# crates/mc-assets/tests/pack_json_gson_parity.rs.

param([string]$GsonJar)

$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$repo = (Resolve-Path (Join-Path $here '..\..\..\..')).Path

if (-not $GsonJar) {
    $mcp = Join-Path $repo 'MCP-919-main'
    $GsonJar = Join-Path $mcp 'jars\libraries\com\google\code\gson\gson\2.2.4\gson-2.2.4.jar'
}
if (-not (Test-Path $GsonJar)) {
    throw "Missing Gson 2.2.4 at $GsonJar. Pass -GsonJar <path to gson-2.2.4.jar>."
}

$classes = Join-Path $env:TEMP 'mc-rs-pack-json-javaref'
New-Item -ItemType Directory -Force -Path $classes | Out-Null
$out = Join-Path $repo 'mc-rs\crates\mc-assets\tests\fixtures\pack_json_ref.tsv'

& javac -nowarn -encoding UTF-8 -cp $GsonJar -d $classes (Join-Path $here 'PackJsonRef.java')
if ($LASTEXITCODE -ne 0) { throw 'javac failed' }
& java -cp "$classes;$GsonJar" PackJsonRef $out
if ($LASTEXITCODE -ne 0) { throw 'PackJsonRef failed' }
Write-Host "wrote $out"
