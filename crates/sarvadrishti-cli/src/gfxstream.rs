//! gfxstream host renderer (`libgfxstream_backend.dll`) ka `Gpu3dBackend`.
//!
//! DLL runtime par `LoadLibraryW` se load hoti hai (koi build-time dependency nahi). ABI
//! AOSP `hardware/google/gfxstream/host/include/gfxstream/virtio-gpu-gfxstream-renderer.h`
//! ka `stream_renderer_*` C API hai — wahi jo crosvm ka `rutabaga_gfx` gfxstream backend
//! use karta hai. DLL na mile ya init fail ho to explicit error: kabhi fake EGL nahi.
//!
//! Host GL: built-in GLES translator `ANDROID_EGL_ON_EGL=1` ke saath host `libEGL.dll` /
//! `libGLESv2.dll` par chalta hai — emulator ke `lib64/gles_swiftshader` (CPU) ya
//! `lib64/gles_angle` (D3D11) directory se.

use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use sarvadrishti_virtio::virtio_gpu::{
    BlobArgs, CapsetInfo, FenceTimeline, Gpu3dBackend, HostIov, MappedBlob, Resource3dArgs,
    RetiredFence, TransferArgs, RESP_ERR_INVALID_PARAMETER, RESP_ERR_INVALID_RESOURCE_ID,
    RESP_ERR_UNSPEC,
};

// --- stream_renderer ABI -----------------------------------------------------------------

const PARAM_USER_DATA: u64 = 1;
const PARAM_RENDERER_FLAGS: u64 = 2;
const PARAM_FENCE_CALLBACK: u64 = 3;
const PARAM_WIN0_WIDTH: u64 = 4;
const PARAM_WIN0_HEIGHT: u64 = 5;
const PARAM_DEBUG_CALLBACK: u64 = 6;

const FLAGS_USE_EGL: u64 = 1 << 0;
const FLAGS_THREAD_SYNC: u64 = 1 << 1;
const FLAGS_USE_SURFACELESS: u64 = 1 << 3;
const FLAGS_USE_GLES: u64 = 1 << 4;

const FENCE_FLAG_FENCE: u32 = 1 << 0;
const FENCE_FLAG_RING_IDX: u32 = 1 << 1;

/// gfxstream ke apne capsets: GFXSTREAM_VULKAN=3, GFXSTREAM_GLES=8, GFXSTREAM_COMPOSER=9.
/// (Baaki ids — virgl/venus/cross-domain/drm/magma — ye DLL "Incorrect capability set" bolta hai.)
const CAPSET_PROBE_IDS: [u32; 3] = [3, 8, 9];

#[repr(C)]
struct Param {
    key: u64,
    value: u64,
}

#[repr(C)]
struct ResourceCreateArgs {
    handle: u32,
    target: u32,
    format: u32,
    bind: u32,
    width: u32,
    height: u32,
    depth: u32,
    array_size: u32,
    last_level: u32,
    nr_samples: u32,
    flags: u32,
}

#[repr(C)]
struct RBox {
    x: u32,
    y: u32,
    z: u32,
    w: u32,
    h: u32,
    d: u32,
}

/// gfxstream Windows par apna `struct iovec { void* iov_base; size_t iov_len; }` define karta hai.
#[repr(C)]
#[derive(Clone, Copy)]
struct Iovec {
    base: *mut c_void,
    len: usize,
}

#[repr(C)]
struct CreateBlob {
    blob_mem: u32,
    blob_flags: u32,
    blob_id: u64,
    size: u64,
}

#[repr(C)]
struct Command {
    ctx_id: u32,
    cmd_size: u32,
    cmd: *const u8,
    num_in_fences: u32,
    in_fence_descriptors: *const *const c_void,
}

#[repr(C)]
struct Fence {
    flags: u32,
    fence_id: u64,
    ctx_id: u32,
    ring_idx: u8,
}

#[repr(C)]
struct Debug {
    debug_type: u32,
    message: *const c_char,
}

type FenceCb = unsafe extern "C" fn(*mut c_void, *const Fence);
type DebugCb = unsafe extern "C" fn(*mut c_void, *const Debug);

struct Api {
    init: unsafe extern "C" fn(*mut Param, u64) -> c_int,
    resource_create: unsafe extern "C" fn(*mut ResourceCreateArgs, *mut Iovec, u32) -> c_int,
    resource_unref: unsafe extern "C" fn(u32),
    context_create: unsafe extern "C" fn(u32, u32, *const c_char, u32) -> c_int,
    context_destroy: unsafe extern "C" fn(u32),
    submit_cmd: unsafe extern "C" fn(*mut Command) -> c_int,
    transfer_read_iov:
        unsafe extern "C" fn(u32, u32, u32, u32, u32, *mut RBox, u64, *mut Iovec, c_int) -> c_int,
    transfer_write_iov:
        unsafe extern "C" fn(u32, u32, u32, u32, u32, *mut RBox, u64, *mut Iovec, c_int) -> c_int,
    get_cap_set: unsafe extern "C" fn(u32, *mut u32, *mut u32),
    fill_caps: unsafe extern "C" fn(u32, u32, *mut c_void),
    resource_attach_iov: unsafe extern "C" fn(c_int, *mut Iovec, c_int) -> c_int,
    resource_detach_iov: unsafe extern "C" fn(c_int, *mut *mut Iovec, *mut c_int),
    ctx_attach_resource: unsafe extern "C" fn(c_int, c_int),
    ctx_detach_resource: unsafe extern "C" fn(c_int, c_int),
    create_blob: unsafe extern "C" fn(u32, u32, *const CreateBlob, *const Iovec, u32, *const c_void) -> c_int,
    resource_map: unsafe extern "C" fn(u32, *mut *mut c_void, *mut u64) -> c_int,
    resource_unmap: unsafe extern "C" fn(u32) -> c_int,
    resource_map_info: unsafe extern "C" fn(u32, *mut u32) -> c_int,
    create_fence: unsafe extern "C" fn(*const Fence) -> c_int,
    flush: unsafe extern "C" fn(u32),
    /// `gfxstream_backend_setup_window` (unstable API; emulator builds export it).
    setup_window: Option<crate::window::SetupWindowFn>,
    /// `initLibrary` (legacy `RenderLib` factory jo Google ka emulator use karta hai). Guest API
    /// level isi object ke vtable se set hota hai.
    init_library: Option<InitLibraryFn>,
}

