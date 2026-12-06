# Mouse-look reference vectors for 1.8.9 and 1.7.10: the rotation after every frame for a table of
# mouse counts, sensitivities, smooth-camera states and starting angles, plus how options.txt
# prints a sensitivity and the slider label it gets.
#
#   powershell -ExecutionPolicy Bypass -File crates/mc-client/javaref/generate-mouse-look.ps1
#   cargo test -p mc-client --lib -- mouse_look
#
# Writes crates/mc-client/javaref/mouse_look_ref.txt, which `src/app/mouse_look.rs`'s tests read.
# MouseLookRef.java uses no Minecraft class: it is plain float and double arithmetic, run on the
# Java 8 runtime both versions shipped with, so the vectors carry Java's own rounding. Set
# JAVA8_HOME, or have javac 1.8 on PATH. Java runs from a temp directory, never from inside
# `crates/`.

$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$target = Join-Path $here 'mouse_look_ref.txt'

$javac = 'javac'
$java = 'java'
if ($env:JAVA8_HOME) {
    $javac = Join-Path $env:JAVA8_HOME 'bin\javac.exe'
    $java = Join-Path $env:JAVA8_HOME 'bin\java.exe'
}

$work = Join-Path ([System.IO.Path]::GetTempPath()) ('mouse-look-ref-' + [guid]::NewGuid())
New-Item -ItemType Directory -Path $work | Out-Null
try {
    & $javac -encoding UTF-8 -d $work (Join-Path $here 'MouseLookRef.java')
    if ($LASTEXITCODE -ne 0) { throw 'javac failed' }
    Push-Location $work
    try {
        & $java -cp $work MouseLookRef (Join-Path $work 'mouse_look_ref.txt')
        if ($LASTEXITCODE -ne 0) { throw 'MouseLookRef failed' }
    } finally {
        Pop-Location
    }
    Copy-Item (Join-Path $work 'mouse_look_ref.txt') $target -Force
    Write-Output ("wrote " + (Get-Content $target).Count + " lines to " + (Resolve-Path $target))
} finally {
    Remove-Item -Recurse -Force $work
}
