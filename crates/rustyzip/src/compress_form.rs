use std::path::{Path, PathBuf};

use rustyzip_core::{
    ArchiveFormat, CompressOptions, LEVEL_FAST, LEVEL_FASTEST, LEVEL_MAXIMUM, LEVEL_NORMAL, LEVEL_STORE, LEVEL_ULTRA,
    Method, first_output_path, format_round_size, parse_size, suggest_archive_path,
};

use crate::job::JobRequest;
use crate::source_scan::SourceScan;
use crate::text::{file_name, pluralize};

pub const DEFAULT_FORMAT: ArchiveFormat = ArchiveFormat::SevenZip;
pub const PASSWORD_MISMATCH: &str = "Passwords don't match";
pub const NO_COMPRESSION: &str = "no compression";
/// Whoever unpacks an archive should know when it takes this much memory or more. PPMd and the
/// archives of 7-Zip take up to half of it.
const DEMANDING_MEMORY: u64 = 512 << 20;
const SMALLEST_DICTIONARY_BITS: u32 = 16;
pub const LEVELS: [(u8, &str); 6] = [
    (LEVEL_STORE, "Store"),
    (LEVEL_FASTEST, "Fastest"),
    (LEVEL_FAST, "Fast"),
    (LEVEL_NORMAL, "Normal"),
    (LEVEL_MAXIMUM, "Maximum"),
    (LEVEL_ULTRA, "Ultra"),
];

pub struct CodecFacts {
    pub name: String,
    /// `None` for Deflate, whose level numbers mean something else in every encoder.
    pub strength: Option<String>,
}

pub struct CompressForm {
    inputs: Vec<PathBuf>,
    holds_one_file: bool,
    pub sources: SourceScan,
    pub archive_path: String,
    pub format: ArchiveFormat,
    pub level: u8,
    pub method: Option<Method>,
    pub dictionary_size: Option<u32>,
    pub threads: usize,
    pub solid: bool,
    pub splits: bool,
    pub part_size: String,
    pub password: String,
    pub password_confirmation: String,
    pub encrypt_names: bool,
    pub exclude: String,
    format_defaults: CompressOptions,
}

impl CompressForm {
    pub fn new(inputs: Vec<PathBuf>) -> Self {
        let defaults = CompressOptions::new(DEFAULT_FORMAT);

        Self {
            archive_path: suggest_path_text(&inputs, DEFAULT_FORMAT),
            holds_one_file: holds_one_file(&inputs),
            sources: SourceScan::start(inputs.clone(), Vec::new()),
            inputs,
            format: defaults.format,
            level: defaults.level,
            method: defaults.method,
            dictionary_size: defaults.dictionary_size,
            threads: defaults.threads,
            solid: defaults.solid,
            splits: false,
            part_size: String::new(),
            password: String::new(),
            password_confirmation: String::new(),
            encrypt_names: defaults.encrypt_names,
            exclude: String::new(),
            format_defaults: defaults,
        }
    }

    pub fn replace_inputs(&mut self, inputs: Vec<PathBuf>) {
        self.archive_path = suggest_path_text(&inputs, self.format);
        self.holds_one_file = holds_one_file(&inputs);
        self.inputs = inputs;
        self.rescan_sources();

        if self.format.is_single_file() && !self.holds_one_file {
            self.change_format(DEFAULT_FORMAT);
        }
    }

    pub fn inputs(&self) -> &[PathBuf] {
        &self.inputs
    }

    pub fn title(&self) -> String {
        match &self.inputs[..] {
            [single] => format!("Compress \"{}\"", file_name(single)),
            several => format!("Compress {}", pluralize(several.len(), "item")),
        }
    }

    pub fn input_names(&self) -> String {
        let names: Vec<String> = self.inputs.iter().map(|input| file_name(input)).collect();

        names.join(", ")
    }

    pub fn offered_formats(&self) -> Vec<ArchiveFormat> {
        ArchiveFormat::ALL.into_iter().filter(|format| self.holds_one_file || !format.is_single_file()).collect()
    }

    pub fn offered_dictionaries(&self) -> Vec<u32> {
        let largest = self.options_at(self.level).largest_dictionary();
        let powers_of_two = (SMALLEST_DICTIONARY_BITS..u32::BITS).map(|bits| 1 << bits);

        powers_of_two.take_while(|size| *size < largest).chain([largest]).collect()
    }

    pub fn change_format(&mut self, format: ArchiveFormat) {
        let defaults = CompressOptions::new(format);

        let is_suggestion = self.archive_path == suggest_path_text(&self.inputs, self.format);
        self.archive_path = if is_suggestion {
            suggest_path_text(&self.inputs, format)
        } else {
            swap_extension(&self.archive_path, self.format, format)
        };

        self.format = format;
        self.method = defaults.method;
        self.dictionary_size = defaults.dictionary_size;
        self.solid = defaults.solid;
        self.encrypt_names = defaults.encrypt_names;
        self.format_defaults = defaults;

        if !format.supports_password() {
            self.password.clear();
            self.password_confirmation.clear();
        }
    }