/// `RenderLibPtr initLibrary()` — MSVC x64: hidden return pointer (2-word shared_ptr) rcx me.
type InitLibraryFn = unsafe extern "C" fn(*mut [usize; 2]) -> *mut [usize; 2];

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    fn SetDllDirectoryW(path: *const u16) -> i32;
    fn GetLastError() -> u32;
}

// ---- Authenticode verification (WinVerifyTrust, offline) ---------------------------------

#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);

#[repr(C)]
struct WintrustFileInfo {
    cb_struct: u32,
    path: *const u16,
    file: *mut c_void,
    known_subject: *const Guid,
}

#[repr(C)]
struct WintrustData {
    cb_struct: u32,
    policy_cb: *mut c_void,
    sip_client: *mut c_void,
    ui_choice: u32,
    revocation: u32,
    union_choice: u32,
    file: *const WintrustFileInfo,
    state_action: u32,
    state: *mut c_void,
    url_ref: *const u16,
    prov_flags: u32,
    ui_context: u32,
    sig_settings: *mut c_void,
}

#[link(name = "wintrust")]
extern "system" {
    fn WinVerifyTrust(hwnd: *mut c_void, action: *const Guid, data: *mut WintrustData) -> i32;
    fn WTHelperProvDataFromStateData(state: *mut c_void) -> *mut c_void;
    fn WTHelperGetProvSignerFromChain(prov: *mut c_void, signer: u32, counter: i32, idx: u32) -> *mut u8;
}

#[link(name = "crypt32")]
extern "system" {
    fn CertGetNameStringW(cert: *const c_void, ty: u32, flags: u32, para: *const c_void, out: *mut u16, n: u32) -> u32;
}

/// `WINTRUST_ACTION_GENERIC_VERIFY_V2`.
const WVT_GENERIC_VERIFY_V2: Guid =
    Guid(0x00AA_C56B, 0xCD44, 0x11D0, [0x8C, 0xC2, 0x00, 0xC0, 0x4F, 0xC2, 0x95, 0xEE]);

/// File ka Authenticode signature valid hai aur leaf signer ka naam `expected` hai.
/// Revocation network check nahi (offline); timestamp/chain local trust store se.
pub fn verify_signed(path: &Path, expected: &str) -> Result<(), String> {
    let wpath = wide(path.as_os_str());
    let fi = WintrustFileInfo {
        cb_struct: std::mem::size_of::<WintrustFileInfo>() as u32,
        path: wpath.as_ptr(),
        file: std::ptr::null_mut(),
        known_subject: std::ptr::null(),
    };
    let mut wd = WintrustData {
        cb_struct: std::mem::size_of::<WintrustData>() as u32,
        policy_cb: std::ptr::null_mut(),
        sip_client: std::ptr::null_mut(),
        ui_choice: 2,      // WTD_UI_NONE
        revocation: 0,     // WTD_REVOKE_NONE
        union_choice: 1,   // WTD_CHOICE_FILE
        file: &fi,
        state_action: 1,   // WTD_STATEACTION_VERIFY
        state: std::ptr::null_mut(),
        url_ref: std::ptr::null(),
        prov_flags: 0x1000 | 0x10, // WTD_CACHE_ONLY_URL_RETRIEVAL | WTD_REVOCATION_CHECK_NONE
        ui_context: 0,
        sig_settings: std::ptr::null_mut(),
    };
    // SAFETY: structs valid for the call; state closed below.
    let rc = unsafe { WinVerifyTrust(std::ptr::null_mut(), &WVT_GENERIC_VERIFY_V2, &mut wd) };
    let mut signer = String::new();
    if rc == 0 {
        // SAFETY: provider data valid until STATEACTION_CLOSE. CRYPT_PROVIDER_SGNR (x64):
        // pasCertChain @16; CRYPT_PROVIDER_CERT: pCert @8.
        unsafe {
            let prov = WTHelperProvDataFromStateData(wd.state);
            let sgnr = if prov.is_null() { std::ptr::null_mut() } else { WTHelperGetProvSignerFromChain(prov, 0, 0, 0) };
            if !sgnr.is_null() {
                let chain = *(sgnr.add(16) as *const *const u8);
                if !chain.is_null() {
                    let cert = *(chain.add(8) as *const *const c_void);
                    let mut buf = [0u16; 256];
                    let n = CertGetNameStringW(cert, 4, 0, std::ptr::null(), buf.as_mut_ptr(), buf.len() as u32);
                    if n > 1 {
                        signer = String::from_utf16_lossy(&buf[..n as usize - 1]);
                    }
                }
            }
        }
    }
    wd.state_action = 2; // WTD_STATEACTION_CLOSE
    // SAFETY: closes the state handle opened above.
    unsafe { WinVerifyTrust(std::ptr::null_mut(), &WVT_GENERIC_VERIFY_V2, &mut wd) };
    if rc != 0 {
        return Err(format!("{}: not validly signed (WinVerifyTrust {:#010x})", path.display(), rc as u32));
    }
    if signer != expected {
        return Err(format!("{}: signed by '{signer}', expected '{expected}'", path.display()));
    }
    Ok(())
}

/// gfxstream DLL, lib64 ki har DLL (loader dependencies) aur chosen host-GL DLLs verify karo.
fn verify_runtime(lib_dir: &Path, gl_dir: &Path) -> Result<usize, String> {
    let mut files: Vec<PathBuf> = Vec::new();
    for dir in [lib_dir, gl_dir] {
        let rd = std::fs::read_dir(dir).map_err(|e| format!("read {}: {e}", dir.display()))?;
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("dll")) {
                files.push(p);
            }
        }
    }
    for f in &files {
        verify_signed(f, "Google LLC")?;
    }
    Ok(files.len())
}

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

