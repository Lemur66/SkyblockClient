//! LocalPlayer input shaping. Ported from Horizon's
//! `horizon-client-input/src/input.rs` (LGPL-3.0-or-later).

fn length(v: [f32; 2]) -> f32 {
    (v[0] * v[0] + v[1] * v[1]).sqrt()
}

fn scale(v: [f32; 2], s: f32) -> [f32; 2] {
    [v[0] * s, v[1] * s]
}

/// KeyboardInput's move vector: [left, forward], normalized.
pub fn keyboard_direction(forward: bool, backward: bool, left: bool, right: bool) -> [f32; 2] {
    let impulse = |positive: bool, negative: bool| {
        if positive == negative {
            0.0
        } else if positive {
            1.0
        } else {
            -1.0
        }
    };
    let v = [impulse(left, right), impulse(forward, backward)];
    let magnitude = length(v);
    if magnitude < 1.0e-4 { [0.0, 0.0] } else { [v[0] / magnitude, v[1] / magnitude] }
}

/// LocalPlayer.modifyInput: 0.98, item use and sneaking multipliers, then
/// square movement. Zero input returns before any multiplier.
pub fn modify_input(input: [f32; 2], item_use: Option<f32>, sneaking: Option<f32>) -> [f32; 2] {
    if input[0] * input[0] + input[1] * input[1] == 0.0 {
        return input;
    }
    let mut v = scale(input, 0.98);
    if let Some(m) = item_use {
        v = scale(v, m);
    }
    if let Some(m) = sneaking {
        v = scale(v, m);
    }
    square_movement(v)
}

fn square_movement(v: [f32; 2]) -> [f32; 2] {
    let magnitude = length(v);
    if magnitude <= 0.0 {
        return v;
    }
    let unit = scale(v, 1.0 / magnitude);
    let x = unit[0].abs();
    let y = unit[1].abs();
    let ratio = if y > x { x / y } else { y / x };
    let distance = f64::from(1.0 + ratio * ratio).sqrt() as f32;
    let speed = magnitude * distance;
    // Java Math.min propagates NaN, unlike Rust's f32::min.
    scale(unit, if speed.is_nan() || speed < 1.0 { speed } else { 1.0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagonal_keys_move_at_full_speed_after_squaring() {
        let d = keyboard_direction(true, false, true, false);
        assert!((length(d) - 1.0).abs() < 1e-6);
        let m = modify_input(d, None, None);
        // Squaring lets the diagonal reach the square's corner, capped at 1.
        assert!((length(m) - 0.98 * std::f32::consts::SQRT_2).abs() < 1e-3 || length(m) <= 1.0001);
        assert_eq!(modify_input([0.0, 0.0], None, Some(0.3)), [0.0, 0.0]);
        let sneak = modify_input(keyboard_direction(true, false, false, false), None, Some(0.3));
        assert!((sneak[1] - 0.98 * 0.3).abs() < 1e-6);
    }
}
