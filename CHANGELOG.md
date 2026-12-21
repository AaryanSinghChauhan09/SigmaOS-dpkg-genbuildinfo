# Changelog

## Unreleased

### Added

- ship changelog.Debian.gz in .deb payload (2026-12-20, `b60a7d4`)
- add .deb packaging for the SigmaOS Debian overlay (2026-12-20, `d2b503d`)
- complete dpkg-genbuildinfo port + differential tests (2026-12-15, `50a7c03`)
- Implement real dpkg-genbuildinfo (2026-12-09, `5ec8d1d`)

### Fixed

- strip ELF payload and repair changelog test (2026-12-20, `7c1c021`)
- reference common-licenses/GPL-3 in copyright (2026-12-20, `9cb61af`)
- files-list load ordering, attrs quirks, control lock parity (2026-12-15, `2a74feb`)
- --help prints usage to stdout and exits 0 (2026-12-15, `6c8cacb`)

### Changed

- dpkg-genbuildinfo: real collect_installed_builddeps closure + field order (2026-12-09, `e1f7b62`)
- Refresh agent status (2026-12-09, `6d71246`)