/// Host GL implementation for the GLES translator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostGl {
    SwiftShader,
    Angle,
    /// Host GPU driver ka apna desktop OpenGL (WGL) — gfxstream ka "OpenGL ES Translator"
    /// seedha usi par. AVD `-gpu host` yahi mode hai: RTX 3050 par verified (2026-12-01,
    /// "OpenGL ES Translator (NVIDIA GeForce RTX 3050 ...), OpenGL 4.5 NVIDIA 610.88").
    Host,
}

impl HostGl {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "swiftshader" => Ok(Self::SwiftShader),
            "angle" => Ok(Self::Angle),
            "host" => Ok(Self::Host),
            other => Err(format!("unknown host GL '{other}' (swiftshader|angle|host)")),
        }
    }
    /// `lib64` ke andar EGL-on-EGL GL directory. `Host` ka koi nahi (driver ka opengl32 use hota hai).
    fn dir(self) -> Option<&'static str> {
        match self {
            Self::SwiftShader => Some("gles_swiftshader"),
            Self::Angle => Some("gles_angle"),
            Self::Host => None,
        }
    }
    /// `stream_renderer` flags. EGL-on-EGL modes host par EGL + GLES chalate hain. Host mode me
    /// `USE_EGL` nahi: us bit ke saath gfxstream EGL dispatcher (libEGL.dll) dhoondta hai
    /// (measured: "Could not open EGL library libEGL.dll"); uske bina native WGL path leta hai.
    fn renderer_flags(self) -> u64 {
        match self {
            Self::Host => FLAGS_USE_SURFACELESS | FLAGS_THREAD_SYNC,
            _ => FLAGS_USE_EGL | FLAGS_USE_SURFACELESS | FLAGS_USE_GLES | FLAGS_THREAD_SYNC,
        }
    }
}

/// SDK ka `platform-tools/adb.exe` (emulator lib64 ke SDK root se).
pub fn sdk_adb_path() -> Option<PathBuf> {
    default_lib_dir()
        .and_then(|d| d.parent().and_then(|e| e.parent()).map(|sdk| sdk.join("platform-tools").join("adb.exe")))
        .filter(|a| a.is_file())
}

/// Default DLL location: `%LOCALAPPDATA%\Android\Sdk\emulator\lib64` (ya `ANDROID_SDK_ROOT`).
pub fn default_lib_dir() -> Option<PathBuf> {
    let mut roots = Vec::new();
    for var in ["ANDROID_SDK_ROOT", "ANDROID_HOME"] {
        if let Some(v) = std::env::var_os(var) {
            roots.push(PathBuf::from(v));
        }
    }
    if let Some(v) = std::env::var_os("LOCALAPPDATA") {
        roots.push(PathBuf::from(v).join("Android").join("Sdk"));
    }
    roots
        .into_iter()
        .map(|r| r.join("emulator").join("lib64"))
        .find(|d| d.join("libgfxstream_backend.dll").is_file())
}

/// gfxstream C API ids ko `int` leti hai: sign bit wali ids kabhi aage na jayein.
fn check_id(id: u32) -> Result<(), u32> {
    if i32::try_from(id).is_ok() {
        Ok(())
    } else {
        Err(sarvadrishti_virtio::virtio_gpu::RESP_ERR_INVALID_RESOURCE_ID)
    }
}

/// Verify se load tak DLL badli na ja sake: write/delete share ke bina khuli rakho (process bhar).
#[cfg(windows)]
fn pin_dlls(dirs: &[&Path]) -> Result<(), String> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    for dir in dirs {
        for entry in std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
            let path = entry.map_err(|e| e.to_string())?.path();
            if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("dll")) {
                let file = std::fs::OpenOptions::new()
                    .read(true)
                    .share_mode(FILE_SHARE_READ)
                    .open(&path)
                    .map_err(|e| format!("lock {}: {e}", path.display()))?;
                std::mem::forget(file);
            }
        }
    }
    Ok(())
}

