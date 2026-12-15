use std::collections::VecDeque;

/// A 24 kHz mono speaker queue. Advance exactly once per 20 ms clock tick.
/// Keep two frames in reserve against network jitter, including after a gap.
#[derive(Default)]
pub struct Playout {
    samples: VecDeque<i16>,
    priming: u8,
}

impl Playout {
    pub fn push(&mut self, pcm: Vec<i16>) {
        self.samples.extend(pcm);
        let excess = self.samples.len().saturating_sub(9600);
        self.samples.drain(..excess);
    }
    pub fn tick(&mut self) -> Vec<u8> {
        if self.samples.is_empty() {
            self.priming = 0;
            return Vec::new();
        }
        if self.priming < 2 && self.samples.len() < 1440 {
            self.priming += 1;
            return Vec::new();
        }
        self.priming = 2;
        self.samples
            .drain(..self.samples.len().min(480))
            .flat_map(i16::to_le_bytes)
            .collect()
    }
    pub fn queued_samples(&self) -> usize {
        self.samples.len()
    }
    pub fn clear(&mut self) {
        self.samples.clear();
        self.priming = 0;
    }
}

#[test]
fn bounded_under_bursts_and_restarts_after_gaps() {
    let mut q = Playout::default();
    for _ in 0..2 {
        q.push(vec![1; 480]);
        assert!(q.tick().is_empty());
        assert!(q.tick().is_empty());
        assert_eq!(q.tick().len(), 960);
        assert!(q.tick().is_empty());
    }
    q.push(vec![1; 480]);
    q.push(vec![2; 9600]);
    assert_eq!(q.queued_samples(), 9600);
    assert_eq!(q.tick(), [2, 0].repeat(480));
    q.clear();
    assert!(q.tick().is_empty());
}
