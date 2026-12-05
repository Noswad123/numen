//! Pure software conversion and logical-coordinate helpers, also testable with rustc.
use crate::raster::RasterSpec;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Mutex,
    time::{Duration, Instant},
};

/// Only an explicit all request may broaden a subset. At capacity, discard the
/// oldest request, never reinterpret targeted requests as all.
#[derive(Default)]
pub struct Reveals(Mutex<VecDeque<Option<Vec<String>>>>);
impl Reveals {
    pub fn post(&self, ids: Option<Vec<String>>) {
        if ids.as_ref().is_some_and(|ids| ids.len() > 16) {
            return;
        }
        let mut pending = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if pending.iter().any(Option::is_none) {
            return;
        }
        if ids.is_none() {
            pending.clear();
        } else if pending.len() == 32 {
            pending.pop_front();
        }
        pending.push_back(ids);
    }
    pub fn take(&self) -> Option<Option<BTreeSet<String>>> {
        let requests = std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()));
        if requests.is_empty() {
            None
        } else if requests.iter().any(Option::is_none) {
            Some(None)
        } else {
            Some(Some(requests.into_iter().flatten().flatten().collect()))
        }
    }
}

#[derive(Default)]
pub struct CloseRequest {
    pub retry_at: Option<Instant>,
    submitted: bool,
}
impl CloseRequest {
    pub fn request(&mut self, now: Instant) {
        if !self.submitted && self.retry_at.is_none() {
            self.retry_at = Some(now);
        }
    }
    pub fn retry(&mut self, now: Instant, submit: impl FnOnce() -> bool) {
        if self.retry_at.is_some_and(|at| now >= at) {
            self.submitted = submit();
            self.retry_at = (!self.submitted).then_some(now + Duration::from_millis(100));
        }
    }
}

pub fn clamp_origin(
    origin: (i32, i32),
    output: Option<(i32, i32)>,
    sprite: (u32, u32),
) -> (i32, i32) {
    let (w, h) = output.unwrap_or((i32::MAX, i32::MAX));
    let bound = |extent: i32, size: u32| {
        extent
            .saturating_sub(size.min(i32::MAX as u32) as i32)
            .max(0)
    };
    (
        origin.0.clamp(0, bound(w, sprite.0)),
        origin.1.clamp(0, bound(h, sprite.1)),
    )
}

pub fn initial_origin(output: Option<(i32, i32)>, sprite: (u32, u32), index: usize) -> (i32, i32) {
    let stagger = (index % 8) as i32 * 36;
    output.map_or((24 + stagger, 24 + stagger), |(w, h)| {
        (
            w.saturating_sub(sprite.0.min(i32::MAX as u32) as i32)
                .saturating_sub(32 + stagger)
                .max(0),
            h.saturating_sub(sprite.1.min(i32::MAX as u32) as i32)
                .saturating_sub(32 + stagger)
                .max(0),
        )
    })
}

pub fn framebuffer_fits((width, height): (u32, u32)) -> bool {
    width > 0
        && height > 0
        && width <= 8192
        && height <= 8192
        && u64::from(width) * u64::from(height) <= 16 * 1024 * 1024
}

/// Immutable emergency cursor when neither cursor-shape nor an installed theme works.
pub fn fallback_cursor() -> Vec<u8> {
    let mut rgba = vec![0; 16 * 24 * 4];
    for y in 0..20 {
        for x in 0..=y.min(12) / 2 {
            let edge = x == 0 || x == y.min(12) / 2 || y == 19;
            let color = if edge { 0 } else { 255 };
            rgba[(y * 16 + x) * 4..(y * 16 + x + 1) * 4]
                .copy_from_slice(&[color, color, color, 255]);
        }
    }
    rgba
}

pub fn write_argb(rgba: &[u8], canvas: &mut [u8], opaque: bool) {
    for (src, dst) in rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(canvas.as_chunks_mut::<4>().0)
    {
        let alpha = u32::from(src[3]);
        let channel = |c: u8| (u32::from(c) * alpha + 127) / 255;
        let argb = ((if opaque { 255 } else { alpha }) << 24)
            | (channel(src[0]) << 16)
            | (channel(src[1]) << 8)
            | channel(src[2]);
        dst.copy_from_slice(&argb.to_ne_bytes());
    }
}

