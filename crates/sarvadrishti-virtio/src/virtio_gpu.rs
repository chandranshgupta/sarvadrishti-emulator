//! `virtio-gpu` control/cursor-queue model + `VirtioGpuMmio` (`sarvadrishti-virtio` ke liye).
//!
//! Do modes hain:
//! - **2D only** (koi backend nahi): device apne paas 2D resources + backing copy rakhta hai.
//!   Is mode me `device_features() == 0` aur `num_capsets == 0` — guest ko 3D ka koi
//!   jhootha wada nahi kiya jaata.
//! - **3D** (`Gpu3dBackend` attach): `VIRTIO_GPU_F_VIRGL | RESOURCE_BLOB | CONTEXT_INIT`
//!   advertise hote hain, har resource/context/submit command backend (gfxstream) ko
//!   jaata hai, fenced commands ka completion backend ke fence retire hone tak ruka rehta
//!   hai, aur `RESOURCE_MAP_BLOB` host pointers ko PCI shared-memory BAR me map karne ke
//!   liye `ShmOp` queue karta hai (VMM `WHvMapGpaRange` se apply karta hai).
//!
//! Wire layouts virtio spec v1.2 §5.7.6 (`virtio_gpu.h`) se hain.

use std::collections::HashMap;

use crate::{guest_slice, guest_slice_mut, MmioTransport, VirtioError};

pub const VIRTIO_DEVICE_GPU: u32 = 16;

// Feature bits (§5.7.3)
pub const VIRTIO_GPU_F_VIRGL: u64 = 1 << 0;
pub const VIRTIO_GPU_F_EDID: u64 = 1 << 1;
pub const VIRTIO_GPU_F_RESOURCE_UUID: u64 = 1 << 2;
pub const VIRTIO_GPU_F_RESOURCE_BLOB: u64 = 1 << 3;
pub const VIRTIO_GPU_F_CONTEXT_INIT: u64 = 1 << 4;

/// Shared-memory region id for host-visible blob mappings (`VIRTIO_GPU_SHM_ID_HOST_VISIBLE`).
pub const SHM_ID_HOST_VISIBLE: u8 = 1;

// Control-queue hdr flags
pub const FLAG_FENCE: u32 = 1 << 0;
pub const FLAG_INFO_RING_IDX: u32 = 1 << 1;

// 2D commands
pub const CMD_GET_DISPLAY_INFO: u32 = 0x0100;
pub const CMD_RESOURCE_CREATE_2D: u32 = 0x0101;
pub const CMD_RESOURCE_UNREF: u32 = 0x0102;
pub const CMD_SET_SCANOUT: u32 = 0x0103;
pub const CMD_RESOURCE_FLUSH: u32 = 0x0104;
pub const CMD_TRANSFER_TO_HOST_2D: u32 = 0x0105;
pub const CMD_RESOURCE_ATTACH_BACKING: u32 = 0x0106;
pub const CMD_RESOURCE_DETACH_BACKING: u32 = 0x0107;
pub const CMD_GET_CAPSET_INFO: u32 = 0x0108;
pub const CMD_GET_CAPSET: u32 = 0x0109;
pub const CMD_GET_EDID: u32 = 0x010a;
pub const CMD_RESOURCE_ASSIGN_UUID: u32 = 0x010b;
pub const CMD_RESOURCE_CREATE_BLOB: u32 = 0x010c;
pub const CMD_SET_SCANOUT_BLOB: u32 = 0x010d;

// 3D commands
pub const CMD_CTX_CREATE: u32 = 0x0200;
pub const CMD_CTX_DESTROY: u32 = 0x0201;
pub const CMD_CTX_ATTACH_RESOURCE: u32 = 0x0202;
pub const CMD_CTX_DETACH_RESOURCE: u32 = 0x0203;
pub const CMD_RESOURCE_CREATE_3D: u32 = 0x0204;
pub const CMD_TRANSFER_TO_HOST_3D: u32 = 0x0205;
pub const CMD_TRANSFER_FROM_HOST_3D: u32 = 0x0206;
pub const CMD_SUBMIT_3D: u32 = 0x0207;
pub const CMD_RESOURCE_MAP_BLOB: u32 = 0x0208;
pub const CMD_RESOURCE_UNMAP_BLOB: u32 = 0x0209;

// Cursor commands
pub const CMD_UPDATE_CURSOR: u32 = 0x0300;
pub const CMD_MOVE_CURSOR: u32 = 0x0301;

// Responses
pub const RESP_OK_NODATA: u32 = 0x1100;
pub const RESP_OK_DISPLAY_INFO: u32 = 0x1101;
pub const RESP_OK_CAPSET_INFO: u32 = 0x1102;
pub const RESP_OK_CAPSET: u32 = 0x1103;
pub const RESP_OK_MAP_INFO: u32 = 0x1106;
pub const RESP_ERR_UNSPEC: u32 = 0x1200;
pub const RESP_ERR_OUT_OF_MEMORY: u32 = 0x1201;
pub const RESP_ERR_INVALID_SCANOUT_ID: u32 = 0x1202;
pub const RESP_ERR_INVALID_RESOURCE_ID: u32 = 0x1203;
pub const RESP_ERR_INVALID_CONTEXT_ID: u32 = 0x1204;
pub const RESP_ERR_INVALID_PARAMETER: u32 = 0x1205;

// Blob memory types
pub const BLOB_MEM_GUEST: u32 = 0x0001;
pub const BLOB_MEM_HOST3D: u32 = 0x0002;
pub const BLOB_MEM_HOST3D_GUEST: u32 = 0x0003;

// 2D pixel formats
pub const FORMAT_B8G8R8A8_UNORM: u32 = 1;
pub const FORMAT_B8G8R8X8_UNORM: u32 = 2;
pub const FORMAT_R8G8B8A8_UNORM: u32 = 67;
pub const FORMAT_R8G8B8X8_UNORM: u32 = 134;

/// Gallium `PIPE_TEXTURE_2D` / `PIPE_BIND_RENDER_TARGET` — `RESOURCE_CREATE_2D` ko 3D backend
/// me isi tarah translate kiya jaata hai (crosvm/rutabaga jaisa).
const PIPE_TEXTURE_2D: u32 = 2;
const PIPE_BIND_RENDER_TARGET: u32 = 1 << 1;

const HDR_LEN: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackingPage {
    pub addr: u64,
    pub len: u32,
}

