//! The decoders must read what other encoders write, and must not trust the data.

use std::io::{self, Cursor, ErrorKind, Read, Write};

use liblzma::stream::{Filters, LzmaOptions, Stream};
use rustyzip_lzma::{Lzma2Decoder, LzmaDecoder, dictionary_for, dictionary_from_code};

mod common;

use common::Random;

const KIB: usize = 1 << 10;
const MIB: usize = 1 << 20;
const DICTIONARY: usize = 64 * KIB;
/// The first chunk of an LZMA2 stream also has a byte for the properties.
const HEADER_OF_CHUNK: usize = 6;

/// Literal context bits, literal position bits, and position bits.
const PROPERTIES: [(u32, u32, u32); 5] = [(3, 0, 2), (0, 0, 0), (4, 0, 4), (0, 4, 1), (1, 2, 3)];

fn options((context, literal_position, position): (u32, u32, u32)) -> LzmaOptions {
    let mut options = LzmaOptions::new_preset(6).unwrap();
    options.dict_size(DICTIONARY as u32);
    options.literal_context_bits(context);
    options.literal_position_bits(literal_position);
    options.position_bits(position);

    options
}

fn encode(filters: &Filters, data: &[u8]) -> Vec<u8> {
    let encoder = Stream::new_raw_encoder(filters).unwrap();
    let mut writer = liblzma::write::XzEncoder::new_stream(Vec::new(), encoder);
    writer.write_all(data).unwrap();

    writer.finish().unwrap()
}

fn lzma2(properties: (u32, u32, u32), data: &[u8]) -> Vec<u8> {
    let mut filters = Filters::new();
    filters.lzma2(&options(properties));

    encode(&filters, data)
}

fn lzma(properties: (u32, u32, u32), data: &[u8]) -> Vec<u8> {
    let mut filters = Filters::new();
    filters.lzma1(&options(properties));

    encode(&filters, data)
}

/// Has the first of the properties. The other encoder always puts a mark at the end.
fn lzma_without_end_mark(data: &[u8]) -> Vec<u8> {
    const HAS_END_MARK: bool = false;

    let mut options = lzma_rust2::LzmaOptions::with_preset(6);
    options.dict_size = DICTIONARY as u32;
    let mut writer = lzma_rust2::LzmaWriter::new_no_header(Vec::new(), &options, HAS_END_MARK).unwrap();
    writer.write_all(data).unwrap();

    writer.finish().unwrap()
}

fn header((context, literal_position, position): (u32, u32, u32)) -> [u8; 5] {
    let [a, b, c, d] = (DICTIONARY as u32).to_le_bytes();

    [((position * 5 + literal_position) * 9 + context) as u8, a, b, c, d]
}

/// Gives one byte per read, as slow sources do.
struct ByteByByte<R>(R);

impl<R: Read> Read for ByteByByte<R> {
    fn read(&mut self, space: &mut [u8]) -> io::Result<usize> {
        let size = space.len().min(1);

        self.0.read(&mut space[..size])
    }
}

/// All data up to the end or to the first error, and that error.
fn read_all(mut decoder: impl Read) -> (Vec<u8>, io::Result<usize>) {
    let mut data = Vec::new();
    let result = decoder.read_to_end(&mut data);

    (data, result)
}

/// A copy of `packed` with a few wrong bytes, or with a part cut out or put in twice.
fn damage(random: &mut Random, packed: &[u8]) -> Vec<u8> {
    let mut damaged = packed.to_vec();
    let start = random.below(packed.len());
    let end = packed.len().min(start + 1 + random.below(1000));
    match random.below(4) {
        0 => damaged[start] ^= 1 << random.below(8),
        1 => damaged[start..end].fill(random.next() as u8),
        2 => drop(damaged.drain(start..end)),
        _ => drop(damaged.splice(start..start, packed[start..end].iter().copied())),
    }

    damaged
}

#[test]
fn streams_of_other_encoders_are_read() {
    let data = Random::new(1).mixture(3 * MIB);

    for properties in PROPERTIES {
        let packed = lzma2(properties, &data);
        let (unpacked, result) = read_all(Lzma2Decoder::new(&packed[..], DICTIONARY).unwrap());
        assert!(result.is_ok() && unpacked == data, "LZMA2 with {properties:?}");

        let packed = lzma(properties, &data);
        let decoder = LzmaDecoder::new(&packed[..], header(properties), data.len() as u64).unwrap();
        let (unpacked, result) = read_all(decoder);
        assert!(result.is_ok() && unpacked == data, "LZMA with {properties:?}");
    }
}

