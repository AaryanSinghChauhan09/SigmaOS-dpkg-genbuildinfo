# SigmaOS-dpkg-genbuildinfo

dpkg-genbuildinfo-compatible .buildinfo generator

**Status:** Implemented · stability `beta` · rust · GPL-3.0-or-later

## Component Contract

- **Provides:** `dpkg-genbuildinfo`, `sigmaos-dpkg-genbuildinfo`
- **Depends on:** none declared
- **Test evidence:** `cargo test 11/11; differential vs dpkg-genbuildinfo 1.22.6 re-verified 2026-12-23 on synthetic build tree: all scenarios byte-identical incl. full .buildinfo output; fixed eval-N diagnostic, empty -c/-u edge cases; tests/build-deb.sh PASS`
- **Next milestone:** re-run differential sweep on dpkg point releases

## Overview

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

## Links

- [Repository](https://github.com/AaryanSinghChauhan09/SigmaOS-dpkg-genbuildinfo)
- [README](../README.md) · [AGENTS](../AGENTS.md) · [COMPONENT.toml](../COMPONENT.toml)
- [SigmaOS Fleet Registry](https://github.com/AaryanSinghChauhan09/SigmaOS)
- [SigmaOS Documentation](https://github.com/AaryanSinghChauhan09/SigmaOS/wiki)
