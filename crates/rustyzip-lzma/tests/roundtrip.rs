//! Whatever the encoder writes must come back unchanged from our own decoder and two others.

use std::io::Read;
use std::sync::atomic::{AtomicUsize, Ordering};

use liblzma::stream::{Filters, LzmaOptions, Stream};
use rustyzip_lzma::{
    Cancelled, Lzma2Decoder, Packed, Parsing, Piece, Properties, RepeatSearch, StreamSettings, Supply, encode,
};

mod common;

use common::Random;

const KIB: usize = 1 << 10;
const MIB: usize = 1 << 20;

const QUICK: Parsing = Parsing::Quick { depth: 1 };
const THOROUGH: Parsing = Parsing::Optimal { nice_length: 64, depth: 32 };
const LIGHT: Parsing = Parsing::Optimal { nice_length: 16, depth: 4 };

fn settings(parsing: Parsing) -> StreamSettings {
    StreamSettings {
        properties: Properties::default(),
        parsing,
        reach: 2 * MIB,
        tree_span: 2 * MIB,
        tree_count: 1 << 20,
        repeats: RepeatSearch { shortest: 32, sparsity: 5 },
        block: usize::MAX,
        section: 256 * KIB,
        batch: 3 * MIB,
        threads: 4,
    }
}

/// Streams of the given data, each noted by its number.
struct Streams<'a> {
    streams: &'a [Vec<u8>],
    number: usize,
    position: usize,
}

impl<'a> Streams<'a> {
    fn new(streams: &'a [Vec<u8>]) -> Self {
        Self { streams, number: 0, position: 0 }
    }
}

impl Supply for Streams<'_> {
    type Note = usize;
    type Error = Cancelled;

    fn fill(&mut self, space: &mut [u8]) -> Result<Vec<Piece<usize>>, Cancelled> {
        let mut pieces = Vec::new();

        let mut used = 0;
        while self.number < self.streams.len() && used < space.len() {
            let rest = &self.streams[self.number][self.position..];
            let length = rest.len().min(space.len() - used);
            space[used..used + length].copy_from_slice(&rest[..length]);
            used += length;
            self.position += length;
            let is_complete = length == rest.len();
            pieces.push(Piece { length, ending: is_complete.then_some(self.number) });

            if is_complete {
                self.number += 1;
                self.position = 0;
            }
        }

        Ok(pieces)
    }
}

fn encode_all(settings: &StreamSettings, streams: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let mut finished = Vec::new();
    let mut current = Vec::new();
    let mut covered = 0;
    let reported = AtomicUsize::new(0);
    let report = |bytes| {
        reported.fetch_add(bytes, Ordering::Relaxed);
        Ok(())
    };
    let output = |packed: Packed<usize>| {
        current.extend(packed.bytes);
        covered += packed.source.length;

        if let Some(number) = packed.source.ending {
            assert_eq!(number, finished.len(), "streams must stay in order");
            finished.push(std::mem::take(&mut current));
        }

        Ok(())
    };
    encode(settings, Streams::new(streams), &report, output).expect("nothing cancels this");
    let length = streams.iter().map(Vec::len).sum::<usize>();
    assert_eq!((reported.into_inner(), covered), (length, length));

    finished
}

fn decode_with_liblzma(packed: &[u8], dictionary: usize) -> Vec<u8> {
    let mut options = LzmaOptions::new_preset(6).expect("6 is a preset");
    options.dict_size(dictionary as u32);
    let mut filters = Filters::new();
    filters.lzma2(&options);
    let stream = Stream::new_raw_decoder(&filters).expect("the filters are valid");
    let mut data = Vec::new();
    liblzma::read::XzDecoder::new_stream(packed, stream).read_to_end(&mut data).expect("the stream is valid");

    data
}

fn decode_with_lzma_rust2(packed: &[u8], dictionary: usize) -> Vec<u8> {
    let mut data = Vec::new();
    lzma_rust2::Lzma2Reader::new(packed, dictionary as u32, None).read_to_end(&mut data).expect("the stream is valid");

    data
}

fn decode(packed: &[u8], dictionary: usize) -> Vec<u8> {
    let mut data = Vec::new();
    Lzma2Decoder::new(packed, dictionary).unwrap().read_to_end(&mut data).expect("the stream is valid");

    data
}