fn load(lib_dir: &Path, gl: HostGl, allow_unsigned: bool) -> Result<&'static Api, String> {
    let dll = lib_dir.join("libgfxstream_backend.dll");
    if !dll.is_file() {
        return Err(format!("gfxstream not configured: {} not found", dll.display()));
    }
    // Host mode me alag GL dir nahi; signature check aur PATH ke liye lib64 hi use hota hai.
    let gl_dir = match gl.dir() {
        Some(d) => lib_dir.join(d),
        None => lib_dir.to_path_buf(),
    };
    if gl.dir().is_some() && !gl_dir.join("libEGL.dll").is_file() {
        return Err(format!("host GL not found: {}", gl_dir.join("libEGL.dll").display()));
    }
    // Guest-facing renderer in-process load hota hai: sirf Google-signed DLLs (planted DLL
    // hijack se bachav). Custom builds ke liye explicit `--gpu-allow-unsigned`.
    if allow_unsigned {
        eprintln!("warning: --gpu-allow-unsigned: skipping Authenticode check of {}", lib_dir.display());
    } else {
        #[cfg(windows)]
        pin_dlls(&[lib_dir, &gl_dir])?;
        let n = verify_runtime(lib_dir, &gl_dir)
            .map_err(|e| format!("refusing to load gfxstream: {e} (use --gpu-allow-unsigned for custom builds)"))?;
        println!("gpu dll signatures     : {n} DLLs verified (Google LLC)");
    }
    // Translator host EGL/GLES ko naam se load karta hai: PATH me GL dir aage rakho.
    let mut path = std::ffi::OsString::from(gl_dir.as_os_str());
    path.push(";");
    path.push(lib_dir.as_os_str());
    if let Some(old) = std::env::var_os("PATH") {
        path.push(";");
        path.push(old);
    }
    std::env::set_var("PATH", path);
    if gl == HostGl::Host {
        // Translator seedha driver ke WGL/opengl32 par: EGL-on-EGL band.
        std::env::remove_var("ANDROID_EGL_ON_EGL");
        std::env::remove_var("ANDROID_GL_SOFTWARE_RENDERER");
    } else {
        std::env::set_var("ANDROID_EGL_ON_EGL", "1");
    }
    if gl == HostGl::SwiftShader {
        std::env::set_var("ANDROID_GL_SOFTWARE_RENDERER", "1");
    }

    // SAFETY: NUL-terminated wide strings; DLL dependencies (`libandroid-emu-*.dll`) lib64 se
    // resolve hoti hain.
    let module = unsafe {
        SetDllDirectoryW(wide(lib_dir.as_os_str()).as_ptr());
        LoadLibraryW(wide(dll.as_os_str()).as_ptr())
    };
    if module.is_null() {
        // SAFETY: plain Win32 call.
        let err = unsafe { GetLastError() };
        return Err(format!("LoadLibrary({}) failed: win32 error {err}", dll.display()));
    }
    macro_rules! sym {
        ($name:literal) => {{
            // SAFETY: module valid hai, naam NUL-terminated hai.
            let p = unsafe { GetProcAddress(module, concat!($name, "\0").as_ptr()) };
            if p.is_null() {
                return Err(format!("{} missing export {}", dll.display(), $name));
            }
            // SAFETY: signature header se match karta hai (field type se infer hota hai).
            unsafe { std::mem::transmute::<*mut c_void, _>(p) }
        }};
    }
    let api = Api {
        init: sym!("stream_renderer_init"),
        resource_create: sym!("stream_renderer_resource_create"),
        resource_unref: sym!("stream_renderer_resource_unref"),
        context_create: sym!("stream_renderer_context_create"),
        context_destroy: sym!("stream_renderer_context_destroy"),
        submit_cmd: sym!("stream_renderer_submit_cmd"),
        transfer_read_iov: sym!("stream_renderer_transfer_read_iov"),
        transfer_write_iov: sym!("stream_renderer_transfer_write_iov"),
        get_cap_set: sym!("stream_renderer_get_cap_set"),
        fill_caps: sym!("stream_renderer_fill_caps"),
        resource_attach_iov: sym!("stream_renderer_resource_attach_iov"),
        resource_detach_iov: sym!("stream_renderer_resource_detach_iov"),
        ctx_attach_resource: sym!("stream_renderer_ctx_attach_resource"),
        ctx_detach_resource: sym!("stream_renderer_ctx_detach_resource"),
        create_blob: sym!("stream_renderer_create_blob"),
        resource_map: sym!("stream_renderer_resource_map"),
        resource_unmap: sym!("stream_renderer_resource_unmap"),
        resource_map_info: sym!("stream_renderer_resource_map_info"),
        create_fence: sym!("stream_renderer_create_fence"),
        flush: sym!("stream_renderer_flush"),
        setup_window: {
            // SAFETY: optional export; null = not available.
            let p = unsafe { GetProcAddress(module, b"gfxstream_backend_setup_window\0".as_ptr()) };
            // SAFETY: signature from virtio-gpu-gfxstream-renderer-unstable.h.
            (!p.is_null()).then(|| unsafe { std::mem::transmute::<*mut c_void, crate::window::SetupWindowFn>(p) })
        },
        init_library: {
            // SAFETY: optional export; null = not available.
            let p = unsafe { GetProcAddress(module, b"initLibrary\0".as_ptr()) };
            // SAFETY: signature upar `InitLibraryFn` me documented.
            (!p.is_null()).then(|| unsafe { std::mem::transmute::<*mut c_void, InitLibraryFn>(p) })
        },
    };
    Ok(Box::leak(Box::new(api)))
}

/// Guest Android API level jo host ko batana zaroori hai (default: hamari image, Android 13).
pub const DEFAULT_GUEST_API_LEVEL: i32 = 33;

/// Host ka `eglChooseConfig` guest level `<= 19` (ya unset = -1) maan kar `EGL_SURFACE_TYPE` se
/// `EGL_SWAP_BEHAVIOR_PRESERVED_BIT` hata deta hai. Chrome ka surfaceless compositor
/// `EGL_SURFACE_TYPE = EGL_DONT_CARE (-1)` bhejta hai; bit hatne se value `0xFFFFFBFF` ban jaati
/// hai, jo ab DONT_CARE nahi rehti -> 0 configs -> "No suitable EGL configs found" -> Chrome abort.
/// (Measured: Google emulator me -1 -> 3 configs, 0xFFFFFBFF -> 0.) Range: Android 5 .. 36.
pub fn parse_guest_api_level(s: &str) -> Result<i32, String> {
    let v: i32 = s.trim().parse().map_err(|_| format!("guest API level '{s}' is not a number"))?;
    if !(21..=36).contains(&v) {
        return Err(format!("guest API level {v} out of range (21..=36)"));
    }
    Ok(v)
}

/// RenderLib vtable me guest-API-level setter ka slot (0 = dtor, 1 = setRenderer, 2 = yeh).
/// Measured (emulator 37.1 `libgfxstream_backend.dll`): slot 2 ka stub `mov ecx,edx; jmp` ek
/// global me int store karta hai jise Vulkan ka "Guest API level: %d" log aur `chooseConfig`
/// padhte hain. DLL version badle to ye slot dobara verify karo (signed DLL pinned hai).
const RENDERLIB_SLOT_SET_API_LEVEL: usize = 2;

/// Google ke emulator jaisa `initLibrary()` -> `RenderLib::setGuestApiLevel` call; `stream_renderer_init`
/// se pehle chalana hai (init ke time host ye level padhta hai).
fn set_guest_api_level(api: &Api, level: i32) -> Result<(), String> {
    let init = api.init_library.ok_or("libgfxstream_backend.dll has no initLibrary export: cannot set guest API level (Chrome/WebView would fail)")?;
    let mut lib = [0usize; 2];
    // SAFETY: `initLibrary` hidden-return pointer par 2-word shared_ptr likhta hai (object heap par,
    // process ki life tak zinda rakha: shared_ptr ka refcount hum kabhi drop nahi karte).
    unsafe { init(&mut lib) };
    let obj = lib[0] as *mut *const usize;
    if obj.is_null() {
        return Err("initLibrary returned a null RenderLib".into());
    }
    // SAFETY: obj C++ object hai jiska pehla word vtable pointer; slot ek `void(this, int)` hai.
    unsafe {
        let vtable = *obj;
        if vtable.is_null() {
            return Err("RenderLib has a null vtable".into());
        }
        let set: unsafe extern "C" fn(*mut c_void, i32) = std::mem::transmute(*vtable.add(RENDERLIB_SLOT_SET_API_LEVEL));
        set(obj as *mut c_void, level);
    }
    Ok(())
}

