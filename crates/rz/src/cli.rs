use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use rustyzip_core::{
    ArchiveFormat, CompressOptions, Error, ExtractOptions, Method, OverwriteMode, Progress, Result, available_threads,
    first_output_path, parse_size,
};

use crate::interrupt::interruptible_progress;
use crate::report::{Completion, print_line, print_listing, print_warnings, run_with_progress};

const EXIT_CODES: &str = "\
Exit codes:
  0  everything worked
  1  something failed or was left out, as the messages say
  2  the command line is wrong";

#[derive(Parser)]
#[command(name = "rz", version, about = "RustyZip: a fast archiver for 7z, zip, tar, gzip, bzip2, xz and zstd")]
#[command(after_help = EXIT_CODES)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Add files and folders to a new archive
    #[command(name = "a")]
    Add(AddArgs),
    /// Extract with full paths
    #[command(name = "x")]
    Extract(ExtractArgs),
    /// Extract every file into one folder, without paths
    #[command(name = "e")]
    ExtractFlat(ExtractArgs),
    /// List the contents of an archive
    #[command(name = "l")]
    List(ListArgs),
    /// Test an archive's integrity
    #[command(name = "t")]
    Test(TestArgs),
}

#[derive(Args)]
pub struct AddArgs {
    /// Archive to create; a split archive gets .001, .002, ... after this name
    pub archive: PathBuf,
    /// Files and folders to add
    #[arg(required = true)]
    pub inputs: Vec<PathBuf>,
    /// Archive type; by default taken from the archive's name
    #[arg(short = 't', long = "type", value_enum)]
    pub format: Option<FormatArg>,
    /// Compression level: 0 store (bz2, xz and zst still compress), 1 fastest, 3 fast, 5 normal, 7 maximum, 9 ultra.
    /// At 9, a large 7z or xz can take 4 GB of memory to unpack
    #[arg(short = 'x', long, default_value_t = rustyzip_core::LEVEL_NORMAL, value_parser = clap::value_parser!(u8).range(0..=9))]
    pub level: u8,
    /// Compression method; by default the format's best general one. At level 9, lzma2 may leave texts to ppmd, where
    /// that is smaller. 7-Zip cannot unpack a 7z made with zstd
    #[arg(short = 'm', long, value_enum)]
    pub method: Option<MethodArg>,
    /// How many threads to use
    #[arg(long, default_value_t = available_threads())]
    pub threads: usize,
    /// Encrypt with this password (AES-256)
    #[arg(short = 'p', long)]
    pub password: Option<String>,
    /// Also encrypt file names (7z)
    #[arg(long)]
    pub encrypt_names: bool,
    /// Pack files together (7z): smaller, but slower to extract single files
    #[arg(long, value_enum)]
    pub solid: Option<Switch>,
    /// Split into volumes of this size, such as 100M or 4G
    #[arg(short = 'v', long, value_parser = parse_size)]
    pub volume: Option<u64>,
    /// Dictionary size, such as 64M: how far back lzma, lzma2 and xz look for repeated data. At most 3840M, or 768M
    /// for lzma. Unpacking can take as much memory
    #[arg(short = 'd', long, value_parser = parse_size)]
    pub dictionary: Option<u64>,
    /// Leave out paths matching this glob; repeat for more
    #[arg(long = "exclude", value_name = "GLOB")]
    pub exclude: Vec<String>,
    /// Replace the archive if it already exists
    #[arg(short = 'y', long)]
    pub yes: bool,
}

#[derive(Args)]
pub struct ExtractArgs {
    /// Archive to extract
    pub archive: PathBuf,
    /// Only these archive paths; a folder takes everything under it
    pub paths: Vec<String>,
    /// Output folder
    #[arg(short = 'o', long, default_value = ".")]
    pub output: PathBuf,
    /// Password of the archive
    #[arg(short = 'p', long)]
    pub password: Option<String>,
    /// What to do when a file already exists
    #[arg(long, value_enum, default_value_t = OverwriteArg::Fail)]
    pub overwrite: OverwriteArg,
    /// How many threads to use
    #[arg(long, default_value_t = available_threads())]
    pub threads: usize,
}

#[derive(Args)]
pub struct ListArgs {
    /// Archive to list
    pub archive: PathBuf,
    /// Password of the archive, if its file names are encrypted
    #[arg(short = 'p', long)]
    pub password: Option<String>,
}