#[test]
fn every_size_is_read() {
    let mut random = Random::new(2);

    for size in (0..300).chain([DICTIONARY - 1, DICTIONARY, DICTIONARY + 1, 2 * MIB, 2 * MIB + 1]) {
        let data = random.mixture(size);
        let (unpacked, result) = read_all(Lzma2Decoder::new(&lzma2(PROPERTIES[0], &data)[..], DICTIONARY).unwrap());
        assert!(result.is_ok() && unpacked == data, "LZMA2 of {size} bytes");

        let packed = lzma(PROPERTIES[0], &data);
        let (unpacked, result) = read_all(LzmaDecoder::new(&packed[..], header(PROPERTIES[0]), size as u64).unwrap());
        assert!(result.is_ok() && unpacked == data, "LZMA of {size} bytes");
    }
}

/// Without a mark at the end, a size that is wrong by a few bytes cannot be told from the right one.
#[test]
fn lzma_ends_where_its_size_says() {
    let data = Random::new(9).mixture(200 * KIB);
    let size = data.len();

    for (packed, error) in [(lzma(PROPERTIES[0], &data), 1), (lzma_without_end_mark(&data), 1000)] {
        let is_read = |size: usize| {
            let decoder = LzmaDecoder::new(&packed[..], header(PROPERTIES[0]), size as u64).unwrap();

            read_all(decoder).1.is_ok()
        };

        assert!(is_read(size));

        for wrong_size in [0, size / 2, size - error, size + error] {
            assert!(!is_read(wrong_size), "{wrong_size} instead of {size}");
        }
    }
}

#[test]
fn small_reads_change_nothing() {
    let data = Random::new(3).mixture(300 * KIB);
    let source = ByteByByte(Cursor::new(lzma2(PROPERTIES[0], &data)));
    let (unpacked, result) = read_all(ByteByByte(Lzma2Decoder::new(source, DICTIONARY).unwrap()));
    assert!(result.is_ok() && unpacked == data);

    let source = ByteByByte(Cursor::new(lzma(PROPERTIES[0], &data)));
    let decoder = LzmaDecoder::new(source, header(PROPERTIES[0]), data.len() as u64).unwrap();
    let (unpacked, result) = read_all(ByteByByte(decoder));
    assert!(result.is_ok() && unpacked == data);
}

#[test]
fn damage_never_does_more_than_fail() {
    let mut random = Random::new(4);
    let data = random.mixture(400 * KIB);
    let intact = lzma2(PROPERTIES[0], &data);
    let intact_plain = lzma(PROPERTIES[0], &data);

    for _ in 0..400 {
        let damaged = damage(&mut random, &intact);
        let (unpacked, result) = read_all(Lzma2Decoder::new(&damaged[..], DICTIONARY).unwrap());
        assert!(result.is_err() || unpacked.len() <= 2 * data.len());

        let damaged = damage(&mut random, &intact_plain);
        if let Ok(decoder) = LzmaDecoder::new(&damaged[..], header(PROPERTIES[0]), data.len() as u64) {
            let (unpacked, result) = read_all(decoder);
            assert!(result.is_err() || unpacked.len() == data.len());
        }
    }
}

#[test]
fn noise_never_does_more_than_fail() {
    let mut random = Random::new(5);

    for control in 0..=255 {
        let mut noise = random.noise(100 * KIB);
        noise[0] = control;
        noise[HEADER_OF_CHUNK] = 0;
        let _ = read_all(Lzma2Decoder::new(&noise[..], DICTIONARY).unwrap());

        let header = [control, 0, 0, 1, 0];
        if let Ok(decoder) = LzmaDecoder::new(&noise[HEADER_OF_CHUNK..], header, 10 * MIB as u64) {
            let _ = read_all(decoder);
        }
    }
}

#[test]
fn packed_data_has_to_start_with_zero() {
    let data = Random::new(8).mixture(1000);
    let mut packed = lzma2(PROPERTIES[0], &data);
    packed[HEADER_OF_CHUNK] = 1;
    let (_, result) = read_all(Lzma2Decoder::new(&packed[..], DICTIONARY).unwrap());
    assert_eq!(result.unwrap_err().kind(), ErrorKind::InvalidData);

    let mut packed = lzma(PROPERTIES[0], &data);
    packed[0] = 1;
    let decoder = LzmaDecoder::new(&packed[..], header(PROPERTIES[0]), data.len() as u64);
    assert_eq!(decoder.err().unwrap().kind(), ErrorKind::InvalidData);
}