fn check(settings: &StreamSettings, streams: &[Vec<u8>]) -> usize {
    let packed = encode_all(settings, streams);
    assert_eq!(packed.len(), streams.len());

    for (packed, data) in packed.iter().zip(streams) {
        assert!(decode(packed, settings.reach) == *data, "our decoder disagrees");
        assert!(decode_with_liblzma(packed, settings.reach) == *data, "liblzma disagrees");
        assert!(decode_with_lzma_rust2(packed, settings.reach) == *data, "lzma-rust2 disagrees");
    }

    packed.iter().map(Vec::len).sum()
}

#[test]
fn every_parsing_survives_mixed_data() {
    let data = Random::new(1).mixture(9 * MIB);

    for parsing in [QUICK, Parsing::Quick { depth: 4 }, LIGHT, THOROUGH] {
        check(&settings(parsing), std::slice::from_ref(&data));
    }
}

#[test]
fn every_property_survives_mixed_data() {
    let data = Random::new(2).mixture(2 * MIB);

    for (literal_context_bits, literal_position_bits, position_bits) in [(0, 0, 0), (4, 0, 0), (0, 4, 4), (1, 2, 2)] {
        let properties = Properties { literal_context_bits, literal_position_bits, position_bits };
        check(&StreamSettings { properties, ..settings(LIGHT) }, std::slice::from_ref(&data));
    }
}

#[test]
fn blocks_can_be_decoded_on_their_own() {
    let data = Random::new(3).mixture(5 * MIB);

    for block in [64 * KIB, MIB, 2 * MIB + 192 * KIB] {
        check(&StreamSettings { block, ..settings(LIGHT) }, std::slice::from_ref(&data));
    }
}

#[test]
fn streams_of_all_sizes_stay_apart() {
    let mut random = Random::new(4);
    let small_sizes: Vec<usize> = (0..300).map(|_| random.below(3000)).collect();
    let large_sizes: Vec<usize> = (0..12).map(|_| random.below(MIB)).collect();
    let mut streams: Vec<Vec<u8>> = small_sizes.into_iter().map(|size| random.words(size)).collect();
    streams.extend(large_sizes.into_iter().map(|size| random.mixture(size)));
    streams.extend([Vec::new(), vec![1], vec![2, 2], vec![3; 3]]);
    streams.push(random.mixture(4 * MIB));

    for parsing in [QUICK, THOROUGH] {
        check(&settings(parsing), &streams);
    }
}

#[test]
fn streams_may_end_where_a_batch_does() {
    let mut random = Random::new(5);
    let batch = settings(LIGHT).batch;
    let streams = [batch, batch, 1, batch - 1, 2 * batch].map(|size| random.mixture(size));

    check(&settings(LIGHT), &streams);
}

/// A single stream in pieces that end at the given places, the last of which is its own end.
struct Chopped<'a> {
    data: &'a [u8],
    ends: std::iter::Peekable<std::slice::Iter<'a, usize>>,
    position: usize,
}

impl Supply for Chopped<'_> {
    type Note = ();
    type Error = Cancelled;

    fn fill(&mut self, space: &mut [u8]) -> Result<Vec<Piece<()>>, Cancelled> {
        let limit = self.data.len().min(self.position + space.len());
        let next = &self.data[self.position..limit];
        space[..next.len()].copy_from_slice(next);

        let mut pieces = Vec::new();

        while self.position < limit {
            let piece_end = self.ends.next_if(|end| **end <= limit).copied().unwrap_or(limit);
            let is_last = piece_end == self.data.len();
            pieces.push(Piece { length: piece_end - self.position, ending: is_last.then_some(()) });
            self.position = piece_end;
        }

        Ok(pieces)
    }
}

#[test]
fn pieces_of_a_stream_are_encoded_apart() {
    let mut random = Random::new(13);
    let data = random.mixture(7 * MIB);
    let mut ends: Vec<usize> = (0..40).map(|_| 1 + random.below(data.len())).collect();
    ends.extend([MIB, 3 * MIB, 3 * MIB + 1, data.len()]);
    ends.sort_unstable();
    ends.dedup();

    for parsing in [QUICK, THOROUGH] {
        let supply = Chopped { data: &data, ends: ends.iter().peekable(), position: 0 };
        let (mut stream, mut covered) = (Vec::new(), vec![0]);
        encode(&settings(parsing), supply, &|_| Ok(()), |packed| {
            stream.extend(packed.bytes);
            covered.push(covered[covered.len() - 1] + packed.source.length);
            Ok(())
        })
        .unwrap();

        assert!(ends.iter().all(|end| covered.contains(end)), "some output has data of two pieces");
        assert!(decode(&stream, settings(parsing).reach) == data);
        assert!(decode_with_liblzma(&stream, settings(parsing).reach) == data);
    }
}

