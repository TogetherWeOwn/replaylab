use anyhow::{Result, ensure};
use std::array::from_fn;

pub(super) type Matrix = [[f64; 4]; 4];
pub(super) const SNOW_SIZE: u32 = 2048;
pub(super) const SNOW_WIDTH: f64 = 21504.;
pub(super) const SNOW_BOTTOM: f64 = -500.;
pub(super) const SNOW_TOP: f64 = 14440.;

pub(super) fn dot<const N: usize>(a: [f64; N], b: [f64; N]) -> f64 {
    a.into_iter().zip(b).map(|(x, y)| x * y).sum()
}

pub(super) fn product(a: Matrix, b: Matrix) -> Matrix {
    a.map(|row| from_fn(|j| dot(row, b.map(|r| r[j]))))
}

pub(super) fn inverse(m: Matrix) -> Result<Matrix> {
    let mut a: [[f64; 8]; 4] = from_fn(|i| {
        from_fn(|j| {
            if j < 4 {
                m[i][j]
            } else {
                f64::from(i + 4 == j)
            }
        })
    });
    for i in 0..4 {
        let mut pivot = i;
        for j in i + 1..4 {
            if a[j][i].abs() > a[pivot][i].abs() {
                pivot = j;
            }
        }
        a.swap(i, pivot);
        let divisor = a[i][i];
        ensure!(divisor.is_finite() && divisor != 0., "Singular transform");
        let row = a[i].map(|v| v / divisor);
        a[i] = row;
        for (j, current) in a.iter_mut().enumerate() {
            if i != j {
                let v = current[i];
                for (field, coeff) in current.iter_mut().zip(row) {
                    *field -= v * coeff;
                }
            }
        }
    }
    Ok(a.map(|row| from_fn(|i| row[i + 4])))
}

#[derive(Clone, Copy)]
#[repr(C)]
pub(super) struct Viewport {
    pub count: i32,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub minimum: f32,
    pub maximum: f32,
}
impl Viewport {
    pub fn new(w: u32, h: u32) -> Self {
        Self {
            count: 1,
            x: 0,
            y: 0,
            width: w as i32,
            height: h as i32,
            minimum: 0.,
            maximum: 1.,
        }
    }
}

#[repr(C, align(16))]
pub(super) struct Camera(pub [u8; 0x420]);

impl Camera {
    fn floats(&mut self, offset: usize, values: impl IntoIterator<Item = f64>) {
        for (slot, value) in self.0[offset..]
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(values)
        {
            slot.copy_from_slice(&(value as f32).to_le_bytes());
        }
    }

    fn transforms(&mut self, view: Matrix, standard: Matrix, reverse: Matrix) -> Result<()> {
        self.floats(0x1d8, view[..3].iter().flatten().copied());
        for (offset, m) in [
            (0x208, standard),
            (0x288, product(standard, view)),
            (0x308, reverse),
            (0x388, product(reverse, view)),
        ] {
            self.floats(offset, m.into_iter().flatten());
            self.floats(offset + 64, inverse(m)?.into_iter().flatten());
        }
        Ok(())
    }