/// Project actual nonzero framebuffer alpha to logical cells, then merge equal
/// horizontal runs vertically. Diagnostic black fill is deliberately excluded.
pub fn input_rectangles(rgba: &[u8], raster: RasterSpec) -> Vec<(i32, i32, i32, i32)> {
    let physical = raster.physical_size();
    if u64::from(physical.0) * u64::from(physical.1) * 4 != rgba.len() as u64 {
        return Vec::new();
    }
    let (width, height) = raster.logical_size();
    let mut result: Vec<(i32, i32, i32, i32)> = Vec::new();
    let mut previous: BTreeMap<(u32, u32), usize> = BTreeMap::new();
    for y in 0..height {
        let filled = |x: u32| {
            let (px, py, w, h) = raster.covering_buffer_rect((x, y, 1, 1));
            (py..py + h).any(|py| {
                (px..px + w)
                    .any(|px| rgba[(py as usize * physical.0 as usize + px as usize) * 4 + 3] != 0)
            })
        };
        let mut current = BTreeMap::new();
        let mut x = 0;
        while x < width {
            if !filled(x) {
                x += 1;
                continue;
            }
            let start = x;
            while x < width && filled(x) {
                x += 1;
            }
            let key = (start, x - start);
            let index = if let Some(&index) = previous.get(&key) {
                result[index].3 += 1;
                index
            } else {
                result.push((start as i32, y as i32, (x - start) as i32, 1));
                result.len() - 1
            };
            current.insert(key, index);
        }
        previous = current;
    }
    result
}

#[derive(Default)]
pub struct Gesture {
    owner: Option<u32>,
    start: Option<(f64, f64)>,
    origin: (i32, i32),
    dragging: bool,
}
impl Gesture {
    pub fn held(&self) -> bool {
        self.owner.is_some()
    }
    pub fn owns_pointer(&self, pointer: u32) -> bool {
        self.owner == Some(pointer)
    }
    pub fn is_dragging(&self) -> bool {
        self.dragging
    }
    pub fn press(&mut self, pointer: u32, local: (f64, f64), origin: (i32, i32)) {
        if self.owner.is_some() {
            return;
        }
        if !local.0.is_finite() || !local.1.is_finite() {
            return;
        }
        self.owner = Some(pointer);
        self.origin = origin;
        self.start = Some((local.0 + f64::from(origin.0), local.1 + f64::from(origin.1)));
        self.dragging = false;
    }
    pub fn moved(
        &mut self,
        pointer: u32,
        local: (f64, f64),
        current_origin: (i32, i32),
    ) -> Option<(i32, i32)> {
        if self.owner != Some(pointer) {
            return None;
        }
        let start = self.start?;
        let dx = local.0 + f64::from(current_origin.0) - start.0;
        let dy = local.1 + f64::from(current_origin.1) - start.1;
        if !dx.is_finite() || !dy.is_finite() {
            *self = Self::default();
            return None;
        }
        self.dragging |= dx.hypot(dy) >= 5.0;
        self.dragging.then(|| {
            (
                (f64::from(self.origin.0) + dx).round().max(0.0) as i32,
                (f64::from(self.origin.1) + dy).round().max(0.0) as i32,
            )
        })
    }
    pub fn cancel(&mut self, pointer: u32) {
        if self.owner == Some(pointer) {
            *self = Self::default();
        }
    }
    pub fn release(&mut self, pointer: u32) -> bool {
        if self.owner != Some(pointer) {
            return false;
        }
        let click = self.start.is_some() && !self.dragging;
        *self = Self::default();
        click
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maximum_valid_scene_geometry_fits_outputs_one_through_eight_without_resizing() {
        use crate::raster::{Density, RasterMode};
        let sprite = (1536, 1664);
        let bubble = (1536, 576);
        for output_scale in 1..=8 {
            for size in [sprite, bubble] {
                let raster = RasterSpec::fit(
                    size,
                    Density::from_integer(output_scale),
                    RasterMode::IntegerBufferScale,
                )
                .unwrap();
                assert!(framebuffer_fits(raster.physical_size()));
                assert_eq!(raster.logical_size(), size);
                assert!(raster.density().as_f64() >= 1.0);
                assert!(raster.density().as_f64() <= f64::from(output_scale));
            }
        }
        let plan = |size| {
            RasterSpec::fit(
                size,
                Density::from_integer(8),
                RasterMode::IntegerBufferScale,
            )
        };
        assert_eq!(plan(sprite).unwrap().density().as_f64(), 2.0);
        assert!(
            plan(bubble).unwrap().density().as_f64() > 2.0,
            "large sprite must not degrade the bubble raster"
        );
        assert_eq!(plan((4096, 4096)).unwrap().density(), Density::ONE);
        assert!(plan((8193, 1)).is_none());
    }

    #[test]
    fn emergency_cursor_has_visible_opaque_ink_and_transparent_padding() {
        let cursor = fallback_cursor();
        assert_eq!(cursor.len(), 16 * 24 * 4);
        assert_eq!(&cursor[..4], &[0, 0, 0, 255]);
        assert!(
            cursor
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel == &[255; 4])
        );
        assert_eq!(&cursor[cursor.len() - 4..], &[0; 4]);
    }

