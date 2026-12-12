//! GDI+ ka chhota (flat API) wrapper: anti-aliased arcs/circles. Koi crate nahi, sirf `gdiplus.dll`.
//! Sirf boot overlay ke liye; saari calls ek hi UI thread se hoti hain.

use std::ffi::c_void;

#[repr(C)]
struct StartupInput {
    version: u32,
    debug_callback: *mut c_void,
    suppress_background_thread: i32,
    suppress_external_codecs: i32,
}

#[link(name = "gdiplus")]
extern "system" {
    fn GdiplusStartup(token: *mut usize, input: *const StartupInput, output: *mut c_void) -> i32;
    fn GdipCreateFromHDC(hdc: *mut c_void, graphics: *mut *mut c_void) -> i32;
    fn GdipDeleteGraphics(graphics: *mut c_void) -> i32;
    fn GdipSetSmoothingMode(graphics: *mut c_void, mode: i32) -> i32;
    fn GdipCreatePen1(argb: u32, width: f32, unit: i32, pen: *mut *mut c_void) -> i32;
    fn GdipDeletePen(pen: *mut c_void) -> i32;
    fn GdipCreateSolidFill(argb: u32, brush: *mut *mut c_void) -> i32;
    fn GdipDeleteBrush(brush: *mut c_void) -> i32;
    fn GdipDrawArc(graphics: *mut c_void, pen: *mut c_void, x: f32, y: f32, w: f32, h: f32, start: f32, sweep: f32) -> i32;
    fn GdipDrawEllipse(graphics: *mut c_void, pen: *mut c_void, x: f32, y: f32, w: f32, h: f32) -> i32;
    fn GdipFillEllipse(graphics: *mut c_void, brush: *mut c_void, x: f32, y: f32, w: f32, h: f32) -> i32;
    fn GdipSetPenStartCap(pen: *mut c_void, cap: i32) -> i32;
    fn GdipSetPenEndCap(pen: *mut c_void, cap: i32) -> i32;
}

/// GDI+ ek baar start (process ki life tak; band nahi karte).
fn ensure_started() -> bool {
    use std::sync::OnceLock;
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| {
        let input = StartupInput { version: 1, debug_callback: std::ptr::null_mut(), suppress_background_thread: 0, suppress_external_codecs: 1 };
        let mut token = 0usize;
        // SAFETY: valid input struct; output null allowed jab background thread suppress nahi.
        unsafe { GdiplusStartup(&mut token, &input, std::ptr::null_mut()) == 0 }
    })
}

pub fn argb(a: u8, r: u8, g: u8, b: u8) -> u32 {
    (a as u32) << 24 | (r as u32) << 16 | (g as u32) << 8 | b as u32
}

/// Ek DC par anti-aliased drawing. Drop = graphics object band.
pub struct Canvas(*mut c_void);

impl Canvas {
    pub fn from_hdc(dc: *mut c_void) -> Option<Canvas> {
        if !ensure_started() {
            return None;
        }
        let mut g = std::ptr::null_mut();
        // SAFETY: dc valid hai (caller WM_PAINT ke andar).
        unsafe {
            if GdipCreateFromHDC(dc, &mut g) != 0 || g.is_null() {
                return None;
            }
            GdipSetSmoothingMode(g, 4 /* SmoothingModeAntiAlias */);
        }
        Some(Canvas(g))
    }

    fn with_pen(&self, color: u32, width: f32, round: bool, f: impl FnOnce(*mut c_void)) {
        let mut pen = std::ptr::null_mut();
        // SAFETY: pen create/delete jodi me; unit 2 = pixel.
        unsafe {
            if GdipCreatePen1(color, width, 2, &mut pen) == 0 && !pen.is_null() {
                if round {
                    GdipSetPenStartCap(pen, 2 /* LineCapRound */);
                    GdipSetPenEndCap(pen, 2);
                }
                f(pen);
                GdipDeletePen(pen);
            }
        }
    }

    /// Center (cx, cy) par radius `r` ka arc, `start`/`sweep` degrees (clockwise, 0 = right).
    pub fn arc(&self, cx: f32, cy: f32, r: f32, start: f32, sweep: f32, color: u32, width: f32) {
        // SAFETY: self.0 valid graphics.
        self.with_pen(color, width, true, |pen| unsafe {
            GdipDrawArc(self.0, pen, cx - r, cy - r, 2.0 * r, 2.0 * r, start, sweep);
        });
    }

    pub fn ring(&self, cx: f32, cy: f32, r: f32, color: u32, width: f32) {
        // SAFETY: as above.
        self.with_pen(color, width, false, |pen| unsafe {
            GdipDrawEllipse(self.0, pen, cx - r, cy - r, 2.0 * r, 2.0 * r);
        });
    }

    pub fn dot(&self, cx: f32, cy: f32, r: f32, color: u32) {
        let mut brush = std::ptr::null_mut();
        // SAFETY: brush create/delete jodi me.
        unsafe {
            if GdipCreateSolidFill(color, &mut brush) == 0 && !brush.is_null() {
                GdipFillEllipse(self.0, brush, cx - r, cy - r, 2.0 * r, 2.0 * r);
                GdipDeleteBrush(brush);
            }
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: graphics humne banaya.
        unsafe {
            GdipDeleteGraphics(self.0);
        }
    }
}
