# SigmaOS-dpkg-genbuildinfo

> `dpkg-genbuildinfo`-compatible `.buildinfo` generator

Produces the `.buildinfo` file that records the exact build environment —
architecture, versions, build paths — required for reproducible-build
verification of Debian binary packages.

## Details

- **Kind:** binary + library (`sigmaos-dpkg-genbuildinfo`)
- **Language:** Rust
- **Maturity:** Implemented — `cargo test` (11 tests incl. differential);
  differential harness **73/74 byte-identical** vs
  `dpkg-genbuildinfo 1.22.6ubuntu6.6` (sole diff: `--version` branding);
  `tests/build-deb.sh` PASS
- **License:** GPL-3.0-or-later

## Build & Test

```sh
cargo build --release
cargo test
cargo clippy -- -D warnings
cargo fmt --check
tests/build-deb.sh
```

## Usage

```sh
sigmaos-dpkg-genbuildinfo [options] <debian.tar.*> <orig.tar.*> <changes-file>
```

Supports `--admindir`, `--buildinfo-file`, `--format`,
`--always-include-path`, `--always-include-kernel`, and compression
detection for `gz`/`bz2`/`lzma`/`xz` archives. See `--help` for the full
option set.

## What's next

Remaining perl-hash-order edge cases in vendor hooks; exotic compression
backends beyond gz/bz2/lzma/xz.

## See Also

- [SigmaOS-dpkg-gencontrol](https://github.com/AaryanSinghChauhan09/SigmaOS-dpkg-gencontrol)
- [SigmaOS-dpkg-source](https://github.com/AaryanSinghChauhan09/SigmaOS-dpkg-source)
