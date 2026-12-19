# SigmaOS-dpkg-genbuildinfo
SigmaOS component. License: GPL-3.0-or-later. Rolling release.
## Build
```sh
cargo build && cargo test
```
## Packaging

`scripts/build-deb.sh` builds the binary with cargo and packs it as
`sigmaos-dpkg-genbuildinfo_<ver>_<arch>.deb` via `dpkg-deb` for the SigmaOS Debian overlay
(`SigmaOS-pkgs-deb`, suite `trixie-sigmaos`). The binary
installs as `/usr/bin/sigmaos-dpkg-genbuildinfo` — never the upstream archive name — so
it cannot collide with the corresponding Debian package.
`tests/build-deb.sh` verifies the package. Flags: `--debug`,
`--output=DIR`, `--version=VER` (default `0.1.0-1` from `Cargo.toml`).

## See Also
- [SigmaOS](https://github.com/AaryanSinghChauhan09/SigmaOS)