/// Fence callback state (gfxstream ke sync thread se likha jaata hai).
struct Shared {
    retired: Mutex<Vec<RetiredFence>>,
    verbose: bool,
}

unsafe extern "C" fn fence_cb(opaque: *mut c_void, fence: *const Fence) {
    if opaque.is_null() || fence.is_null() {
        return;
    }
    // SAFETY: opaque `Arc<Shared>` ka leaked pointer hai jo process ki life tak zinda hai.
    let shared = unsafe { &*(opaque as *const Shared) };
    // SAFETY: gfxstream valid fence struct pass karta hai.
    let f = unsafe { &*fence };
    let ring = if f.flags & FENCE_FLAG_RING_IDX != 0 { Some(f.ring_idx) } else { None };
    let timeline = match ring {
        None => FenceTimeline { ctx_id: 0, ring_idx: None },
        Some(r) => FenceTimeline { ctx_id: f.ctx_id, ring_idx: Some(r) },
    };
    if let Ok(mut v) = shared.retired.lock() {
        v.push(RetiredFence { timeline, fence_id: f.fence_id });
    }
}

unsafe extern "C" fn debug_cb(opaque: *mut c_void, dbg: *const Debug) {
    if opaque.is_null() || dbg.is_null() {
        return;
    }
    // SAFETY: dekho `fence_cb`.
    let shared = unsafe { &*(opaque as *const Shared) };
    // SAFETY: gfxstream valid struct + NUL-terminated message deta hai.
    let d = unsafe { &*dbg };
    if d.message.is_null() {
        return;
    }
    // debug_type: 1=error, 2=warn, 3=info, 4=debug
    if d.debug_type <= 2 || shared.verbose {
        let msg = unsafe { CStr::from_ptr(d.message) }.to_string_lossy();
        eprintln!("gfxstream[{}]: {}", d.debug_type, msg.trim_end());
    }
}

pub struct GfxstreamBackend {
    api: &'static Api,
    shared: &'static Shared,
    capsets: Vec<CapsetInfo>,
    /// Per-resource host iovecs (Vec ka buffer stable rehta hai jab tak resource zinda hai).
    backing: HashMap<u32, Vec<Iovec>>,
    pub stats: GfxStats,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct GfxStats {
    pub contexts: u64,
    pub resources: u64,
    pub blobs: u64,
    pub submits: u64,
    pub submit_bytes: u64,
    pub fences: u64,
    pub errors: u64,
}

// gfxstream API thread-safe hai; backend sirf vCPU thread se use hota hai.
unsafe impl Send for GfxstreamBackend {}

impl GfxstreamBackend {
    /// DLL load + `stream_renderer_init`. Ek process me sirf ek baar call karo.
    pub fn new(
        lib_dir: &Path,
        gl: HostGl,
        width: u32,
        height: u32,
        verbose: bool,
        allow_unsigned: bool,
        guest_api_level: i32,
    ) -> Result<Self, String> {
        let api = load(lib_dir, gl, allow_unsigned)?;
        let shared: &'static Shared = Box::leak(Box::new(Shared {
            retired: Mutex::new(Vec::new()),
            verbose,
        }));
        set_guest_api_level(api, guest_api_level)?;
        let flags = gl.renderer_flags();
        let mut params = [
            Param { key: PARAM_USER_DATA, value: shared as *const Shared as u64 },
            Param { key: PARAM_RENDERER_FLAGS, value: flags },
            Param { key: PARAM_FENCE_CALLBACK, value: fence_cb as FenceCb as usize as u64 },
            Param { key: PARAM_WIN0_WIDTH, value: width as u64 },
            Param { key: PARAM_WIN0_HEIGHT, value: height as u64 },
            Param { key: PARAM_DEBUG_CALLBACK, value: debug_cb as DebugCb as usize as u64 },
        ];
        // SAFETY: params array valid hai; callbacks `extern "C"` aur 'static hain.
        let rc = unsafe { (api.init)(params.as_mut_ptr(), params.len() as u64) };
        if rc != 0 {
            return Err(format!("stream_renderer_init failed: {rc}"));
        }
        let mut capsets = Vec::new();
        for id in CAPSET_PROBE_IDS {
            let (mut ver, mut size) = (0u32, 0u32);
            // SAFETY: out-pointers valid hain.
            unsafe { (api.get_cap_set)(id, &mut ver, &mut size) };
            if size > 0 {
                capsets.push(CapsetInfo { id, max_version: ver, max_size: size });
            }
        }
        Ok(Self { api, shared, capsets, backing: HashMap::new(), stats: GfxStats::default() })
    }

    pub fn setup_window_fn(&self) -> Option<crate::window::SetupWindowFn> {
        self.api.setup_window
    }

    pub fn capsets_summary(&self) -> Vec<String> {
        self.capsets.iter().map(|c| format!("{}:v{}/{}B", c.id, c.max_version, c.max_size)).collect()
    }

    fn rc(&mut self, op: &str, rc: c_int) -> Result<(), u32> {
        if rc == 0 {
            Ok(())
        } else {
            self.stats.errors += 1;
            if self.shared.verbose {
                eprintln!("gfxstream: {op} -> {rc}");
            }
            Err(RESP_ERR_UNSPEC)
        }
    }

    fn to_iovecs(iovs: &[HostIov]) -> Vec<Iovec> {
        iovs.iter().map(|i| Iovec { base: i.ptr as *mut c_void, len: i.len }).collect()
    }
}

