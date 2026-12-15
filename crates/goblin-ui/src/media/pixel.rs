//! Muse PIXEL_AVATAR.md v1. The pack is data only. The UI supplies both poses.

use goblin_ui_kit::Image;
use std::io::Read;
use std::path::Path;

const LIMIT: usize = 65_536;

pub(super) struct PixelAvatar {
    pub idle: Image,
    raised: Image,
}

impl PixelAvatar {
    // The prepared revision opts in with the expected, opaque key. No path
    // or URL from the identity or the pack is used to find the file.
    pub fn load(root: &Path, key: &str) -> Option<Self> {
        if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let mut expected = [0; 32];
        for (out, pair) in expected.iter_mut().zip(key.as_bytes().chunks_exact(2)) {
            *out = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
        }
        let path = root.join("avatar.mspix");
        let meta = path.symlink_metadata().ok()?;
        if !meta.is_file() || meta.len() > LIMIT as u64 {
            return None;
        }
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .ok()?
            .take(LIMIT as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        Self::parse(&bytes, &expected)
    }

    fn parse(bytes: &[u8], expected: &[u8; 32]) -> Option<Self> {
        if !(64..=LIMIT).contains(&bytes.len()) {
            return None;
        }
        let (header, payload) = bytes.split_at(64);
        let word = |i| u16::from_le_bytes([header[i], header[i + 1]]) as usize;
        let dword =
            |i| u32::from_le_bytes([header[i], header[i + 1], header[i + 2], header[i + 3]]);
        let (w, h, count) = (word(12), word(14), word(16));
        if &header[..8] != b"MSPIX01\0"
            || dword(8) as usize != bytes.len()
            || !(16..=128).contains(&w)
            || !(16..=128).contains(&h)
            || !(1..=64).contains(&count)
            || word(18) != 0
            || dword(20) != 15
            || &header[24..56] != expected
            || dword(60) != crc32fast::hash(&header[..60])
            || dword(56) != crc32fast::hash(payload)
        {
            return None;
        }
        // These products are bounded by the dimension and palette checks above.
        if payload.len() != 2 * count + 2 * w * h {
            return None;
        }
        let (palette, cells) = payload.split_at(count * 2);
        let (indices, alpha) = cells.split_at(w * h);
        if indices.iter().any(|&i| i as usize >= count) || alpha.iter().all(|&a| a == 0) {
            return None;
        }
        let colors: Vec<_> = palette
            .chunks_exact(2)
            .map(|pair| {
                let rgb = u16::from_le_bytes([pair[0], pair[1]]);
                let r = (rgb >> 11) as u8;
                let g = ((rgb >> 5) & 63) as u8;
                let b = (rgb & 31) as u8;
                [
                    (r << 3) | (r >> 2),
                    (g << 2) | (g >> 4),
                    (b << 3) | (b >> 2),
                ]
            })
            .collect();

        // Pad to a square so even a rectangular sprite fits inside the round
        // header. Move the whole sprite, leaving the background transparent.
        let side = w.max(h) * 3 / 2;
        let pose = |lift: usize| {
            let mut pixels = vec![0; side * side];
            let left = (side - w) / 2;
            let top = (side - h) / 2 - lift;
            for (i, (&index, &a)) in indices.iter().zip(alpha).enumerate() {
                let [r, g, b] = colors[index as usize];
                pixels[(top + i / w) * side + left + i % w] = u32::from_le_bytes([r, g, b, a]);
            }
            Image::from_packed(side as u32, side as u32, pixels)
        };
        Some(Self {
            idle: pose(0),
            raised: pose(side / 24),
        })
    }

    pub fn frame(&self, raised: bool) -> &Image {
        if raised {
            &self.raised
        } else {
            &self.idle
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::AvatarAssets;
    use goblin_ui_kit::{Canvas, Mode, Theme, Ui};
    use std::fs;

    const KEY: [u8; 32] = [0xab; 32];

    fn seal(bytes: &mut [u8]) {
        let len = bytes.len() as u32;
        bytes[8..12].copy_from_slice(&len.to_le_bytes());
        let payload = crc32fast::hash(&bytes[64..]);
        bytes[56..60].copy_from_slice(&payload.to_le_bytes());
        let header = crc32fast::hash(&bytes[..60]);
        bytes[60..64].copy_from_slice(&header.to_le_bytes());
    }

    fn pack(w: u16, h: u16) -> Vec<u8> {
        let mut bytes = b"MSPIX01\0".to_vec();
        bytes.extend([0; 4]);
        bytes.extend(w.to_le_bytes());
        bytes.extend(h.to_le_bytes());
        bytes.extend([2, 0, 0, 0, 15, 0, 0, 0]);
        bytes.extend(KEY);
        bytes.extend([0; 8]);
        bytes.extend([0, 0, 0, 0xf8]); // black, red
        let n = usize::from(w) * usize::from(h);
        bytes.extend(vec![1; n]);
        bytes[68] = 0;
        bytes.extend(vec![255; n]);
        bytes[68 + n + 1] = 123;
        seal(&mut bytes);
        bytes
    }

    #[test]
    fn pixel_pack_preserves_black_alpha_and_aspect_ratio() {
        let avatar = PixelAvatar::parse(&pack(16, 32), &KEY).unwrap();
        let image = &avatar.idle;
        assert_eq!((image.w, image.h), (48, 48));
        assert_eq!(image.get(16, 8).pack(), 0xff00_0000);
        assert_eq!(image.get(17, 8).pack(), 0x7b00_00ff);
        assert_eq!(image.get(15, 8).a, 0);
        assert_eq!(avatar.raised.get(16, 6).pack(), 0xff00_0000);
        assert!(PixelAvatar::parse(&pack(128, 128), &KEY).is_some());
    }

    #[test]
    fn pixel_pack_requires_exact_lengths_crcs_and_source() {
        let good = pack(16, 16);
        let rejects = |bytes: &[u8]| assert!(PixelAvatar::parse(bytes, &KEY).is_none());
        for end in 0..good.len() {
            rejects(&good[..end]);
        }
        assert!(PixelAvatar::parse(&good, &[0; 32]).is_none());
        for offset in [8, 60, 64] {
            let mut bad = good.clone();
            bad[offset] ^= 1;
            rejects(&bad);
        }
        for len in [64, good.len() - 1, good.len() + 1, LIMIT + 1] {
            let mut bad = good.clone();
            bad.resize(len, 0);
            seal(&mut bad);
            rejects(&bad);
        }
    }

    #[test]
    fn pixel_pack_checks_even_transparent_indices_with_valid_crcs() {
        let good = pack(16, 16);
        for (offset, value) in [
            (0, 0),
            (12, 15),
            (14, 129),
            (16, 0),
            (16, 65),
            (18, 1),
            (20, 14),
            (68, 2),
        ] {
            let mut bad = good.clone();
            bad[offset] = value;
            bad[68 + 256] = 0;
            seal(&mut bad);
            assert!(PixelAvatar::parse(&bad, &KEY).is_none(), "offset {offset}");
        }
        let mut invisible = good;
        invisible[68 + 256..].fill(0);
        seal(&mut invisible);
        assert!(PixelAvatar::parse(&invisible, &KEY).is_none());
    }

    fn prepared() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let meta = serde_json::json!({"size": 1, "fps": 10, "clips": {"working": 1},
            "pixel_source_key": "ab".repeat(32)});
        fs::write(dir.path().join("meta.json"), meta.to_string()).unwrap();
        fs::write(dir.path().join("working.rgba"), [1, 2, 3, 255]).unwrap();
        Image::from_packed(1, 1, vec![0xff00_ff00])
            .save_png(&dir.path().join("avatar.png"))
            .unwrap();
        dir
    }

    #[test]
    fn missing_stale_or_malformed_pixel_pack_keeps_the_still_and_clips() {
        let dir = prepared();
        let mut stale = pack(16, 16);
        stale[24] ^= 1;
        seal(&mut stale);
        for data in [
            None,
            Some(stale),
            Some(vec![0; 12]),
            Some(vec![0; LIMIT + 1]),
        ] {
            if let Some(bytes) = data {
                fs::write(dir.path().join("avatar.mspix"), bytes).unwrap();
            }
            let mut a = AvatarAssets::load(dir.path().to_str().unwrap()).unwrap();
            assert!(!a.has_pixel());
            assert_eq!(a.poster().unwrap().pixels(), &[0xff00_ff00]);
            assert_eq!(a.frame("working", 0).unwrap().pixels(), &[0xff03_0201]);
        }
    }

    #[test]
    fn pixel_avatar_moves_only_during_speech_in_the_mock_chat() {
        let dir = prepared();
        fs::write(dir.path().join("avatar.mspix"), pack(16, 16)).unwrap();
        let mut mock = crate::data::MockProvider::new();
        mock.avatar_dir = Some(dir.path().to_string_lossy().into_owned());
        let mut app = crate::App::with_provider(Theme::new(Mode::Light, 1.0), Box::new(mock));
        let mut ui = Ui::new().unwrap();
        let mut canvas = Canvas::new(640, 480);
        assert!(app.force_screen("chat"));
        for t in [0, 500, 1000, 1500] {
            app.tick(&mut ui, t);
            app.render(&mut canvas, &mut ui, t);
        }
        let red_top = |c: &Canvas| c.pixels().iter().position(|&p| p == 0xff00_00ff).unwrap() / 640;
        let idle = red_top(&canvas);
        app.tick(&mut ui, 1750);
        assert!(!app.needs_redraw());
        assert!(app.force_screen("chat@speaking"));
        app.tick(&mut ui, 2000);
        app.render(&mut canvas, &mut ui, 2000);
        assert!(red_top(&canvas) < idle);
        for t in 2001..2250 {
            app.tick(&mut ui, t);
            assert!(!app.needs_redraw());
        }
        app.tick(&mut ui, 2250);
        assert!(app.needs_redraw());
        app.render(&mut canvas, &mut ui, 2250);
        assert_eq!(red_top(&canvas), idle);
        app.reduce_motion = true;
        app.tick(&mut ui, 2500);
        app.render(&mut canvas, &mut ui, 2500);
        assert_eq!(red_top(&canvas), idle);
        app.tick(&mut ui, 2750);
        assert!(!app.needs_redraw());
    }

    #[test]
    fn broken_pixel_revision_without_a_still_settles_on_the_mascot() {
        let dir = tempfile::tempdir().unwrap();
        let meta = serde_json::json!({"size": 1, "fps": 10, "pixel_source_key": "ab".repeat(32)});
        fs::write(dir.path().join("meta.json"), meta.to_string()).unwrap();
        fs::write(dir.path().join("avatar.mspix"), b"short").unwrap();
        let mut mock = crate::data::MockProvider::new();
        mock.avatar_dir = Some(dir.path().to_string_lossy().into_owned());
        let mut app = crate::App::with_provider(Theme::new(Mode::Light, 1.0), Box::new(mock));
        let mut ui = Ui::new().unwrap();
        let mut canvas = Canvas::new(640, 480);
        for t in [0, 500, 1000, 1500] {
            app.tick(&mut ui, t);
            app.render(&mut canvas, &mut ui, t);
        }
        app.tick(&mut ui, 2000);
        assert!(!app.needs_redraw());
    }
}
