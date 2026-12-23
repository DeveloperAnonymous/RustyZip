/// Bytes that no method can make smaller, the same ones every time.
pub(crate) fn noise(length: usize) -> Vec<u8> {
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;

        state as u8
    };

    (0..length).map(|_| next()).collect()
}