impl Gpu3dBackend for GfxstreamBackend {
    fn capsets(&self) -> Vec<CapsetInfo> {
        self.capsets.clone()
    }

    fn get_capset(&mut self, id: u32, version: u32) -> Result<Vec<u8>, u32> {
        let Some(c) = self.capsets.iter().find(|c| c.id == id) else {
            return Err(RESP_ERR_INVALID_PARAMETER);
        };
        let mut buf = vec![0u8; c.max_size as usize];
        // SAFETY: buffer max_size bytes ka hai, jitna gfxstream ne bataya.
        unsafe { (self.api.fill_caps)(id, version, buf.as_mut_ptr() as *mut c_void) };
        Ok(buf)
    }

    fn ctx_create(&mut self, ctx_id: u32, context_init: u32, name: &[u8]) -> Result<(), u32> {
        check_id(ctx_id)?;
        self.stats.contexts += 1;
        // SAFETY: name ptr+len valid hain (nlen gfxstream ko diya jaata hai, NUL zaroori nahi).
        let rc = unsafe {
            (self.api.context_create)(ctx_id, name.len() as u32, name.as_ptr() as *const c_char, context_init)
        };
        self.rc("context_create", rc)
    }

    fn ctx_destroy(&mut self, ctx_id: u32) -> Result<(), u32> {
        // SAFETY: plain FFI call.
        unsafe { (self.api.context_destroy)(ctx_id) };
        Ok(())
    }

    fn ctx_attach_resource(&mut self, ctx_id: u32, resource_id: u32) -> Result<(), u32> {
        check_id(ctx_id)?;
        check_id(resource_id)?;
        // SAFETY: plain FFI call.
        unsafe { (self.api.ctx_attach_resource)(ctx_id as c_int, resource_id as c_int) };
        Ok(())
    }

    fn ctx_detach_resource(&mut self, ctx_id: u32, resource_id: u32) -> Result<(), u32> {
        check_id(ctx_id)?;
        check_id(resource_id)?;
        // SAFETY: plain FFI call.
        unsafe { (self.api.ctx_detach_resource)(ctx_id as c_int, resource_id as c_int) };
        Ok(())
    }

    fn resource_create_3d(&mut self, a: &Resource3dArgs) -> Result<(), u32> {
        check_id(a.resource_id)?;
        self.stats.resources += 1;
        let mut args = ResourceCreateArgs {
            handle: a.resource_id,
            target: a.target,
            format: a.format,
            bind: a.bind,
            width: a.width,
            height: a.height,
            depth: a.depth,
            array_size: a.array_size,
            last_level: a.last_level,
            nr_samples: a.nr_samples,
            flags: a.flags,
        };
        // SAFETY: args valid; koi iov nahi (backing baad me ATTACH_BACKING se aata hai).
        let rc = unsafe { (self.api.resource_create)(&mut args, std::ptr::null_mut(), 0) };
        self.rc("resource_create", rc)
    }

    fn resource_create_blob(&mut self, a: &BlobArgs, iovs: &[HostIov]) -> Result<(), u32> {
        check_id(a.resource_id)?;
        self.stats.blobs += 1;
        let cb = CreateBlob { blob_mem: a.blob_mem, blob_flags: a.blob_flags, blob_id: a.blob_id, size: a.size };
        let v = Self::to_iovecs(iovs);
        // SAFETY: iovecs guest RAM ke andar validate ho chuke hain aur VM life tak valid hain.
        let rc = unsafe {
            (self.api.create_blob)(a.ctx_id, a.resource_id, &cb, v.as_ptr(), v.len() as u32, std::ptr::null())
        };
        if rc == 0 && !v.is_empty() {
            self.backing.insert(a.resource_id, v);
        }
        self.rc("create_blob", rc)
    }

    fn resource_unref(&mut self, resource_id: u32) -> Result<(), u32> {
        // SAFETY: plain FFI call; backing Vec iske baad drop hota hai.
        unsafe { (self.api.resource_unref)(resource_id) };
        self.backing.remove(&resource_id);
        Ok(())
    }

    fn attach_backing(&mut self, resource_id: u32, iovs: &[HostIov]) -> Result<(), u32> {
        let mut v = Self::to_iovecs(iovs);
        // SAFETY: Vec buffer `self.backing` me tab tak rehta hai jab tak detach/unref na ho.
        let rc = unsafe { (self.api.resource_attach_iov)(resource_id as c_int, v.as_mut_ptr(), v.len() as c_int) };
        if rc == 0 {
            self.backing.insert(resource_id, v);
        }
        self.rc("attach_iov", rc)
    }

    fn detach_backing(&mut self, resource_id: u32) -> Result<(), u32> {
        let mut iov: *mut Iovec = std::ptr::null_mut();
        let mut n: c_int = 0;
        // SAFETY: out-pointers valid; returned iov hamara hi buffer hai (free nahi karna).
        unsafe { (self.api.resource_detach_iov)(resource_id as c_int, &mut iov, &mut n) };
        self.backing.remove(&resource_id);
        Ok(())
    }

    fn transfer_to_host(&mut self, t: &TransferArgs) -> Result<(), u32> {
        let mut b = RBox { x: t.bx.x, y: t.bx.y, z: t.bx.z, w: t.bx.w, h: t.bx.h, d: t.bx.d };
        // SAFETY: null iov = resource ki attached backing use karo.
        let rc = unsafe {
            (self.api.transfer_write_iov)(
                t.resource_id, t.ctx_id, t.level, t.stride, t.layer_stride, &mut b, t.offset,
                std::ptr::null_mut(), 0,
            )
        };
        self.rc("transfer_write", rc)
    }

    fn transfer_from_host(&mut self, t: &TransferArgs) -> Result<(), u32> {
        let mut b = RBox { x: t.bx.x, y: t.bx.y, z: t.bx.z, w: t.bx.w, h: t.bx.h, d: t.bx.d };
        // SAFETY: null iov = resource ki attached backing use karo.
        let rc = unsafe {
            (self.api.transfer_read_iov)(
                t.resource_id, t.ctx_id, t.level, t.stride, t.layer_stride, &mut b, t.offset,
                std::ptr::null_mut(), 0,
            )
        };
        self.rc("transfer_read", rc)
    }

