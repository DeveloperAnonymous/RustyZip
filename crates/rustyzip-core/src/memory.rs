/// How much memory the computer has, if the system tells.
pub(crate) fn physical_memory() -> Option<u64> {
    // SAFETY: the function has no arguments and no side effects.
    let bytes = unsafe { liblzma_sys::lzma_physmem() };

    (bytes > 0).then_some(bytes)
}
