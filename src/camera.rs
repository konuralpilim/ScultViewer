//! Turntable orbit camera around a target point, Z up like sculta's scene space.

use sculta_core::render::Camera;
use std::f64::consts::{PI, TAU};

/// Vertical field of view, in degrees.
const FOV_Y_DEG: f64 = 30.0;
/// Share of the window the model's box fills after a reset (sculta's previews use 0.86).
const FILL: f64 = 0.85;
/// Stop just short of straight up or down, where "up" would stop defining a frame.
const MAX_PITCH: f64 = 89.0 * PI / 180.0;

type V3 = [f64; 3];

#[derive(Clone)]
pub struct Orbit {
    target: V3,
    dist: f64,
    /// Azimuth of the eye around +Z, in radians.
    yaw: f64,
    /// Elevation of the eye above the XY plane, in radians.
    pitch: f64,
    /// Half the model's box diagonal; bounds how far zoom may go.
    radius: f64,
}

impl Orbit {
    /// sculta's ISO view (eye front-right-above), framed so the whole box fits.
    pub fn framed(min: V3, max: V3, aspect: f64) -> Self {
        let mut orbit = Self {
            target: [
                0.5 * (min[0] + max[0]),
                0.5 * (min[1] + max[1]),
                0.5 * (min[2] + max[2]),
            ],
            dist: 1.0,
            yaw: (-1.0f64).atan2(1.0),
            pitch: 0.78f64.atan2(2f64.sqrt()),
            radius: (0.5 * len(sub(max, min))).max(1e-9),
        };
        orbit.dist = orbit.fit_distance(min, max, aspect);
        orbit
    }

    /// Smallest eye distance at which all eight box corners land inside `FILL` of the view.
    fn fit_distance(&self, min: V3, max: V3, aspect: f64) -> f64 {
        let (fwd, right, up) = self.basis();
        let ty = half_fov_tan();
        let tx = ty * aspect.max(1e-3);
        let mut dist = self.radius * 0.1;
        for i in 0..8 {
            let corner = [
                if i & 1 == 0 { min[0] } else { max[0] },
                if i & 2 == 0 { min[1] } else { max[1] },
                if i & 4 == 0 { min[2] } else { max[2] },
            ];
            let c = sub(corner, self.target);
            // A corner at depth z projects to x / (z tan): solve for the eye distance.
            let need = (dot(c, right).abs() / (FILL * tx)).max(dot(c, up).abs() / (FILL * ty))
                - dot(c, fwd);
            dist = dist.max(need);
        }
        dist
    }

    /// Unit vector from the target to the eye.
    fn to_eye(&self) -> V3 {
        let (sp, cp) = self.pitch.sin_cos();
        let (sy, cy) = self.yaw.sin_cos();
        [cp * cy, cp * sy, sp]
    }

    /// Forward (eye toward target), right and up, built the way sculta's renderer builds them.
    fn basis(&self) -> (V3, V3, V3) {
        let e = self.to_eye();
        let fwd = [-e[0], -e[1], -e[2]];
        let right = normalize(cross(fwd, [0.0, 0.0, 1.0]));
        let up = cross(right, fwd);
        (fwd, right, up)
    }

    pub fn rotate(&mut self, dyaw: f64, dpitch: f64) {
        self.yaw = (self.yaw + dyaw).rem_euclid(TAU);
        self.pitch = (self.pitch + dpitch).clamp(-MAX_PITCH, MAX_PITCH);
    }

    /// Scale the eye distance by `factor` (below 1 moves closer) while the point under
    /// `ndc` (-1..1 across the window, +y up) stays where it is on screen.
    pub fn zoom(&mut self, factor: f64, ndc: [f64; 2], aspect: f64) {
        let dist = (self.dist * factor).clamp(self.radius * 0.02, self.radius * 200.0);
        let keep = 1.0 - dist / self.dist;
        let (_, right, up) = self.basis();
        let ty = half_fov_tan();
        let sx = ndc[0] * ty * aspect * self.dist;
        let sy = ndc[1] * ty * self.dist;
        for i in 0..3 {
            self.target[i] += (right[i] * sx + up[i] * sy) * keep;
        }
        self.dist = dist;
    }

    pub fn camera(&self, width: usize, height: usize) -> Camera {
        let e = self.to_eye();
        Camera {
            eye: [
                self.target[0] + e[0] * self.dist,
                self.target[1] + e[1] * self.dist,
                self.target[2] + e[2] * self.dist,
            ],
            target: self.target,
            up: [0.0, 0.0, 1.0],
            width,
            height,
            ortho_height: None,
            fov_y_degrees: Some(FOV_Y_DEG),
        }
    }
}

fn half_fov_tan() -> f64 {
    (FOV_Y_DEG.to_radians() * 0.5).tan()
}

fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn len(a: V3) -> f64 {
    dot(a, a).sqrt()
}

fn normalize(a: V3) -> V3 {
    let l = len(a).max(1e-300);
    [a[0] / l, a[1] / l, a[2] / l]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(o: &Orbit, p: V3, aspect: f64) -> [f64; 2] {
        let (fwd, right, up) = o.basis();
        let eye = o.camera(1, 1).eye;
        let c = sub(p, eye);
        let z = dot(c, fwd);
        let ty = half_fov_tan();
        [dot(c, right) / (z * ty * aspect), dot(c, up) / (z * ty)]
    }

    #[test]
    fn framing_fits_every_corner_and_touches_one_edge() {
        let (min, max) = ([-2.0, -1.0, 0.0], [3.0, 1.5, 0.4]);
        for aspect in [0.5, 1.0, 16.0 / 9.0] {
            let o = Orbit::framed(min, max, aspect);
            let mut widest: f64 = 0.0;
            for i in 0..8 {
                let p = [
                    if i & 1 == 0 { min[0] } else { max[0] },
                    if i & 2 == 0 { min[1] } else { max[1] },
                    if i & 4 == 0 { min[2] } else { max[2] },
                ];
                let [x, y] = project(&o, p, aspect);
                widest = widest.max(x.abs()).max(y.abs());
            }
            assert!(
                (widest - FILL).abs() < 1e-9,
                "aspect {aspect}: widest {widest}"
            );
        }
    }

    #[test]
    fn zoom_keeps_the_point_under_the_cursor() {
        let mut o = Orbit::framed([-1.0; 3], [1.0; 3], 1.5);
        let (_, right, up) = o.basis();
        let ndc = [0.4, -0.3];
        // The point at the target's depth that sits under the cursor.
        let ty = half_fov_tan();
        let p: V3 = std::array::from_fn(|i| {
            o.target[i] + right[i] * ndc[0] * ty * 1.5 * o.dist + up[i] * ndc[1] * ty * o.dist
        });
        o.zoom(0.5, ndc, 1.5);
        let [x, y] = project(&o, p, 1.5);
        assert!(
            (x - ndc[0]).abs() < 1e-9 && (y - ndc[1]).abs() < 1e-9,
            "{x} {y}"
        );
    }

    #[test]
    fn pitch_stops_short_of_the_poles() {
        let mut o = Orbit::framed([-1.0; 3], [1.0; 3], 1.0);
        o.rotate(0.0, 10.0);
        assert!(o.pitch <= MAX_PITCH);
        let (_, right, _) = o.basis();
        assert!((len(right) - 1.0).abs() < 1e-9);
    }
}
