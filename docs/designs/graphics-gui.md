# Graphics & GUI Subsystem Design (`virtio-gpu` + `gfxstream` / `rutabaga_gfx` + Host Window)

## Problem & Goal
`sarvadrishti` currently boots Android 13 to `adbd` (`adb shell id` works), but `vendor.hwcomposer-2-4` (`Gralloc3Mapper` / `HostComposer`) and `surfaceflinger` (`SkiaGLRenderEngine`) abort with `SIGABRT` (`EGL_NOT_INITIALIZED` / `no suitable EGLConfig found`). Because `init` restarts `zygote` whenever `surfaceflinger` dies, `system_server` never finishes booting `PackageManager` (`package` service), blocking `adb install` and any interactive GUI.

## Root Cause Observed
From live `adb shell logcat` on `android-33`:
- `/vendor/lib64/egl/` contains `libEGL_emulation.so` and `libEGL_angle.so` (no `libEGL_swiftshader.so`).
- `SurfaceFlinger` loads `libEGL_emulation.so`, which requires a host OpenGL/Vulkan renderer (`gfxstream` / `libOpenglRender`) over `virtio-gpu` Address-Space Graphics (ASG) or `goldfish_pipe` (`opengles`).
- `hwcomposer.ranchu.so` (`HostComposer::CompositionResultBuffer::create`) requires `Gralloc3` (`android.hardware.graphics.allocator@3.0` + `goldfish_address_space` / `virtio-gpu` blob resources).

## Architecture Options
1. **`rutabaga_gfx` + `gfxstream` (Recommended path from `crosvm` / `simee`)**:
   - Embed `rutabaga_gfx` (from `google/crosvm`) with `gfxstream` backend (`gfxstream_backend.dll` on Windows).
   - Implement `virtio-gpu` 3D (`VIRTIO_GPU_F_VIRGL`, `RESOURCE_CREATE_3D`, `RESOURCE_CREATE_BLOB`, `CTX_CREATE`, `SUBMIT_3D`) plus `LegacyAsg` (`0x1001..0x1003`) translation in `virtio_gpu.rs` for Android 13 (`API 33`).
   - Trade-off: Requires shipping/building `gfxstream_backend.dll` on Windows; gives full hardware-accelerated GLES/Vulkan + `SurfaceFlinger` + `PackageManager` + `screencap`.
2. **Host-side GUI Window (`winit` + `softbuffer`/`wgpu` or WebSocket/WebRTC in Sarvadrishti)**:
   - Present the `virtio-gpu` / `gfxstream` scanout framebuffer in a native desktop window (for local debugging) and/or stream frames + forward `virtio-input` touch/key events over a local socket to Sarvadrishti's `web/` UI.
   - Trade-off: Native `winit` window is fast to test locally; socket/WebSocket transport integrates cleanly with Sarvadrishti's browser UI.

## Detailed Implementation Plan
1. **3D & Blob Support in `virtio_gpu.rs`**: Add `VIRTIO_GPU_F_VIRGL` (`1 << 0`) and `VIRTIO_GPU_F_RESOURCE_BLOB` (`1 << 3`), implement `CTX_CREATE`, `CTX_DESTROY`, `CTX_ATTACH_RESOURCE`, `RESOURCE_CREATE_3D`, `RESOURCE_CREATE_BLOB`, and `CMD_SUBMIT_3D` command dispatch.
2. **Legacy ASG Translator**: Port the `0x1001` (`OP_CREATE`), `0x1002` (`OP_PING`), `0x1003` (`OP_PING_WITH_RESPONSE`) state machine (`RING_STORAGE = 12 KiB`, `BUFFER = 1 MiB`) so Android 13's `virtgpu_address_space` binds to `gfxstream` without guest modifications.
3. **`rutabaga_gfx` / `gfxstream` Integration**: Add feature-gated `gfxstream` backend in `sarvadrishti-virtio` (loading `gfxstream_backend.dll` dynamically when present, returning explicit `NOT_CONFIGURED` error when absent — never faking EGL).
4. **Display Scanout & Input Bridge**: Expose framebuffer readback (`--screenshot` + live frame socket) and connect `virtio-input` touch/key injection to the GUI viewer.
5. **Verification**: Boot `android-33` until `getprop sys.boot_completed` == `1`, `adb install` succeeds, and `--screenshot` captures the Android launcher.
