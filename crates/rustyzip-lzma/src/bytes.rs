use std::ops::Range;

const WORD: usize = size_of::<u64>();

#[inline(always)]
pub(crate) fn load_u32(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(data[at..at + size_of::<u32>()].try_into().expect("the slice is four bytes long"))
}

#[inline(always)]
fn load_word(data: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(data[at..at + WORD].try_into().expect("the slice is a word long"))
}

/// How many bytes from `earlier` on equal those from `later` on, up to `span.end`. The first
/// `span.start` are known to be equal.
#[inline(always)]
pub(crate) fn common_length(data: &[u8], (earlier, later): (usize, usize), span: Range<usize>) -> usize {
    let limit = span.end;
    let ours = &data[later..later + limit];
    let theirs = &data[earlier..earlier + limit];

    let mut length = span.start;
    while length + WORD <= limit {
        let difference = load_word(ours, length) ^ load_word(theirs, length);
        if difference != 0 {
            return length + (difference.trailing_zeros() / u8::BITS) as usize;
        }

        length += WORD;
    }

    while length < limit && ours[length] == theirs[length] {
        length += 1;
    }

    length
}

/// Whether at least `SHORTEST_MATCH` bytes are equal at two places that both have them.
#[inline(always)]
pub(crate) fn starts_alike(data: &[u8], earlier: usize, later: usize) -> bool {
    data[earlier..earlier + 2] == data[later..later + 2]
}

/// Asks the processor to fetch what will be needed soon. Most of the match finder's time goes
/// into waiting for memory.
#[inline(always)]
pub(crate) fn prefetch<T>(items: &[T], index: usize) {
    #[cfg(target_arch = "x86_64")]
    if let Some(item) = items.get(index) {
        // SAFETY: the pointer comes from a live reference, and a prefetch has no other effect.
        unsafe {
            std::arch::x86_64::_mm_prefetch(std::ptr::from_ref(item).cast(), std::arch::x86_64::_MM_HINT_T0);
        }
    }

    #[cfg(not(target_arch = "x86_64"))]
    let _ = (items, index);
}
