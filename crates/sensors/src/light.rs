//! The light on glass from gravity (D121): the one thing Lumen's sensor service gives out (D90: no app, not even
//! the shell, sees how the phone moves).
//!
//! The light comes from the world's up. Held upright, it is the design's light (`rest`, a little left of straight
//! up); turned, it turns with the world; lying flat, up has no direction on the screen and the light eases back to
//! `rest`. Screen axes: x right, y down; the vector points at the light, length 1.
//!
//! Wire: 8 bytes, x and y as little-endian f32, sent only when the light moved by more than [`STEP`].

/// The least turn worth sending (radians, about 1°): below it no frame is drawn for the light.
pub const STEP: f32 = 0.017;

/// From gravity (m/s², the phone's axes: x right, y top, z out of the screen) to the light on the screen.
pub fn from_gravity(g: crate::Gravity, rest: [f32; 2]) -> [f32; 2] {
    let rest = unit(rest).unwrap_or([0.0, -1.0]);
    let [x, y, z] = g;
    let len = (x * x + y * y + z * z).sqrt();
    if !len.is_finite() || len < 1.0 {
        return rest;
    }
    // Up on the screen (y down), and how much of up lies in the screen's plane.
    let up = [x / len, -y / len];
    let upright = (up[0] * up[0] + up[1] * up[1]).sqrt();
    let Some(dir) = unit(up) else { return rest };
    // Turned as `rest` is turned from straight up (0, -1): upright, the light is `rest` itself.
    let (s, c) = (rest[0], -rest[1]);
    let turned = [dir[0] * c - dir[1] * s, dir[0] * s + dir[1] * c];
    let w = smoothstep(0.15, 0.5, upright);
    unit([rest[0] + (turned[0] - rest[0]) * w, rest[1] + (turned[1] - rest[1]) * w]).unwrap_or(rest)
}

fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn unit(v: [f32; 2]) -> Option<[f32; 2]> {
    let l = (v[0] * v[0] + v[1] * v[1]).sqrt();
    (l.is_finite() && l > 1e-4).then(|| [v[0] / l, v[1] / l])
}

/// The angle between two lights (radians).
pub fn turn(a: [f32; 2], b: [f32; 2]) -> f32 {
    (a[0] * b[0] + a[1] * b[1]).clamp(-1.0, 1.0).acos()
}

pub fn encode(l: [f32; 2]) -> [u8; 8] {
    let mut b = [0; 8];
    b[..4].copy_from_slice(&l[0].to_le_bytes());
    b[4..].copy_from_slice(&l[1].to_le_bytes());
    b
}

/// A light from the wire (foreign bytes): only a finite direction, made length 1.
pub fn decode(b: [u8; 8]) -> Option<[f32; 2]> {
    let [a0, a1, a2, a3, b0, b1, b2, b3] = b;
    unit([f32::from_le_bytes([a0, a1, a2, a3]), f32::from_le_bytes([b0, b1, b2, b3])])
}

#[cfg(test)]
mod tests {
    use super::*;

    const REST: [f32; 2] = [-0.45, -0.893];

    fn near(a: [f32; 2], b: [f32; 2]) -> bool {
        (a[0] - b[0]).abs() < 0.01 && (a[1] - b[1]).abs() < 0.01
    }

    #[test]
    fn the_light_follows_the_worlds_up() {
        let r = unit(REST).unwrap();
        // Upright: the design's light.
        assert!(near(from_gravity([0.0, 9.8, 0.0], REST), r));
        // Flat on a table: up is out of the screen; the design's light.
        assert!(near(from_gravity([0.3, 0.1, 9.8], REST), r));
        // Turned a quarter to the left (its top to the left: up is the phone's +x, the screen's right)... the light
        // comes from the right, turned as at rest.
        let l = from_gravity([9.8, 0.0, 0.0], REST);
        assert!(near(l, [0.893, -0.45]), "{l:?}");
        // Upside down: from below.
        let l = from_gravity([0.0, -9.8, 0.0], REST);
        assert!(near(l, [0.45, 0.893]), "{l:?}");
        // No reading worth the name: the design's light.
        assert!(near(from_gravity([0.0, 0.0, 0.0], REST), r));
        assert!(near(from_gravity([f32::NAN, 9.8, 0.0], REST), r));
        // Always length 1.
        for g in [[1.0, 2.0, 9.0], [5.0, 5.0, 5.0], [-3.0, 0.5, 9.0]] {
            let l = from_gravity(g, REST);
            assert!(((l[0] * l[0] + l[1] * l[1]).sqrt() - 1.0).abs() < 1e-4, "{g:?}");
        }
    }

    #[test]
    fn the_wire_takes_only_directions() {
        let l = [0.6, -0.8];
        assert!(near(decode(encode(l)).unwrap(), l));
        assert!(near(decode(encode([3.0, -4.0])).unwrap(), l), "made length 1");
        assert_eq!(decode(encode([f32::NAN, 1.0])), None);
        assert_eq!(decode(encode([0.0, 0.0])), None);
        assert_eq!(decode(encode([f32::INFINITY, 0.0])), None);
        assert!((turn([0.0, -1.0], [1.0, 0.0]) - std::f32::consts::FRAC_PI_2).abs() < 1e-4);
    }
}