    pub fn change_method(&mut self, method: Method) {
        self.method = Some(method);
        self.dictionary_size = None;
    }

    pub fn rescan_sources(&mut self) {
        self.sources = SourceScan::start(self.inputs.clone(), self.read_exclude_patterns());
    }

    pub fn describe_level(&self) -> String {
        let Some(CodecFacts { name, strength }) = self.codec_facts(self.level) else {
            return format!("{}: {NO_COMPRESSION}.", level_name(self.level));
        };

        // Formats that cannot store pack at the lowest level as they do at the next one.
        let level = level_name(self.level.max(LEVEL_FASTEST));
        let strength = strength.map(|strength| format!(", {strength}")).unwrap_or_default();

        format!("{level}: {name}{strength}, on {}.", pluralize(self.threads, "thread"))
    }

    pub fn codec_facts(&self, level: u8) -> Option<CodecFacts> {
        let options = self.options_at(level);
        let codec = options.codec()?;
        let strength = match options.effective_dictionary_size() {
            Some(size) => Some(format!("{} dictionary", format_round_size(u64::from(size)))),
            None if codec == Method::Deflate => None,
            None => Some(format!("level {}", options.codec_level()?)),
        };

        let name = if options.may_use_ppmd() { format!("{codec} or {}", Method::Ppmd) } else { codec.to_string() };

        Some(CodecFacts { name, strength })
    }

    /// Unpacking takes as much memory as the dictionary has, and that never gets larger than the
    /// files need.
    pub fn unpacking_note(&self) -> Option<String> {
        let dictionary = u64::from(self.options_at(self.level).effective_dictionary_size()?);
        let memory = dictionary.min(self.most_packed_together()?.next_power_of_two());
        let is_demanding = memory >= DEMANDING_MEMORY;

        is_demanding.then(|| format!("Unpacking needs about {} of memory.", format_round_size(memory)))
    }

    fn most_packed_together(&self) -> Option<u64> {
        let sources = self.sources.summary()?;
        let is_apart = self.format.supports_solid() && !self.solid;

        Some(if is_apart { sources.largest_file } else { sources.bytes })
    }

    pub fn compatibility_note(&self) -> Option<&'static str> {
        let is_foreign_to_seven_zip = self.format == ArchiveFormat::SevenZip && self.method == Some(Method::Zstd);

        is_foreign_to_seven_zip.then_some("7-Zip cannot unpack a 7z made with Zstandard.")
    }

    fn options_at(&self, level: u8) -> CompressOptions {
        CompressOptions {
            level,
            method: self.method,
            dictionary_size: self.dictionary_size,
            solid: self.solid,
            ..self.format_defaults.clone()
        }
    }

    pub fn passwords_match(&self) -> bool {
        self.password == self.password_confirmation
    }

    pub fn build_request(&self) -> Result<JobRequest, String> {
        let output = self.archive_path.trim();
        if output.is_empty() {
            return Err("Enter the path of the archive to create.".to_string());
        }

        let options = self.build_options()?;
        let output = PathBuf::from(output);
        refuse_existing_output(&output, options.volume_size)?;

        Ok(JobRequest::Compress { inputs: self.inputs.clone(), output, options })
    }

    fn build_options(&self) -> Result<CompressOptions, String> {
        let mut options = CompressOptions::new(self.format);
        options.level = self.level;
        options.method = self.method;
        options.dictionary_size = self.dictionary_size;
        options.threads = self.threads;
        options.solid = self.solid;
        options.volume_size = self.read_part_size()?;
        options.password = self.read_password()?;
        options.encrypt_names = self.encrypt_names;
        options.exclude = self.read_exclude_patterns();

        Ok(options)
    }

    fn read_part_size(&self) -> Result<Option<u64>, String> {
        if !self.splits {
            return Ok(None);
        }

        parse_size(&self.part_size).map(Some).map_err(|error| error.to_string())
    }

    fn read_password(&self) -> Result<Option<String>, String> {
        if !self.passwords_match() {
            return Err(PASSWORD_MISMATCH.to_string());
        }

        if self.password.is_empty() && self.encrypt_names {
            return Err("Hiding file names needs a password.".to_string());
        }

        Ok((!self.password.is_empty()).then(|| self.password.clone()))
    }

    fn read_exclude_patterns(&self) -> Vec<String> {
        self.exclude.lines().map(str::trim).filter(|pattern| !pattern.is_empty()).map(str::to_string).collect()
    }
}

pub fn level_name(level: u8) -> &'static str {
    LEVELS.iter().find(|(value, _)| *value == level).map(|(_, name)| *name).expect("the level is one of LEVELS")
}

fn holds_one_file(inputs: &[PathBuf]) -> bool {
    matches!(inputs, [single] if single.is_file())
}

fn swap_extension(path: &str, old: ArchiveFormat, new: ArchiveFormat) -> String {
    let old_suffix = format!(".{}", old.extension());
    let stem = path.strip_suffix(&old_suffix).unwrap_or(path);

    format!("{stem}.{}", new.extension())
}