    #[test]
    fn reveal_subsets_remain_targeted_on_overflow_and_explicit_all_dominates() {
        let queue = Reveals::default();
        for n in 0..32 {
            queue.post(Some(vec![format!("id-{n}")]));
        }
        let ids = queue.take().unwrap().unwrap();
        assert_eq!(ids.len(), 32);
        assert!(ids.contains("id-0") && ids.contains("id-31"));
        queue.post(Some(vec!["first".into()]));
        queue.post(None);
        queue.post(Some(vec!["last".into()]));
        assert_eq!(queue.take(), Some(None));
        assert_eq!(queue.take(), None);
        for n in 0..513 {
            queue.post(Some(vec![format!("id-{n}")]));
        }
        let ids = queue.take().unwrap().unwrap();
        assert_eq!(ids.len(), 32);
        assert!(ids.contains("id-481") && ids.contains("id-512"));
        assert!(!ids.contains("id-480"));
    }

    #[test]
    fn oversized_reveal_requests_do_not_mutate_pending_requests() {
        let queue = Reveals::default();
        queue.post(Some(vec!["kept".into()]));
        queue.post(Some((0..17).map(|i| i.to_string()).collect()));
        assert_eq!(queue.take(), Some(Some(BTreeSet::from(["kept".into()]))));
        queue.post(Some(vec!["bad".into(); 17]));
        assert_eq!(queue.take(), None);
        for n in 0..33 {
            queue.post(Some((0..16).map(|i| format!("{n}-{i}")).collect()));
        }
        let ids = queue.take().unwrap().unwrap();
        assert_eq!(ids.len(), 512);
        assert!(!ids.contains("0-0") && ids.contains("32-15"));
    }

    #[test]
    fn close_retries_only_after_backoff_and_stops_on_queue_acceptance() {
        let now = Instant::now();
        let mut pending = CloseRequest::default();
        pending.request(now);
        pending.retry(now, || false);
        assert_eq!(pending.retry_at, Some(now + Duration::from_millis(100)));
        pending.request(now);
        pending.retry(now + Duration::from_millis(99), || {
            panic!("retried too soon")
        });
        pending.retry(now + Duration::from_millis(100), || true);
        assert_eq!(pending.retry_at, None);
        pending.request(now + Duration::from_secs(1));
        pending.retry(now + Duration::from_secs(1), || {
            panic!("resubmitted accepted close")
        });
    }