#[test]
fn a_dictionary_may_be_smaller_than_the_steps_of_the_history() {
    let mut random = Random::new(11);
    let streams = [100 * KIB + 1, 2 * MIB].map(|size| random.mixture(size));

    for reach in [4 * KIB, 32 * KIB, 64 * KIB, 100 * KIB] {
        for parsing in [QUICK, LIGHT] {
            check(&StreamSettings { reach, batch: 512 * KIB, ..settings(parsing) }, &streams);
        }
    }
}

#[test]
fn noise_costs_next_to_nothing() {
    let data = Random::new(6).noise(3 * MIB);

    for parsing in [QUICK, THOROUGH] {
        let size = check(&settings(parsing), std::slice::from_ref(&data));
        assert!(size < data.len() + data.len() / 10_000);
    }
}

#[test]
fn a_far_copy_of_noise_is_found() {
    let noise = Random::new(7).noise(MIB);
    let data = [noise.clone(), noise].concat();

    for parsing in [QUICK, THOROUGH] {
        let size = check(&settings(parsing), std::slice::from_ref(&data));
        assert!(size < MIB + 16 * KIB, "the second half should be a copy, but there are {size} bytes");
    }
}

#[test]
fn checksums_out_of_a_table_are_found_again() {
    const CHECKSUM: usize = 16;

    let mut random = Random::new(11);
    let (table, others) = (random.noise(64 * KIB), random.noise(64 * KIB));
    let beginning = [random.words(384 * KIB), table.clone(), random.words(192 * KIB)].concat();
    let size_with_references_to = |checksums: &[u8]| {
        let mut words = Random::new(12);
        let mut sorted: Vec<&[u8]> = checksums.chunks(CHECKSUM).collect();
        sorted.sort_unstable();
        let references = sorted.into_iter().flat_map(|checksum| [&words.words(9), checksum].concat());

        check(&settings(THOROUGH), &[beginning.iter().copied().chain(references).collect()])
    };

    let gain_per_checksum =
        (size_with_references_to(&others) - size_with_references_to(&table)) * CHECKSUM / table.len();
    assert!(gain_per_checksum >= CHECKSUM / 2, "{gain_per_checksum}");
}

#[test]
fn one_thread_writes_the_same_as_many() {
    let data = [Random::new(8).mixture(4 * MIB)];
    let many = encode_all(&settings(THOROUGH), &data);
    let one = encode_all(&StreamSettings { threads: 1, ..settings(THOROUGH) }, &data);

    assert!(one == many);
}

#[test]
fn the_encoder_stops_when_told_to() {
    let data = [Random::new(9).mixture(8 * MIB)];
    let report = |_| Err(Cancelled);

    for parsing in [QUICK, THOROUGH] {
        assert_eq!(encode(&settings(parsing), Streams::new(&data), &report, |_| Ok(())), Err(Cancelled));
    }
}

#[test]
fn a_failed_output_stops_the_encoder() {
    let data = [Random::new(10).mixture(8 * MIB)];
    let result = encode(&settings(THOROUGH), Streams::new(&data), &|_| Ok(()), |_| Err(Cancelled));

    assert_eq!(result, Err(Cancelled));
}

#[test]
fn a_failed_supply_stops_the_encoder() {
    struct Broken;

    impl Supply for Broken {
        type Note = ();
        type Error = Cancelled;

        fn fill(&mut self, _space: &mut [u8]) -> Result<Vec<Piece<()>>, Cancelled> {
            Err(Cancelled)
        }
    }

    assert_eq!(encode(&settings(QUICK), Broken, &|_| Ok(()), |_| Ok(())), Err(Cancelled));
}

/// Runs `encode` with the given supply and output, and tells whether it ended in a panic.
fn panics(supply: impl Supply<Note = usize, Error = Cancelled>, output: fn(Packed<usize>)) -> bool {
    let run = || {
        encode(&settings(QUICK), supply, &|_| Ok(()), |packed| {
            output(packed);
            Ok(())
        })
    };

    std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).is_err()
}

#[test]
fn a_panic_ends_all_threads() {
    struct Mistaken;

    impl Supply for Mistaken {
        type Note = usize;
        type Error = Cancelled;

        fn fill(&mut self, _space: &mut [u8]) -> Result<Vec<Piece<usize>>, Cancelled> {
            panic!("the supply made a mistake")
        }
    }

    let data = [Random::new(12).mixture(8 * MIB)];

    assert!(panics(Mistaken, |_| ()));
    assert!(panics(Streams::new(&data), |_| panic!("the output made a mistake")));
}
