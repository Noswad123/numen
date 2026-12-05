//! Pointer-only Linux menu. Tracking and painting never mutate familiar state.
use anyhow::{Context as _, Result};

use crate::{
    activity::{AttachmentBinding, FocusTarget},
    context_menu::{self, Action, AttachmentContext, ChatChoice, Entry},
    ipc::{FamiliarTargetSnapshot, RuntimeBinding},
    typography::Typeface,
};

const PAD: u32 = 4;
const ROW: u32 = 30;
const SIZE: (u32, u32) = (320, 338);
const LEFT: u32 = 272;

pub(crate) struct AttachmentMenu {
    pub context: AttachmentContext,
    pub frozen: Option<FrozenAttachment>,
}

impl AttachmentMenu {
    pub fn new(
        id: &str,
        applied: &AttachmentBinding,
        snapshot: Option<FamiliarTargetSnapshot>,
    ) -> Self {
        let (context, frozen) = attachment(id, applied, snapshot);
        Self { context, frozen }
    }
}

pub(crate) struct FrozenAttachment {
    binding: RuntimeBinding,
    choices: Vec<ChatChoice>,
}

/// Only a snapshot of the applied attachment may supply selectable choices.
pub fn attachment(
    id: &str,
    applied: &AttachmentBinding,
    snapshot: Option<FamiliarTargetSnapshot>,
) -> (AttachmentContext, Option<FrozenAttachment>) {
    let Some(snapshot) = snapshot.filter(|s| &s.binding.attachment == applied) else {
        return (
            AttachmentContext {
                current: applied.target.clone(),
                available: false,
                choices: Vec::new(),
            },
            None,
        );
    };
    let choices: Vec<_> = snapshot
        .targets
        .iter()
        .filter(|target| target.claimed_by.as_deref().is_none_or(|owner| owner == id))
        .map(|target| ChatChoice {
            target: FocusTarget::from(&target.selection),
            incarnation: target.incarnation,
            summary: target.selection.summary.clone(),
        })
        .collect();
    (
        AttachmentContext {
            current: applied.target.clone(),
            available: true,
            choices: choices.clone(),
        },
        Some(FrozenAttachment {
            binding: snapshot.binding,
            choices,
        }),
    )
}