fn suggest_path_text(inputs: &[PathBuf], format: ArchiveFormat) -> String {
    match suggest_archive_path(inputs, format) {
        Some(path) => path.display().to_string(),
        None => String::new(),
    }
}

pub fn refuse_existing_output(output: &Path, volume_size: Option<u64>) -> Result<(), String> {
    let first_file = first_output_path(output, volume_size);
    if first_file.exists() {
        return Err(format!("{} already exists; pick another name.", first_file.display()));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use rustyzip_core::{Progress, compress};
    use tempfile::TempDir;

    use super::*;
    use crate::testing::write_note;

    fn form(format: ArchiveFormat) -> CompressForm {
        let mut form = CompressForm::new(vec![PathBuf::from("notes")]);
        form.threads = 4;
        form.change_format(format);

        form
    }

    #[test]
    fn a_dictionary_is_shown_as_a_round_size() {
        let mut form = form(ArchiveFormat::SevenZip);
        form.dictionary_size = Some(1 << 30);

        assert_eq!(form.describe_level(), "Normal: LZMA2, 1 GiB dictionary, on 4 threads.");
    }

    #[test]
    fn deflate_is_shown_without_a_level() {
        let form = form(ArchiveFormat::Zip);

        assert_eq!(form.describe_level(), "Normal: Deflate, on 4 threads.");
        assert_eq!(form.codec_facts(LEVEL_ULTRA).unwrap().strength, None);
    }

    #[test]
    fn ppmd_is_shown_where_it_may_pack_texts() {
        let mut form = form(ArchiveFormat::SevenZip);
        form.level = LEVEL_ULTRA;
        form.dictionary_size = Some(1 << 30);
        assert_eq!(form.describe_level(), "Ultra: LZMA2 or PPMd, 1 GiB dictionary, on 4 threads.");

        form.solid = false;
        assert_eq!(form.describe_level(), "Ultra: LZMA2, 1 GiB dictionary, on 4 threads.");
    }

    #[test]
    fn only_formats_that_can_store_are_shown_to_do_so() {
        let mut form = form(ArchiveFormat::SevenZip);
        form.level = LEVEL_STORE;
        assert_eq!(form.describe_level(), "Store: no compression.");

        form.change_format(ArchiveFormat::TarBzip2);
        assert_eq!(form.describe_level(), "Fastest: BZip2, level 1, on 4 threads.");
    }

    #[test]
    fn the_engine_takes_every_offered_dictionary_and_none_that_is_larger() {
        let folder = TempDir::new().unwrap();
        let inputs = [write_note(folder.path())];
        let mut form = form(ArchiveFormat::SevenZip);

        for method in [Method::Lzma, Method::Lzma2] {
            form.change_method(method);
            let sizes = form.offered_dictionaries();
            let mut pack = |size: u32| {
                form.dictionary_size = Some(size);
                let output = folder.path().join(format!("{method}-{size}.7z"));
                compress(&inputs, &output, &form.build_options().unwrap(), &Progress::default())
            };

            assert!(sizes.iter().all(|size| pack(*size).is_ok()), "{method}");
            assert!(pack(sizes.last().unwrap() + 1).is_err(), "{method}");
        }
    }

    #[test]
    fn a_big_dictionary_comes_with_a_word_about_memory() {
        let mut form = form(ArchiveFormat::TarXz);
        form.sources = SourceScan::of_files(1, 10 << 30);

        form.dictionary_size = Some(256 << 20);
        assert_eq!(form.unpacking_note(), None);

        form.dictionary_size = form.offered_dictionaries().last().copied();
        assert_eq!(form.unpacking_note().unwrap(), "Unpacking needs about 3.75 GiB of memory.");
    }

    #[test]
    fn a_few_files_need_little_memory_whatever_the_dictionary() {
        let mut form = form(ArchiveFormat::SevenZip);
        form.dictionary_size = Some(1 << 30);

        form.sources = SourceScan::of_files(2, 100 << 20);
        assert_eq!(form.unpacking_note(), None);

        form.sources = SourceScan::of_files(4, 100 << 20);
        assert_eq!(form.unpacking_note().unwrap(), "Unpacking needs about 512 MiB of memory.");
    }

    #[test]
    fn files_that_are_packed_apart_need_no_more_memory_than_the_largest() {
        let mut form = form(ArchiveFormat::SevenZip);
        form.sources = SourceScan::of_files(100, 100 << 20);
        form.dictionary_size = Some(1 << 30);
        assert!(form.unpacking_note().is_some());

        form.solid = false;
        assert_eq!(form.unpacking_note(), None);
    }

    #[test]
    fn only_zstandard_in_a_7z_is_foreign_to_7_zip() {
        let mut form = form(ArchiveFormat::SevenZip);
        assert_eq!(form.compatibility_note(), None);

        form.change_method(Method::Zstd);
        assert!(form.compatibility_note().is_some());

        form.change_format(ArchiveFormat::Zip);
        form.change_method(Method::Zstd);
        assert_eq!(form.compatibility_note(), None);
    }
}
