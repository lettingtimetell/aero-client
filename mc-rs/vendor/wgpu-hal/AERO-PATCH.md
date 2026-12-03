# wgpu-hal 30.0.0, patched

This folder is wgpu-hal 30.0.0 exactly as published on crates.io: package SHA-256
`cf765132d8d5f50e192e7880464890c13f4e7457aafe8e5466e8174586e9f101`, the checksum in `Cargo.lock`
before this patch, built from upstream commit `8bf3e5ff4ab45e2c150e0d6c70d01d25f5b126c1`. One file
is changed: `src/dx12/mod.rs`. Every changed line is marked `Aero Client patch`. This note is new.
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
