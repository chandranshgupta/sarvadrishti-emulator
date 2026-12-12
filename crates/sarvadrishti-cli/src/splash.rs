//! Boot overlay ki animation ka geometry (pure: time -> shapes). Drawing `window.rs` + `gdip.rs` me.
//!
//! Idea: "सर्वदृष्टि" = sab kuch dekhne wali nazar. Logo ke chaaron taraf scanning arcs ghoomte hain,
//! ek pulse bahar failta hai, chhote dots orbit karte hain. Android ready hone par sab bahar phailkar
//! gayab (burst). Koi jhootha progress percent nahi: animation indeterminate hai, aur text sirf asli
//! boot stage batata hai.

pub const BURST_MS: u64 = 450;
/// Overlay kabhi itne se zyada nahi rukega (guest atak jaye to user phone dekh sake).
pub const MAX_SHOW_MS: u64 = 240_000;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Arc {
    pub radius: f32,
    pub start_deg: f32,
    pub sweep_deg: f32,
    /// 0..=255
    pub alpha: u8,
    pub width: f32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Frame {
    pub arcs: Vec<Arc>,
    /// Faint poore gol rings: (radius, alpha).
    pub rings: Vec<(f32, u8)>,
    /// Bahar failta pulse: (radius, alpha).
    pub pulse: Option<(f32, u8)>,
    /// Orbit karte dots: (dx, dy, alpha) center se.
    pub dots: Vec<(f32, f32, u8)>,
    /// Logo ka scale (saans lene jaisa).
    pub mark_scale: f32,
    /// Burst ka progress 0..=1 (None = abhi chal raha hai).
    pub burst: Option<f32>,
}

fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

fn fade(alpha: f32, k: f32) -> u8 {
    (alpha * k).clamp(0.0, 255.0) as u8
}

/// `ms` = overlay dikhne se ab tak; `ready_ms` = Android ready hone ka waqt (same clock).
pub fn frame(ms: u64, ready_ms: Option<u64>) -> Frame {
    let t = ms as f32 / 1000.0;
    let burst = ready_ms.map(|r| (ms.saturating_sub(r) as f32 / BURST_MS as f32).clamp(0.0, 1.0));
    let (grow, keep) = match burst {
        Some(b) => (1.0 + 0.7 * ease_out(b), 1.0 - b),
        None => (1.0, 1.0),
    };
    let mut arcs = vec![
        Arc { radius: 74.0 * grow, start_deg: (t * 180.0) % 360.0, sweep_deg: 100.0, alpha: fade(235.0, keep), width: 3.0 },
        Arc { radius: 94.0 * grow, start_deg: 360.0 - (t * 120.0) % 360.0, sweep_deg: 60.0, alpha: fade(190.0, keep), width: 2.5 },
        Arc { radius: 114.0 * grow, start_deg: (t * 70.0) % 360.0, sweep_deg: 40.0, alpha: fade(140.0, keep), width: 2.0 },
        Arc { radius: 114.0 * grow, start_deg: ((t * 70.0) + 180.0) % 360.0, sweep_deg: 40.0, alpha: fade(140.0, keep), width: 2.0 },
    ];
    arcs.retain(|a| a.alpha > 0);
    let rings = [74.0f32, 94.0, 114.0].iter().map(|r| (r * grow, fade(30.0, keep))).filter(|r| r.1 > 0).collect();
    // Har 1.8 s me ek pulse: radius 60 -> 150, alpha 150 -> 0.
    let pulse = if burst.is_none() {
        let p = (t % 1.8) / 1.8;
        Some((60.0 + 90.0 * ease_out(p), fade(150.0, 1.0 - p)))
    } else {
        None
    };
    let dots = (0..6)
        .map(|i| {
            let a = (i as f32 * 60.0 + t * (22.0 + i as f32 * 5.0)).to_radians();
            let r = (132.0 + 8.0 * (t * 1.3 + i as f32).sin()) * grow;
            (r * a.cos(), r * a.sin(), fade(140.0, keep))
        })
        .filter(|d| d.2 > 0)
        .collect();
    Frame { arcs, rings, pulse, dots, mark_scale: 1.0 + 0.04 * (t * 2.2).sin(), burst }
}

/// Asli boot stage ka text. `phase`: 0 kernel, 1 Android shuru, 2 renderer juda.
pub fn stage_label(phase: u8, ready: bool) -> &'static str {
    match (phase, ready) {
        (_, true) => "Ready",
        (0, _) => "Waking the phone",
        (1, _) => "Starting Android",
        _ => "Loading your home screen",
    }
}

/// Overlay abhi dikhna chahiye? Ready ke baad burst tak, ya MAX_SHOW_MS tak, jo pehle.
pub fn visible(ms: u64, ready_ms: Option<u64>) -> bool {
    if ms >= MAX_SHOW_MS {
        return false;
    }
    match ready_ms {
        Some(r) => ms < r + BURST_MS,
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arcs_rotate_over_time_in_opposite_directions() {
        let (a, b) = (frame(0, None), frame(500, None));
        assert_ne!(a.arcs[0].start_deg, b.arcs[0].start_deg);
        let d0 = b.arcs[0].start_deg - a.arcs[0].start_deg;
        let d1 = b.arcs[1].start_deg - a.arcs[1].start_deg;
        assert!(d0 > 0.0 && d1 < 0.0, "pehla clockwise, doosra ulta: {d0} {d1}");
    }

    #[test]
    fn frames_are_deterministic_and_bounded() {
        for ms in (0..20_000).step_by(37) {
            let f = frame(ms, None);
            assert_eq!(f, frame(ms, None));
            assert!(f.arcs.iter().all(|a| a.radius > 0.0 && a.start_deg >= 0.0 && a.start_deg < 360.0 + 1.0));
            assert!(f.mark_scale > 0.9 && f.mark_scale < 1.1);
            assert!(f.pulse.is_some() && f.burst.is_none());
        }
    }

    #[test]
    fn burst_expands_and_fades_to_nothing() {
        let start = frame(1000, Some(1000));
        let mid = frame(1000 + BURST_MS / 2, Some(1000));
        let end = frame(1000 + BURST_MS, Some(1000));
        assert!(mid.arcs[0].radius > start.arcs[0].radius);
        assert!(mid.arcs[0].alpha < start.arcs[0].alpha);
        assert!(end.arcs.is_empty() && end.dots.is_empty() && end.rings.is_empty(), "burst ke end par kuch nahi bachta");
        assert_eq!(end.burst, Some(1.0));
        assert!(mid.pulse.is_none(), "burst me naya pulse nahi");
    }

    #[test]
    fn overlay_stays_until_ready_then_leaves_after_the_burst_and_never_forever() {
        assert!(visible(10_000, None));
        assert!(visible(10_000, Some(10_000)));
        assert!(visible(10_000 + BURST_MS - 1, Some(10_000)));
        assert!(!visible(10_000 + BURST_MS, Some(10_000)));
        assert!(!visible(MAX_SHOW_MS, None), "guest atke to bhi user phone dekh sake");
    }

    #[test]
    fn stage_text_follows_real_phases_and_never_shows_a_percentage() {
        assert_eq!(stage_label(0, false), "Waking the phone");
        assert_eq!(stage_label(1, false), "Starting Android");
        assert_eq!(stage_label(2, false), "Loading your home screen");
        assert_eq!(stage_label(2, true), "Ready");
        for p in 0..3 {
            assert!(!stage_label(p, false).contains('%'));
        }
    }
}