    #[test]
    fn premultiplied_argb_is_native_endian_and_opaque_keeps_artwork_alpha() {
        let rgba = [255, 128, 64, 128, 99, 88, 77, 0];
        let mut bytes = [0; 8];
        write_argb(&rgba, &mut bytes, false);
        assert_eq!(&bytes[..4], &0x8080_4020u32.to_ne_bytes());
        assert_eq!(&bytes[4..], &[0; 4]);
        write_argb(&rgba, &mut bytes, true);
        assert_eq!(&bytes[..4], &0xff80_4020u32.to_ne_bytes());
        assert_eq!(&bytes[4..], &0xff00_0000u32.to_ne_bytes());
    }

    #[test]
    fn alpha_projection_and_vertical_run_merging() {
        let mut rgba = vec![0; 8 * 6 * 4];
        for (x, y) in [(2, 0), (3, 3), (6, 4)] {
            rgba[(y * 8 + x) * 4 + 3] = 1;
        }
        assert_eq!(
            input_rectangles(&rgba, RasterSpec::from_sizes((4, 3), (8, 6)).unwrap()),
            vec![(1, 0, 1, 2), (3, 2, 1, 1)]
        );
        let raster = RasterSpec::from_sizes((4, 3), (8, 6)).unwrap();
        let before = input_rectangles(&rgba, raster);
        let mut diagnostic = vec![0; rgba.len()];
        write_argb(&rgba, &mut diagnostic, true);
        assert_eq!(input_rectangles(&rgba, raster), before);
        assert!(
            input_rectangles(&[0; 64], RasterSpec::from_sizes((4, 4), (4, 4)).unwrap()).is_empty()
        );
    }

    #[test]
    fn input_rectangles_exactly_cover_logical_alpha_at_integer_scales() {
        for scale in 1..=3 {
            let physical = (3 * scale, 3 * scale);
            for mask in 0u32..512 {
                let mut rgba = vec![0; (physical.0 * physical.1 * 4) as usize];
                for cell in 0..9 {
                    if mask & (1 << cell) != 0 {
                        let x = cell % 3 * scale + scale - 1;
                        let y = cell / 3 * scale + scale - 1;
                        rgba[((y * physical.0 + x) * 4 + 3) as usize] = 1;
                    }
                }
                let rectangles =
                    input_rectangles(&rgba, RasterSpec::from_sizes((3, 3), physical).unwrap());
                for cell in 0..9 {
                    let (x, y) = (cell % 3, cell / 3);
                    let coverage = rectangles
                        .iter()
                        .filter(|&&(rx, ry, w, h)| x >= rx && x < rx + w && y >= ry && y < ry + h)
                        .count();
                    assert_eq!(coverage, usize::from(mask & (1 << cell) != 0));
                }
            }
        }
        assert!(input_rectangles(&[], RasterSpec::from_sizes((1, 1), (1, 1)).unwrap()).is_empty());
    }