/// Guest backing page translated to a host address (gfxstream `iovec`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostIov {
    pub ptr: usize,
    pub len: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapsetInfo {
    pub id: u32,
    pub max_version: u32,
    pub max_size: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Resource3dArgs {
    pub resource_id: u32,
    pub target: u32,
    pub format: u32,
    pub bind: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub array_size: u32,
    pub last_level: u32,
    pub nr_samples: u32,
    pub flags: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BlobArgs {
    pub resource_id: u32,
    pub ctx_id: u32,
    pub blob_mem: u32,
    pub blob_flags: u32,
    pub blob_id: u64,
    pub size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Box3d {
    pub x: u32,
    pub y: u32,
    pub z: u32,
    pub w: u32,
    pub h: u32,
    pub d: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TransferArgs {
    pub resource_id: u32,
    pub ctx_id: u32,
    pub level: u32,
    pub stride: u32,
    pub layer_stride: u32,
    pub bx: Box3d,
    pub offset: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MappedBlob {
    /// Host virtual address of the blob's memory.
    pub host_addr: usize,
    pub size: u64,
    /// `VIRTIO_GPU_MAP_CACHE_*` value reported to the guest.
    pub map_info: u32,
}

/// Fence timeline: `ring_idx == None` = global timeline (ctx ignored).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FenceTimeline {
    pub ctx_id: u32,
    pub ring_idx: Option<u8>,
}

impl FenceTimeline {
    fn new(ctx_id: u32, ring_idx: Option<u8>) -> Self {
        match ring_idx {
            None => Self { ctx_id: 0, ring_idx: None },
            Some(r) => Self { ctx_id, ring_idx: Some(r) },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetiredFence {
    pub timeline: FenceTimeline,
    pub fence_id: u64,
}

/// Guest-physical-memory change the VMM must apply for the host-visible shared-memory BAR.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShmOp {
    /// Map `len` bytes at host address `host_addr` to `shm_base + offset`.
    Map { offset: u64, host_addr: usize, len: u64 },
    /// Backend ka blob memory chhodo - VMM ise `Unmap` lagane ke BAAD hi chalaye (`release_blob`).
    Release { resource_id: u32, unref: bool },
    /// Remove the mapping at `shm_base + offset`.
    Unmap { offset: u64, len: u64 },
}

/// 3D renderer behind the device (gfxstream `stream_renderer_*` in `sarvadrishti-cli`).
///
/// Errors are virtio-gpu response codes (`RESP_ERR_*`), returned to the guest as-is.
pub trait Gpu3dBackend {
    fn capsets(&self) -> Vec<CapsetInfo>;
    fn get_capset(&mut self, id: u32, version: u32) -> Result<Vec<u8>, u32>;
    fn ctx_create(&mut self, ctx_id: u32, context_init: u32, name: &[u8]) -> Result<(), u32>;
    fn ctx_destroy(&mut self, ctx_id: u32) -> Result<(), u32>;
    fn ctx_attach_resource(&mut self, ctx_id: u32, resource_id: u32) -> Result<(), u32>;
    fn ctx_detach_resource(&mut self, ctx_id: u32, resource_id: u32) -> Result<(), u32>;
    fn resource_create_3d(&mut self, args: &Resource3dArgs) -> Result<(), u32>;
    fn resource_create_blob(&mut self, args: &BlobArgs, iovs: &[HostIov]) -> Result<(), u32>;
    fn resource_unref(&mut self, resource_id: u32) -> Result<(), u32>;
    fn attach_backing(&mut self, resource_id: u32, iovs: &[HostIov]) -> Result<(), u32>;
    fn detach_backing(&mut self, resource_id: u32) -> Result<(), u32>;
    fn transfer_to_host(&mut self, t: &TransferArgs) -> Result<(), u32>;
    fn transfer_from_host(&mut self, t: &TransferArgs) -> Result<(), u32>;
    fn submit_cmd(&mut self, ctx_id: u32, cmd: &[u8]) -> Result<(), u32>;
    fn create_fence(&mut self, timeline: FenceTimeline, fence_id: u64) -> Result<(), u32>;
    /// Fences retired since the last call (backends collect them from their callback).
    fn take_retired_fences(&mut self) -> Vec<RetiredFence>;
    fn map_blob(&mut self, resource_id: u32) -> Result<MappedBlob, u32>;
    fn unmap_blob(&mut self, resource_id: u32) -> Result<(), u32>;
    /// `RESOURCE_FLUSH`: scanout resource ko renderer ke display par post karo.
    fn flush(&mut self, _resource_id: u32) {}
}

#[derive(Debug, Clone)]
pub struct Resource2d {
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub pixels: Vec<u8>,
    pub backing: Vec<BackingPage>,
}

/// Processed control command: response type + bytes after the 24-byte header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub ty: u32,
    pub payload: Vec<u8>,
}

impl Response {
    fn code(ty: u32) -> Self {
        Self { ty, payload: Vec::new() }
    }
    fn from_result(r: Result<(), u32>) -> Self {
        Self::code(match r {
            Ok(()) => RESP_OK_NODATA,
            Err(e) => e,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CursorState {
    pub resource_id: u32,
    pub x: u32,
    pub y: u32,
    pub hot_x: u32,
    pub hot_y: u32,
    pub updates: u64,
}

pub struct VirtioGpu2d {
    pub width: u32,
    pub height: u32,
    pub resources: HashMap<u32, Resource2d>,
    pub scanout_resource_id: u32,
    pub flush_count: u64,
    pub cursor: CursorState,
    backend: Option<Box<dyn Gpu3dBackend>>,
    /// Host-visible shared-memory region size (0 = no BAR2).
    shm_size: u64,
    /// `resource_id -> (offset, len)` of live blob mappings.
    mapped_blobs: HashMap<u32, (u64, u64)>,
    shm_ops: Vec<ShmOp>,
}

impl std::fmt::Debug for VirtioGpu2d {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VirtioGpu2d")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("resources", &self.resources.len())
            .field("scanout_resource_id", &self.scanout_resource_id)
            .field("flush_count", &self.flush_count)
            .field("backend", &self.backend.is_some())
            .field("shm_size", &self.shm_size)
            .finish()
    }
}

impl VirtioGpu2d {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            resources: HashMap::new(),
            scanout_resource_id: 0,
            flush_count: 0,
            cursor: CursorState::default(),
            backend: None,
            shm_size: 0,
            mapped_blobs: HashMap::new(),
            shm_ops: Vec::new(),
        }
    }

    /// 3D backend attach karo. `shm_size` host-visible BAR2 region ka size hai
    /// (power of two, `RESOURCE_MAP_BLOB` offsets isi ke andar hone chahiye).
    pub fn with_backend(mut self, backend: Box<dyn Gpu3dBackend>, shm_size: u64) -> Self {
        self.backend = Some(backend);
        self.shm_size = shm_size;
        self
    }

    pub fn has_backend(&self) -> bool {
        self.backend.is_some()
    }

    pub fn shm_size(&self) -> u64 {
        self.shm_size
    }

    /// Features guest ko advertise karne ke liye. Backend ke bina 0 (pure 2D).
    pub fn device_features(&self) -> u64 {
        if self.backend.is_none() {
            return 0;
        }
        let mut f = VIRTIO_GPU_F_VIRGL | VIRTIO_GPU_F_CONTEXT_INIT;
        if self.shm_size > 0 {
            f |= VIRTIO_GPU_F_RESOURCE_BLOB;
        }
        f
    }

    /// Pending shared-memory map/unmap ops (VMM inhe WHPX par apply karta hai).
    /// `ShmOp::Release` lagao: ab guest mapping hat chuki hai.
    pub fn release_blob(&mut self, resource_id: u32, unref: bool) {
        if let Some(backend) = self.backend.as_mut() {
            let _ = backend.unmap_blob(resource_id);
            if unref {
                let _ = backend.resource_unref(resource_id);
            }
        }
    }

    /// Koi release pending hai? Tab controlq yahin rukti hai taaki order bana rahe.
    pub fn release_pending(&self) -> bool {
        self.shm_ops.iter().any(|op| matches!(op, ShmOp::Release { .. }))
    }

    pub fn take_shm_ops(&mut self) -> Vec<ShmOp> {
        std::mem::take(&mut self.shm_ops)
    }

    /// `virtio_gpu_config`: `events_read`, `events_clear`, `num_scanouts = 1`, `num_capsets`.
    pub fn config_bytes(&self) -> Vec<u8> {
        let mut cfg = vec![0u8; 16];
        cfg[8..12].copy_from_slice(&1u32.to_le_bytes());
        let num_capsets = self.backend.as_ref().map(|b| b.capsets().len() as u32).unwrap_or(0);
        cfg[12..16].copy_from_slice(&num_capsets.to_le_bytes());
        cfg
    }

    /// Active scanout resource ke pixels RGBA8888 me (sirf 2D mode me host copy hoti hai).
    pub fn framebuffer_rgba(&self) -> Option<(u32, u32, Vec<u8>)> {
        if self.scanout_resource_id == 0 {
            return None;
        }
        let res = self.resources.get(&self.scanout_resource_id)?;
        let mut out = vec![0u8; res.pixels.len()];
        match res.format {
            FORMAT_B8G8R8A8_UNORM => {
                for (dst, src) in out.chunks_exact_mut(4).zip(res.pixels.chunks_exact(4)) {
                    dst[0] = src[2];
                    dst[1] = src[1];
                    dst[2] = src[0];
                    dst[3] = src[3];
                }
            }
            FORMAT_B8G8R8X8_UNORM => {
                for (dst, src) in out.chunks_exact_mut(4).zip(res.pixels.chunks_exact(4)) {
                    dst[0] = src[2];
                    dst[1] = src[1];
                    dst[2] = src[0];
                    dst[3] = 0xFF;
                }
            }
            FORMAT_R8G8B8X8_UNORM => {
                for (dst, src) in out.chunks_exact_mut(4).zip(res.pixels.chunks_exact(4)) {
                    dst[0] = src[0];
                    dst[1] = src[1];
                    dst[2] = src[2];
                    dst[3] = 0xFF;
                }
            }
            _ => out.copy_from_slice(&res.pixels),
        }
        Some((res.width, res.height, out))
    }

    /// Command process karke sirf response type return karta hai (tests / simple callers).
    pub fn handle_cmd(&mut self, req: &[u8]) -> u32 {
        self.process(req, None).ty
    }

    pub fn handle_cmd_with_mem(&mut self, mem: &[u8], req: &[u8]) -> u32 {
        self.process(req, Some(mem)).ty
    }

    /// Full command handling: response type + payload.
    pub fn process(&mut self, req: &[u8], mem: Option<&[u8]>) -> Response {
        if req.len() < HDR_LEN {
            return Response::code(RESP_ERR_UNSPEC);
        }
        let cmd_type = rd32(req, 0);
        let ctx_id = rd32(req, 16);
        if self.backend.is_some() {
            if let Some(r) = self.process_3d(cmd_type, ctx_id, req, mem) {
                return r;
            }
        }
        Response::code(self.process_2d(cmd_type, req, mem))
    }

    /// 3D-mode handling. `None` = command ka 3D-specific handling nahi hai (2D path par jao).
    fn process_3d(&mut self, cmd: u32, ctx_id: u32, req: &[u8], mem: Option<&[u8]>) -> Option<Response> {
        let backend = self.backend.as_mut()?;
        let r = match cmd {
            CMD_GET_CAPSET_INFO => {
                if req.len() < 28 {
                    return Some(Response::code(RESP_ERR_UNSPEC));
                }
                let idx = rd32(req, 24) as usize;
                let caps = backend.capsets();
                let Some(c) = caps.get(idx) else {
                    return Some(Response::code(RESP_ERR_INVALID_PARAMETER));
                };
                let mut p = vec![0u8; 16];
                p[0..4].copy_from_slice(&c.id.to_le_bytes());
                p[4..8].copy_from_slice(&c.max_version.to_le_bytes());
                p[8..12].copy_from_slice(&c.max_size.to_le_bytes());
                Response { ty: RESP_OK_CAPSET_INFO, payload: p }
            }
            CMD_GET_CAPSET => {
                if req.len() < 32 {
                    return Some(Response::code(RESP_ERR_UNSPEC));
                }
                let id = rd32(req, 24);
                let version = rd32(req, 28);
                match backend.get_capset(id, version) {
                    Ok(data) => Response { ty: RESP_OK_CAPSET, payload: data },
                    Err(e) => Response::code(e),
                }
            }
            CMD_CTX_CREATE => {
                if req.len() < 32 {
                    return Some(Response::code(RESP_ERR_UNSPEC));
                }
                let nlen = (rd32(req, 24) as usize).min(64);
                let context_init = rd32(req, 28);
                let name_end = (32 + nlen).min(req.len());
                Response::from_result(backend.ctx_create(ctx_id, context_init, &req[32..name_end]))
            }
            CMD_CTX_DESTROY => Response::from_result(backend.ctx_destroy(ctx_id)),
            CMD_CTX_ATTACH_RESOURCE | CMD_CTX_DETACH_RESOURCE => {
                if req.len() < 28 {
                    return Some(Response::code(RESP_ERR_UNSPEC));
                }
                let res = rd32(req, 24);
                Response::from_result(if cmd == CMD_CTX_ATTACH_RESOURCE {
                    backend.ctx_attach_resource(ctx_id, res)
                } else {
                    backend.ctx_detach_resource(ctx_id, res)
                })
            }
            CMD_RESOURCE_CREATE_2D => {
                if req.len() < 40 {
                    return Some(Response::code(RESP_ERR_UNSPEC));
                }
                let args = Resource3dArgs {
                    resource_id: rd32(req, 24),
                    target: PIPE_TEXTURE_2D,
                    format: rd32(req, 28),
                    bind: PIPE_BIND_RENDER_TARGET,
                    width: rd32(req, 32),
                    height: rd32(req, 36),
                    depth: 1,
                    array_size: 1,
                    ..Default::default()
                };
                if args.resource_id == 0 {
                    return Some(Response::code(RESP_ERR_INVALID_RESOURCE_ID));
                }
                Response::from_result(backend.resource_create_3d(&args))
            }
            CMD_RESOURCE_CREATE_3D => {
                if req.len() < 72 {
                    return Some(Response::code(RESP_ERR_UNSPEC));
                }
                let args = Resource3dArgs {
                    resource_id: rd32(req, 24),
                    target: rd32(req, 28),
                    format: rd32(req, 32),
                    bind: rd32(req, 36),
                    width: rd32(req, 40),
                    height: rd32(req, 44),
                    depth: rd32(req, 48),
                    array_size: rd32(req, 52),
                    last_level: rd32(req, 56),
                    nr_samples: rd32(req, 60),
                    flags: rd32(req, 64),
                };
                if args.resource_id == 0 {
                    return Some(Response::code(RESP_ERR_INVALID_RESOURCE_ID));
                }
                Response::from_result(backend.resource_create_3d(&args))
            }
            CMD_RESOURCE_CREATE_BLOB => {
                if req.len() < 56 {
                    return Some(Response::code(RESP_ERR_UNSPEC));
                }
                let args = BlobArgs {
                    resource_id: rd32(req, 24),
                    ctx_id,
                    blob_mem: rd32(req, 28),
                    blob_flags: rd32(req, 32),
                    blob_id: rd64(req, 40),
                    size: rd64(req, 48),
                };
                let nr = rd32(req, 36) as usize;
                if args.resource_id == 0 {
                    return Some(Response::code(RESP_ERR_INVALID_RESOURCE_ID));
                }
                let iovs = match parse_mem_entries(req, 56, nr, mem) {
                    Ok(v) => v,
                    Err(e) => return Some(Response::code(e)),
                };
                Response::from_result(backend.resource_create_blob(&args, &iovs))
            }
            CMD_RESOURCE_UNREF => {
                if req.len() < 28 {
                    return Some(Response::code(RESP_ERR_UNSPEC));
                }
                let res = rd32(req, 24);
                if self.scanout_resource_id == res {
                    self.scanout_resource_id = 0;
                }
                // Mapped blob: pehle GPA unmap, phir backend free (warna guest freed memory dekhta hai).
                if let Some((offset, len)) = self.mapped_blobs.remove(&res) {
                    self.shm_ops.push(ShmOp::Unmap { offset, len });
                    self.shm_ops.push(ShmOp::Release { resource_id: res, unref: true });
                    return Some(Response::from_result(Ok(())));
                }
                Response::from_result(backend.resource_unref(res))
            }
            CMD_RESOURCE_ATTACH_BACKING => {
                if req.len() < 32 {
                    return Some(Response::code(RESP_ERR_UNSPEC));
                }
                let res = rd32(req, 24);
                let nr = rd32(req, 28) as usize;
                let iovs = match parse_mem_entries(req, 32, nr, mem) {
                    Ok(v) => v,
                    Err(e) => return Some(Response::code(e)),
                };
                Response::from_result(backend.attach_backing(res, &iovs))
            }
            CMD_RESOURCE_DETACH_BACKING => {
                if req.len() < 28 {
                    return Some(Response::code(RESP_ERR_UNSPEC));
                }
                Response::from_result(backend.detach_backing(rd32(req, 24)))
            }
            CMD_TRANSFER_TO_HOST_2D => {
                if req.len() < 56 {
                    return Some(Response::code(RESP_ERR_UNSPEC));
                }
                let t = TransferArgs {
                    resource_id: rd32(req, 48),
                    ctx_id: 0,
                    bx: Box3d {
                        x: rd32(req, 24),
                        y: rd32(req, 28),
                        z: 0,
                        w: rd32(req, 32),
                        h: rd32(req, 36),
                        d: 1,
                    },
                    offset: rd64(req, 40),
                    ..Default::default()
                };
                Response::from_result(backend.transfer_to_host(&t))
            }
            CMD_TRANSFER_TO_HOST_3D | CMD_TRANSFER_FROM_HOST_3D => {
                if req.len() < 72 {
                    return Some(Response::code(RESP_ERR_UNSPEC));
                }
                let t = TransferArgs {
                    bx: Box3d {
                        x: rd32(req, 24),
                        y: rd32(req, 28),
                        z: rd32(req, 32),
                        w: rd32(req, 36),
                        h: rd32(req, 40),
                        d: rd32(req, 44),
                    },
                    offset: rd64(req, 48),
                    resource_id: rd32(req, 56),
                    level: rd32(req, 60),
                    stride: rd32(req, 64),
                    layer_stride: rd32(req, 68),
                    ctx_id,
                };
                Response::from_result(if cmd == CMD_TRANSFER_TO_HOST_3D {
                    backend.transfer_to_host(&t)
                } else {
                    backend.transfer_from_host(&t)
                })
            }
            CMD_SUBMIT_3D => {
                if req.len() < 32 {
                    return Some(Response::code(RESP_ERR_UNSPEC));
                }
                let size = rd32(req, 24) as usize;
                let Some(cmd_bytes) = req.get(32..32 + size) else {
                    return Some(Response::code(RESP_ERR_INVALID_PARAMETER));
                };
                Response::from_result(backend.submit_cmd(ctx_id, cmd_bytes))
            }
            CMD_RESOURCE_MAP_BLOB => {
                if req.len() < 40 {
                    return Some(Response::code(RESP_ERR_UNSPEC));
                }
                let res = rd32(req, 24);
                let offset = rd64(req, 32);
                if self.shm_size == 0 || self.mapped_blobs.contains_key(&res) {
                    return Some(Response::code(RESP_ERR_INVALID_PARAMETER));
                }
                let m = match backend.map_blob(res) {
                    Ok(m) => m,
                    Err(e) => return Some(Response::code(e)),
                };
                let len = page_round_up(m.size);
                let fits = offset % 4096 == 0
                    && len > 0
                    && offset.checked_add(len).is_some_and(|end| end <= self.shm_size);
                if !fits || m.host_addr % 4096 != 0 {
                    let _ = backend.unmap_blob(res);
                    return Some(Response::code(RESP_ERR_INVALID_PARAMETER));
                }
                self.mapped_blobs.insert(res, (offset, len));
                self.shm_ops.push(ShmOp::Map { offset, host_addr: m.host_addr, len });
                let mut p = vec![0u8; 8];
                p[0..4].copy_from_slice(&m.map_info.to_le_bytes());
                Response { ty: RESP_OK_MAP_INFO, payload: p }
            }
            CMD_RESOURCE_UNMAP_BLOB => {
                if req.len() < 28 {
                    return Some(Response::code(RESP_ERR_UNSPEC));
                }
                let res = rd32(req, 24);
                let Some((offset, len)) = self.mapped_blobs.remove(&res) else {
                    return Some(Response::code(RESP_ERR_INVALID_RESOURCE_ID));
                };
                self.shm_ops.push(ShmOp::Unmap { offset, len });
                self.shm_ops.push(ShmOp::Release { resource_id: res, unref: false });
                Response::from_result(Ok(()))
            }
            CMD_SET_SCANOUT => {
                if req.len() < 48 {
                    return Some(Response::code(RESP_ERR_UNSPEC));
                }
                if rd32(req, 40) != 0 {
                    return Some(Response::code(RESP_ERR_INVALID_SCANOUT_ID));
                }
                self.scanout_resource_id = rd32(req, 44);
                Response::code(RESP_OK_NODATA)
            }
            CMD_SET_SCANOUT_BLOB => {
                if req.len() < 48 {
                    return Some(Response::code(RESP_ERR_UNSPEC));
                }
                if rd32(req, 40) != 0 {
                    return Some(Response::code(RESP_ERR_INVALID_SCANOUT_ID));
                }
                self.scanout_resource_id = rd32(req, 44);
                Response::code(RESP_OK_NODATA)
            }
            CMD_RESOURCE_FLUSH => {
                if req.len() < 44 {
                    return Some(Response::code(RESP_ERR_UNSPEC));
                }
                backend.flush(rd32(req, 40));
                self.flush_count += 1;
                Response::code(RESP_OK_NODATA)
            }
            _ => return None,
        };
        Some(r)
    }

    fn process_2d(&mut self, cmd_type: u32, req: &[u8], mem: Option<&[u8]>) -> u32 {
        match cmd_type {
            CMD_GET_DISPLAY_INFO => RESP_OK_DISPLAY_INFO,
            CMD_RESOURCE_CREATE_2D => {
                if req.len() < 40 {
                    return RESP_ERR_UNSPEC;
                }
                let res_id = rd32(req, 24);
                let format = rd32(req, 28);
                let w = rd32(req, 32);
                let h = rd32(req, 36);
                if res_id == 0 || w == 0 || h == 0 || w > 4096 || h > 4096 {
                    return RESP_ERR_UNSPEC;
                }
                let byte_len = (w as usize) * (h as usize) * 4;
                self.resources.insert(
                    res_id,
                    Resource2d {
                        width: w,
                        height: h,
                        format,
                        pixels: vec![0; byte_len],
                        backing: Vec::new(),
                    },
                );
                RESP_OK_NODATA
            }
            CMD_RESOURCE_UNREF => {
                if req.len() < 28 {
                    return RESP_ERR_UNSPEC;
                }
                let res_id = rd32(req, 24);
                if self.resources.remove(&res_id).is_some() {
                    if self.scanout_resource_id == res_id {
                        self.scanout_resource_id = 0;
                    }
                    RESP_OK_NODATA
                } else {
                    RESP_ERR_INVALID_RESOURCE_ID
                }
            }
            CMD_SET_SCANOUT => {
                if req.len() < 48 {
                    return RESP_ERR_UNSPEC;
                }
                let res_id = rd32(req, 44);
                if res_id != 0 && !self.resources.contains_key(&res_id) {
                    return RESP_ERR_INVALID_RESOURCE_ID;
                }
                self.scanout_resource_id = res_id;
                RESP_OK_NODATA
            }
            CMD_RESOURCE_ATTACH_BACKING => {
                if req.len() < 32 {
                    return RESP_ERR_UNSPEC;
                }
                let res_id = rd32(req, 24);
                let nr_entries = rd32(req, 28) as usize;
                let Some(res) = self.resources.get_mut(&res_id) else {
                    return RESP_ERR_INVALID_RESOURCE_ID;
                };
                res.backing.clear();
                for i in 0..nr_entries {
                    let off = 32 + i * 16;
                    if off + 16 > req.len() {
                        break;
                    }
                    res.backing.push(BackingPage { addr: rd64(req, off), len: rd32(req, off + 8) });
                }
                RESP_OK_NODATA
            }
            CMD_RESOURCE_DETACH_BACKING => {
                if req.len() < 28 {
                    return RESP_ERR_UNSPEC;
                }
                match self.resources.get_mut(&rd32(req, 24)) {
                    Some(res) => {
                        res.backing.clear();
                        RESP_OK_NODATA
                    }
                    None => RESP_ERR_INVALID_RESOURCE_ID,
                }
            }
            CMD_TRANSFER_TO_HOST_2D => {
                if req.len() < 56 {
                    if req.len() >= 28 && mem.is_none() {
                        let res_id = rd32(req, 24);
                        return if self.resources.contains_key(&res_id) {
                            RESP_OK_NODATA
                        } else {
                            RESP_ERR_INVALID_RESOURCE_ID
                        };
                    }
                    return RESP_ERR_UNSPEC;
                }
                let x = rd32(req, 24) as usize;
                let y = rd32(req, 28) as usize;
                let w = rd32(req, 32) as usize;
                let h = rd32(req, 36) as usize;
                let offset = rd64(req, 40) as usize;
                let res_id = rd32(req, 48);
                let Some(res) = self.resources.get_mut(&res_id) else {
                    return RESP_ERR_INVALID_RESOURCE_ID;
                };
                if let Some(mem) = mem {
                    copy_from_backing(mem, res, x, y, w, h, offset);
                }
                RESP_OK_NODATA
            }
            CMD_RESOURCE_FLUSH => {
                if req.len() < 44 {
                    return RESP_ERR_UNSPEC;
                }
                if self.resources.contains_key(&rd32(req, 40)) {
                    self.flush_count += 1;
                    RESP_OK_NODATA
                } else {
                    RESP_ERR_INVALID_RESOURCE_ID
                }
            }
            _ => RESP_ERR_UNSPEC,
        }
    }

    /// Cursor-queue command (`UPDATE_CURSOR` / `MOVE_CURSOR`, 56 bytes). Koi response nahi hota.
    pub fn handle_cursor(&mut self, req: &[u8]) {
        if req.len() < 56 {
            return;
        }
        let cmd = rd32(req, 0);
        if cmd != CMD_UPDATE_CURSOR && cmd != CMD_MOVE_CURSOR {
            return;
        }
        // pos: scanout_id @24, x @28, y @32; resource_id @40, hot_x @44, hot_y @48
        self.cursor.x = rd32(req, 28);
        self.cursor.y = rd32(req, 32);
        if cmd == CMD_UPDATE_CURSOR {
            self.cursor.resource_id = rd32(req, 40);
            self.cursor.hot_x = rd32(req, 44);
            self.cursor.hot_y = rd32(req, 48);
        }
        self.cursor.updates += 1;
    }

    fn take_retired_fences(&mut self) -> Vec<RetiredFence> {
        self.backend.as_mut().map(|b| b.take_retired_fences()).unwrap_or_default()
    }

    fn create_fence(&mut self, timeline: FenceTimeline, fence_id: u64) -> Result<(), u32> {
        match self.backend.as_mut() {
            Some(b) => b.create_fence(timeline, fence_id),
            None => Err(RESP_ERR_UNSPEC),
        }
    }
}

fn rd32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

fn rd64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
}

fn page_round_up(v: u64) -> u64 {
    v.checked_add(4095).map(|x| x & !4095).unwrap_or(0)
}

/// `virtio_gpu_mem_entry[nr]` (addr u64, length u32, pad u32) ko host iovecs me badlo.
/// Har entry guest RAM ke andar honi chahiye — bahar ho to `RESP_ERR_INVALID_PARAMETER`.
fn parse_mem_entries(req: &[u8], start: usize, nr: usize, mem: Option<&[u8]>) -> Result<Vec<HostIov>, u32> {
    if nr == 0 {
        return Ok(Vec::new());
    }
    let mem = mem.ok_or(RESP_ERR_UNSPEC)?;
    let end = nr.checked_mul(16).and_then(|n| n.checked_add(start)).ok_or(RESP_ERR_INVALID_PARAMETER)?;
    if end > req.len() {
        return Err(RESP_ERR_INVALID_PARAMETER);
    }
    let base = mem.as_ptr() as usize;
    let mut out = Vec::with_capacity(nr);
    for i in 0..nr {
        let off = start + i * 16;
        let addr = rd64(req, off);
        let len = rd32(req, off + 8) as usize;
        let ok = usize::try_from(addr)
            .ok()
            .and_then(|a| a.checked_add(len))
            .is_some_and(|e| e <= mem.len());
        if !ok {
            return Err(RESP_ERR_INVALID_PARAMETER);
        }
        // Guest RAM VM ki poori life tak ek hi host allocation me rehta hai, isliye ye address
        // backend ke paas `RESOURCE_DETACH_BACKING`/`UNREF` tak valid rehta hai.
        out.push(HostIov { ptr: base + addr as usize, len });
    }
    Ok(out)
}

fn copy_from_backing(
    mem: &[u8],
    res: &mut Resource2d,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    base_off: usize,
) {
    if x >= res.width as usize {
        return;
    }
    let stride = (res.width as usize) * 4;
    let copy_w = w.min(res.width as usize - x);
    let row_bytes = copy_w * 4;
    for row in 0..h {
        let gy = y + row;
        if gy >= res.height as usize {
            break;
        }
        let dst_off = gy * stride + x * 4;
        // Backing offset already rect ke (x, y) se start hota hai, isliye row * stride add karo
        let src_off = base_off + row * stride;
        if dst_off + row_bytes > res.pixels.len() {
            break;
        }
        read_backing_slice(mem, &res.backing, src_off, &mut res.pixels[dst_off..dst_off + row_bytes]);
    }
}

fn read_backing_slice(mem: &[u8], backing: &[BackingPage], mut off: usize, mut dst: &mut [u8]) {
    for page in backing {
        let plen = page.len as usize;
        if off >= plen {
            off -= plen;
            continue;
        }
        let take = dst.len().min(plen - off);
        if let Ok(src) = guest_slice(mem, page.addr + off as u64, take) {
            dst[..take].copy_from_slice(src);
        }
        dst = &mut dst[take..];
        off = 0;
        if dst.is_empty() {
            break;
        }
    }
}

/// Fenced command jiska used-ring entry fence retire hone tak ruka hai.
#[derive(Debug, Clone, Copy)]
struct PendingFence {
    timeline: FenceTimeline,
    fence_id: u64,
    head: u16,
    written: u32,
}

/// `virtio-mmio` v2 wrapper: queue 0 = controlq, queue 1 = cursorq.
pub struct VirtioGpuMmio {
    pub gpu: VirtioGpu2d,
    pub transport: MmioTransport,
    pending: Vec<PendingFence>,
}

impl VirtioGpuMmio {
    pub fn new(width: u32, height: u32) -> Self {
        Self::from_gpu(VirtioGpu2d::new(width, height))
    }

    pub fn from_gpu(gpu: VirtioGpu2d) -> Self {
        Self {
            gpu,
            transport: MmioTransport::new(VIRTIO_DEVICE_GPU, 2),
            pending: Vec::new(),
        }
    }

    pub fn config_bytes(&self) -> Vec<u8> {
        self.gpu.config_bytes()
    }

    pub fn device_features(&self) -> u64 {
        self.gpu.device_features()
    }

    pub fn framebuffer_rgba(&self) -> Option<(u32, u32, Vec<u8>)> {
        self.gpu.framebuffer_rgba()
    }

    /// Fenced commands jo abhi tak complete nahi hue.
    pub fn pending_fences(&self) -> usize {
        self.pending.len()
    }

    pub fn notify_ctrl(&mut self, mem: &mut [u8]) -> Result<usize, VirtioError> {
        let mut done = 0usize;
        while let Some(head) = self.transport.queues[0].next_avail(mem)? {
            let chain = self.transport.queues[0].read_chain(mem, head)?;
            let mut req = Vec::new();
            let mut resp_desc = None;
            for d in chain {
                if d.is_device_writable() {
                    if resp_desc.is_none() {
                        resp_desc = Some(d);
                    }
                } else {
                    req.extend_from_slice(guest_slice(mem, d.addr, d.len as usize)?);
                }
            }
            let mut resp = self.gpu.process(&req, Some(mem));
            let flags = if req.len() >= HDR_LEN { rd32(&req, 4) } else { 0 };
            let fence_id = if req.len() >= HDR_LEN { rd64(&req, 8) } else { 0 };
            let ctx_id = if req.len() >= HDR_LEN { rd32(&req, 16) } else { 0 };
            let ring_idx = if req.len() >= HDR_LEN && flags & FLAG_INFO_RING_IDX != 0 {
                Some(req[20])
            } else {
                None
            };

            // 3D mode me fenced command ka completion backend fence par ruka rehta hai.
            let mut defer = None;
            if flags & FLAG_FENCE != 0 && self.gpu.has_backend() && resp.ty < RESP_ERR_UNSPEC {
                let timeline = FenceTimeline::new(ctx_id, ring_idx);
                match self.gpu.create_fence(timeline, fence_id) {
                    Ok(()) => defer = Some(timeline),
                    Err(e) => resp = Response::code(e),
                }
            }

            let mut written = 0u32;
            if let Some(rd) = resp_desc {
                let want_len = if resp.ty == RESP_OK_DISPLAY_INFO {
                    408usize
                } else {
                    HDR_LEN + resp.payload.len()
                };
                if rd.len as usize >= want_len {
                    let out = guest_slice_mut(mem, rd.addr, want_len)?;
                    out.fill(0);
                    out[0..4].copy_from_slice(&resp.ty.to_le_bytes());
                    if req.len() >= HDR_LEN {
                        // flags, fence_id, ctx_id, ring_idx echo karo (fence match ke liye)
                        out[4..24].copy_from_slice(&req[4..24]);
                    }
                    if resp.ty == RESP_OK_DISPLAY_INFO {
                        // pmodes[0]: x=0, y=0, width, height, enabled=1, flags=0
                        out[32..36].copy_from_slice(&self.gpu.width.to_le_bytes());
                        out[36..40].copy_from_slice(&self.gpu.height.to_le_bytes());
                        out[40..44].copy_from_slice(&1u32.to_le_bytes());
                    } else {
                        out[HDR_LEN..].copy_from_slice(&resp.payload);
                    }
                    written = want_len as u32;
                } else if rd.len as usize >= HDR_LEN {
                    // Response buffer chhota hai: payload nahi bhej sakte, error do.
                    let out = guest_slice_mut(mem, rd.addr, HDR_LEN)?;
                    out.fill(0);
                    out[0..4].copy_from_slice(&RESP_ERR_UNSPEC.to_le_bytes());
                    if req.len() >= HDR_LEN {
                        out[4..24].copy_from_slice(&req[4..24]);
                    }
                    written = HDR_LEN as u32;
                }
            }
            self.transport.queues[0].advance_avail();
            match defer {
                Some(timeline) => self.pending.push(PendingFence { timeline, fence_id, head, written }),
                None => {
                    self.transport.queues[0].push_used(mem, head, written)?;
                    done += 1;
                }
            }
            // Release pending: VMM pehle unmap lagaye, tabhi agla command (same id reuse safe).
            if self.gpu.release_pending() {
                break;
            }
        }
        done += self.poll_fences(mem)?;
        if done > 0 {
            self.transport.interrupt_status |= 1;
        }
        Ok(done)
    }

    /// Backend ke retired fences ke hisaab se ruke hue used-ring entries complete karo.
    /// VMM ise periodically (ticker par) bhi call karta hai.
    pub fn poll_fences(&mut self, mem: &mut [u8]) -> Result<usize, VirtioError> {
        let retired = self.gpu.take_retired_fences();
        if retired.is_empty() || self.pending.is_empty() {
            return Ok(0);
        }
        let mut done = 0usize;
        let mut keep = Vec::with_capacity(self.pending.len());
        for p in std::mem::take(&mut self.pending) {
            let hit = retired
                .iter()
                .any(|r| r.timeline == p.timeline && r.fence_id >= p.fence_id);
            if hit {
                self.transport.queues[0].push_used(mem, p.head, p.written)?;
                done += 1;
            } else {
                keep.push(p);
            }
        }
        self.pending = keep;
        if done > 0 {
            self.transport.interrupt_status |= 1;
        }
        Ok(done)
    }

    /// Cursor queue (queue 1): commands consume karo, koi response data nahi.
    pub fn notify_cursor(&mut self, mem: &mut [u8]) -> Result<usize, VirtioError> {
        let mut done = 0usize;
        while let Some(head) = self.transport.queues[1].next_avail(mem)? {
            let chain = self.transport.queues[1].read_chain(mem, head)?;
            let mut req = Vec::new();
            for d in chain {
                if !d.is_device_writable() {
                    req.extend_from_slice(guest_slice(mem, d.addr, d.len as usize)?);
                }
            }
            self.gpu.handle_cursor(&req);
            self.transport.queues[1].push_used(mem, head, 0)?;
            self.transport.queues[1].advance_avail();
            done += 1;
        }
        if done > 0 {
            self.transport.interrupt_status |= 1;
        }
        Ok(done)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[test]
    fn gpu_2d_lifecycle_create_scanout_flush_unref() {
        let mut gpu = VirtioGpu2d::new(720, 1280);

        let mut create = vec![0u8; 40];
        create[0..4].copy_from_slice(&CMD_RESOURCE_CREATE_2D.to_le_bytes());
        create[24..28].copy_from_slice(&1u32.to_le_bytes()); // res_id=1
        create[28..32].copy_from_slice(&1u32.to_le_bytes()); // format
        create[32..36].copy_from_slice(&720u32.to_le_bytes());
        create[36..40].copy_from_slice(&1280u32.to_le_bytes());
        assert_eq!(gpu.handle_cmd(&create), RESP_OK_NODATA);

        let mut scanout = vec![0u8; 48];
        scanout[0..4].copy_from_slice(&CMD_SET_SCANOUT.to_le_bytes());
        scanout[44..48].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(gpu.handle_cmd(&scanout), RESP_OK_NODATA);
        assert_eq!(gpu.scanout_resource_id, 1);

        let mut flush = vec![0u8; 44];
        flush[0..4].copy_from_slice(&CMD_RESOURCE_FLUSH.to_le_bytes());
        flush[40..44].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(gpu.handle_cmd(&flush), RESP_OK_NODATA);
        assert_eq!(gpu.flush_count, 1);

        let mut unref = vec![0u8; 28];
        unref[0..4].copy_from_slice(&CMD_RESOURCE_UNREF.to_le_bytes());
        unref[24..28].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(gpu.handle_cmd(&unref), RESP_OK_NODATA);
        assert_eq!(gpu.scanout_resource_id, 0);
        assert_eq!(gpu.handle_cmd(&unref), RESP_ERR_INVALID_RESOURCE_ID);
    }

    #[test]
    fn gpu_attach_backing_and_transfer_copies_pixels() {
        let mut mem = vec![0u8; 0x2000];
        mem[0x1000..0x1004].copy_from_slice(&[0x11, 0x22, 0x33, 0xFF]);
        let mut gpu = VirtioGpu2d::new(2, 2);

        let mut create = vec![0u8; 40];
        create[0..4].copy_from_slice(&CMD_RESOURCE_CREATE_2D.to_le_bytes());
        create[24..28].copy_from_slice(&5u32.to_le_bytes());
        create[32..36].copy_from_slice(&2u32.to_le_bytes());
        create[36..40].copy_from_slice(&2u32.to_le_bytes());
        assert_eq!(gpu.handle_cmd(&create), RESP_OK_NODATA);

        let mut attach = vec![0u8; 48];
        attach[0..4].copy_from_slice(&CMD_RESOURCE_ATTACH_BACKING.to_le_bytes());
        attach[24..28].copy_from_slice(&5u32.to_le_bytes());
        attach[28..32].copy_from_slice(&1u32.to_le_bytes()); // 1 entry
        attach[32..40].copy_from_slice(&0x1000u64.to_le_bytes());
        attach[40..44].copy_from_slice(&16u32.to_le_bytes());
        assert_eq!(gpu.handle_cmd_with_mem(&mem, &attach), RESP_OK_NODATA);

        let mut xfer = vec![0u8; 56];
        xfer[0..4].copy_from_slice(&CMD_TRANSFER_TO_HOST_2D.to_le_bytes());
        xfer[32..36].copy_from_slice(&1u32.to_le_bytes()); // w=1
        xfer[36..40].copy_from_slice(&1u32.to_le_bytes()); // h=1
        xfer[48..52].copy_from_slice(&5u32.to_le_bytes()); // res_id=5
        assert_eq!(gpu.handle_cmd_with_mem(&mem, &xfer), RESP_OK_NODATA);
        assert_eq!(&gpu.resources[&5].pixels[0..4], &[0x11, 0x22, 0x33, 0xFF]);
    }

    #[test]
    fn gpu_config_bytes_and_framebuffer_rgba() {
        let mut gpu = VirtioGpu2d::new(2, 1);
        let cfg = gpu.config_bytes();
        assert_eq!(cfg.len(), 16);
        assert_eq!(u32::from_le_bytes(cfg[8..12].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(cfg[12..16].try_into().unwrap()), 0);
        assert_eq!(gpu.device_features(), 0);
        assert!(gpu.framebuffer_rgba().is_none());

        let mut create = vec![0u8; 40];
        create[0..4].copy_from_slice(&CMD_RESOURCE_CREATE_2D.to_le_bytes());
        create[24..28].copy_from_slice(&3u32.to_le_bytes());
        create[28..32].copy_from_slice(&FORMAT_B8G8R8X8_UNORM.to_le_bytes());
        create[32..36].copy_from_slice(&2u32.to_le_bytes());
        create[36..40].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(gpu.handle_cmd(&create), RESP_OK_NODATA);

        let mut scanout = vec![0u8; 48];
        scanout[0..4].copy_from_slice(&CMD_SET_SCANOUT.to_le_bytes());
        scanout[44..48].copy_from_slice(&3u32.to_le_bytes());
        assert_eq!(gpu.handle_cmd(&scanout), RESP_OK_NODATA);

        // BGRX -> RGBA (alpha force 0xFF)
        gpu.resources.get_mut(&3).unwrap().pixels[0..4].copy_from_slice(&[0x10, 0x20, 0x30, 0x00]);
        let (w, h, rgba) = gpu.framebuffer_rgba().unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(&rgba[0..4], &[0x30, 0x20, 0x10, 0xFF]);
    }

    #[test]
    fn no_backend_rejects_3d_commands() {
        let mut gpu = VirtioGpu2d::new(2, 2);
        for cmd in [CMD_GET_CAPSET_INFO, CMD_CTX_CREATE, CMD_SUBMIT_3D, CMD_RESOURCE_MAP_BLOB] {
            let mut req = vec![0u8; 72];
            req[0..4].copy_from_slice(&cmd.to_le_bytes());
            assert_eq!(gpu.handle_cmd(&req), RESP_ERR_UNSPEC, "cmd {cmd:#x}");
        }
    }

    /// Mock backend: calls record karta hai, fences manually retire hote hain.
    #[derive(Default)]
    struct MockState {
        calls: Vec<String>,
        fences: Vec<(FenceTimeline, u64)>,
        retired: Vec<RetiredFence>,
        submitted: Vec<u8>,
        iovs: Vec<HostIov>,
    }

    struct Mock(Rc<RefCell<MockState>>);

    impl Gpu3dBackend for Mock {
        fn capsets(&self) -> Vec<CapsetInfo> {
            vec![CapsetInfo { id: 3, max_version: 1, max_size: 8 }]
        }
        fn get_capset(&mut self, id: u32, _v: u32) -> Result<Vec<u8>, u32> {
            if id == 3 {
                Ok(vec![1, 2, 3, 4, 5, 6, 7, 8])
            } else {
                Err(RESP_ERR_INVALID_PARAMETER)
            }
        }
        fn ctx_create(&mut self, ctx: u32, init: u32, name: &[u8]) -> Result<(), u32> {
            let n = String::from_utf8_lossy(name);
            self.0.borrow_mut().calls.push(format!("ctx_create {ctx} {init} {n}"));
            Ok(())
        }
        fn ctx_destroy(&mut self, ctx: u32) -> Result<(), u32> {
            self.0.borrow_mut().calls.push(format!("ctx_destroy {ctx}"));
            Ok(())
        }
        fn ctx_attach_resource(&mut self, ctx: u32, res: u32) -> Result<(), u32> {
            self.0.borrow_mut().calls.push(format!("attach {ctx} {res}"));
            Ok(())
        }
        fn ctx_detach_resource(&mut self, ctx: u32, res: u32) -> Result<(), u32> {
            self.0.borrow_mut().calls.push(format!("detach {ctx} {res}"));
            Ok(())
        }
        fn resource_create_3d(&mut self, a: &Resource3dArgs) -> Result<(), u32> {
            self.0.borrow_mut().calls.push(format!(
                "create3d {} t{} {}x{} b{}",
                a.resource_id, a.target, a.width, a.height, a.bind
            ));
            Ok(())
        }
        fn resource_create_blob(&mut self, a: &BlobArgs, iovs: &[HostIov]) -> Result<(), u32> {
            let mut s = self.0.borrow_mut();
            s.calls.push(format!("blob {} mem{} id{} size{}", a.resource_id, a.blob_mem, a.blob_id, a.size));
            s.iovs = iovs.to_vec();
            Ok(())
        }
        fn resource_unref(&mut self, res: u32) -> Result<(), u32> {
            self.0.borrow_mut().calls.push(format!("unref {res}"));
            Ok(())
        }
        fn attach_backing(&mut self, _res: u32, iovs: &[HostIov]) -> Result<(), u32> {
            self.0.borrow_mut().iovs = iovs.to_vec();
            Ok(())
        }
        fn detach_backing(&mut self, _res: u32) -> Result<(), u32> {
            Ok(())
        }
        fn transfer_to_host(&mut self, t: &TransferArgs) -> Result<(), u32> {
            self.0.borrow_mut().calls.push(format!("to_host {} {}x{}", t.resource_id, t.bx.w, t.bx.h));
            Ok(())
        }
        fn transfer_from_host(&mut self, t: &TransferArgs) -> Result<(), u32> {
            self.0.borrow_mut().calls.push(format!("from_host {}", t.resource_id));
            Ok(())
        }
        fn submit_cmd(&mut self, ctx: u32, cmd: &[u8]) -> Result<(), u32> {
            let mut s = self.0.borrow_mut();
            s.calls.push(format!("submit {ctx}"));
            s.submitted = cmd.to_vec();
            Ok(())
        }
        fn create_fence(&mut self, tl: FenceTimeline, id: u64) -> Result<(), u32> {
            self.0.borrow_mut().fences.push((tl, id));
            Ok(())
        }
        fn take_retired_fences(&mut self) -> Vec<RetiredFence> {
            std::mem::take(&mut self.0.borrow_mut().retired)
        }
        fn map_blob(&mut self, _res: u32) -> Result<MappedBlob, u32> {
            Ok(MappedBlob { host_addr: 0x7000_0000, size: 5000, map_info: 2 })
        }
        fn unmap_blob(&mut self, res: u32) -> Result<(), u32> {
            self.0.borrow_mut().calls.push(format!("unmap {res}"));
            Ok(())
        }
    }

    fn gpu_with_mock() -> (VirtioGpu2d, Rc<RefCell<MockState>>) {
        let st = Rc::new(RefCell::new(MockState::default()));
        let gpu = VirtioGpu2d::new(720, 1280).with_backend(Box::new(Mock(st.clone())), 1 << 20);
        (gpu, st)
    }

    fn hdr(cmd: u32, ctx: u32, len: usize) -> Vec<u8> {
        let mut r = vec![0u8; len];
        r[0..4].copy_from_slice(&cmd.to_le_bytes());
        r[16..20].copy_from_slice(&ctx.to_le_bytes());
        r
    }

    #[test]
    fn backend_features_config_and_capsets() {
        let (mut gpu, _st) = gpu_with_mock();
        assert_eq!(
            gpu.device_features(),
            VIRTIO_GPU_F_VIRGL | VIRTIO_GPU_F_CONTEXT_INIT | VIRTIO_GPU_F_RESOURCE_BLOB
        );
        assert_eq!(rd32(&gpu.config_bytes(), 12), 1);

        let r = gpu.process(&hdr(CMD_GET_CAPSET_INFO, 0, 32), None);
        assert_eq!(r.ty, RESP_OK_CAPSET_INFO);
        assert_eq!((rd32(&r.payload, 0), rd32(&r.payload, 4), rd32(&r.payload, 8)), (3, 1, 8));

        let mut bad = hdr(CMD_GET_CAPSET_INFO, 0, 32);
        bad[24] = 1;
        assert_eq!(gpu.process(&bad, None).ty, RESP_ERR_INVALID_PARAMETER);

        let mut get = hdr(CMD_GET_CAPSET, 0, 32);
        get[24..28].copy_from_slice(&3u32.to_le_bytes());
        let r = gpu.process(&get, None);
        assert_eq!(r.ty, RESP_OK_CAPSET);
        assert_eq!(r.payload, vec![1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn backend_ctx_resource_submit_dispatch() {
        let (mut gpu, st) = gpu_with_mock();
        let mut c = hdr(CMD_CTX_CREATE, 7, 96);
        c[24..28].copy_from_slice(&4u32.to_le_bytes());
        c[28..32].copy_from_slice(&3u32.to_le_bytes()); // context_init = capset 3
        c[32..36].copy_from_slice(b"surf");
        assert_eq!(gpu.handle_cmd(&c), RESP_OK_NODATA);

        let mut r3 = hdr(CMD_RESOURCE_CREATE_3D, 7, 72);
        r3[24..28].copy_from_slice(&9u32.to_le_bytes());
        r3[28..32].copy_from_slice(&2u32.to_le_bytes());
        r3[40..44].copy_from_slice(&64u32.to_le_bytes());
        r3[44..48].copy_from_slice(&32u32.to_le_bytes());
        assert_eq!(gpu.handle_cmd(&r3), RESP_OK_NODATA);

        let mut r2 = hdr(CMD_RESOURCE_CREATE_2D, 0, 40);
        r2[24..28].copy_from_slice(&10u32.to_le_bytes());
        r2[32..36].copy_from_slice(&720u32.to_le_bytes());
        r2[36..40].copy_from_slice(&1280u32.to_le_bytes());
        assert_eq!(gpu.handle_cmd(&r2), RESP_OK_NODATA);

        let mut at = hdr(CMD_CTX_ATTACH_RESOURCE, 7, 32);
        at[24..28].copy_from_slice(&9u32.to_le_bytes());
        assert_eq!(gpu.handle_cmd(&at), RESP_OK_NODATA);

        let mut t = hdr(CMD_TRANSFER_TO_HOST_3D, 7, 72);
        t[36..40].copy_from_slice(&64u32.to_le_bytes());
        t[40..44].copy_from_slice(&32u32.to_le_bytes());
        t[56..60].copy_from_slice(&9u32.to_le_bytes());
        assert_eq!(gpu.handle_cmd(&t), RESP_OK_NODATA);

        let mut s = hdr(CMD_SUBMIT_3D, 7, 36);
        s[24..28].copy_from_slice(&4u32.to_le_bytes());
        s[32..36].copy_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD]);
        assert_eq!(gpu.handle_cmd(&s), RESP_OK_NODATA);

        let mut s_bad = hdr(CMD_SUBMIT_3D, 7, 36);
        s_bad[24..28].copy_from_slice(&100u32.to_le_bytes());
        assert_eq!(gpu.handle_cmd(&s_bad), RESP_ERR_INVALID_PARAMETER);

        let st = st.borrow();
        assert_eq!(
            st.calls,
            vec![
                "ctx_create 7 3 surf",
                "create3d 9 t2 64x32 b0",
                "create3d 10 t2 720x1280 b2",
                "attach 7 9",
                "to_host 9 64x32",
                "submit 7",
            ]
        );
        assert_eq!(st.submitted, vec![0xAA, 0xBB, 0xCC, 0xDD]);
    }

    #[test]
    fn blob_create_map_unmap_queues_shm_ops() {
        let (mut gpu, st) = gpu_with_mock();
        let mem = vec![0u8; 0x4000];

        let mut b = hdr(CMD_RESOURCE_CREATE_BLOB, 7, 72);
        b[24..28].copy_from_slice(&11u32.to_le_bytes());
        b[28..32].copy_from_slice(&BLOB_MEM_HOST3D_GUEST.to_le_bytes());
        b[36..40].copy_from_slice(&1u32.to_le_bytes()); // nr_entries
        b[40..48].copy_from_slice(&42u64.to_le_bytes());
        b[48..56].copy_from_slice(&0x1000u64.to_le_bytes());
        b[56..64].copy_from_slice(&0x2000u64.to_le_bytes()); // entry addr
        b[64..68].copy_from_slice(&0x1000u32.to_le_bytes());
        assert_eq!(gpu.handle_cmd_with_mem(&mem, &b), RESP_OK_NODATA);
        assert_eq!(st.borrow().iovs, vec![HostIov { ptr: mem.as_ptr() as usize + 0x2000, len: 0x1000 }]);

        // Entry outside guest RAM is rejected.
        let mut oob = b.clone();
        oob[56..64].copy_from_slice(&0x3800u64.to_le_bytes());
        assert_eq!(gpu.handle_cmd_with_mem(&mem, &oob), RESP_ERR_INVALID_PARAMETER);

        let mut m = hdr(CMD_RESOURCE_MAP_BLOB, 7, 40);
        m[24..28].copy_from_slice(&11u32.to_le_bytes());
        m[32..40].copy_from_slice(&0x10000u64.to_le_bytes());
        let r = gpu.process(&m, None);
        assert_eq!(r.ty, RESP_OK_MAP_INFO);
        assert_eq!(rd32(&r.payload, 0), 2);
        // size 5000 -> 2 pages
        assert_eq!(
            gpu.take_shm_ops(),
            vec![ShmOp::Map { offset: 0x10000, host_addr: 0x7000_0000, len: 0x2000 }]
        );
        // Double map rejected.
        assert_eq!(gpu.process(&m, None).ty, RESP_ERR_INVALID_PARAMETER);

        // Offset past the shm region rejected.
        let mut far = hdr(CMD_RESOURCE_MAP_BLOB, 7, 40);
        far[24..28].copy_from_slice(&12u32.to_le_bytes());
        far[32..40].copy_from_slice(&((1u64 << 20) - 0x1000).to_le_bytes());
        assert_eq!(gpu.process(&far, None).ty, RESP_ERR_INVALID_PARAMETER);

        let mut u = hdr(CMD_RESOURCE_UNMAP_BLOB, 7, 32);
        u[24..28].copy_from_slice(&11u32.to_le_bytes());
        assert_eq!(gpu.handle_cmd(&u), RESP_OK_NODATA);
        assert_eq!(
            gpu.take_shm_ops(),
            vec![ShmOp::Unmap { offset: 0x10000, len: 0x2000 }, ShmOp::Release { resource_id: 11, unref: false }]
        );
        assert_eq!(gpu.handle_cmd(&u), RESP_ERR_INVALID_RESOURCE_ID);
    }

    #[test]
    fn unref_of_mapped_blob_unmaps_first() {
        let (mut gpu, st) = gpu_with_mock();
        let mut m = hdr(CMD_RESOURCE_MAP_BLOB, 7, 40);
        m[24..28].copy_from_slice(&11u32.to_le_bytes());
        assert_eq!(gpu.process(&m, None).ty, RESP_OK_MAP_INFO);
        gpu.take_shm_ops();
        let mut u = hdr(CMD_RESOURCE_UNREF, 0, 32);
        u[24..28].copy_from_slice(&11u32.to_le_bytes());
        assert_eq!(gpu.handle_cmd(&u), RESP_OK_NODATA);
        assert_eq!(
            gpu.take_shm_ops(),
            vec![ShmOp::Unmap { offset: 0, len: 0x2000 }, ShmOp::Release { resource_id: 11, unref: true }]
        );
        // Backend tab tak free nahi hota jab tak VMM unmap ke baad release na kare.
        assert!(st.borrow().calls.is_empty());
        gpu.release_blob(11, true);
        assert_eq!(st.borrow().calls, vec!["unmap 11", "unref 11"]);
    }

    fn setup_queue(t: &mut MmioTransport, q: u32, desc: u64, avail: u64, used: u64) {
        t.write(crate::mmio::QUEUE_SEL, q);
        t.write(crate::mmio::QUEUE_NUM, 4);
        t.write(crate::mmio::QUEUE_DESC_LOW, desc as u32);
        t.write(crate::mmio::DRIVER_DESC_LOW, avail as u32);
        t.write(crate::mmio::DEVICE_DESC_LOW, used as u32);
    }

    /// desc[idx] = (addr,len,flags,next)
    fn put_desc(mem: &mut [u8], table: usize, idx: usize, addr: u64, len: u32, flags: u16, next: u16) {
        let o = table + idx * 16;
        mem[o..o + 8].copy_from_slice(&addr.to_le_bytes());
        mem[o + 8..o + 12].copy_from_slice(&len.to_le_bytes());
        mem[o + 12..o + 14].copy_from_slice(&flags.to_le_bytes());
        mem[o + 14..o + 16].copy_from_slice(&next.to_le_bytes());
    }

    #[test]
    fn mmio_get_display_info_writes_408_byte_pmode() {
        use crate::{DESC_F_NEXT, DESC_F_WRITE};
        let mut mem = vec![0u8; 0x8000];
        let mut gpu = VirtioGpuMmio::new(720, 1280);
        setup_queue(&mut gpu.transport, 0, 0x1000, 0x2000, 0x3000);

        mem[0x4000..0x4004].copy_from_slice(&CMD_GET_DISPLAY_INFO.to_le_bytes());
        mem[0x4004..0x4008].copy_from_slice(&1u32.to_le_bytes()); // FLAG_FENCE
        mem[0x4008..0x4010].copy_from_slice(&0x99u64.to_le_bytes());
        put_desc(&mut mem, 0x1000, 0, 0x4000, 24, DESC_F_NEXT, 1);
        put_desc(&mut mem, 0x1000, 1, 0x5000, 408, DESC_F_WRITE, 0);
        mem[0x2002..0x2004].copy_from_slice(&1u16.to_le_bytes()); // avail.idx = 1

        assert_eq!(gpu.notify_ctrl(&mut mem).unwrap(), 1);
        assert_eq!(rd32(&mem, 0x5000), RESP_OK_DISPLAY_INFO);
        assert_eq!(rd64(&mem, 0x5008), 0x99);
        assert_eq!(rd32(&mem, 0x5020), 720);
        assert_eq!(rd32(&mem, 0x5024), 1280);
        assert_eq!(rd32(&mem, 0x5028), 1); // enabled
    }

    #[test]
    fn mmio_fenced_submit_completes_only_after_fence_retires() {
        use crate::{DESC_F_NEXT, DESC_F_WRITE};
        let mut mem = vec![0u8; 0x8000];
        let st = Rc::new(RefCell::new(MockState::default()));
        let mut gpu = VirtioGpuMmio::from_gpu(
            VirtioGpu2d::new(720, 1280).with_backend(Box::new(Mock(st.clone())), 1 << 20),
        );
        setup_queue(&mut gpu.transport, 0, 0x1000, 0x2000, 0x3000);

        // SUBMIT_3D ctx=7, FLAG_FENCE|FLAG_INFO_RING_IDX, fence 5, ring 1, 4-byte payload.
        let r = 0x4000;
        mem[r..r + 4].copy_from_slice(&CMD_SUBMIT_3D.to_le_bytes());
        mem[r + 4..r + 8].copy_from_slice(&(FLAG_FENCE | FLAG_INFO_RING_IDX).to_le_bytes());
        mem[r + 8..r + 16].copy_from_slice(&5u64.to_le_bytes());
        mem[r + 16..r + 20].copy_from_slice(&7u32.to_le_bytes());
        mem[r + 20] = 1;
        mem[r + 24..r + 28].copy_from_slice(&4u32.to_le_bytes());
        put_desc(&mut mem, 0x1000, 0, r as u64, 36, DESC_F_NEXT, 1);
        put_desc(&mut mem, 0x1000, 1, 0x5000, 24, DESC_F_WRITE, 0);
        mem[0x2002..0x2004].copy_from_slice(&1u16.to_le_bytes());

        assert_eq!(gpu.notify_ctrl(&mut mem).unwrap(), 0);
        assert_eq!(gpu.pending_fences(), 1);
        assert_eq!(u16::from_le_bytes([mem[0x3002], mem[0x3003]]), 0); // used.idx untouched
        let tl = FenceTimeline { ctx_id: 7, ring_idx: Some(1) };
        assert_eq!(st.borrow().fences, vec![(tl, 5)]);

        // A retire on another timeline does not complete it.
        st.borrow_mut().retired.push(RetiredFence {
            timeline: FenceTimeline { ctx_id: 7, ring_idx: Some(0) },
            fence_id: 9,
        });
        assert_eq!(gpu.poll_fences(&mut mem).unwrap(), 0);

        st.borrow_mut().retired.push(RetiredFence { timeline: tl, fence_id: 5 });
        assert_eq!(gpu.poll_fences(&mut mem).unwrap(), 1);
        assert_eq!(gpu.pending_fences(), 0);
        assert_eq!(u16::from_le_bytes([mem[0x3002], mem[0x3003]]), 1);
        assert_eq!(rd32(&mem, 0x5000), RESP_OK_NODATA);
        assert_eq!(rd64(&mem, 0x5008), 5);
        assert_eq!(mem[0x5014], 1); // ring_idx echoed
    }

    #[test]
    fn mmio_capset_response_carries_payload() {
        use crate::{DESC_F_NEXT, DESC_F_WRITE};
        let mut mem = vec![0u8; 0x8000];
        let st = Rc::new(RefCell::new(MockState::default()));
        let mut gpu = VirtioGpuMmio::from_gpu(
            VirtioGpu2d::new(720, 1280).with_backend(Box::new(Mock(st)), 1 << 20),
        );
        setup_queue(&mut gpu.transport, 0, 0x1000, 0x2000, 0x3000);
        mem[0x4000..0x4004].copy_from_slice(&CMD_GET_CAPSET.to_le_bytes());
        mem[0x4018..0x401C].copy_from_slice(&3u32.to_le_bytes());
        put_desc(&mut mem, 0x1000, 0, 0x4000, 32, DESC_F_NEXT, 1);
        put_desc(&mut mem, 0x1000, 1, 0x5000, 64, DESC_F_WRITE, 0);
        mem[0x2002..0x2004].copy_from_slice(&1u16.to_le_bytes());
        assert_eq!(gpu.notify_ctrl(&mut mem).unwrap(), 1);
        assert_eq!(rd32(&mem, 0x5000), RESP_OK_CAPSET);
        assert_eq!(&mem[0x5018..0x5020], &[1, 2, 3, 4, 5, 6, 7, 8]);
        // used.len = 24 + 8
        assert_eq!(rd32(&mem, 0x3008), 32);
    }

    #[test]
    fn mmio_cursor_queue_consumes_commands() {
        let mut mem = vec![0u8; 0x8000];
        let mut gpu = VirtioGpuMmio::new(720, 1280);
        setup_queue(&mut gpu.transport, 1, 0x1000, 0x2000, 0x3000);
        mem[0x4000..0x4004].copy_from_slice(&CMD_UPDATE_CURSOR.to_le_bytes());
        mem[0x401C..0x4020].copy_from_slice(&100u32.to_le_bytes()); // x
        mem[0x4020..0x4024].copy_from_slice(&200u32.to_le_bytes()); // y
        mem[0x4028..0x402C].copy_from_slice(&4u32.to_le_bytes()); // resource
        put_desc(&mut mem, 0x1000, 0, 0x4000, 56, 0, 0);
        mem[0x2002..0x2004].copy_from_slice(&1u16.to_le_bytes());
        assert_eq!(gpu.notify_cursor(&mut mem).unwrap(), 1);
        assert_eq!(gpu.gpu.cursor, CursorState { resource_id: 4, x: 100, y: 200, hot_x: 0, hot_y: 0, updates: 1 });
        assert_eq!(gpu.transport.interrupt_status & 1, 1);
    }
}
