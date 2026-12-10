# wgpu-hal 30.0.0, patched

This folder is wgpu-hal 30.0.0 exactly as published on crates.io: package SHA-256
`cf765132d8d5f50e192e7880464890c13f4e7457aafe8e5466e8174586e9f101`, the checksum in `Cargo.lock`
before this patch, built from upstream commit `8bf3e5ff4ab45e2c150e0d6c70d01d25f5b126c1`, with two
DirectX 12 patches. The first (the frame-latency slots, just below) changes one file,
`src/dx12/mod.rs`. The second (compiled shaders kept on disk, at the end) adds
`src/dx12/shader_disk_cache.rs` and changes a few lines of `src/dx12/mod.rs`, `src/dx12/device.rs`
and `src/dx12/shader_compilation.rs`. Every changed line is marked `Aero Client patch`. This note is
new.
The workspace uses the folder through `[patch.crates-io]` in `mc-rs/Cargo.toml`, and lists it under
`exclude` so that it stays outside the workspace. Its own license files (`LICENSE.MIT`,
`LICENSE.APACHE`) stay in the folder, and the third-party notices pick them up as for any other crate.

## The bug

On DirectX 12, `acquire_texture` waits on the swap chain's frame-latency waitable object, and each
wait takes one slot. A present gives the slot back, because DXGI releases the object when that frame
leaves the queue. `discard_texture` (an image dropped without a present) gave nothing back.
`configure` reuses the swap chain through `ResizeBuffers`, which keeps the object and its count.

So every image dropped unpresented shrinks the frame queue by one for the life of the swap chain.
The client drops its acquired-ahead image before every reconfigure (a resize, the switch to
fullscreen, a restore). With the default frame latency of 2, one drop leaves one frame in flight,
and frames lock to the GPU. A second drop leaves none, and that acquire waits out its whole
1-second timeout.

## The fix

Count the slots each acquire takes. A discarded image moves its slot to a spare count, and the next
acquire uses a spare slot instead of waiting. A reconfigure that reuses the swap chain carries the
spare slots over. A new swap chain starts with none, because its object starts full. With
`Dx12UseFrameLatencyWaitableObject::None` or `DontWait`, nothing changes.

## Measured

Radeon RX 7900 XTX, 1440p borderless fullscreen at 240 Hz, frame latency 2. Figures are ms per
frame, mean / p99.