    #[test]
    fn fractional_alpha_matches_independent_rational_overlap_oracle() {
        use crate::raster::{Density, RasterMode};

        for logical in [(7, 5), (101, 79)] {
            for units in [120, 150, 180, 210, 240] {
                let raster = RasterSpec::fit(
                    logical,
                    Density::from_preferred_scale(units).unwrap(),
                    RasterMode::ViewportDestination,
                )
                .unwrap();
                let (pw, ph) = raster.physical_size();
                // Include edge pixels, low alpha, and a sparse asymmetric interior.
                let pixels: Vec<_> = (0..ph)
                    .flat_map(|py| (0..pw).map(move |px| (px, py)))
                    .filter(|&(px, py)| {
                        (px * 13 + py * 7) % 211 == 0 || (px == pw - 1 && py == ph - 1)
                    })
                    .collect();
                let mut rgba = vec![0; (pw * ph * 4) as usize];
                for &(px, py) in &pixels {
                    rgba[((py * pw + px) * 4 + 3) as usize] = 1;
                }
                let rects = input_rectangles(&rgba, raster);
                for y in 0..logical.1 {
                    for x in 0..logical.0 {
                        // Strict inequalities exclude boundary-only contact.
                        // This oracle uses no raster projection helpers.
                        let expected = pixels.iter().any(|&(px, py)| {
                            u64::from(px) * u64::from(logical.0) < u64::from(x + 1) * u64::from(pw)
                                && u64::from(px + 1) * u64::from(logical.0)
                                    > u64::from(x) * u64::from(pw)
                                && u64::from(py) * u64::from(logical.1)
                                    < u64::from(y + 1) * u64::from(ph)
                                && u64::from(py + 1) * u64::from(logical.1)
                                    > u64::from(y) * u64::from(ph)
                        });
                        let coverage = rects
                            .iter()
                            .filter(|&&(rx, ry, w, h)| {
                                x as i32 >= rx
                                    && (x as i32) < rx + w
                                    && y as i32 >= ry
                                    && (y as i32) < ry + h
                            })
                            .count();
                        assert_eq!(
                            coverage,
                            usize::from(expected),
                            "{logical:?} {units} ({x}, {y})"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn drag_uses_moving_origin_and_five_logical_pixel_threshold() {
        let mut gesture = Gesture::default();
        gesture.press(1, (10.0, 12.0), (100, 200));
        assert!(gesture.held());
        assert!(!gesture.is_dragging());
        assert_eq!(gesture.moved(1, (14.0, 12.0), (100, 200)), None);
        assert_eq!(gesture.moved(1, (15.0, 12.0), (100, 200)), Some((105, 200)));
        assert_eq!(gesture.moved(1, (10.0, 12.0), (105, 200)), Some((105, 200)));
        assert_eq!(gesture.moved(1, (13.0, 14.0), (105, 200)), Some((108, 202)));
        assert!(!gesture.release(1));
        assert!(!gesture.held());
        gesture.press(1, (10.0, 12.0), (100, 200));
        assert!(gesture.release(1));
    }

    // These model client-side committed coordinates, not compositor confirmation
    // or physical pointer/compositor event ordering.
    #[test]
    fn repeated_motion_before_presentation_does_not_accumulate_pending_origin() {
        let mut gesture = Gesture::default();
        let mut committed_origin = (100, 200);
        gesture.press(1, (10.0, 12.0), committed_origin);
        for (local, expected) in [
            ((16.0, 14.0), (106, 202)),
            ((19.0, 16.0), (109, 204)),
            ((19.0, 16.0), (109, 204)),
            ((22.0, 18.0), (112, 206)),
        ] {
            let pending_origin = gesture.moved(1, local, committed_origin).unwrap();
            assert_eq!(pending_origin, expected);
            assert_eq!(committed_origin, (100, 200));
        }
        // Only a modeled successful presentation advances the coordinate basis.
        committed_origin = (112, 206);
        assert_eq!(
            gesture.moved(1, (10.0, 12.0), committed_origin),
            Some((112, 206))
        );
        assert_eq!(
            gesture.moved(1, (13.0, 14.0), committed_origin),
            Some((115, 208))
        );
        assert!(!gesture.release(1));
    }

    #[test]
    fn drag_reverses_from_actual_clamped_committed_origin() {
        let mut gesture = Gesture::default();
        let output = Some((200, 160));
        let sprite = (40, 40);
        let mut committed_origin = (150, 110);
        gesture.press(1, (10.0, 10.0), committed_origin);
        let requested = gesture.moved(1, (40.0, 40.0), committed_origin).unwrap();
        assert_eq!(requested, (180, 140));
        let pending_origin = clamp_origin(requested, output, sprite);
        assert_eq!(pending_origin, (160, 120));
        // Motion before presentation still uses the old committed coordinates.
        assert_eq!(
            clamp_origin(
                gesture.moved(1, (35.0, 35.0), committed_origin).unwrap(),
                output,
                sprite,
            ),
            pending_origin
        );
        committed_origin = pending_origin;
        assert_eq!(
            clamp_origin(
                gesture.moved(1, (5.0, 5.0), committed_origin).unwrap(),
                output,
                sprite,
            ),
            (155, 115)
        );
        let requested = gesture
            .moved(1, (-200.0, -200.0), committed_origin)
            .unwrap();
        committed_origin = clamp_origin(requested, output, sprite);
        assert_eq!(committed_origin, (0, 0));
        assert_eq!(
            clamp_origin(
                gesture.moved(1, (15.0, 15.0), committed_origin).unwrap(),
                output,
                sprite,
            ),
            (5, 5)
        );
        assert!(!gesture.release(1));
    }

    #[test]
    fn geometry_change_cancellation_prevents_release_click_or_reveal() {
        for drag in [false, true] {
            let mut gesture = Gesture::default();
            gesture.press(1, (10.0, 10.0), (100, 100));
            if drag {
                assert_eq!(gesture.moved(1, (20.0, 20.0), (100, 100)), Some((110, 110)));
            }
            // Native geometry changes discard the gesture before using new geometry.
            gesture = Gesture::default();
            assert_eq!(gesture.moved(1, (20.0, 20.0), (50, 50)), None);
            assert!(
                !gesture.release(1),
                "cancelled release must not request reveal"
            );
            gesture.press(1, (10.0, 10.0), (50, 50));
            gesture.cancel(1);
            assert!(!gesture.release(1));
        }
    }

    #[test]
    fn wrong_seat_release_does_not_consume_owner_click() {
        let mut gesture = Gesture::default();
        gesture.press(1, (10.0, 10.0), (100, 100));
        assert!(!gesture.release(2));
        assert_eq!(gesture.moved(1, (13.0, 10.0), (100, 100)), None);
        assert!(gesture.release(1));
        assert!(!gesture.release(1));
    }

    #[test]
    fn other_seats_cannot_hijack_release_or_cancel_a_drag() {
        let mut gesture = Gesture::default();
        gesture.press(1, (10.0, 10.0), (100, 100));
        gesture.press(2, (500.0, 500.0), (0, 0));
        assert_eq!(gesture.moved(2, (600.0, 600.0), (0, 0)), None);
        assert!(!gesture.release(2));
        gesture.cancel(2);
        assert_eq!(gesture.moved(1, (16.0, 10.0), (100, 100)), Some((106, 100)));
        gesture.cancel(1);
        assert_eq!(gesture.moved(1, (20.0, 10.0), (100, 100)), None);
        assert!(!gesture.release(1));
    }

    #[test]
    fn invalid_coordinates_never_start_a_click_or_survive_motion() {
        for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut gesture = Gesture::default();
            gesture.press(1, (invalid, 1.0), (0, 0));
            assert!(!gesture.release(1));
            gesture.press(1, (1.0, 1.0), (0, 0));
            assert_eq!(gesture.moved(1, (1.0, invalid), (0, 0)), None);
            assert!(!gesture.release(1));
        }
    }

    #[test]
    fn geometry_clamps_to_outputs_and_handles_oversize_or_invalid_dimensions() {
        assert_eq!(
            clamp_origin((-1, 1000), Some((1920, 1080)), (144, 156)),
            (0, 924)
        );
        assert_eq!(clamp_origin((100, 100), Some((40, 40)), (144, 156)), (0, 0));
        assert_eq!(
            clamp_origin(
                (i32::MAX, i32::MAX),
                Some((i32::MIN, 0)),
                (u32::MAX, u32::MAX)
            ),
            (0, 0)
        );
        assert_eq!(
            initial_origin(Some((i32::MIN, i32::MIN)), (u32::MAX, u32::MAX), 0),
            (0, 0)
        );
        let raster = RasterSpec::from_sizes((4, 4), (4, 4)).unwrap();
        assert!(input_rectangles(&[0; 63], raster).is_empty());
        assert!(input_rectangles(&[0; 65], raster).is_empty());
    }

    #[test]
    fn bottom_right_placement_staggers_and_bounds_small_outputs() {
        assert_eq!(
            initial_origin(Some((1920, 1080)), (144, 156), 0),
            (1744, 892)
        );
        assert_eq!(
            initial_origin(Some((1920, 1080)), (144, 156), 1),
            (1708, 856)
        );
        assert_eq!(initial_origin(Some((40, 40)), (144, 156), 0), (0, 0));
    }
}