    fn submit_cmd(&mut self, ctx_id: u32, cmd: &[u8]) -> Result<(), u32> {
        self.stats.submits += 1;
        self.stats.submit_bytes += cmd.len() as u64;
        let mut c = Command {
            ctx_id,
            cmd_size: cmd.len() as u32,
            cmd: cmd.as_ptr(),
            num_in_fences: 0,
            in_fence_descriptors: std::ptr::null(),
        };
        // SAFETY: cmd buffer call ke dauraan valid hai.
        let rc = unsafe { (self.api.submit_cmd)(&mut c) };
        self.rc("submit_cmd", rc)
    }

    fn create_fence(&mut self, timeline: FenceTimeline, fence_id: u64) -> Result<(), u32> {
        self.stats.fences += 1;
        let f = Fence {
            flags: FENCE_FLAG_FENCE | if timeline.ring_idx.is_some() { FENCE_FLAG_RING_IDX } else { 0 },
            fence_id,
            ctx_id: timeline.ctx_id,
            ring_idx: timeline.ring_idx.unwrap_or(0),
        };
        // SAFETY: fence struct valid.
        let rc = unsafe { (self.api.create_fence)(&f) };
        self.rc("create_fence", rc)
    }

    fn take_retired_fences(&mut self) -> Vec<RetiredFence> {
        self.shared.retired.lock().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default()
    }

    fn map_blob(&mut self, resource_id: u32) -> Result<MappedBlob, u32> {
        let mut hva: *mut c_void = std::ptr::null_mut();
        let mut size = 0u64;
        // SAFETY: out-pointers valid.
        let rc = unsafe { (self.api.resource_map)(resource_id, &mut hva, &mut size) };
        if rc != 0 || hva.is_null() {
            self.stats.errors += 1;
            return Err(RESP_ERR_INVALID_RESOURCE_ID);
        }
        let mut map_info = 0u32;
        // SAFETY: out-pointer valid.
        unsafe { (self.api.resource_map_info)(resource_id, &mut map_info) };
        Ok(MappedBlob { host_addr: hva as usize, size, map_info })
    }

    fn unmap_blob(&mut self, resource_id: u32) -> Result<(), u32> {
        // SAFETY: plain FFI call.
        let rc = unsafe { (self.api.resource_unmap)(resource_id) };
        self.rc("resource_unmap", rc)
    }

    fn flush(&mut self, resource_id: u32) {
        // SAFETY: plain FFI call (scanout post).
        unsafe { (self.api.flush)(resource_id) };
    }
}

/// `Arc` wrapper taaki CLI stats padh sake jab backend device ke andar ho.
pub struct SharedBackend(pub Arc<Mutex<GfxstreamBackend>>);

macro_rules! fwd {
    ($self:ident, $m:ident($($a:expr),*)) => {
        match $self.0.lock() {
            Ok(mut b) => b.$m($($a),*),
            Err(_) => Err(RESP_ERR_UNSPEC),
        }
    };
}

impl Gpu3dBackend for SharedBackend {
    fn capsets(&self) -> Vec<CapsetInfo> {
        self.0.lock().map(|b| b.capsets()).unwrap_or_default()
    }
    fn get_capset(&mut self, id: u32, v: u32) -> Result<Vec<u8>, u32> {
        fwd!(self, get_capset(id, v))
    }
    fn ctx_create(&mut self, c: u32, i: u32, n: &[u8]) -> Result<(), u32> {
        fwd!(self, ctx_create(c, i, n))
    }
    fn ctx_destroy(&mut self, c: u32) -> Result<(), u32> {
        fwd!(self, ctx_destroy(c))
    }
    fn ctx_attach_resource(&mut self, c: u32, r: u32) -> Result<(), u32> {
        fwd!(self, ctx_attach_resource(c, r))
    }
    fn ctx_detach_resource(&mut self, c: u32, r: u32) -> Result<(), u32> {
        fwd!(self, ctx_detach_resource(c, r))
    }
    fn resource_create_3d(&mut self, a: &Resource3dArgs) -> Result<(), u32> {
        fwd!(self, resource_create_3d(a))
    }
    fn resource_create_blob(&mut self, a: &BlobArgs, i: &[HostIov]) -> Result<(), u32> {
        fwd!(self, resource_create_blob(a, i))
    }
    fn resource_unref(&mut self, r: u32) -> Result<(), u32> {
        fwd!(self, resource_unref(r))
    }
    fn attach_backing(&mut self, r: u32, i: &[HostIov]) -> Result<(), u32> {
        fwd!(self, attach_backing(r, i))
    }
    fn detach_backing(&mut self, r: u32) -> Result<(), u32> {
        fwd!(self, detach_backing(r))
    }
    fn transfer_to_host(&mut self, t: &TransferArgs) -> Result<(), u32> {
        fwd!(self, transfer_to_host(t))
    }
    fn transfer_from_host(&mut self, t: &TransferArgs) -> Result<(), u32> {
        fwd!(self, transfer_from_host(t))
    }
    fn submit_cmd(&mut self, c: u32, cmd: &[u8]) -> Result<(), u32> {
        fwd!(self, submit_cmd(c, cmd))
    }
    fn create_fence(&mut self, t: FenceTimeline, f: u64) -> Result<(), u32> {
        fwd!(self, create_fence(t, f))
    }
    fn take_retired_fences(&mut self) -> Vec<RetiredFence> {
        self.0.lock().map(|mut b| b.take_retired_fences()).unwrap_or_default()
    }
    fn map_blob(&mut self, r: u32) -> Result<MappedBlob, u32> {
        fwd!(self, map_blob(r))
    }
    fn unmap_blob(&mut self, r: u32) -> Result<(), u32> {
        fwd!(self, unmap_blob(r))
    }
    fn flush(&mut self, r: u32) {
        if let Ok(mut b) = self.0.lock() {
            b.flush(r);
        }
    }
}