| Path | SkyWars | Terrain |
|---|---|---|
| Vulkan (today's default) | 0.854 / 1.638 | 1.130 / 2.002 |
| DX12, 30.0.0 | 1.248 / 1.723 | 1.570 / 2.030 |
| DX12, this patch | 0.636 / 1.159 | 0.891 / 1.465 |

In a window resized four times, 30.0.0 runs at 0.46–0.55 ms per frame before the first resize and
0.85–0.87 ms after it, with a 1,008–1,012 ms freeze at each later resize. With this patch, frames
stay at 0.46–0.56 ms and nothing freezes.

## Upstream

wgpu pull request #10511 (merged 2026-11-14, not in a release as of v30.0.2) adds a counter. It
skips the wait when wgpu thinks no slot is free. That avoids the 1-second hang for repeated drops
with no reconfigure between them. It does not give a dropped image's slot back, and `configure`
resets its counter while DXGI's count stays reduced, so the client's drop-then-reconfigure pattern
still shrinks the queue (this is from reading its code; it has not been run here). When wgpu is
next updated, rerun the resize test (`resize-test.ps1` in the bench kit) on DX12 without this
folder. If frames stay at full speed after resizes, delete the folder and the `[patch.crates-io]`
entry.

# Second patch: compiled shaders kept on disk

Files: `src/dx12/shader_disk_cache.rs` (new), and a few lines in `src/dx12/mod.rs`,
`src/dx12/device.rs` and `src/dx12/shader_compilation.rs`, each marked `Aero Client patch`
(`fxc_flags` is `compile_fxc`'s flag code moved into a function, unchanged, so that the key can
name the flags).

## The problem

On DirectX 12, wgpu-hal turns every shader into HLSL and compiles it with FXC
(`d3dcompiler_47.dll`) when a pipeline is made. Its `ShaderCache` lives in memory and dies with
the device, and `create_pipeline_cache` does nothing on DirectX 12, so every start compiled every
shader again. Measured before this patch on an RTX 5070 Ti (perf-ab builds): 1512 ms to the title
screen against Vulkan's 912 (medians), and single frames of 0.5-2.3 s when a world first draws, on
every start.

## The fix

`load_shader` asks `shader_disk_cache::compile_or_load` before it compiles. With a folder set
(`wgpu_hal::dx12::set_shader_cache_dir`, which the client calls with `<gameDir>/cache/dx12-shaders`
before it makes the GPU context), each compiled shader is kept as one file named by a 128-bit hash
of everything the compiler is given: the compiler and its flags (FXC's flag word; DXC's version,
kind and arguments), the target (stage and shader model), the entry point, the source name and the
HLSL source, and wgpu-hal's own version (another version may pass other arguments). A later start
loads the file and hands D3D12 the same bytecode instead of compiling
(`CompiledShader::Precompiled`, which wgpu-hal already had for DXIL passthrough).

- A file is a 40-byte header (magic `AERODXSC`, format version 1, a second 64-bit hash of the key
  and its length, the bytecode's length and FNV-1a checksum) and then the bytecode, which must be
  a `DXBC` container. Anything else (a missing, short, damaged or old file, or one written for
  another key) is compiled again and replaced.
- A file is written under a temporary name and then renamed, so a start that stops halfway leaves
  no partial entry, and two clients writing the same entry leave one whole file.
- At the first new entry of a process the folder is pruned: past 4096 files or 64 MiB, the oldest
  go until a quarter of each limit is free; temporary files older than an hour go too.
- Without a folder (`MC_DX12_SHADER_CACHE=0` in the client), nothing changes from 30.0.0.
- Vulkan is untouched: its shaders go to the driver as SPIR-V, and the driver keeps its own cache.
- A later start still pays for the pipeline itself: D3D12 turns the bytecode into the GPU's own
  code, and the graphics driver keeps its own cache of that.
- The key has no version of `d3dcompiler_47.dll` itself (FXC has not changed in years). To drop
  every kept shader, raise `VERSION` in `shader_disk_cache.rs`.

## Tests

`crates/mc-render/tests/dx12_shader_cache.rs`, on WARP (so no real GPU is needed): a second device
loads what the first compiled without writing it again, and draws the same; a changed bytecode
byte, a file cut short, another format version and a file for another key are each compiled again
and replaced with the same bytes; the folder is pruned as above; with no folder nothing is kept.
Debug logs (`RUST_LOG=wgpu_hal::dx12::shader_disk_cache=debug`) give each shader's compile or load
time.

## Measured

RTX 5070 Ti, a `perf-ab` build of this patch, a 1920x1080 background window, a player's
settings, the API forced per row (`MC_GPU_BACKEND`); medians, with the range in brackets. "No
cache" is `MC_DX12_SHADER_CACHE=0`, which behaves as 30.0.0 does. "First start" empties the folder
before each start; "later starts" keep it.

Time from process start to the title screen, in ms (5 starts each):

| | title screen | shaders compiled |
|---|---|---|
| Vulkan | 969 (958-987) | - |
| DirectX 12, no cache | 1526 (1514-1540) | 107 |
| DirectX 12, first start | 1550 (1531-1593) | 107 |
| DirectX 12, later starts | 1103 (1081-1106) | none (103 loaded, 10-13 ms in all) |

Entering a world (a replay, with the Classic shader pack; 3 starts each), in ms:

| | longest of the first 10 frames | longest later loading frame | whole loading phase |
|---|---|---|---|
| Vulkan | 57 (51-62) | 101 (100-101) | 905 (904-913) |
| DirectX 12, no cache | 458 (453-478) | 807 (778-949) | 2047 (2012-2272) |
| DirectX 12, first start | 532 (530-556) | 921 (822-956) | 2282 (2144-2315) |
| DirectX 12, later starts | 94 (92-109) | 94 (84-109) | 976 (970-1073) |

A first start pays a little for the writes: 24 ms more to the title screen, and 75-115 ms more on
its longest world-entry frames. Every later start reaches the title screen about 0.13 s after
Vulkan and enters a world with no frame over 0.11 s.

For comparison, DXC in place of FXC (`dxcompiler.dll` and `dxil.dll` beside the program, no cache)
compiled in less than half FXC's time: 1.07 s against 2.44 s, summed over a start. It still did
not reach the title screen sooner (1586 ms), its longest world-entry frames were 557 and 556 ms,
and it adds 15.8 MB (7.2 MB zipped).

## Upstream

wgpu 30.0.0 keeps no compiled shaders on DirectX 12. If a later wgpu caches compiled shaders (or
pipelines) itself, compare the time to the title screen and the world-entry frames against the
client's `MC_DX12_SHADER_CACHE=0`, and drop this patch if wgpu's own cache does as well.
