use crate::options::LEVEL_MAXIMUM;

use super::StreamCompressor;

const TRIAL_LEVEL: u32 = 1;

/// Packing less than this takes hardly longer than trying it.
const SMALLEST_DATA: usize = 128 << 10;
const SAMPLE_SIZE: usize = 4 << 10;
const SAMPLE_DISTANCE: usize = 64 << 10;
/// With fewer, what holds for the samples may not hold for all of the data.
const FEWEST_SAMPLES: usize = 4;

const LEAST_GAIN_PERCENT: usize = 2;
/// Files that are packed already may end with a long list of what is in them, which is worth
/// packing. The notes that a photo starts with are too short for that, and gain less than this.
const LEAST_GAIN_AT_ENDS_PERCENT: usize = 33;

/// Tells from a few samples of the data whether Deflate can make it smaller.
pub(super) struct Trial {
    compressor: StreamCompressor,
}

impl Trial {
    /// There is none from maximum on, where a small gain is worth the time too.
    pub fn for_level(level: u8) -> Option<Self> {
        (level < LEVEL_MAXIMUM).then(|| Self { compressor: StreamCompressor::new(TRIAL_LEVEL) })
    }

    pub fn is_promising(&mut self, data: &[u8]) -> bool {
        if data.len() < SMALLEST_DATA {
            return true;
        }

        let samples: Vec<&[u8]> = sample_starts(data.len()).map(|start| &data[start..][..SAMPLE_SIZE]).collect();
        let ends = [&data[..SAMPLE_SIZE], &data[data.len() - SAMPLE_SIZE..]];

        self.shrinks_by(LEAST_GAIN_PERCENT, &samples.concat())
            || ends.iter().any(|end| self.shrinks_by(LEAST_GAIN_AT_ENDS_PERCENT, end))
    }

    fn shrinks_by(&mut self, percent: usize, data: &[u8]) -> bool {
        self.compressor.pack(data).len() * 100 <= data.len() * (100 - percent)
    }
}

/// Where the samples are, each in the middle of its part of the data.
fn sample_starts(size: usize) -> impl Iterator<Item = usize> {
    let count = (size / SAMPLE_DISTANCE).max(FEWEST_SAMPLES);

    (0..count).map(move |number| (2 * number + 1) * size / (2 * count) - SAMPLE_SIZE / 2)
}

#[cfg(test)]
mod tests {
    use super::{SAMPLE_SIZE, SMALLEST_DATA, Trial, sample_starts};
    use crate::options::{LEVEL_MAXIMUM, LEVEL_NORMAL};
    use crate::test_data::noise;

    const MIB: usize = 1 << 20;

    #[test]
    fn samples_lie_within_the_data() {
        for size in [SMALLEST_DATA, SMALLEST_DATA + 1, MIB - 1, MIB, 3_333_333, 4 * MIB, 64 * MIB] {
            let starts: Vec<usize> = sample_starts(size).collect();
            assert!(starts.is_sorted_by(|one, next| one + SAMPLE_SIZE <= *next), "{size}: {starts:?}");
            assert!(starts.last().is_some_and(|start| start + SAMPLE_SIZE <= size), "{size}: {starts:?}");
        }
    }

    #[test]
    fn only_noise_is_not_worth_packing() {
        let mut trial = Trial::for_level(LEVEL_NORMAL).unwrap();

        for size in [SMALLEST_DATA, MIB / 2, 2 * MIB] {
            let noise = noise(size);
            let slightly_better: Vec<u8> = noise.iter().map(|byte| byte % 200).collect();

            assert!(!trial.is_promising(&noise), "{size}");
            assert!(trial.is_promising(&slightly_better), "{size}");
            assert!(trial.is_promising(&noise[..SMALLEST_DATA - 1]), "too small for a trial");
        }
    }

    #[test]
    fn noise_with_text_at_an_end_is_worth_packing() {
        let mut trial = Trial::for_level(LEVEL_NORMAL).unwrap();
        let (noise, text) = (noise(MIB), b"the name of a file ".repeat(1000));

        assert!(trial.is_promising(&[&noise[..], &text].concat()));
        assert!(trial.is_promising(&[&text, &noise[..]].concat()));
        assert!(!trial.is_promising(&[&text[..SAMPLE_SIZE / 4], &noise].concat()), "a few notes");
    }

    #[test]
    fn small_gains_count_from_maximum_on() {
        assert!(Trial::for_level(LEVEL_MAXIMUM).is_none());
    }
}