#[derive(Args)]
pub struct TestArgs {
    /// Archive to test
    pub archive: PathBuf,
    /// Password of the archive
    #[arg(short = 'p', long)]
    pub password: Option<String>,
    /// How many threads to use
    #[arg(long, default_value_t = available_threads())]
    pub threads: usize,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum FormatArg {
    #[value(name = "7z")]
    SevenZip,
    Zip,
    Tar,
    #[value(name = "tar.gz", alias = "tgz")]
    TarGzip,
    #[value(name = "tar.bz2", alias = "tbz2")]
    TarBzip2,
    #[value(name = "tar.xz", alias = "txz")]
    TarXz,
    #[value(name = "tar.zst", alias = "tzst")]
    TarZstd,
    #[value(alias = "gz")]
    Gzip,
    #[value(alias = "bz2")]
    Bzip2,
    Xz,
    #[value(alias = "zst")]
    Zstd,
}

impl From<FormatArg> for ArchiveFormat {
    fn from(format: FormatArg) -> Self {
        match format {
            FormatArg::SevenZip => ArchiveFormat::SevenZip,
            FormatArg::Zip => ArchiveFormat::Zip,
            FormatArg::Tar => ArchiveFormat::Tar,
            FormatArg::TarGzip => ArchiveFormat::TarGzip,
            FormatArg::TarBzip2 => ArchiveFormat::TarBzip2,
            FormatArg::TarXz => ArchiveFormat::TarXz,
            FormatArg::TarZstd => ArchiveFormat::TarZstd,
            FormatArg::Gzip => ArchiveFormat::Gzip,
            FormatArg::Bzip2 => ArchiveFormat::Bzip2,
            FormatArg::Xz => ArchiveFormat::Xz,
            FormatArg::Zstd => ArchiveFormat::Zstd,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub enum MethodArg {
    Copy,
    Deflate,
    Bzip2,
    Lzma,
    Lzma2,
    Ppmd,
    Xz,
    Zstd,
}

impl From<MethodArg> for Method {
    fn from(method: MethodArg) -> Self {
        match method {
            MethodArg::Copy => Method::Copy,
            MethodArg::Deflate => Method::Deflate,
            MethodArg::Bzip2 => Method::Bzip2,
            MethodArg::Lzma => Method::Lzma,
            MethodArg::Lzma2 => Method::Lzma2,
            MethodArg::Ppmd => Method::Ppmd,
            MethodArg::Xz => Method::Xz,
            MethodArg::Zstd => Method::Zstd,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Switch {
    On,
    Off,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum OverwriteArg {
    Fail,
    Overwrite,
    Skip,
    Rename,
}

impl From<OverwriteArg> for OverwriteMode {
    fn from(mode: OverwriteArg) -> Self {
        match mode {
            OverwriteArg::Fail => OverwriteMode::Fail,
            OverwriteArg::Overwrite => OverwriteMode::Overwrite,
            OverwriteArg::Skip => OverwriteMode::Skip,
            OverwriteArg::Rename => OverwriteMode::RenameNew,
        }
    }
}

#[derive(Clone, Copy)]
enum PathMode {
    Full,
    Flat,
}

fn archive_format(args: &AddArgs) -> Result<ArchiveFormat> {
    if let Some(format) = args.format {
        return Ok(format.into());
    }

    let name = args.archive.file_name().unwrap_or_default().to_string_lossy();
    ArchiveFormat::from_name(&name)
        .ok_or_else(|| Error::InvalidOption(format!("cannot tell the format from '{name}'; pass -t")))
}

fn compress_options(args: &AddArgs) -> Result<CompressOptions> {
    let mut options = CompressOptions::new(archive_format(args)?);
    options.level = args.level;
    options.method = args.method.map(Method::from).or(options.method);
    options.threads = args.threads;
    options.password = args.password.clone();
    options.encrypt_names = args.encrypt_names;
    options.volume_size = args.volume;
    options.exclude = args.exclude.clone();

    if let Some(solid) = args.solid {
        options.solid = matches!(solid, Switch::On);
    }

    if let Some(dictionary) = args.dictionary {
        let dictionary = u32::try_from(dictionary)
            .map_err(|_| Error::InvalidOption("the dictionary can be at most 3840M".to_string()))?;
        options.dictionary_size = Some(dictionary);
    }

    Ok(options)
}

pub fn run(command: Command) -> Result<Completion> {
    match command {
        Command::Add(args) => add(args),
        Command::Extract(args) => extract(args, PathMode::Full),
        Command::ExtractFlat(args) => extract(args, PathMode::Flat),
        Command::List(args) => list(args),
        Command::Test(args) => test(args),
    }
}

fn add(args: AddArgs) -> Result<Completion> {
    let options = compress_options(&args)?;

    let output = first_output_path(&args.archive, options.volume_size);
    if output.exists() && !args.yes {
        return Err(Error::AlreadyExists(output));
    }

    let progress = interruptible_progress()?;

    run_with_progress(&progress, || rustyzip_core::compress(&args.inputs, &args.archive, &options, &progress))
}

fn extract(args: ExtractArgs, mode: PathMode) -> Result<Completion> {
    let mut options = ExtractOptions::new(&args.output);
    options.password = args.password;
    options.overwrite = args.overwrite.into();
    options.keep_paths = matches!(mode, PathMode::Full);
    options.threads = args.threads;
    options.selection = args.paths;
    let progress = interruptible_progress()?;

    run_with_progress(&progress, || rustyzip_core::extract(&args.archive, &options, &progress))
}

fn test(args: TestArgs) -> Result<Completion> {
    let progress = interruptible_progress()?;
    let password = args.password.as_deref();
    let completion =
        run_with_progress(&progress, || rustyzip_core::test(&args.archive, password, args.threads, &progress))?;

    if completion == Completion::Full {
        print_line("Everything is Ok")?;
    }

    Ok(completion)
}

fn list(args: ListArgs) -> Result<Completion> {
    let progress = Progress::default();
    let entries = rustyzip_core::list(&args.archive, args.password.as_deref(), &progress)?;
    print_listing(&entries)?;
    print_warnings(&progress)?;

    Ok(Completion::of(&progress))
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn every_argument_is_explained() {
        for command in Cli::command().get_subcommands() {
            for argument in command.get_arguments() {
                assert!(argument.get_help().is_some(), "{} {}", command.get_name(), argument.get_id());
            }
        }
    }
}