#[test]
fn a_cut_off_stream_gives_its_start_and_an_error() {
    let data = Random::new(6).words(6 * MIB);
    let packed = lzma2(PROPERTIES[0], &data);
    let (unpacked, result) = read_all(Lzma2Decoder::new(&packed[..packed.len() / 2], DICTIONARY).unwrap());

    assert_eq!(result.unwrap_err().kind(), ErrorKind::UnexpectedEof);
    assert!(unpacked.len() > data.len() / 3 && data.starts_with(&unpacked));
}

#[test]
fn an_error_of_the_source_comes_through_once() {
    struct Broken;

    impl Read for Broken {
        fn read(&mut self, _space: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("the disk is gone"))
        }
    }

    let data = Random::new(7).words(MIB);
    let packed = lzma2(PROPERTIES[0], &data);
    let mut decoder = Lzma2Decoder::new(packed[..packed.len() / 2].chain(Broken), DICTIONARY).unwrap();
    let mut unpacked = Vec::new();

    assert_eq!(decoder.read_to_end(&mut unpacked).unwrap_err().to_string(), "the disk is gone");
    assert_eq!(decoder.read(&mut [0]).unwrap_err().kind(), ErrorKind::InvalidData);
}

#[test]
fn copies_from_before_the_dictionary_are_refused() {
    let noise = Random::new(8).noise(2 * DICTIONARY);
    let data = [&noise[..], &vec![0; 5 * MIB], &noise].concat();
    let mut options = options(PROPERTIES[0]);
    options.dict_size(8 * MIB as u32);
    let mut filters = Filters::new();
    filters.lzma2(&options);
    let packed = encode(&filters, &data);

    let (unpacked, result) = read_all(Lzma2Decoder::new(&packed[..], 8 * MIB).unwrap());
    assert!(result.is_ok() && unpacked == data);

    let (_, result) = read_all(Lzma2Decoder::new(&packed[..], DICTIONARY).unwrap());
    assert_eq!(result.unwrap_err().kind(), ErrorKind::InvalidData);
}

#[test]
fn a_copy_from_before_the_dictionary_leaves_nothing_behind() {
    const SMALLEST_DICTIONARY: usize = 4 * KIB;
    let text = Random::new(9).words(50 * KIB);
    let mut far_copy = lzma2(PROPERTIES[0], &[&text[..], &text[..1000]].concat());
    far_copy.pop();
    let raw_chunk = [&[0x02, 0x1F, 0xFF][..], &[0; 8 * KIB]].concat();
    let literal_chunk = [0x80, 0, 0, 0, 4, 0, 0, 0, 0, 0];
    let stream = [&far_copy[..], &raw_chunk, &literal_chunk].concat();
    let (_, result) = read_all(Lzma2Decoder::new(&stream[..], SMALLEST_DICTIONARY).unwrap());

    assert_eq!(result.unwrap_err().kind(), ErrorKind::InvalidData);
}

#[test]
fn a_header_without_a_dictionary_means_the_smallest_one() {
    let data = Random::new(10).words(100 * KIB);
    let mut options = options(PROPERTIES[0]);
    options.dict_size(4 * KIB as u32);
    let mut filters = Filters::new();
    filters.lzma1(&options);
    let [properties, ..] = header(PROPERTIES[0]);
    let without_dictionary = [properties, 0, 0, 0, 0];
    let packed = encode(&filters, &data);
    let (unpacked, result) = read_all(LzmaDecoder::new(&packed[..], without_dictionary, data.len() as u64).unwrap());

    assert!(result.is_ok() && unpacked == data);
}

#[test]
fn dictionary_sizes_have_codes() {
    let sizes = [(0, 4 * KIB), (1, 6 * KIB), (24, 16 * MIB), (39, 3 << 30)];

    for (code, size) in sizes {
        assert_eq!(dictionary_from_code(code), Some(size as u32));
        assert_eq!(dictionary_for(size as u64), (code, size as u64));
    }

    assert_eq!(dictionary_from_code(40), Some(u32::MAX));
    assert_eq!(dictionary_from_code(41), None);
}
