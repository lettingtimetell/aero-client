# wgpu-hal 30.0.0, patched

This folder is wgpu-hal 30.0.0 exactly as published on crates.io: package SHA-256
`cf765132d8d5f50e192e7880464890c13f4e7457aafe8e5466e8174586e9f101`, the checksum in `Cargo.lock`
before this patch, built from upstream commit `8bf3e5ff4ab45e2c150e0d6c70d01d25f5b126c1`, with four
patches: three for DirectX 12 and one for Vulkan. The first (the frame-latency slots, just below)
changes one file, `src/dx12/mod.rs`. The second (compiled shaders kept on disk, after it) adds
`src/dx12/shader_disk_cache.rs` and changes a few lines of `src/dx12/mod.rs`, `src/dx12/device.rs`
and `src/dx12/shader_compilation.rs`. The third (intermediate copy buffers freed) changes a few
lines of `src/dx12/command.rs`, `src/dx12/mod.rs` and `src/dx12/adapter.rs`. The fourth (the memory
of idle encoders given back, at the end) changes a few lines of `src/vulkan/command.rs`,
`src/vulkan/mod.rs`, `src/vulkan/device.rs` and `src/vulkan/adapter.rs`. Every changed line is
marked `Aero Client patch`. This note is new.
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

# Third patch: intermediate copy buffers freed

Files: a few lines of `src/dx12/command.rs` (the fix), and of `src/dx12/mod.rs` and
`src/dx12/adapter.rs` (a switch for tests), each marked `Aero Client patch`.

## The bug

A buffer-texture copy on DirectX 12 must read or write the buffer at an offset that is a multiple
of 512 (`D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT`), unless the device reports
`UnrestrictedBufferTextureCopyPitchSupported` (`D3D12_OPTIONS13`). Windows 11 reports it; Windows
10's D3D12 runtime does not. Without it, `copy_buffer_to_texture` and `copy_texture_to_buffer` take
a region at any other offset through an intermediate buffer (`buf_tex_intermediate`): a new placed
buffer from the device's gpu-allocator, kept in the encoder's `intermediate_copy_bufs` until
`reset_all`. `reset_all` only cleared that list. Dropping a buffer releases its D3D12 resource, but
its allocation goes back to gpu-allocator only through `free_resource`, which is what
`Device::destroy_buffer` calls. So every such copy kept its allocation (64 KiB for a small copy)
for the life of the device, and wgpu's buffer memory counter never went down.

The client's animated block-atlas uploads copied each record from an offset that was only a
multiple of 4, so on Windows 10 nearly all of them took that path: about 500 copies a second in a
world. Seen on Windows 10 with DirectX 12: GPU memory climbed for as long as a world was open, the
game slowed down more and more, and then it stopped with `internal error: failed to allocate
intermediate buffer for offset alignment: OutOfMemory`. gpu-allocator's leak report at the end
listed hundreds of thousands of live allocations, every one an "Unlabeled buffer", most of them
64 KiB: over 20 GiB.

## The fix

`reset_all` gives every intermediate buffer back through `DeviceAllocationContext::free_resource`,
as `destroy_buffer` does, and so does dropping an encoder that still holds some (one dropped while
it records, say). That is safe because of when wgpu-core 30.0.0 calls `reset_all`: only from
`InnerCommandEncoder`'s `Drop` (`command/mod.rs`). A submitted encoder waits in the lifetime
tracker (`ActiveSubmission::encoders`, `device/life.rs`) until `triage_submissions` is given a
fence value at or past its submission: `Device::maintain` reads that value from the device's fence
(`device/resource.rs`), and `Queue`'s `Drop` waits for the queue to go idle first. An encoder that
was never submitted (dropped unfinished or unsubmitted, or turned away by submit's validation)
built nothing the GPU ever saw. `reset_all` already resets the `ID3D12CommandAllocator` on those
same terms. The one exception is a failed hal `submit` (the device is lost): wgpu-core then drops
that submission's encoders at once, and the command allocator was reset at that point before this
patch too.

The client now also starts every atlas record at a multiple of 512 bytes (`atlas_transfer.rs` in
`mc-render`), so those copies need no intermediate buffer at all. This patch covers every other
copy from an unaligned offset.

`TEST_ONLY_RESTRICTED_COPY_PITCH` (a hidden static in `src/dx12/mod.rs`, read in
`src/dx12/adapter.rs` when an adapter is opened) makes the adapter report no
`UnrestrictedBufferTextureCopyPitchSupported`, as on Windows 10, so that the path can be tested on
Windows 11. Only tests set it: a static, unlike an environment variable, cannot be switched on from
outside the program.

## Tests

`crates/mc-render/tests/dx12_intermediate_copy_buffers.rs`, its own test binary with the switch on,
on the DirectX 12 adapter `MC_GPU_ADAPTER` names (otherwise the default one):

- 8 rounds of 64 copies from buffer offset 256: right after encoding, each round holds one
  intermediate buffer per copy; once the GPU is done, the allocator is back where it started, and
  every texel arrived.
- Atlas animation batches through the staging belt, on such a device: no copy makes an
  intermediate buffer, and every texel at every mip level is what plain queue writes leave.

## Measured

An integrated GPU on DirectX 12 with the switch on, 8 rounds of 64 copies of a 16x16
RGBA8 region from buffer offset 256, the allocator's live bytes once the GPU was done:

| | before the rounds | after them | left behind |
|---|---|---|---|
| 30.0.0 | 5,242,880 | 38,797,312 | 512 buffers, 33,554,432 bytes (64 KiB each) |
| this patch | 1,048,576 | 1,048,576 | none |

30.0.0's "before" already holds the first round's 64 buffers. On WARP the patched run also ended
where it started (983,040 bytes). With the atlas records packed as before this change (4-byte
offsets), 8 of a batch's 9 copies made an intermediate buffer.

## Upstream

wgpu pull request #11069 ("[dx12] Free intermediate copy buffers through the allocator", merged
2026-11-30) makes the same change, in `reset_all` and in `Drop`. It is in wgpu 31.0.0
(2026-12-04), not in a 30.x release. When the client moves to wgpu 31 or later, drop this patch.
Its switch for tests goes with it, so the test then needs another way to force the path.

