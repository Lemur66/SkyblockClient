//! What the client tells the server about its player each tick
//! (LocalPlayer.sendPosition and friends). Ported from Horizon's
//! `horizon-client/src/player_sync.rs` (LGPL-3.0-or-later).

use horizon_protocol::packets::play::{self, Serverbound as S};

const POSITION_REMINDER_TICKS: u32 = 20;

#[derive(Default)]
pub struct PositionSender {
    position: [f64; 3],
    rotation: (f32, f32),
    on_ground: bool,
    collision: bool,
    reminder: u32,
    last_input: Option<u8>,
    was_sprinting: bool,
}

impl PositionSender {
    /// After a teleport the baseline is the teleport's target.
    pub fn teleported(&mut self, position: [f64; 3], rotation: (f32, f32)) {
        self.position = position;
        self.rotation = rotation;
    }

    /// Packets for this tick, in vanilla's order: input keys when they
    /// changed, sprint when it changed, then position/rotation.
    pub fn tick(
        &mut self,
        entity_id: i32,
        input: u8,
        sprinting: bool,
        position: [f64; 3],
        rotation: (f32, f32),
        on_ground: bool,
        collision: bool,
    ) -> Vec<S> {
        let mut out = Vec::new();
        if self.last_input != Some(input) {
            self.last_input = Some(input);
            out.push(S::PlayerInput(play::PlayerInput { flags: input }));
        }
        if sprinting != self.was_sprinting {
            self.was_sprinting = sprinting;
            out.push(S::PlayerCommand(play::PlayerCommand {
                id: entity_id,
                action: if sprinting { 1 } else { 2 },
                data: 0,
            }));
        }
        if let Some(p) = self.position_packet(position, rotation, on_ground, collision) {
            out.push(p);
        }
        out
    }

    fn position_packet(&mut self, position: [f64; 3], rotation: (f32, f32), on_ground: bool, collision: bool) -> Option<S> {
        self.reminder += 1;
        let d: [f64; 3] = std::array::from_fn(|i| position[i] - self.position[i]);
        let moved = d[0] * d[0] + d[1] * d[1] + d[2] * d[2] > 2.0e-4 * 2.0e-4
            || self.reminder >= POSITION_REMINDER_TICKS;
        let rotated = rotation.0 - self.rotation.0 != 0.0 || rotation.1 - self.rotation.1 != 0.0;
        let flags = u8::from(on_ground) | u8::from(collision) << 1;
        let [x, y, z] = position;
        let (yaw, pitch) = rotation;
        let packet = if moved && rotated {
            Some(S::MovePlayerPosRot(play::MovePlayerPosRot { x, y, z, yaw, pitch, flags }))
        } else if moved {
            Some(S::MovePlayerPos(play::MovePlayerPos { x, y, z, flags }))
        } else if rotated {
            Some(S::MovePlayerRot(play::MovePlayerRot { yaw, pitch, flags }))
        } else if self.on_ground != on_ground || self.collision != collision {
            Some(S::MovePlayerStatus(play::MovePlayerStatus { flags }))
        } else {
            None
        };
        if moved {
            self.position = position;
            self.reminder = 0;
        }
        if rotated {
            self.rotation = rotation;
        }
        self.on_ground = on_ground;
        self.collision = collision;
        packet
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standing_still_sends_a_reminder_every_twenty_ticks() {
        let mut s = PositionSender::default();
        s.teleported([1.0, 2.0, 3.0], (0.0, 0.0));
        let mut sent = 0;
        for tick in 0..40 {
            let out = s.tick(1, 0, false, [1.0, 2.0, 3.0], (0.0, 0.0), true, false);
            // First tick: input packet and the on-ground status.
            if tick == 0 {
                assert!(matches!(out[0], S::PlayerInput(_)));
            }
            sent += out.iter().filter(|p| matches!(p, S::MovePlayerPos(_))).count();
        }
        assert_eq!(sent, 2);
    }

    #[test]
    fn moving_and_turning_send_position_and_rotation() {
        let mut s = PositionSender::default();
        let out = s.tick(1, 1, true, [0.5, 0.0, 0.0], (10.0, 0.0), true, false);
        assert!(matches!(out[1], S::PlayerCommand(play::PlayerCommand { action: 1, .. })));
        assert!(matches!(out[2], S::MovePlayerPosRot(_)));
        let out = s.tick(1, 1, true, [0.5, 0.0, 0.0], (10.0, 0.0), true, false);
        assert!(out.is_empty(), "{out:?}");
    }
}
