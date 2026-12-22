# SigmaOS-dpkg-genbuildinfo Component Wiki

dpkg-genbuildinfo-compatible .buildinfo generator

## Overview

SigmaOS-dpkg-genbuildinfo is a SigmaOS component. **Language:** rust · **Tier:** 2 · **Stability:** beta

**Provides:** `dpkg-genbuildinfo`, `sigmaos-dpkg-genbuildinfo`

**Depends on:** (none)

**License:** GPL-3.0-or-later · **Maturity:** Implemented

**Test evidence:** cargo test (11 incl. differential vs reference); differential harness 73/74 byte-identical vs dpkg-genbuildinfo 1.22.6ubuntu6.6 (sole diff: --version branding); tests/build-deb.sh PASS

## Engineering principles

SigmaOS components follow fleet-wide rules: single responsibility,
fail-fast errors, secure defaults, SOLID/GRASP, DRY/KISS/YAGNI,
AAA + FIRST testing, SigmaOS identity only, GPL-3.0-or-later, and
`#![forbid(unsafe_code)]` outside kernel/driver modules.

## Development & verification

Run the build/test/lint gates before committing:

```sh
cargo build
cargo test
cargo clippy -- -D warnings
cargo fmt --check
```

See `AGENTS.md` and `COMPONENT.toml` for the full contract and agent rules.

## Roadmap

**Next milestone:** perl-hash-order edge cases in vendor hooks; exotic compression backends beyond gz/bz2/lzma/xz

## See Also

- [Home](Home.md)
- [SigmaOS connector](https://github.com/AaryanSinghChauhan09/SigmaOS) — fleet registry and hub

---

*This page summarizes registry metadata; implementation details are established from the component repository's source, CI, and release evidence.*