# Fourth patch: the memory of idle encoders given back

Files: a few lines of `src/vulkan/command.rs` (the fix), and of `src/vulkan/mod.rs`,
`src/vulkan/device.rs` and `src/vulkan/adapter.rs`, each marked `Aero Client patch`.

## The problem

On Vulkan an encoder is a command pool with its command buffers. `reset_all` resets the pool
without `VK_COMMAND_POOL_RESET_RELEASE_RESOURCES_BIT`, so the pool keeps the memory of its largest
recording, and no other pool can use it. wgpu-core keeps every encoder it ever made: once the GPU
is done with one, it waits on a stack for its next recording. So a moment with many submissions in
flight makes many encoders, large recordings then visit one of them after the other, and each keeps
their memory for the rest of the session.

The client has such moments. The first frame of a ray traced video traces eight times the samples
of the others, and its passes are cut into submissions of a limited length (`shaderpack/pace.rs` in
`mc-render`), all handed in one after the other: a path traced export went from 19 encoders to 174.
There the client also builds the structures of the whole scene again, up to 1536 in one recording,
which takes many times the memory of a frame.

Seen on Vulkan with a dedicated graphics card: every ray traced export left 70 to 180 MB of main
memory behind until the game was closed. The sizes of wgpu's own allocators did not change from one
export to the next, because it is the driver's memory. A test that talks to the driver directly
showed the rule: one big recording after the other in 16 pools took 818 MB with the plain reset, and
66 MB with the flag. Another buffer of the same pool did use the memory again.

## The fix

- Only the 16 encoders used last (`IDLE_POOLS_KEPT`) keep the memory of their recordings while they
  wait. When one more joins them, the one that has waited longest is reset again, with the flag.
  They are listed in `DeviceShared::idle_pools`; an encoder takes itself out, under the list's
  lock, before it records, is reset or is dropped, so nobody else touches its pool then.
- A recording with more than 64 builds of acceleration structures (`BUILDS_KEPT`) gives its memory
  back at once. A column of the world has at most 64 (16 sections of 4 layers).

In ordinary frames fewer than 16 encoders wait at a time, and a recording builds a few sections or
a column, so for them everything is as in 30.0.0. What is recorded does not change. A pool is still
reset only when nothing of it is pending: wgpu-core calls `reset_all` once the GPU is done with a
recording (see the third patch), and an idle pool has recorded nothing since.

## Tests

`crates/mc-render/tests/vulkan_idle_encoders.rs`, on Vulkan: forty encoders in flight at once,
round after round. Afterwards at most 16 hold memory (`Device::idle_encoders_with_memory`, there
for this test), and the ones that gave theirs back record the right thing again.

## Measured

The game's main memory (private bytes, in MB) after the first and after the last of a row of ray
traced exports in one session: one second of video each, 1080p at 60 frames a second, nine samples
a frame, on the same card.

| | first | last |
|---|---|---|
| 21 exports, Balanced, 30.0.0 | 2,072 | 3,485 |
| 21 exports, Balanced, this patch | 1,961 | 2,534 |
| 7 exports, Path traced, only big recordings give back | 2,004 | 3,102 |
| 7 exports, Path traced, this patch | 1,823 | 1,976 |

The driver's allocator keeps the most it ever had until the game ends. In the second row, measured
while another program used the card too, that still grew, with more submissions in flight at once.

While playing (a street and a fight, four presets, no frame limit), 14 to 17 encoders took turns
and none gave its memory back. In fast flight over new land about five recordings a second were big
enough to. Giving back takes this driver 1 to 4 microseconds.

## Upstream

wgpu's development branch still resets its pools without the flag (checked when this patch was
written). When wgpu is next updated, export twenty ray traced clips in one session without this
patch. If the memory stays level, drop it.
