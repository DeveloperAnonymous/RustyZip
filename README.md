# <img src="crates/rustyzip/assets/icon.svg" width="48" align="top" alt=""> RustyZip

A fast archiver for Windows, Linux and macOS, written in Rust. It reads and writes
7z, zip, tar, gzip, bzip2, xz and zstd. It comes with a desktop app in the spirit of the
7-Zip File Manager, and a command line tool (`rz`) with 7-Zip's verbs.

Packing runs on all cores, and so does unpacking wherever the archive allows it:

- **7z, xz and tar.xz:** RustyZip has its own LZMA2 encoder. All threads share one index of the
  data, so each part can refer to what was packed before it, up to 3.75 GiB back at the highest
  level. Data that cannot shrink is noticed early and stored as it is. In a 7z, the highest level
  also packs text with PPMd where that is smaller.
- **zip:** files are packed side by side, and unpacked the same way. Large ones are packed in
  pieces that are joined into one ordinary Deflate stream.
- **bz2 and tar.bz2:** the data is packed and unpacked block by block. That works for the files of
  other programs, too.
- **gz and tar.gz:** the data is packed in pieces that every gzip tool reads as one file. RustyZip
  unpacks its own files piece by piece, and those of other programs on one core.
- **zst and tar.zst:** these use the multithreaded encoder of zstd. Unpacking takes one core.
- **Unpacking 7z and xz:** RustyZip has its own LZMA decoder. Parts that do not depend on each
  other are unpacked side by side, as far as the memory of the computer allows. A single long
  part, such as the highest level makes, takes one core.

## Features

- **Create:** 7z, zip, tar, tar.gz, tar.bz2, tar.xz, tar.zst, and single-file gz, bz2, xz and zst.
- **Extract, test and list:** all of the above, plus zip entries made with Deflate64, LZMA and
  PPMd, ZipCrypto zip, and 7z with Deflate64, Delta, BCJ2 and the other filters for programs (x86,
  ARM, PowerPC, SPARC, IA-64 and RISC-V).
- **Levels:** store, fastest, fast, normal, maximum and ultra (0 to 9). Ultra makes the smallest
  archives. For more than 4 GB of data it takes about 17 GB of memory to pack a 7z, and 4 GB to
  unpack it. A computer with 16 GB of memory or less uses less for both.
- **Memory:** several parts of an archive are unpacked side by side, as long as that takes no more
  than a quarter of the computer's memory.
- **Methods:**
  - 7z: LZMA2, LZMA, PPMd, BZip2, Deflate, Zstandard and Copy. The official 7-Zip cannot unpack
    a 7z made with Zstandard.
  - zip: Deflate, Zstandard, BZip2, XZ and Store.
- **Options:** dictionary size, thread count, and solid or non-solid mode.
- **Encryption:** AES-256 for 7z (file names too) and for zip.
- **Symbolic links:** what they lead to is packed in their place. Those in an archive are left out,
  with a message.
- **Split archives:** `name.7z.001`, `.002`, and so on. 7-Zip opens them and RustyZip opens 7-Zip's.
- **Selection and overwrite:** exclude patterns, extract only selected paths, and replace files
  that already exist, skip them, or keep both. Unless told beforehand, the app asks and `rz` stops.

## Install