impl FrozenAttachment {
    /// A busy fresh read is safe: the submitted runtime binding is still frozen,
    /// and the authoritative queue must validate it when applying the command.
    pub fn queue(
        &self,
        id: &str,
        index: usize,
        applied: &AttachmentBinding,
        fresh: Option<&FamiliarTargetSnapshot>,
        submit: impl FnOnce(&RuntimeBinding, &ChatChoice) -> Result<()>,
    ) -> Result<()> {
        anyhow::ensure!(
            &self.binding.attachment == applied,
            "chat attachment changed"
        );
        let choice = self.choices.get(index).context("chat attachment changed")?;
        anyhow::ensure!(
            fresh.is_none_or(|fresh| {
                fresh.binding == self.binding
                    && fresh.targets.iter().any(|target| {
                        target.incarnation == choice.incarnation
                            && FocusTarget::from(&target.selection) == choice.target
                            && target.claimed_by.as_deref().is_none_or(|owner| owner == id)
                    })
            }),
            "selected chat is no longer available"
        );
        submit(&self.binding, choice)
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum MenuResult {
    None,
    Changed,
    Dismiss,
    Action(Action),
}

struct Page {
    entries: Vec<Entry>,
    offset: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum RowTarget {
    Entry(usize),
    Back,
}

pub(crate) struct Model {
    pages: Vec<Page>,
    viewport: (u32, u32),
    hover: Option<usize>,
    pressed: Option<usize>,
    scroll_delta: f64,
}

impl Model {
    pub fn new(context: crate::context_menu::Context) -> Self {
        Self {
            pages: vec![Page {
                entries: context_menu::entries(context),
                offset: 0,
            }],
            viewport: SIZE,
            hover: None,
            pressed: None,
            scroll_delta: 0.0,
        }
    }

    /// Stable requested size across all pages, in logical pixels.
    pub fn size(&self) -> (u32, u32) {
        SIZE
    }

    #[cfg(test)]
    fn visible_position(&self, matches: impl Fn(RowTarget) -> bool) -> Option<(f64, f64)> {
        self.visible()
            .into_iter()
            .enumerate()
            .find(|(_, target)| self.row(*target).1 && matches(*target))
            .map(|(row, _)| (40.0, f64::from(PAD + ROW * row as u32 + ROW / 2)))
    }

    #[cfg(test)]
    pub fn visible_position_for_action(&self, action: Action) -> Option<(f64, f64)> {
        self.visible_position(|target| match target {
            RowTarget::Entry(index) => matches!(
                &self.pages.last().unwrap().entries[index],
                Entry::Item { action: Some(candidate), .. } if *candidate == action
            ),
            _ => false,
        })
    }

    #[cfg(test)]
    pub fn visible_position_for_submenu(&self, label: &str) -> Option<(f64, f64)> {
        self.visible_position(|target| match target {
            RowTarget::Entry(index) => matches!(
                &self.pages.last().unwrap().entries[index],
                Entry::Submenu { label: candidate, .. } if candidate == label
            ),
            _ => false,
        })
    }

    #[cfg(test)]
    pub fn visible_position_for_navigation(&self, label: &str) -> Option<(f64, f64)> {
        self.visible_position(|target| {
            !matches!(target, RowTarget::Entry(_)) && self.row(target).0 == label
        })
    }

    /// Call on compositor configure before dispatching input or painting.
    pub fn configure(&mut self, size: (u32, u32)) -> bool {
        self.scroll_delta = 0.0;
        let size = (size.0.min(SIZE.0), size.1.min(SIZE.1));
        if size == self.viewport {
            return false;
        }
        self.viewport = size;
        self.hover = None;
        self.pressed = None;
        // Reflow from the beginning instead of retaining an inaccessible tail.
        for page in &mut self.pages {
            page.offset = 0;
        }
        true
    }

    pub fn input_rect(&self) -> (i32, i32, i32, i32) {
        (
            PAD as i32,
            PAD as i32,
            self.viewport.0.saturating_sub(2 * PAD) as i32,
            self.viewport.1.saturating_sub(2 * PAD) as i32,
        )
    }

    fn capacity(&self) -> usize {
        // The root must also fit content plus Back before offering submenus;
        // otherwise a one-row root could enter an entirely unusable child.
        if self.viewport.0 < 96 || self.viewport.1 < 2 * PAD + 2 * ROW {
            return 0;
        }
        ((self.viewport.1 - 2 * PAD) / ROW).min(11) as usize
    }

    fn visible(&self) -> Vec<RowTarget> {
        let capacity = self.capacity();
        if capacity == 0 {
            return Vec::new();
        }
        let page = self.pages.last().unwrap();
        let count = capacity - usize::from(self.pages.len() > 1);
        let end = (page.offset + count).min(page.entries.len());
        let mut rows: Vec<_> = (page.offset..end).map(RowTarget::Entry).collect();
        if self.pages.len() > 1 {
            rows.push(RowTarget::Back);
        }
        rows
    }

    /// Vertical logical pixels, positive toward later entries.
    pub fn scroll(&mut self, delta: f64) -> bool {
        if !delta.is_finite() || delta == 0.0 {
            return false;
        }
        let count = self
            .capacity()
            .saturating_sub(usize::from(self.pages.len() > 1));
        let page = self.pages.last_mut().unwrap();
        let max = page.entries.len().saturating_sub(count);
        if count == 0 || max == 0 {
            self.scroll_delta = 0.0;
            return false;
        }
        // Bound before adding, including huge finite input, so excess motion at
        // either edge cannot delay a subsequent scroll in the other direction.
        self.scroll_delta = (self.scroll_delta + delta).clamp(
            -(page.offset as f64) * f64::from(ROW),
            (max - page.offset) as f64 * f64::from(ROW),
        );
        let steps = (self.scroll_delta / f64::from(ROW)).trunc();
        if steps == 0.0 {
            return false;
        }
        page.offset = (page.offset as f64 + steps) as usize;
        self.scroll_delta -= steps * f64::from(ROW);
        self.hover = None;
        self.pressed = None;
        true
    }

    fn row(&self, target: RowTarget) -> (&str, bool, bool, bool) {
        let page = self.pages.last().unwrap();
        match target {
            RowTarget::Entry(index) => match &page.entries[index] {
                Entry::Item {
                    label,
                    action,
                    enabled,
                    checked,
                    ..
                } => (label, *enabled && action.is_some(), *checked, false),
                Entry::Submenu { label, entries } => (label, !entries.is_empty(), false, true),
                Entry::Separator => ("", false, false, false),
            },
            RowTarget::Back => ("Back", true, false, false),
        }
    }

    fn hit(&self, position: (f64, f64)) -> Option<usize> {
        let (x, y) = position;
        if !x.is_finite()
            || !y.is_finite()
            || x < f64::from(PAD)
            || y < f64::from(PAD)
            || x >= f64::from(self.viewport.0.saturating_sub(PAD))
            || y >= f64::from(self.viewport.1.saturating_sub(PAD))
        {
            return None;
        }
        let index = ((y - f64::from(PAD)) / f64::from(ROW)) as usize;
        self.visible()
            .get(index)
            .filter(|&&target| self.row(target).1)
            .map(|_| index)
    }

    pub fn pointer_motion(&mut self, position: (f64, f64)) -> bool {
        let hover = self.hit(position);
        let changed = hover != self.hover;
        self.hover = hover;
        changed
    }

    pub fn pointer_press(&mut self, button: u32, position: (f64, f64)) {
        if button == LEFT {
            self.pressed = self.hit(position);
        }
    }

    pub fn pointer_release(&mut self, button: u32, position: (f64, f64)) -> MenuResult {
        if button != LEFT {
            return MenuResult::None;
        }
        let pressed = self.pressed.take();
        let Some(index) = pressed.filter(|pressed| Some(*pressed) == self.hit(position)) else {
            return MenuResult::None;
        };
        let target = self.visible()[index];
        match target {
            RowTarget::Back => {
                self.pages.pop();
            }
            RowTarget::Entry(index) => match &self.pages.last().unwrap().entries[index] {
                Entry::Item {
                    action: Some(action),
                    enabled: true,
                    ..
                } => return MenuResult::Action(*action),
                Entry::Submenu { entries, .. } => self.pages.push(Page {
                    entries: entries.clone(),
                    offset: 0,
                }),
                _ => return MenuResult::None,
            },
        }
        self.hover = None;
        self.scroll_delta = 0.0;
        MenuResult::Changed
    }

    /// Straight RGBA, top-left origin. Native owns font loading (including a lazy
    /// Typeface::bundled fallback when bubbles have not loaded a face).
    #[cfg(test)]
    pub fn paint(
        &self,
        typeface: &mut Typeface,
        physical_size: (u32, u32),
        logical_size: (u32, u32),
    ) -> Vec<u8> {
        crate::raster::RasterSpec::from_sizes(logical_size, physical_size)
            .map_or_else(Vec::new, |raster| self.paint_raster(typeface, raster))
    }

    #[cfg(any(target_os = "linux", test))]
    pub fn paint_raster(
        &self,
        typeface: &mut Typeface,
        raster: crate::raster::RasterSpec,
    ) -> Vec<u8> {
        let (pw, ph) = raster.physical_size();
        let logical_size = raster.logical_size();
        let mut pixels = vec![0; pw as usize * ph as usize * 4];
        let project = |(x0, y0, x1, y1): (u32, u32, u32, u32)| {
            let (x, y, w, h) = raster.covering_buffer_rect((x0, y0, x1 - x0, y1 - y0));
            (x, y, x + w, y + h)
        };
        let width = self.viewport.0.min(logical_size.0);
        let height = self.viewport.1.min(logical_size.1);
        if width <= 2 * PAD || height <= 2 * PAD {
            return pixels;
        }
        let panel = (PAD, PAD, width - PAD, height - PAD);
        fill(&mut pixels, pw, project(panel), [29, 32, 39, 255]);
        let mut runs = Vec::new();
        for (index, target) in self.visible().into_iter().enumerate() {
            let top = PAD + index as u32 * ROW;
            let bottom = top + ROW;
            if bottom > panel.3 {
                break;
            }
            let (label, enabled, checked, submenu) = self.row(target);
            if self.hover == Some(index) && enabled {
                fill(
                    &mut pixels,
                    pw,
                    project((panel.0, top, panel.2, bottom)),
                    [55, 68, 89, 255],
                );
            }
            let color = if enabled {
                [236, 239, 245]
            } else {
                [133, 139, 151]
            };
            let clip = (panel.0, top, panel.2, bottom);
            if checked {
                // Geometric marker works even with a face lacking UI symbols.
                fill(
                    &mut pixels,
                    pw,
                    project((11, top + 12, 17, top + 18)),
                    [140, 195, 236, 255],
                );
            }
            let font = if matches!(target, RowTarget::Entry(_)) {
                14.0
            } else {
                12.0
            };
            let px = font;
            let right = panel.2.saturating_sub(22);
            let x = 25;
            let available = right.saturating_sub(x) as f32;
            let mut text = label.to_owned();
            if typeface.measure(&text, px) > available {
                while !text.is_empty() && typeface.measure(&format!("{text}..."), px) > available {
                    text.pop();
                }
                text.push_str("...");
            }
            let metrics = typeface.line_metrics(px);
            let baseline = top as f32
                + (ROW as f32 - (metrics.ascent - metrics.descent)) / 2.0
                + metrics.ascent;
            runs.push((
                text,
                px,
                (x as f32, baseline),
                color,
                (clip.0, clip.1, right, clip.3),
            ));
            if submenu {
                runs.push((
                    ">".into(),
                    px,
                    ((panel.2 - 16) as f32, baseline),
                    color,
                    clip,
                ));
            }
        }
        // Batch each font size to avoid repeatedly invalidating Typeface's raster cache.
        for font in [14.0, 12.0] {
            for (text, px, origin, color, clip) in &runs {
                if *px != font {
                    continue;
                }
                crate::bubble::paint_raster_text(
                    &mut pixels,
                    typeface,
                    raster,
                    1.0,
                    *origin,
                    text,
                    *px,
                    [color[0], color[1], color[2], 255],
                    (
                        clip.0 as f32,
                        clip.1 as f32,
                        (clip.2 - clip.0) as f32,
                        (clip.3 - clip.1) as f32,
                    ),
                );
            }
        }
        // Overflow is uncommon at the root, but long chat lists and constrained
        // outputs must advertise that more actions are available by scrolling.
        let capacity = self.capacity();
        let count = capacity.saturating_sub(usize::from(self.pages.len() > 1));
        let page = self.pages.last().unwrap();
        if count > 0 && page.entries.len() > count {
            let track_top = panel.1 + 2;
            let track_height = count as u32 * ROW - 4;
            let thumb_height = (track_height * count as u32 / page.entries.len() as u32).max(4);
            let thumb_top = track_top
                + (track_height - thumb_height) * page.offset as u32
                    / (page.entries.len() - count) as u32;
            fill(
                &mut pixels,
                pw,
                project((
                    panel.2 - 4,
                    track_top,
                    panel.2 - 2,
                    track_top + track_height,
                )),
                [55, 68, 89, 255],
            );
            fill(
                &mut pixels,
                pw,
                project((
                    panel.2 - 4,
                    thumb_top,
                    panel.2 - 2,
                    thumb_top + thumb_height,
                )),
                [140, 195, 236, 255],
            );
        }
        pixels
    }
}

fn fill(pixels: &mut [u8], width: u32, rect: (u32, u32, u32, u32), color: [u8; 4]) {
    for y in rect.1..rect.3 {
        for x in rect.0..rect.2 {
            let offset = (y as usize * width as usize + x as usize) * 4;
            pixels[offset..offset + 4].copy_from_slice(&color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{context_menu::Context, protocol::FamiliarSettings};

    fn context() -> Context {
        Context {
            paused: false,
            bubbles: true,
            copy_session_id: false,
            open_chat: false,
            navigation: false,
            corner_navigation: false,
            settings: Some(FamiliarSettings::default()),
            preferences: false,
            attachments: None,
            open_familiar: None,
        }
    }

    fn model() -> Model {
        Model::new(context())
    }

    #[test]
    fn fractional_paint_maps_odd_panel_and_preserves_logical_input() {
        use crate::raster::{Density, RasterMode, RasterSpec};
        let mut face = Typeface::bundled().unwrap();
        for units in [120, 150, 180, 210, 240] {
            let mut model = model();
            let logical = (301, 337);
            model.configure(logical);
            let raster = RasterSpec::fit(
                logical,
                Density::from_preferred_scale(units).unwrap(),
                RasterMode::ViewportDestination,
            )
            .unwrap();
            let position = model
                .visible_position_for_action(Action::RevealStatus)
                .unwrap();
            let rect = model.input_rect();
            let rows = model.visible();
            let normal = model.paint_raster(&mut face, raster);
            let (pw, ph) = raster.physical_size();
            let (x0, y0, w, h) =
                raster.covering_buffer_rect((PAD, PAD, logical.0 - 2 * PAD, logical.1 - 2 * PAD));
            let mut ink = 0;
            for y in 0..ph {
                for x in 0..pw {
                    let offset = ((y * pw + x) * 4) as usize;
                    let inside = x >= x0 && x < x0 + w && y >= y0 && y < y0 + h;
                    assert_eq!(normal[offset + 3], if inside { 255 } else { 0 });
                    ink += usize::from(inside && normal[offset..offset + 3] != [29, 32, 39]);
                }
            }
            assert!(ink > 0);
            assert_eq!(model.input_rect(), rect);
            assert_eq!(model.visible(), rows);
            assert_eq!(
                model.visible_position_for_action(Action::RevealStatus),
                Some(position)
            );
            let relative = raster.buffer_to_logical(raster.logical_to_buffer(position));
            assert_eq!(
                click_position(&mut model, relative),
                MenuResult::Action(Action::RevealStatus)
            );
        }
    }

    fn click_position(model: &mut Model, position: (f64, f64)) -> MenuResult {
        model.pointer_press(LEFT, position);
        model.pointer_release(LEFT, position)
    }

    fn find(model: &mut Model, lookup: impl Fn(&Model) -> Option<(f64, f64)>) -> (f64, f64) {
        for _ in 0..1024 {
            if let Some(position) = lookup(model) {
                return position;
            }
            assert!(model.scroll(30.0), "target not reachable");
        }
        panic!("scrolling did not terminate")
    }

    fn open_submenu(model: &mut Model, label: &str) {
        let position = find(model, |model| model.visible_position_for_submenu(label));
        assert_eq!(click_position(model, position), MenuResult::Changed);
    }

    fn click(model: &mut Model, row: usize) -> MenuResult {
        let position = (40.0, f64::from(PAD + ROW * row as u32 + ROW / 2));
        model.pointer_press(LEFT, position);
        model.pointer_release(LEFT, position)
    }

    fn choice(index: usize) -> ChatChoice {
        ChatChoice {
            target: FocusTarget {
                source: "djinn".into(),
                instance: format!("instance-{index}"),
                activity: "chat".into(),
            },
            incarnation: index as u64 + 1,
            summary: Some("Same title".into()),
        }
    }

    fn assert_available(entries: &[Entry]) {
        assert!(!matches!(entries.first(), Some(Entry::Separator)));
        assert!(!matches!(entries.last(), Some(Entry::Separator)));
        assert!(
            !entries
                .windows(2)
                .any(|pair| matches!(pair, [Entry::Separator, Entry::Separator]))
        );
        for entry in entries {
            match entry {
                Entry::Item {
                    enabled, action, ..
                } => assert!(*enabled && action.is_some()),
                Entry::Submenu { entries, .. } => {
                    assert!(!entries.is_empty());
                    assert_available(entries);
                }
                Entry::Separator => {}
            }
        }
    }

    #[test]
    fn typical_linux_root_is_directly_visible_without_navigation_rows() {
        let mut model = Model::new(Context {
            corner_navigation: true,
            open_familiar: Some(true),
            attachments: Some(AttachmentContext {
                current: None,
                available: true,
                choices: vec![choice(0)],
            }),
            ..context()
        });
        assert!(model.pages[0].entries.len() <= 11);
        assert_eq!(
            model.visible(),
            (0..model.pages[0].entries.len())
                .map(RowTarget::Entry)
                .collect::<Vec<_>>()
        );
        assert!(!model.scroll(30.0));
        for label in ["Previous", "Next", "Dismiss", "Back"] {
            assert_eq!(model.visible_position_for_navigation(label), None);
        }
        open_submenu(&mut model, "Settings");
        let labels: Vec<_> = model
            .pages
            .last()
            .unwrap()
            .entries
            .iter()
            .filter_map(|entry| {
                if let Entry::Submenu { label, .. } = entry {
                    Some(label.as_str())
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(
            labels,
            crate::menu::SETTINGS
                .iter()
                .map(|(_, label, _)| *label)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn scrolling_accumulates_clamps_cancels_presses_and_resets() {
        let mut model = model();
        model.configure((180, 98));
        let position = (40.0, 19.0);
        model.pointer_motion(position);
        model.pointer_press(LEFT, position);
        for delta in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0] {
            assert!(!model.scroll(delta));
        }
        for _ in 0..119 {
            assert!(!model.scroll(0.25));
        }
        assert_eq!(model.pages[0].offset, 0);
        assert!(model.scroll(0.25));
        assert_eq!(model.pages[0].offset, 1);
        assert_eq!(model.hover, None);
        assert_eq!(model.pointer_release(LEFT, position), MenuResult::None);
        assert!(model.scroll(f64::MAX));
        assert_eq!(
            model.pages[0].offset,
            model.pages[0].entries.len() - model.capacity()
        );
        assert!(!model.scroll(f64::MAX));
        assert!(model.scroll(-30.0));
        assert!(model.scroll(-f64::MAX));
        assert_eq!(model.pages[0].offset, 0);
        assert!(!model.scroll(-f64::MAX));
        assert!(model.scroll(30.0));
        assert!(!model.scroll(29.0));
        assert!(!model.configure((180, 98)));
        assert!(!model.scroll(1.0));
        model.configure(SIZE);
        assert!(!model.scroll(29.0));
        open_submenu(&mut model, "Settings");
        assert_eq!(model.scroll_delta, 0.0);
        open_submenu(&mut model, crate::menu::SETTINGS[0].1);
        model.scroll_delta = 29.0;
        let back = model.visible_position_for_navigation("Back").unwrap();
        assert_eq!(click_position(&mut model, back), MenuResult::Changed);
        assert_eq!(model.scroll_delta, 0.0);
    }

    #[test]
    fn tiny_outputs_are_inert_until_content_and_back_fit() {
        let mut model = model();
        for height in [38, 67] {
            model.configure((180, height));
            assert!(model.visible().is_empty());
            assert!(!model.scroll(f64::MAX));
            assert_eq!(click(&mut model, 0), MenuResult::None);
            assert_eq!(model.pages.len(), 1);
        }
        model.configure((180, 68));
        open_submenu(&mut model, "Settings");
        assert!(model.visible_position_for_navigation("Back").is_some());
        let back = model.visible_position_for_navigation("Back").unwrap();
        assert_eq!(click_position(&mut model, back), MenuResult::Changed);
        model.configure(SIZE);
        open_submenu(&mut model, "Settings");
        for size in [(0, 0), (95, 338), (320, 37), (320, 67)] {
            model.configure(size);
            assert!(model.visible().is_empty());
            assert!(!model.scroll(f64::MAX));
            assert_eq!(click(&mut model, 0), MenuResult::None);
            assert_eq!(model.pages.last().unwrap().offset, 0);
            assert_eq!(model.scroll_delta, 0.0);
            assert_eq!(model.size(), SIZE);
        }
        model.configure((u32::MAX, u32::MAX));
        assert_eq!(model.viewport, SIZE);
        assert!(!model.visible().is_empty());
    }

    #[test]
    fn root_matches_shared_catalog_exactly_across_contexts() {
        for settings in [
            None,
            Some(FamiliarSettings::default()),
            Some(FamiliarSettings {
                sprite_scale: 0.5 + f64::EPSILON,
                font_size: 13.0,
                bubble_duration: 7.0,
            }),
        ] {
            for attachment_state in 0..5 {
                for features in [false, true] {
                    for capacity in [None, Some(false), Some(true)] {
                        let make_context = || Context {
                            paused: features,
                            bubbles: features,
                            copy_session_id: features,
                            open_chat: features,
                            navigation: features,
                            corner_navigation: !features,
                            settings,
                            preferences: features,
                            attachments: (attachment_state > 0).then(|| AttachmentContext {
                                current: (attachment_state >= 3).then(|| choice(0).target),
                                available: attachment_state % 2 == 1,
                                choices: vec![choice(0)],
                            }),
                            open_familiar: capacity,
                        };
                        let model = Model::new(make_context());
                        assert_available(&model.pages[0].entries);
                        assert_eq!(
                            model.pages[0].entries,
                            context_menu::entries(make_context())
                        );
                        assert!(!model.pages[0].entries.iter().any(|entry| match entry {
                            Entry::Item { label, .. } | Entry::Submenu { label, .. } =>
                                label == "Appearance" || label == "Reveal status",
                            Entry::Separator => false,
                        }));
                    }
                }
            }
        }
    }

    #[test]
    fn linux_and_macos_navigation_contexts_preserve_canonical_tree_and_click_gates() {
        for (navigation, corner_navigation) in
            [(false, false), (false, true), (true, false), (true, true)]
        {
            let make_context = || Context {
                navigation,
                corner_navigation,
                open_familiar: Some(true),
                ..context()
            };
            let macos_catalog = context_menu::entries(make_context());
            let mut linux_model = Model::new(make_context());
            assert_eq!(linux_model.pages[0].entries, macos_catalog);
            let actions: Vec<_> = macos_catalog
                .iter()
                .filter_map(|entry| match entry {
                    Entry::Item { action, .. } => *action,
                    _ => None,
                })
                .collect();
            let mut expected = vec![Action::RevealStatus];
            if navigation {
                expected.push(Action::GoToMouse);
            }
            if corner_navigation {
                expected.push(Action::GoToCorner);
            }
            expected.extend([
                Action::SetPaused(true),
                Action::OpenFamiliar,
                Action::CloseFamiliar,
                Action::QuitNumen,
            ]);
            assert_eq!(actions, expected);
            for (action, enabled) in [
                (Action::GoToMouse, navigation),
                (Action::GoToCorner, corner_navigation),
            ] {
                assert_eq!(
                    linux_model.visible_position_for_action(action).is_some(),
                    enabled
                );
                if enabled {
                    let position = linux_model.visible_position_for_action(action).unwrap();
                    assert_eq!(
                        click_position(&mut linux_model, position),
                        MenuResult::Action(action)
                    );
                }
            }
            assert_eq!(linux_model.pages[0].entries, macos_catalog);
        }
    }

    #[test]
    fn scrolling_root_reaches_every_enabled_entry_and_preserves_separators() {
        for size in [SIZE, (180, 158)] {
            for enabled in [false, true] {
                for capacity in [None, Some(false), Some(true)] {
                    let mut model = Model::new(Context {
                        copy_session_id: enabled,
                        open_chat: enabled,
                        navigation: enabled,
                        corner_navigation: enabled,
                        open_familiar: capacity,
                        attachments: Some(AttachmentContext {
                            current: Some(choice(0).target),
                            available: true,
                            choices: vec![choice(0)],
                        }),
                        ..context()
                    });
                    model.configure(size);
                    let expected = model.pages[0].entries.clone();
                    let mut visited = Vec::new();
                    loop {
                        for (row, target) in model.visible().into_iter().enumerate() {
                            let RowTarget::Entry(index) = target else {
                                continue;
                            };
                            if visited.contains(&index) {
                                continue;
                            }
                            visited.push(index);
                            match &expected[index] {
                                Entry::Item {
                                    action: Some(action),
                                    enabled,
                                    ..
                                } => {
                                    let action = *action;
                                    let enabled = *enabled;
                                    assert_eq!(
                                        model.visible_position_for_action(action).is_some(),
                                        enabled
                                    );
                                    assert_eq!(
                                        click(&mut model, row),
                                        if enabled {
                                            MenuResult::Action(action)
                                        } else {
                                            MenuResult::None
                                        }
                                    );
                                }
                                Entry::Separator => {
                                    assert_eq!(click(&mut model, row), MenuResult::None)
                                }
                                Entry::Submenu { label, .. } => {
                                    let position =
                                        model.visible_position_for_submenu(label).unwrap();
                                    assert_eq!(
                                        click_position(&mut model, position),
                                        MenuResult::Changed
                                    );
                                    let back =
                                        model.visible_position_for_navigation("Back").unwrap();
                                    assert_eq!(
                                        click_position(&mut model, back),
                                        MenuResult::Changed
                                    );
                                }
                                _ => panic!("unexpected root entry"),
                            }
                        }
                        if !model.scroll(model.capacity() as f64 * f64::from(ROW)) {
                            break;
                        }
                    }
                    assert_eq!(visited, (0..expected.len()).collect::<Vec<_>>());
                    assert_eq!(model.pages[0].entries, expected);
                    for label in ["Previous", "Next", "Dismiss", "Back"] {
                        assert_eq!(model.visible_position_for_navigation(label), None);
                    }
                }
            }
        }
    }

    #[test]
    fn settings_and_preferences_follow_context_gates() {
        for settings in [None, Some(FamiliarSettings::default())] {
            for preferences in [false, true] {
                let mut model = Model::new(Context {
                    settings,
                    preferences,
                    ..context()
                });
                if settings.is_none() && !preferences {
                    assert!(!model.pages[0].entries.iter().any(
                        |entry| matches!(entry, Entry::Submenu { label, .. } if label == "Settings")
                    ));
                    continue;
                }
                open_submenu(&mut model, "Settings");
                assert_eq!(
                    model
                        .visible_position_for_action(Action::ForgetPreferences)
                        .is_some(),
                    preferences
                );
                if preferences {
                    let position = model
                        .visible_position_for_action(Action::ForgetPreferences)
                        .unwrap();
                    assert_eq!(
                        click_position(&mut model, position),
                        MenuResult::Action(Action::ForgetPreferences)
                    );
                }
                let fields = &model.pages.last().unwrap().entries;
                assert_eq!(
                    fields
                        .iter()
                        .filter(|entry| matches!(entry, Entry::Submenu { .. }))
                        .count(),
                    if settings.is_some() {
                        crate::menu::SETTINGS.len()
                    } else {
                        0
                    }
                );
            }
        }
    }

    fn visit(model: &mut Model, indices: &mut Vec<usize>) {
        let mut visited = Vec::new();
        loop {
            let rows = model.visible();
            assert!(rows.len() <= 11);
            assert!(rows.len() <= model.capacity());
            for (row, target) in rows.iter().enumerate() {
                if let RowTarget::Entry(index) = *target {
                    if visited.contains(&index) {
                        continue;
                    }
                    visited.push(index);
                    match &model.pages.last().unwrap().entries[index] {
                        Entry::Submenu { .. } => {
                            assert_eq!(click(model, row), MenuResult::Changed);
                            visit(model, indices);
                        }
                        Entry::Item {
                            action: Some(Action::Attach(index)),
                            ..
                        } => {
                            let index = *index;
                            assert_eq!(
                                click(model, row),
                                MenuResult::Action(Action::Attach(index))
                            );
                            indices.push(index);
                        }
                        _ => {}
                    }
                }
            }
            let count = rows
                .iter()
                .filter(|row| matches!(row, RowTarget::Entry(_)))
                .count();
            if !model.scroll(count as f64 * f64::from(ROW)) {
                let back = rows
                    .iter()
                    .position(|target| *target == RowTarget::Back)
                    .unwrap();
                assert_eq!(click(model, back), MenuResult::Changed);
                break;
            }
        }
    }

    #[test]
    fn all_512_original_indices_are_reachable_with_bounded_scrolling() {
        for size in [SIZE, (180, 158), (96, 68)] {
            let mut model = Model::new(Context {
                attachments: Some(AttachmentContext {
                    current: None,
                    available: true,
                    choices: (0..512).map(choice).collect(),
                }),
                ..context()
            });
            model.configure(size);
            open_submenu(&mut model, "Attach to app / chat");
            let mut indices = Vec::new();
            visit(&mut model, &mut indices);
            assert_eq!(indices, (0..512).collect::<Vec<_>>());
        }
    }

    #[test]
    fn paging_boundaries_never_hide_a_tail_and_size_stays_stable() {
        for count in [1, 8, 9, 10, 11, 16, 17] {
            let mut model = Model::new(Context {
                paused: true,
                bubbles: false,
                attachments: Some(AttachmentContext {
                    current: None,
                    available: true,
                    choices: (0..count).map(choice).collect(),
                }),
                ..context()
            });
            assert_eq!(
                model.visible_position_for_action(Action::RevealStatus),
                None
            );
            let pause = find(&mut model, |model| {
                model.visible_position_for_action(Action::SetPaused(false))
            });
            assert_eq!(
                click_position(&mut model, pause),
                MenuResult::Action(Action::SetPaused(false))
            );
            // Start at the root's beginning before searching for an earlier submenu.
            model.pages[0].offset = 0;
            open_submenu(&mut model, "Attach to app / chat");
            let mut indices = Vec::new();
            visit(&mut model, &mut indices);
            assert_eq!(indices, (0..count).collect::<Vec<_>>());
            assert_eq!(model.size(), SIZE);
        }
    }

    #[test]
    fn exact_f64_custom_values_are_not_rounded_to_presets() {
        let mut model = Model::new(Context {
            settings: Some(FamiliarSettings {
                sprite_scale: 0.5 + f64::EPSILON,
                font_size: 13.0,
                bubble_duration: 7.0,
            }),
            ..context()
        });
        open_submenu(&mut model, "Settings");
        for entry in &model.pages.last().unwrap().entries {
            let Entry::Submenu { label, entries } = entry else {
                panic!()
            };
            assert!(label.contains(" \u{2014} Custom ("));
            assert_eq!(entries.len(), 4);
            assert!(entries.iter().all(|entry| matches!(
                entry,
                Entry::Item {
                    checked: false,
                    enabled: true,
                    action: Some(_),
                    ..
                }
            )));
        }
    }

    #[test]
    fn malformed_disabled_cancelled_and_nonfinite_clicks_do_nothing() {
        let mut model = model();
        let p = (40.0, 19.0);
        assert_eq!(model.pointer_release(LEFT, p), MenuResult::None);
        model.pointer_press(273, p);
        assert_eq!(model.pointer_release(273, p), MenuResult::None);
        assert_eq!(model.pointer_release(LEFT, p), MenuResult::None);
        for invalid in [
            (f64::NAN, 19.0),
            (40.0, f64::INFINITY),
            (-1.0, 19.0),
            (2.0, 19.0),
            (40.0, 337.0),
        ] {
            model.pointer_press(LEFT, p);
            assert_eq!(model.pointer_release(LEFT, invalid), MenuResult::None);
            model.pointer_press(LEFT, invalid);
            assert_eq!(model.pointer_release(LEFT, p), MenuResult::None);
        }
        model.pointer_press(LEFT, p);
        assert_eq!(model.pointer_release(LEFT, (40.0, 49.0)), MenuResult::None);
        model.pointer_press(LEFT, p);
        model.configure((90, 120));
        assert_eq!(model.pointer_release(LEFT, p), MenuResult::None);
        assert!(model.visible().is_empty());
    }

    #[test]
    fn peer_labels_cannot_forge_actions_or_escape_catalog_sanitization() {
        let mut hostile = choice(0);
        hostile.summary = Some(format!("Close familiar\n\u{202e}{}", "x".repeat(300)));
        hostile.target.instance = "\t\u{2066}malicious".into();
        let original = hostile.clone();
        let mut model = Model::new(Context {
            attachments: Some(AttachmentContext {
                current: None,
                available: true,
                choices: vec![hostile],
            }),
            ..context()
        });
        open_submenu(&mut model, "Attach to app / chat");
        let Entry::Item { label, action, .. } = &model.pages.last().unwrap().entries[0] else {
            panic!()
        };
        assert!(
            !label
                .chars()
                .any(|c| c.is_control() || matches!(c, '\u{202e}' | '\u{2066}'))
        );
        assert!(label.chars().count() < 100);
        assert_eq!(*action, Some(Action::Attach(0)));
        let position = model
            .visible_position_for_action(Action::Attach(0))
            .unwrap();
        assert_eq!(
            click_position(&mut model, position),
            MenuResult::Action(Action::Attach(0))
        );
        assert!(original.target.instance.contains('\t'));
    }

    fn snapshot(applied: AttachmentBinding) -> FamiliarTargetSnapshot {
        FamiliarTargetSnapshot {
            binding: RuntimeBinding {
                service_instance: "service-1".into(),
                attachment: applied,
            },
            targets: (0..3)
                .map(|index| crate::activity::LiveTarget {
                    selection: crate::activity::Selection {
                        source: "djinn".into(),
                        instance: format!("instance-{index}"),
                        activity: "chat".into(),
                        state: crate::protocol::ActivityState::Working,
                        attention: false,
                        reason: None,
                        summary: Some("Same title".into()),
                    },
                    claimed_by: match index {
                        0 => None,
                        1 => Some("main".into()),
                        _ => Some("other".into()),
                    },
                    incarnation: index + 1,
                })
                .collect::<Vec<_>>()
                .into(),
        }
    }

    #[test]
    fn frozen_payload_binding_freshness_claims_and_incarnations() {
        let applied = AttachmentBinding {
            target: None,
            generation: 1,
        };
        let snapshot = snapshot(applied.clone());
        let menu = AttachmentMenu::new("main", &applied, Some(snapshot.clone()));
        assert_eq!(menu.context.choices.len(), 2);
        let frozen = menu.frozen.unwrap();
        let mut reordered = snapshot.clone();
        let mut targets = reordered.targets.to_vec();
        targets.reverse();
        reordered.targets = targets.into();
        for fresh in [None, Some(&snapshot), Some(&reordered)] {
            frozen
                .queue("main", 1, &applied, fresh, |binding, selected| {
                    assert_eq!(binding, &snapshot.binding);
                    assert_eq!(selected, &choice(1));
                    Ok(())
                })
                .unwrap();
        }
        for change in 0..5 {
            let mut fresh = snapshot.clone();
            let mut targets = fresh.targets.to_vec();
            match change {
                0 => targets[0].incarnation += 1,
                1 => targets[0].claimed_by = Some("other".into()),
                2 => {
                    targets.remove(0);
                }
                3 => fresh.binding.service_instance = "new-service".into(),
                _ => fresh.binding.attachment.generation += 1,
            }
            fresh.targets = targets.into();
            assert!(
                frozen
                    .queue("main", 0, &applied, Some(&fresh), |_, _| panic!(
                        "stale submission"
                    ))
                    .is_err()
            );
        }
        for index in [2, usize::MAX] {
            assert!(
                frozen
                    .queue("main", index, &applied, None, |_, _| panic!())
                    .is_err()
            );
        }
        let changed = AttachmentBinding {
            generation: 2,
            ..applied.clone()
        };
        assert!(
            frozen
                .queue("main", 0, &changed, None, |_, _| panic!())
                .is_err()
        );
        assert!(
            frozen
                .queue("main", 0, &applied, None, |_, _| anyhow::bail!(
                    "queue full"
                ))
                .is_err()
        );
        for snapshot in [None, Some(snapshot)] {
            let (context, frozen) = attachment("main", &changed, snapshot);
            assert!(!context.available);
            assert!(context.choices.is_empty());
            assert!(frozen.is_none());
        }
    }

    #[test]
    fn renderer_rgba_alpha_hover_integer_scale_and_clipping() {
        let mut model = model();
        let mut face = Typeface::bundled().unwrap();
        for size in [SIZE, (140, 158), (30, 30)] {
            model.configure(size);
            for scale in [1, 2] {
                let physical = (size.0 * scale, size.1 * scale);
                let normal = model.paint(&mut face, physical, size);
                assert_eq!(normal.len(), physical.0 as usize * physical.1 as usize * 4);
                for y in 0..physical.1 {
                    for x in 0..physical.0 {
                        let alpha = normal[((y * physical.0 + x) * 4 + 3) as usize];
                        assert_eq!(
                            alpha,
                            if x >= PAD * scale
                                && y >= PAD * scale
                                && x < (size.0 - PAD) * scale
                                && y < (size.1 - PAD) * scale
                            {
                                255
                            } else {
                                0
                            }
                        );
                    }
                }
                if size.0 >= 96 {
                    model.pointer_motion((40.0, 19.0));
                    assert_ne!(normal, model.paint(&mut face, physical, size));
                    model.pointer_motion((-1.0, -1.0));
                }
            }
        }
    }
}
