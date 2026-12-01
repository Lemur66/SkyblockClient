//! LocalPlayer.aiStep's sprint phase. Ported from Horizon's
//! `horizon-client/src/sprint.rs` (LGPL-3.0-or-later), for a player on foot.

/// Vanilla's double-tap-forward window, in ticks.
pub const DOUBLE_TAP_WINDOW: i32 = 7;

#[derive(Clone, Copy, Debug, Default)]
pub struct Conditions {
    pub sprinting: bool,
    pub enough_food: bool,
    pub may_fly: bool,
    pub flying: bool,
    pub slow_item: bool,
    pub moving_slowly: bool,
    pub on_ground: bool,
    pub horizontal_collision: bool,
    pub minor_horizontal_collision: bool,
}

impl Conditions {
    fn possible(self) -> bool {
        self.enough_food || self.may_fly
    }
    fn can_start(self, forward: bool) -> bool {
        !self.sprinting && forward && self.possible() && !self.slow_item && !self.moving_slowly
    }
    fn should_stop(self, forward: bool) -> bool {
        !self.possible() || !forward || (self.horizontal_collision && !self.minor_horizontal_collision)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SprintState {
    pub trigger_time: i32,
    pub previous_forward: bool,
    pub previous_shift: bool,
}

impl SprintState {
    /// Returns the new sprinting state.
    pub fn tick(&mut self, forward_value: f32, backward: bool, shift: bool, sprint_key: bool, c: Conditions) -> bool {
        if self.trigger_time > 0 {
            self.trigger_time -= 1;
        }
        let old_forward = self.previous_forward;
        let old_shift = self.previous_shift;
        let forward = forward_value > 1.0e-5;
        self.previous_forward = forward;
        self.previous_shift = shift;
        if old_shift || c.slow_item || backward {
            self.trigger_time = 0;
        }
        let mut sprinting = c.sprinting;
        if c.can_start(forward) {
            if !old_forward {
                if self.trigger_time > 0 {
                    sprinting = true;
                } else {
                    self.trigger_time = DOUBLE_TAP_WINDOW;
                }
            }
            if sprint_key {
                sprinting = true;
            }
        }
        if sprinting && c.should_stop(forward) {
            sprinting = false;
        }
        sprinting
    }
}
