use std::ops::Range;

use crate::noise::NoiseDetector;
use crate::repeats::Repeat;

/// Part of a section that is either worth encoding or not worth trying.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Stretch {
    pub range: Range<usize>,
    pub is_noise: bool,
}

const PROBE_SIZE: usize = 1 << 16;
const SMALLEST_NOISE: usize = 1 << 12;

/// Cuts `range` where noise starts and ends. Whatever a repeat covers is never noise.
pub(crate) fn split_at_noise(data: &[u8], range: Range<usize>, repeats: &[Repeat]) -> Vec<Stretch> {
    let mut detector = NoiseDetector::new(data, range.start);
    let mut stretches = Vec::new();
    let mut position = range.start;

    for repeat in repeats {
        let covered = repeat.start.clamp(position, range.end)..repeat.end().clamp(position, range.end);
        probe(&mut detector, position..covered.start, &mut stretches);
        extend_last(&mut stretches, Stretch { range: covered.clone(), is_noise: false });
        position = covered.end;
    }

    probe(&mut detector, position..range.end, &mut stretches);

    stretches
}

fn probe(detector: &mut NoiseDetector, range: Range<usize>, stretches: &mut Vec<Stretch>) {
    let mut start = range.start;
    while start < range.end {
        let end = range.end.min((start / PROBE_SIZE + 1) * PROBE_SIZE);
        let is_noise = end - start >= SMALLEST_NOISE && detector.is_noise(start..end);
        extend_last(stretches, Stretch { range: start..end, is_noise });
        start = end;
    }
}

/// Appends `next`, as part of the last stretch if it is of the same kind.
fn extend_last(stretches: &mut Vec<Stretch>, next: Stretch) {
    if next.range.is_empty() {
        return;
    }

    match stretches.last_mut() {
        Some(last) if last.is_noise == next.is_noise => last.range.end = next.range.end,
        _ => stretches.push(next),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(len: usize) -> Vec<u8> {
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;

        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 32) as u8
            })
            .collect()
    }

    #[test]
    fn noise_is_told_from_text() {
        let mut data = b"some text that repeats itself, ".repeat(PROBE_SIZE / 31 + 1);
        data.truncate(PROBE_SIZE);
        data.extend(noise(2 * PROBE_SIZE));
        let stretches = split_at_noise(&data, 0..data.len(), &[]);

        assert_eq!(
            stretches,
            [
                Stretch { range: 0..PROBE_SIZE, is_noise: false },
                Stretch { range: PROBE_SIZE..3 * PROBE_SIZE, is_noise: true },
            ]
        );
    }

    #[test]
    fn repeated_noise_is_worth_encoding() {
        let data = noise(3 * PROBE_SIZE);
        let repeat = Repeat { start: PROBE_SIZE, length: PROBE_SIZE, distance: PROBE_SIZE };
        let stretches = split_at_noise(&data, 0..data.len(), &[repeat]);
        let kinds: Vec<bool> = stretches.iter().map(|stretch| stretch.is_noise).collect();

        assert_eq!(kinds, [true, false, true]);
    }
}