Get an installer from the [latest release](https://github.com/DeveloperAnonymous/RustyZip/releases/latest):

| OS      | Installer                                                      |
|---------|----------------------------------------------------------------|
| Windows | `.exe` (NSIS)                                                  |
| macOS   | `.dmg`, for Apple silicon or Intel                             |
| Linux   | `.deb` or `.AppImage`                                          |

Each release also has a plain `.zip` or `.tar.gz` holding the two programs.

The installers are not signed, so the first start needs a confirmation:

- **Windows:** choose **More info**, then **Run anyway**.
- **macOS:** try to open RustyZip, then choose **Open Anyway** in the system settings, under
  **Privacy & Security**.

On a Mac, open archives with the button in RustyZip or drop them on its window. Opening them from the
Finder does not work yet.

Releases are built by `.github/workflows/release.yml` whenever a tag such as `v0.1.0` is pushed.

### Right-click menu

On Windows the installer adds a **RustyZip** submenu for files and folders. It offers Open
archive, Extract files, Extract here, Extract to "name\", Test archive, Add to archive,
Add to "name.7z" and Add to "name.zip", and works on whole selections. On Windows 11 it sits
under "Show more options". The `.deb` adds the same entries to Dolphin and Nemo.

## Command line

The `.deb` puts `rz` on the PATH. The Windows installer does not: there it is in
`%LOCALAPPDATA%\RustyZip`.

```sh
rz a backup.7z ~/projects               # 7z, LZMA2, normal level
rz a smallest.7z ~/projects -x 9        # ultra
rz a site.zip public -m zstd -p secret  # zip with Zstandard and AES-256
rz a logs.tar.zst /var/log              # format from the name
rz a big.7z data -v 4G --encrypt-names -p secret
rz x backup.7z -o restored              # extract with full paths
rz e backup.7z -o flat --overwrite rename  # without paths, equal names get a number
rz x backup.7z projects/docs/report.pdf # extract only some paths
rz l backup.7z                          # list
rz t big.7z.001 -p secret               # test a split archive
```

Run `rz help a` for every option.

## Building from source

```sh
cargo build --release            # target/release/rustyzip (app) and rz (CLI)
cargo test --workspace
```

On Linux, the app loads some libraries when it starts. Most desktops have them; on Debian and Ubuntu
the packages are `libegl1 libxcursor1 libxi6 libxkbcommon-x11-0`.

To build installers, use [cargo-packager](https://github.com/crabnebula-dev/cargo-packager):

```sh
cargo install cargo-packager --locked
cargo build --release -p rustyzip -p rustyzip-shell -p rz
cd crates/rustyzip && cargo packager --release
```

## Benchmarks

Time to pack and size of the archive, against 7-Zip 24.09 with the same level. Measured on a
Ryzen 7 9800X3D with 16 threads and an NVMe drive, on Windows 11:

| Files                                | Format and level | RustyZip          | 7-Zip             |
|--------------------------------------|------------------|-------------------|-------------------|
| Source code, 12,134 files, 221 MB    | 7z, fastest      | 0.7 s, 26.7 MB    | 2.2 s, 32.1 MB    |
|                                      | 7z, normal       | 3.7 s, 19.1 MB    | 11.9 s, 19.6 MB   |
|                                      | 7z, ultra        | 9.1 s, 18.1 MB    | 24.1 s, 18.7 MB   |
|                                      | zip, normal      | 1.3 s, 43.8 MB    | 2.5 s, 45.4 MB    |
| Compiled libraries, 45 files, 124 MB | 7z, normal       | 1.9 s, 23.6 MB    | 7.9 s, 23.8 MB    |
|                                      | 7z, ultra        | 3.0 s, 23.4 MB    | 10.0 s, 23.5 MB   |
|                                      | zip, normal      | 0.5 s, 35.9 MB    | 3.6 s, 36.3 MB    |
| Server log (generated), 401 MB       | 7z, ultra        | 12.2 s, 21.8 MB   | 67.7 s, 28.9 MB   |
| Game data, 4 files, 1,074 MB         | 7z, fastest      | 2.1 s, 611.6 MB   | 3.8 s, 745.8 MB   |
|                                      | 7z, normal       | 8.9 s, 574.9 MB   | 17.0 s, 587.5 MB  |
|                                      | 7z, ultra        | 14.3 s, 567.5 MB  | 30.4 s, 572.6 MB  |
|                                      | zip, normal      | 1.7 s, 801.7 MB   | 15.2 s, 800.2 MB  |
| A whole game, 5,048 files, 92.1 GB   | 7z, ultra        | 13.8 min, 79.3 GB | 22.4 min, 81.5 GB |

Unpacking the source code from a 7z made by 7-Zip takes 2.8 s, against 11.7 s with 7-Zip.
Text that ultra packs with PPMd takes longer to unpack than with LZMA2: 12 s for the server log,
against 0.6 s for the archive of 7-Zip.

`scripts/bench.sh <folder>` times both programs on files of your own.

## Layout

| Path                   | What                                                      |
|------------------------|-----------------------------------------------------------|
| `crates/rustyzip-core` | The archive engine: reads and writes all formats          |
| `crates/rustyzip-lzma` | The LZMA2 encoder and the LZMA decoder                    |
| `crates/rz`            | Command line tool                                         |
| `crates/rustyzip`      | Desktop app (egui)                                        |
| `crates/rustyzip-shell`| Right-click menu for Windows Explorer                     |

## License

MIT. The licenses of the libraries inside come with every installer, in `third-party-licenses.txt`.
After a change of the libraries, [cargo-about](https://github.com/EmbarkStudios/cargo-about) writes
that file anew:

```sh
cd crates/rustyzip/packaging/licenses
cargo about generate --manifest-path ../../../../Cargo.toml --workspace -c about.toml -o third-party-licenses.txt about.hbs
```
