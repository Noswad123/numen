//! Render-only locomotion driven by observed window positions, never pointer requests.

use std::time::Instant;

use crate::{
    animation::{Animation, Player},
    assets::SpriteAtlas,
    motion::{Facing, Point},
};

#[derive(Default)]
pub struct DragLocomotion {
    drag: Option<Drag>,
}

struct Drag {
    position: Point,
    units: f64,
    extreme_x: f64,
    facing: Facing,
    moved: bool,
    player: Option<Player>,
    last_tick: Instant,
}

pub struct Change {
    pub facing: Option<Facing>,
    pub dirty: bool,
}

impl DragLocomotion {
    pub fn begin(&mut self, position: Point, units_per_logical: f64, facing: Facing, now: Instant) {
        if !valid(position, units_per_logical) {
            return;
        }
        self.drag = Some(Drag {
            position,
            units: units_per_logical,
            extreme_x: position.x,
            facing,
            moved: false,
            player: None,
            last_tick: now,
        });
    }

    pub fn observe(
        &mut self,
        position: Point,
        units_per_logical: f64,
        now: Instant,
        paused: bool,
    ) -> Change {
        let mut change = Change {
            facing: None,
            dirty: false,
        };
        if !valid(position, units_per_logical) {
            return change;
        }
        let Some(drag) = &mut self.drag else {
            return change;
        };
        if drag.units != units_per_logical {
            drag.position = position;
            drag.extreme_x = position.x;
            drag.units = units_per_logical;
            return change;
        }
        if position == drag.position {
            return change;
        }
        drag.position = position;
        drag.moved = true;
        let reversal = (position.x - drag.extreme_x) / drag.units;
        let facing = match drag.facing {
            Facing::Left if reversal >= 2.0 => Facing::Right,
            Facing::Right if reversal <= -2.0 => Facing::Left,
            facing => facing,
        };
        if facing != drag.facing {
            drag.facing = facing;
            drag.extreme_x = position.x;
            change.dirty = true;
        }
        drag.extreme_x = match facing {
            Facing::Left => drag.extreme_x.min(position.x),
            Facing::Right => drag.extreme_x.max(position.x),
        };
        change.facing = Some(facing);
        if !paused && drag.player.is_none() {
            drag.player = Some(Player::new(Animation::RunningRight));
            drag.last_tick = now;
            change.dirty = true;
        }
        change
    }

    pub fn tick(&mut self, now: Instant, paused: bool, atlas: &SpriteAtlas) -> Change {
        let mut change = Change {
            facing: None,
            dirty: false,
        };
        let Some(drag) = &mut self.drag else {
            return change;
        };
        let elapsed = now.saturating_duration_since(drag.last_tick);
        drag.last_tick = now;
        if paused || !drag.moved {
            return change;
        }
        if let Some(player) = &mut drag.player {
            change.dirty = player.advance(elapsed, atlas);
        } else {
            drag.player = Some(Player::new(Animation::RunningRight));
            change.dirty = true;
        }
        change
    }

    pub fn pose(&self) -> Option<(Animation, usize)> {
        let drag = self.drag.as_ref()?;
        let player = drag.player.as_ref()?;
        let animation = match drag.facing {
            Facing::Left => Animation::RunningLeft,
            Facing::Right => Animation::RunningRight,
        };
        Some((animation, player.frame_index()))
    }

    pub fn active(&self) -> bool {
        self.drag.is_some()
    }

    /// Ends the accepted drag; returns whether a visible overlay was removed.
    pub fn end(&mut self) -> bool {
        self.drag.take().is_some_and(|drag| drag.player.is_some())
    }

    /// Discards wall-clock debt without discarding the current frame's progress.
    pub fn rebase(&mut self, now: Instant) {
        if let Some(drag) = &mut self.drag {
            drag.last_tick = now;
        }
    }

    pub fn deadline(&self, now: Instant, atlas: &SpriteAtlas, paused: bool) -> Option<Instant> {
        if paused {
            return None;
        }
        let player = self.drag.as_ref()?.player.as_ref()?;
        Some(now + player.until_next_frame(atlas))
    }
}

