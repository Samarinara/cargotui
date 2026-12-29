# Changelog

## Unreleased

### Added
- Publish > validate now reads the GitHub Actions workflows in `.github/workflows`: whether one really runs `cargo publish` (not a dry run, an echo or a comment), whether it gets a token cargo reads (trusted publishing or a stored secret), the release trigger, a test before publishing, and whether the tag filter matches the crate version.
- New manifest checks: `publish = false`, and git-only or path-only dependencies that crates.io would refuse.
- A "not checked" result (`?`) for anything the validator could not read, such as an unreadable run block or a workflow-inherited version. It keeps the headline at "Validation incomplete" and never "passed".

### Changed
- The headline says "ready to publish" only when every check is clean and a publishing workflow with a token was found. Otherwise it says whether publishing was verified.
- A workspace-inherited version (`version.workspace = true`) is reported as not checked instead of failing as a missing version.

### Maintenance
- Add the `yaml-rust2` dependency to read workflow files.

## 0.3.0 - 2026-12-11

### Added
- Add Left and Right cursor movement, Home and End, and forward Delete to command input fields.
- Keep cursor movement and deletion on UTF-8 character boundaries, including accented characters and emoji.

### Fixed
- Correct the Git installation command in the README to use the actual `Samarinara/cargotui` repository.

### Maintenance
- Update Ratatui to 0.30.2 and Crossterm to 0.29. Set the Tokio minimum version to 1.53.3.
- Update `rustix` to 1.1.6 to address RustSec advisory RUSTSEC-2026-0486.
- Refresh the dependency lockfile and resolve the RustSec advisories identified by the dependency audit.
- Add GitHub Actions checks for formatting, Clippy, documentation, release builds, and tests on Linux, macOS, and Windows. Add a scheduled RustSec dependency audit.