    pub fn new(pos: [f64; 3], angles: [f64; 2], vp: Viewport, near: f64, far: f64) -> Result<Self> {
        ensure!(
            pos.into_iter().chain(angles).all(f64::is_finite)
                && vp.width > 0
                && vp.height > 0
                && near > 0.
                && far > near
                && far.is_finite(),
            "Invalid scene camera"
        );
        let mut cam = Self([0; 0x420]);
        let ratio = f64::from(vp.width) / f64::from(vp.height);
        let tx: f64 = 4. / 3.;
        let ty = tx / ratio;
        let fov = (2. * tx.atan()).to_degrees();
        cam.floats(
            0,
            pos.into_iter().chain(angles).chain([
                0.,
                fov,
                ratio,
                near,
                far,
                vp.width.into(),
                vp.height.into(),
            ]),
        );
        cam.floats(0x170, [-1., -1., 1., 1.]);
        cam.0[0x180..0x182].copy_from_slice(&0x100u16.to_le_bytes());
        let [pitch, yaw] = angles.map(f64::to_radians);
        let (sp, cp) = pitch.sin_cos();
        let (sy, cy) = yaw.sin_cos();
        let fwd = [cp * cy, cp * sy, -sp];
        let left = [-sy, cy, 0.];
        let up = [sp * cy, sp * sy, cp];
        cam.floats(0x184, [fwd, left, up].into_iter().flatten());
        cam.floats(0x1a8, (0..3).flat_map(|i| [fwd[i], left[i], up[i], pos[i]]));
        let axis = |v: [f64; 3]| [v[0], v[1], v[2], -dot(v, pos)];
        let view = [
            axis(left.map(|x| -x)),
            axis(up),
            axis(fwd.map(|x| -x)),
            [0., 0., 0., 1.],
        ];
        let projection = [
            [1. / tx, 0., 0., 0.],
            [0., 1. / ty, 0., 0.],
            [0., 0., far / (near - far), far * near / (near - far)],
            [0., 0., -1., 0.],
        ];
        let reverse = [
            projection[0],
            projection[1],
            [0., 0., 0., near],
            projection[3],
        ];
        cam.transforms(view, projection, reverse)?;
        cam.floats(0x408, [1., tx, 1. / tx, 0., 0.]);
        let world = product(projection, view);
        let mut planes = [[0.; 4]; 8];
        for (out, (i, sign)) in
            planes
                .iter_mut()
                .zip([(0, -1.), (0, 1.), (1, -1.), (1, 1.), (2, 1.), (2, -1.)])
        {
            let v: [f64; 4] = from_fn(|j| world[3][j] + sign * world[i][j]);
            let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
            ensure!(len > 0., "Degenerate frustum");
            *out = [v[0] / len, v[1] / len, v[2] / len, -v[3] / len];
        }
        let center = world.map(|r| dot(r, [pos[0], pos[1], pos[2], 1.]));
        ensure!(
            [center[0], center[1], center[3]]
                .into_iter()
                .all(|v| v.abs() < 1e-5),
            "Off-axis camera center"
        );
        for first in [0, 4] {
            let off = 0x30 + first * 40;
            for axis in [0, 1, 2] {
                let values: [f64; 4] = from_fn(|j| planes[first + j][axis]);
                cam.floats(off + 16 * axis, values);
                for (i, x) in values.iter().enumerate() {
                    let p = off + 64 + 16 * axis + 4 * i;
                    cam.0[p..p + 4].copy_from_slice(&(-i32::from(*x < 0.)).to_le_bytes());
                }
                cam.floats(off + 112 + 16 * axis, values.map(f64::abs));
            }
            cam.floats(off + 48, [-1_000_000.; 4]);
        }
        Ok(cam)
    }

    pub fn snow() -> Result<Self> {
        let near = 1.;
        let z = SNOW_TOP + near;
        let span = SNOW_TOP - SNOW_BOTTOM;
        let vp = Viewport::new(SNOW_SIZE, SNOW_SIZE);
        let mut cam = Self::new([0., 0., z], [90., 90.], vp, near, span + near)?;
        cam.floats(0x18, [-1.]);
        cam.floats(0x28, [SNOW_WIDTH, SNOW_WIDTH]);
        cam.0[0x180..0x182].fill(0);
        let view = [
            [1., 0., 0., 0.],
            [0., 1., 0., 0.],
            [0., 0., 1., -z],
            [0., 0., 0., 1.],
        ];
        let k = 2. / SNOW_WIDTH;
        let standard = [
            [k, 0., 0., 0.],
            [0., k, 0., 0.],
            [0., 0., -1. / span, -near / span],
            view[3],
        ];
        let reverse = [
            standard[0],
            standard[1],
            [0., 0., 1. / span, (span + near) / span],
            view[3],
        ];
        cam.transforms(view, standard, reverse)?;
        cam.floats(0x408, [1., k, k, 0., 0.]);
        Ok(cam)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inverse_round_trip_and_worker_layout() -> Result<()> {
        let m = [
            [2., 0., 0., 12.],
            [0., -1., 0., 3.],
            [0., 0., 8., 5.],
            [0., 0., 0., 1.],
        ];
        assert_eq!(
            product(m, inverse(m)?),
            from_fn(|i| from_fn(|j| f64::from(i == j)))
        );
        assert!(inverse([[0.; 4]; 4]).is_err());
        assert_eq!(size_of::<Viewport>(), 28);
        assert_eq!(size_of::<Camera>(), 0x420);
        let cam = Camera::new(
            [10., -43., 200.],
            [5., 17.],
            Viewport::new(1280, 720),
            4.,
            32768.,
        )?;
        assert_eq!(&cam.0[0x180..0x182], &[0, 1]);
        assert_eq!(&Camera::snow()?.0[0x180..0x182], &[0, 0]);
        Ok(())
    }
}