fn valid(position: Point, units: f64) -> bool {
    position.x.is_finite() && position.y.is_finite() && units.is_finite() && units > 0.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn p(x: f64, y: f64) -> Point {
        Point { x, y }
    }

    #[test]
    fn accepted_unmoved_and_clamped_observations_have_no_pose_or_deadline() {
        let atlas = SpriteAtlas::load().unwrap();
        let now = Instant::now();
        let mut drag = DragLocomotion::default();
        drag.begin(p(10.0, 20.0), 1.0, Facing::Left, now);
        assert!(drag.active());
        for i in 0..10 {
            let at = now + Duration::from_secs(i);
            assert!(!drag.observe(p(10.0, 20.0), 1.0, at, false).dirty);
            assert!(!drag.tick(at, false, &atlas).dirty);
            assert_eq!(drag.pose(), None);
            assert_eq!(drag.deadline(at, &atlas, false), None);
        }
        assert!(!drag.end());
        assert!(!drag.active());
    }

    #[test]
    fn vertical_motion_runs_and_reversal_uses_extreme_not_event_delta() {
        let now = Instant::now();
        let mut drag = DragLocomotion::default();
        drag.begin(p(0.0, 0.0), 1.0, Facing::Right, now);
        assert!(drag.observe(p(0.0, 1.0), 1.0, now, false).dirty);
        assert_eq!(drag.pose(), Some((Animation::RunningRight, 0)));
        drag.observe(p(10.0, 1.0), 1.0, now, false);
        for x in [9.9, 9.0, 9.7, 8.1] {
            assert_eq!(
                drag.observe(p(x, 1.0), 1.0, now, false).facing,
                Some(Facing::Right)
            );
        }
        assert_eq!(
            drag.observe(p(8.0, 1.0), 1.0, now, false).facing,
            Some(Facing::Left)
        );
        assert_eq!(drag.pose(), Some((Animation::RunningLeft, 0)));
        drag.observe(p(7.0, 1.0), 1.0, now, false);
        assert_eq!(
            drag.observe(p(8.9, 1.0), 1.0, now, false).facing,
            Some(Facing::Left)
        );
        assert_eq!(
            drag.observe(p(9.0, 1.0), 1.0, now, false).facing,
            Some(Facing::Right)
        );
    }

    #[test]
    fn physical_deadband_accumulates_logical_units_and_dpi_change_only_rebases() {
        let now = Instant::now();
        for units in [1.0, 1.25, 2.0, 3.0] {
            let mut drag = DragLocomotion::default();
            drag.begin(p(0.0, 0.0), units, Facing::Left, now);
            for i in 1..8 {
                assert_eq!(
                    drag.observe(p(f64::from(i) * 0.25 * units, 0.0), units, now, false)
                        .facing,
                    Some(Facing::Left)
                );
            }
            assert_eq!(
                drag.observe(p(2.0 * units, 0.0), units, now, false).facing,
                Some(Facing::Right)
            );
            let pose = drag.pose();
            let changed = drag.observe(p(-1000.0, 0.0), units * 2.0, now, false);
            assert!(!changed.dirty && changed.facing.is_none());
            assert_eq!(drag.pose(), pose);
            assert_eq!(
                drag.observe(p(-1000.0 - 4.0 * units, 0.0), units * 2.0, now, false)
                    .facing,
                Some(Facing::Left)
            );
        }
        let mut drag = DragLocomotion::default();
        drag.begin(p(0.0, 0.0), 1.0, Facing::Left, now);
        drag.observe(p(100.0, 0.0), 2.0, now, false);
        assert_eq!(drag.pose(), None, "a DPI jump alone is not motion");
    }

    #[test]
    fn observations_reversals_and_duplicate_ticks_do_not_reset_or_double_advance() {
        let atlas = SpriteAtlas::load().unwrap();
        let now = Instant::now();
        let mut drag = DragLocomotion::default();
        drag.begin(p(0.0, 0.0), 1.0, Facing::Right, now);
        drag.observe(p(1.0, 0.0), 1.0, now, false);
        let mut expected = Player::new(Animation::RunningRight);
        let step = Duration::from_millis(17);
        for i in 1..=60 {
            let at = now + step * i;
            let x = if i % 2 == 0 { -10.0 } else { 10.0 };
            drag.observe(p(x, 0.0), 1.0, at, false);
            expected.advance(step, &atlas);
            drag.tick(at, false, &atlas);
            assert_eq!(drag.pose().unwrap().1, expected.frame_index());
            assert!(!drag.tick(at, false, &atlas).dirty);
            assert_eq!(
                drag.deadline(at, &atlas, false),
                Some(at + expected.until_next_frame(&atlas))
            );
        }
        let at = now + step * 61;
        expected.advance(step, &atlas);
        drag.tick(at, false, &atlas);
        assert_eq!(
            drag.pose().unwrap().1,
            expected.frame_index(),
            "holding still keeps running"
        );
    }

    #[test]
    fn pause_before_and_during_overlay_freezes_without_resume_debt() {
        let atlas = SpriteAtlas::load().unwrap();
        let now = Instant::now();
        let mut drag = DragLocomotion::default();
        drag.begin(p(0.0, 0.0), 1.0, Facing::Left, now);
        assert_eq!(
            drag.observe(p(3.0, 0.0), 1.0, now, true).facing,
            Some(Facing::Right)
        );
        assert_eq!(drag.pose(), None);
        let resume = now + Duration::from_secs(100);
        drag.rebase(resume);
        drag.tick(resume, false, &atlas);
        assert_eq!(drag.pose(), Some((Animation::RunningRight, 0)));
        let partial = Duration::from_millis(17);
        drag.tick(resume + partial, false, &atlas);
        let remaining =
            drag.deadline(resume + partial, &atlas, false).unwrap() - (resume + partial);
        drag.rebase(resume + partial);
        drag.observe(p(-3.0, 0.0), 1.0, resume + partial, true);
        let frozen = drag.pose();
        drag.tick(resume + Duration::from_secs(100), true, &atlas);
        assert_eq!(drag.pose(), frozen);
        assert_eq!(drag.deadline(resume, &atlas, true), None);
        let later = resume + Duration::from_secs(200);
        drag.rebase(later);
        drag.tick(later, false, &atlas);
        assert_eq!(drag.pose(), frozen);
        assert_eq!(drag.deadline(later, &atlas, false), Some(later + remaining));
        assert!(drag.end());
        assert_eq!(drag.pose(), None);
    }

    #[test]
    fn invalid_input_is_ignored_without_dirty_or_panics() {
        let now = Instant::now();
        let mut drag = DragLocomotion::default();
        for units in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            drag.begin(p(0.0, 0.0), units, Facing::Right, now);
            assert!(!drag.active());
        }
        drag.begin(p(0.0, 0.0), 1.0, Facing::Right, now);
        for (position, units) in [
            (p(f64::NAN, 0.0), 1.0),
            (p(2.0, f64::INFINITY), 1.0),
            (p(3.0, 0.0), 0.0),
        ] {
            let change = drag.observe(position, units, now, false);
            assert!(!change.dirty && change.facing.is_none());
            assert_eq!(drag.pose(), None);
        }
        assert!(drag.observe(p(3.0, 0.0), 1.0, now, false).dirty);
    }
}