/// `sarvadrishti gfx-probe [--gl swiftshader|angle] [--lib-dir <dir>] [--verbose]`:
/// DLL load + init + capset listing, bina guest ke ABI verify karne ke liye.
pub fn cmd_gfx_probe(args: &[String]) -> Result<(), String> {
    let mut gl = HostGl::SwiftShader;
    let mut lib_dir = None;
    let mut verbose = false;
    let mut allow_unsigned = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--gl" => {
                i += 1;
                gl = HostGl::parse(args.get(i).ok_or("--gl needs a value")?)?;
            }
            "--lib-dir" => {
                i += 1;
                lib_dir = Some(PathBuf::from(args.get(i).ok_or("--lib-dir needs a path")?));
            }
            "--verbose" => verbose = true,
            "--allow-unsigned" => allow_unsigned = true,
            other => return Err(format!("unknown flag {other}")),
        }
        i += 1;
    }
    let lib_dir = lib_dir.or_else(default_lib_dir).ok_or("gfxstream not configured: emulator lib64 not found")?;
    println!("gfxstream dll          : {}", lib_dir.join("libgfxstream_backend.dll").display());
    println!("host gl                : {gl:?} ({})", gl.dir().map(|d| lib_dir.join(d).display().to_string()).unwrap_or_else(|| "host driver OpenGL".into()));
    let mut b = GfxstreamBackend::new(&lib_dir, gl, 720, 1280, verbose, allow_unsigned, DEFAULT_GUEST_API_LEVEL)?;
    println!("stream_renderer_init   : ok");
    if b.capsets.is_empty() {
        println!("capsets                : none");
    }
    for c in b.capsets() {
        let data = b.get_capset(c.id, c.max_version).map_err(|e| format!("fill_caps {}: {e:#x}", c.id))?;
        let head: Vec<String> = data.iter().take(16).map(|x| format!("{x:02x}")).collect();
        println!(
            "capset {:<2}              : max_version {} max_size {}  [{}]",
            c.id, c.max_version, c.max_size, head.join(" ")
        );
    }
    // Smoke: context + 2D resource + fence round trip.
    b.ctx_create(1, 0, b"sarvadrishti-probe").map_err(|e| format!("ctx_create: {e:#x}"))?;
    b.resource_create_3d(&Resource3dArgs {
        resource_id: 1,
        target: 2,
        format: 1,
        bind: 2,
        width: 64,
        height: 64,
        depth: 1,
        array_size: 1,
        ..Default::default()
    })
    .map_err(|e| format!("resource_create: {e:#x}"))?;
    let mut pixels = vec![0xABu8; 64 * 64 * 4];
    b.attach_backing(1, &[HostIov { ptr: pixels.as_mut_ptr() as usize, len: pixels.len() }])
        .map_err(|e| format!("attach_iov: {e:#x}"))?;
    let tl = FenceTimeline { ctx_id: 0, ring_idx: None };
    b.create_fence(tl, 1).map_err(|e| format!("create_fence: {e:#x}"))?;
    let t0 = std::time::Instant::now();
    let mut retired = Vec::new();
    while t0.elapsed() < std::time::Duration::from_secs(5) && retired.is_empty() {
        retired = b.take_retired_fences();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    println!("context/resource/iov   : ok");
    // fbcon jaisa path: transfer + flush (flush = display post).
    b.transfer_to_host(&TransferArgs {
        resource_id: 1,
        bx: sarvadrishti_virtio::virtio_gpu::Box3d { x: 0, y: 0, z: 0, w: 64, h: 64, d: 1 },
        ..Default::default()
    })
    .map_err(|e| format!("transfer_write: {e:#x}"))?;
    println!("transfer_write         : ok");
    b.flush(1);
    println!("flush (post)           : ok");
    match retired.first() {
        Some(f) => println!("fence round trip       : retired id {} in {:?}", f.fence_id, t0.elapsed()),
        None => return Err("fence 1 never retired within 5 s".into()),
    }
    b.detach_backing(1).ok();
    b.resource_unref(1).ok();
    b.ctx_destroy(1).ok();
    drop(pixels);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsigned_file_is_rejected() {
        let p = std::env::temp_dir().join(format!("sarvadrishti-unsigned-{}.dll", std::process::id()));
        std::fs::write(&p, b"MZ not really a dll").unwrap();
        let r = verify_signed(&p, "Google LLC");
        let _ = std::fs::remove_file(&p);
        assert!(r.is_err(), "{r:?}");
    }

    /// Real SDK DLL: original passes, a one-byte-tampered copy fails. Skips if SDK absent.
    #[test]
    fn guest_api_level_parsing() {
        assert_eq!(parse_guest_api_level("33"), Ok(33));
        assert_eq!(parse_guest_api_level(" 30 "), Ok(30));
        // host ka `<= 19` / unset (-1) path hi Chrome todta hai: wo values kabhi na jayein
        assert!(parse_guest_api_level("-1").is_err());
        assert!(parse_guest_api_level("19").is_err());
        assert!(parse_guest_api_level("37").is_err());
        assert!(parse_guest_api_level("abc").is_err());
        assert!(DEFAULT_GUEST_API_LEVEL > 19);
    }

    #[test]
    fn google_signature_ok_and_tamper_detected() {
        let Some(dir) = default_lib_dir() else {
            eprintln!("skip: emulator lib64 not found");
            return;
        };
        let orig = dir.join("libandroid-emu-base-logging.dll");
        verify_signed(&orig, "Google LLC").unwrap();
        assert!(verify_signed(&orig, "Someone Else").is_err());
        let mut bytes = std::fs::read(&orig).unwrap();
        let mid = bytes.len() / 2;
        bytes[mid] ^= 0xFF;
        let p = std::env::temp_dir().join(format!("sarvadrishti-tampered-{}.dll", std::process::id()));
        std::fs::write(&p, &bytes).unwrap();
        let r = verify_signed(&p, "Google LLC");
        let _ = std::fs::remove_file(&p);
        assert!(r.is_err(), "tampered copy accepted: {r:?}");
    }
}
