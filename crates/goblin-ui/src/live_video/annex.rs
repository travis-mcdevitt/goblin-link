//! The SDK uses progressive Constrained Baseline, 8-bit 4:2:0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Size(pub usize, pub usize);

pub(super) struct Unit {
    pub idr: bool,
    pub size: Option<Size>,
}

pub(super) fn inspect(mut data: &[u8]) -> Option<Unit> {
    let mut unit = Unit {
        idr: false,
        size: None,
    };
    let mut slices = false;
    for _ in 0..256 {
        data = data
            .strip_prefix(&[0, 0, 0, 1])
            .or_else(|| data.strip_prefix(&[0, 0, 1]))?;
        let end = data
            .windows(3)
            .position(|w| w == [0, 0, 1])
            .unwrap_or(data.len());
        let (nal, rest) = data.split_at_checked(end)?;
        let (&h, body) = nal.split_first()?;
        if h & 128 != 0 || body.is_empty() {
            return None;
        }
        match h & 31 {
            7 if !slices && unit.size.is_none() => unit.size = Some(sps(body)?),
            1 | 5 => {
                let idr = h & 31 == 5;
                if slices && idr != unit.idr {
                    return None;
                }
                slices = true;
                unit.idr = idr;
            }
            6 | 8 | 9 | 12 => {}
            _ => return None,
        }
        if rest.is_empty() {
            return slices.then_some(unit);
        }
        data = rest;
    }
    None
}

struct Bits {
    data: Vec<u8>,
    pos: usize,
}
impl Bits {
    fn read(&mut self, n: usize) -> Option<usize> {
        let mut v = 0;
        for _ in 0..n {
            v = v * 2 + usize::from((self.data.get(self.pos / 8)? >> (7 - self.pos % 8)) & 1);
            self.pos += 1;
        }
        Some(v)
    }
    fn ue(&mut self) -> Option<usize> {
        let mut zeros = 0;
        while self.read(1)? == 0 {
            zeros += 1;
            if zeros > 15 {
                return None;
            }
        }
        Some((1 << zeros) - 1 + self.read(zeros)?)
    }
}

fn sps(nal: &[u8]) -> Option<Size> {
    if nal.len() > 1024 {
        return None;
    }
    let mut b = Bits {
        data: Vec::with_capacity(nal.len()),
        pos: 0,
    };
    for (i, &v) in nal.iter().enumerate() {
        if v != 3 || i < 2 || nal.get(i - 2..i) != Some(&[0, 0]) {
            b.data.push(v);
        }
    }
    if b.read(8)? != 66 {
        return None;
    }
    b.read(16)?;
    if b.ue()? > 31 || b.ue()? > 12 {
        return None;
    }
    match b.ue()? {
        0 if b.ue()? <= 12 => {}
        1 => {
            b.read(1)?;
            b.ue()?;
            b.ue()?;
            let cycle = b.ue()?;
            if cycle > 255 {
                return None;
            }
            for _ in 0..cycle {
                b.ue()?;
            }
        }
        2 => {}
        _ => return None,
    }
    if b.ue()? > 16 {
        return None;
    }
    b.read(1)?;
    let (mut w, mut h) = ((b.ue()? + 1) * 16, (b.ue()? + 1) * 16);
    if w > 768 || h > 768 || w * h > 393216 || b.read(1)? != 1 {
        return None;
    }
    b.read(1)?;
    if b.read(1)? != 0 {
        w = w.checked_sub((b.ue()? + b.ue()?) * 2)?;
        h = h.checked_sub((b.ue()? + b.ue()?) * 2)?;
    }
    (w > 0 && h > 0).then_some(Size(w, h))
}
