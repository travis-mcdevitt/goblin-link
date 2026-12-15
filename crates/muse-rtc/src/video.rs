//! RFC 6184 single NAL, STAP-A and FU-A packets to bounded Annex B pictures.
pub const MAX_UNIT: usize = 256 * 1024;
pub const MAX_NALS: usize = 256;

#[derive(Debug)]
pub struct Unit {
    pub bytes: Vec<u8>,
    pub idr: bool,
}

#[derive(Default)]
struct Picture {
    data: Vec<u8>,
    nals: usize,
    idr: bool,
    fragment: Option<u8>,
    broken: bool,
}
impl Picture {
    fn append(&mut self, b: &[u8]) -> Option<()> {
        if b.len() > MAX_UNIT.saturating_sub(self.data.len()) {
            return None;
        }
        self.data.extend_from_slice(b);
        Some(())
    }
    fn nal(&mut self, b: &[u8]) -> Option<()> {
        let h = *b.first()?;
        if self.nals >= MAX_NALS
            || h & 128 != 0
            || !(1..=23).contains(&(h & 31))
            || self.fragment.is_some()
        {
            return None;
        }
        self.idr |= h & 31 == 5;
        self.nals += 1;
        self.append(&[0, 0, 0, 1])?;
        self.append(b)
    }
    fn consume(&mut self, p: &[u8]) -> Option<()> {
        let (&h, mut rest) = p.split_first()?;
        if h & 128 != 0 {
            return None;
        }
        match h & 31 {
            1..=23 => self.nal(p),
            24 if !rest.is_empty() => {
                while !rest.is_empty() {
                    let size = u16::from_be_bytes(rest.get(..2)?.try_into().ok()?) as usize;
                    let (nal, next) = rest.get(2..)?.split_at_checked(size)?;
                    self.nal(nal)?;
                    rest = next;
                }
                Some(())
            }
            28 => {
                let (&flag, body) = rest.split_first()?;
                let header = h & 0xe0 | flag & 31;
                if flag & 0x20 != 0 || flag & 0xc0 == 0xc0 || body.is_empty() {
                    return None;
                }
                if flag & 128 != 0 {
                    self.nal(&[header])?;
                    self.fragment = Some(header);
                }
                if self.fragment != Some(header) {
                    return None;
                }
                self.append(body)?;
                if flag & 64 != 0 {
                    self.fragment = None;
                }
                Some(())
            }
            _ => None,
        }
    }
}

#[derive(Default)]
pub(crate) struct Assembler {
    picture: Picture,
    expected: Option<u16>,
    timestamp: Option<u32>,
    ready: bool,
}
impl Assembler {
    pub fn needs_key(&self) -> bool {
        !self.ready
    }
    pub fn push(&mut self, seq: u16, ts: u32, last: bool, p: &[u8]) -> Option<Unit> {
        if self.timestamp.is_some_and(|t| t != ts) {
            self.ready = false;
            self.picture = Picture::default();
        }
        self.timestamp = Some(ts);
        if self.expected.is_some_and(|s| s != seq)
            || (!self.picture.broken && self.picture.consume(p).is_none())
        {
            self.ready = false;
            self.picture = Picture {
                broken: true,
                ..Picture::default()
            };
        }
        self.expected = Some(seq.wrapping_add(1));
        if !last {
            return None;
        }
        self.timestamp = None;
        let pic = std::mem::take(&mut self.picture);
        if pic.broken || pic.fragment.is_some() || pic.nals == 0 {
            self.ready = false;
            return None;
        }
        self.ready |= pic.idr;
        self.ready.then_some(Unit {
            bytes: pic.data,
            idr: pic.idr,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reordered_or_truncated_fragments_need_a_fresh_idr() {
        let mut a = Assembler::default();
        assert!(a.push(0, 0, true, &[101, 1]).is_some());
        for (seq, ts, last, p) in [
            (1, 1, false, [124, 129, 1]),
            (3, 1, true, [124, 65, 3]),
            (2, 1, false, [124, 1, 2]),
            (4, 2, true, [65, 1, 1]),
            (5, 3, true, [124, 133, 1]),
        ] {
            assert!(a.push(seq, ts, last, &p).is_none());
            if seq != 1 {
                assert!(a.needs_key());
            }
        }
        assert!(a.push(6, 4, true, &[101, 1]).unwrap().idr);
        assert!(a.push(7, 5, true, &[65, 1]).is_some());
    }

    #[test]
    fn bounds_fragments_loss_and_recovery() {
        let mut a = Assembler::default();
        assert!(a.push(65535, 0, false, &[124, 133, 1]).is_none());
        assert_eq!(
            a.push(0, 0, true, &[124, 69, 2]).unwrap().bytes,
            [0, 0, 0, 1, 101, 1, 2]
        );
        assert!(a.push(2, 1, true, &[65, 1]).is_none());
        assert!(a.push(3, 2, true, &[65, 1]).is_none());
        assert!(a.push(4, 3, true, &[24, 0, 2, 101, 1]).unwrap().idr);
        assert!(a.push(5, 4, true, &[24, 0, 9, 101]).is_none());
        assert!(a.push(6, 5, true, &vec![101; MAX_UNIT]).is_none());
        let mut many = vec![24];
        for _ in 0..257 {
            many.extend([0, 1, 101]);
        }
        assert!(a.push(7, 6, true, &many).is_none());
        for seq in 8..1008 {
            if seq % 100 == 0 {
                continue;
            }
            let idr = seq % 25 == 2;
            let got = a.push(seq, seq.into(), true, &[if idr { 101 } else { 65 }, 1]);
            if idr {
                assert!(got.is_some())
            }
            if seq % 100 == 1 {
                assert!(got.is_none())
            }
        }
    }
}
