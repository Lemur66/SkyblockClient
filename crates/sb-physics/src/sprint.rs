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
    /// Entity.isInShallowWater: in water with the eyes out.
    pub shallow_water: bool,
    pub slow_item: bool,
    pub fall_flying: bool,
    pub under_water: bool,
    pub moving_slowly: bool,
    pub swimming: bool,
    pub in_water: bool,
    pub on_ground: bool,
    pub horizontal_collision: bool,
    pub minor_horizontal_collision: bool,
}

impl Conditions {
    fn possible(self, allow_shallow_water: bool) -> bool {
        (self.enough_food || self.may_fly) && (allow_shallow_water || !self.shallow_water)
    }
    fn can_start(self, forward: bool) -> bool {
        !self.sprinting
            && forward
            && self.possible(self.flying)
            && !self.slow_item
            && (!self.fall_flying || self.under_water)
            && (!self.moving_slowly || self.under_water)
    }
    fn should_stop(self, forward: bool, shift: bool) -> bool {
        if self.swimming {
            !self.possible(true) || !self.in_water || (!forward && !self.on_ground && !shift)
        } else {
            !self.possible(self.flying) || !forward || (self.horizontal_collision && !self.minor_horizontal_collision)
        }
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
        if sprinting && c.should_stop(forward, shift) {
            sprinting = false;
        }
        sprinting
    }
}
