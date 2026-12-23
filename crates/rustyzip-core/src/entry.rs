use std::time::SystemTime;

/// One item of an archive's listing.
#[derive(Debug, Clone)]
pub struct EntryInfo {
    pub path: String,
    pub is_dir: bool,
    /// `None` where the format does not record it, as in a gzip stream.
    pub size: Option<u64>,
    pub packed_size: Option<u64>,
    pub modified: Option<SystemTime>,
    pub encrypted: bool,
    pub method: Option<String>,
    pub crc: Option<u32>,
}
