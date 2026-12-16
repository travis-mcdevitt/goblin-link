//! Extend a uniform portrait backdrop into the space beside the picture.
use super::{rgb_pixel, Frame};

type Rgb = [u8; 3];

fn close(a: Rgb, b: Rgb, tolerance: u8) -> bool {
    a.into_iter()
        .zip(b)
        .all(|(x, y)| x.abs_diff(y) <= tolerance)
}

fn edges(frame: &Frame) -> Option<Rgb> {
    let (w, h) = frame.size();
    let (y, u, v) = frame.planes();
    // Stay just inside each side, away from corners and the central subject.
    // Sample the same number of points regardless of resolution.
    let inset = (w / 2 - 1).min(3);
    let samples: [Rgb; 32] = std::array::from_fn(|i| {
        let x = if i % 2 == 0 { inset } else { w - 1 - inset };
        let row = (2 * (i / 2) + 1) * h / 32;
        let j = (row / 2) * (w / 2) + x / 2;
        rgb_pixel(y[row * w + x], u[j], v[j])
    });
    let median = std::array::from_fn(|channel| {
        let mut values = samples.map(|s| s[channel]);
        values.select_nth_unstable(16);
        values[16]
    });
    // A split background or a busy edge is not a reliable canvas colour.
    (samples.iter().filter(|&&s| close(s, median, 18)).count() >= 24).then_some(median)
}

#[derive(Default)]
pub(super) struct Matte {
    shown: Option<Rgb>,
    candidate: Option<Rgb>,
    streak: u8,
}

impl Matte {
    pub(super) fn update(&mut self, frame: &Frame) -> Option<Rgb> {
        let next = edges(frame);
        let (Some(old), Some(new)) = (self.shown, next) else {
            self.streak = 0;
            self.shown = self.shown.or(next);
            return self.shown;
        };
        // Ignore compression noise and brief occlusions. Ease into a new
        // colour only after it persists across three decoded pictures.
        if close(old, new, 2) {
            self.streak = 0;
        } else {
            self.streak = if self.candidate.is_some_and(|c| close(c, new, 12)) {
                self.streak.saturating_add(1)
            } else {
                1
            };
            self.candidate = Some(new);
            if self.streak >= 3 {
                self.shown = Some(std::array::from_fn(|i| {
                    new[i].clamp(old[i].saturating_sub(8), old[i].saturating_add(8))
                }));
            }
        }
        self.shown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(y: u8, u: u8, v: u8) -> Frame {
        let (w, h) = (32, 64);
        Frame {
            w,
            h,
            matte: None,
            yuv: [vec![y; w * h], vec![u; w * h / 4], vec![v; w * h / 4]].concat(),
        }
    }

    #[test]
    fn measures_the_background_without_repainting_the_picture() {
        let mut picture = solid(140, 96, 164);
        let expected = rgb_pixel(140, 96, 164);
        for (i, row) in picture.yuv[..32 * 64].chunks_exact_mut(32).enumerate() {
            row[8..24].fill(16);
            if i < 16 {
                row.fill(16);
            }
        }
        assert_eq!(edges(&picture), Some(expected));
        assert_eq!(picture.size(), (32, 64));
        assert_eq!(edges(&solid(235, 128, 128)), Some([255; 3]));
        let tiny = Frame {
            w: 2,
            h: 2,
            yuv: vec![16, 16, 16, 16, 128, 128],
            matte: None,
        };
        assert_eq!(edges(&tiny), Some([0; 3]));
    }

    #[test]
    fn ambiguous_edges_noise_and_short_flashes_do_not_pulse() {
        let mut split = solid(235, 128, 128);
        for row in split.yuv[..32 * 64].chunks_exact_mut(32) {
            row[..16].fill(16);
        }
        let mut matte = Matte::default();
        assert_eq!(matte.update(&split), None);
        let light = solid(235, 128, 128);
        let dark = solid(16, 128, 128);
        let white = Some([255; 3]);
        assert_eq!(matte.update(&light), white);
        for picture in [
            &dark,
            &dark,
            &split,
            &dark,
            &dark,
            &solid(234, 128, 128),
            &dark,
            &dark,
        ] {
            assert_eq!(matte.update(picture), white);
        }
        assert_eq!(matte.update(&dark), Some([247; 3]));
        for _ in 0..32 {
            matte.update(&dark);
        }
        assert_eq!(matte.update(&dark), Some([0; 3]));
    }
}
