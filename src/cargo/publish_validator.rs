use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use std::path::Path;

pub mod workflow;
use workflow::CrateVersion;

// ── Types ────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub enum ValidationStatus {
    Pass,
    Warn,
    Fail,
    /// The checker could not read something, so it cannot say pass or fail.
    /// Never produced by a pass path; always keeps the headline off "passed".
    NotChecked,
}

/// What publish detection positively found. Only the workflow detection pass
/// sets this; the "ready" headline requires `FoundWithToken`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum PublishEvidence {
    #[default]
    None,
    FoundNoToken,
    FoundWithToken,
}

#[derive(Debug, Clone)]
pub struct ValidationResult {
    pub check: &'static str,
    pub status: ValidationStatus,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct ValidationReport {
    pub results: Vec<ValidationResult>,
    pub publish_evidence: PublishEvidence,
}

// ── Headlines ────────────────────────────────────────────────────────────────
// The six headline templates live here and nowhere else. "ready" appears in
// exactly one of them (the clean, verified one); "passed" appears in none of
// the branches reachable with a NotChecked item.

/// Any Fail. `{f}` errors, `{w}` warnings; `{n}` not-checked suffix added when n > 0.
pub const HEADLINE_FAILED: &str = "Validation failed: {f} error(s), {w} warning(s)";
pub const HEADLINE_FAILED_NOT_CHECKED_SUFFIX: &str = ", {n} not checked";
/// No Fail, any NotChecked. Warning suffix added when w > 0.
pub const HEADLINE_INCOMPLETE: &str = "Validation incomplete: {n} item(s) not checked";
pub const HEADLINE_INCOMPLETE_WARN_SUFFIX: &str = ", {w} warning(s)";
/// No Fail, no NotChecked, some Warn, evidence FoundWithToken.
pub const HEADLINE_WARN_VERIFIED: &str = "Checks passed with {w} warning(s), publish verified";
/// No Fail, no NotChecked, some Warn, any other evidence.
pub const HEADLINE_WARN_NOT_VERIFIED: &str =
    "Checks passed with {w} warning(s), publish not verified";
/// Clean report with evidence FoundWithToken. The only "ready" headline.
pub const HEADLINE_READY: &str = "All checks passed, ready to publish";
/// Clean report with any other evidence.
pub const HEADLINE_CLEAN_NOT_VERIFIED: &str = "Checks passed, publish not verified";

/// Shown under the results; facts no offline check can settle. Not counted.
pub const OFFLINE_LIMITS_NOTE: &str = "Not checkable offline: crate name availability on crates.io, whether a first publish succeeds, whether GitHub runs the workflow";

fn fill(t: &str, f: usize, w: usize, n: usize) -> String {
    t.replace("{f}", &f.to_string())
        .replace("{w}", &w.to_string())
        .replace("{n}", &n.to_string())
}

impl ValidationReport {
    /// A report with no publish evidence.
    pub fn new(results: Vec<ValidationResult>) -> Self {
        ValidationReport {
            results,
            publish_evidence: PublishEvidence::None,
        }
    }

    fn count(&self, status: ValidationStatus) -> usize {
        self.results.iter().filter(|r| r.status == status).count()
    }

    pub fn warn_count(&self) -> usize {
        self.count(ValidationStatus::Warn)
    }

    pub fn fail_count(&self) -> usize {
        self.count(ValidationStatus::Fail)
    }

    pub fn not_checked_count(&self) -> usize {
        self.count(ValidationStatus::NotChecked)
    }

    /// The headline. First match wins: Fail, NotChecked, Warn (verified or
    /// not), then clean (ready only with FoundWithToken).
    pub fn summary(&self) -> String {
        let (f, w, n) = (
            self.fail_count(),
            self.warn_count(),
            self.not_checked_count(),
        );
        let verified = self.publish_evidence == PublishEvidence::FoundWithToken;
        if f > 0 {
            let mut s = fill(HEADLINE_FAILED, f, w, n);
            if n > 0 {
                s.push_str(&fill(HEADLINE_FAILED_NOT_CHECKED_SUFFIX, f, w, n));
            }
            s
        } else if n > 0 {
            let mut s = fill(HEADLINE_INCOMPLETE, f, w, n);
            if w > 0 {
                s.push_str(&fill(HEADLINE_INCOMPLETE_WARN_SUFFIX, f, w, n));
            }
            s
        } else if w > 0 {
            fill(
                if verified {
                    HEADLINE_WARN_VERIFIED
                } else {
                    HEADLINE_WARN_NOT_VERIFIED
                },
                f,
                w,
                n,
            )
        } else if verified {
            HEADLINE_READY.to_string()
        } else {
            HEADLINE_CLEAN_NOT_VERIFIED.to_string()
        }
    }
}

// ── SPDX identifiers ─────────────────────────────────────────────────────────

static SPDX_IDENTIFIERS: &[&str] = &[
    "MIT",
    "Apache-2.0",
    "GPL-2.0-only",
    "GPL-3.0-only",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "ISC",
    "MPL-2.0",
    "LGPL-2.1-only",
    "LGPL-3.0-only",
    "CC0-1.0",
    "Unlicense",
];

// ── Helpers ───────────────────────────────────────────────────────────────────

fn pass(check: &'static str, message: impl Into<String>) -> ValidationResult {
    ValidationResult {
        check,
        status: ValidationStatus::Pass,
        message: message.into(),
    }
}

fn warn(check: &'static str, message: impl Into<String>) -> ValidationResult {
    ValidationResult {
        check,
        status: ValidationStatus::Warn,
        message: message.into(),
    }
}

fn fail(check: &'static str, message: impl Into<String>) -> ValidationResult {
    ValidationResult {
        check,
        status: ValidationStatus::Fail,
        message: message.into(),
    }
}

fn not_checked(check: &'static str, message: impl Into<String>) -> ValidationResult {
    ValidationResult {
        check,
        status: ValidationStatus::NotChecked,
        message: message.into(),
    }
}

fn get_str<'a>(table: &'a toml::Value, key: &str) -> Option<&'a str> {
    table.get("package")?.get(key)?.as_str()
}

fn get_array<'a>(table: &'a toml::Value, key: &str) -> Option<&'a Vec<toml::Value>> {
    table.get("package")?.get(key)?.as_array()
}

// ── Semver validation ─────────────────────────────────────────────────────────

/// Returns true if `s` is a valid semver string (MAJOR.MINOR.PATCH[...]).
/// Does not require the `semver` crate.
pub fn is_valid_semver(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    // Strip optional pre-release / build metadata after the third component
    // e.g. "1.0.0-alpha", "1.0.0+build", "1.0.0-alpha.1+build"
    let core = s.split(['-', '+']).next().unwrap_or(s);
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3 {
        return false;
    }
    parts
        .iter()
        .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

// ── Name validation ───────────────────────────────────────────────────────────

fn check_name(name: &str) -> Vec<ValidationResult> {
    let mut results = Vec::new();

    // Check allowed characters
    let invalid_chars: Vec<char> = name
        .chars()
        .filter(|c| !c.is_ascii_alphanumeric() && *c != '-' && *c != '_')
        .collect();
    if !invalid_chars.is_empty() {
        let chars_str: String = invalid_chars
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect();
        results.push(fail(
            "name",
            format!("crate name contains invalid characters: '{}'", chars_str),
        ));
        return results; // further checks on name are moot if chars are invalid
    }

    // Check starts with alpha
    if !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
        results.push(fail(
            "name",
            "crate name must start with an alphabetic character",
        ));
        return results;
    }

    // Check length
    if name.len() > 64 {
        results.push(fail("name", "crate name must not exceed 64 characters"));
        return results;
    }

    results.push(pass("name", format!("name '{}' is valid", name)));
    results
}

// ── License validation ────────────────────────────────────────────────────────

fn check_license(manifest: &toml::Value, manifest_dir: &Path) -> ValidationResult {
    let license = get_str(manifest, "license");
    let license_file = get_str(manifest, "license-file");

    match (license, license_file) {
        (None, None) => {
            // Check if either key exists but is not a string (e.g. empty table)
            let has_license = manifest
                .get("package")
                .and_then(|p| p.get("license"))
                .is_some();
            let has_license_file = manifest
                .get("package")
                .and_then(|p| p.get("license-file"))
                .is_some();
            if has_license || has_license_file {
                fail("license", "license field is empty")
            } else {
                fail("license", "missing required field: license or license-file")
            }
        }
        (Some(lic), _) => {
            if lic.is_empty() {
                return fail("license", "license field is empty");
            }
            // Tokenize by splitting on AND, OR, WITH, and whitespace
            let tokens: Vec<&str> = lic
                .split(|c: char| c.is_whitespace())
                .flat_map(|t| {
                    // further split on AND/OR/WITH as whole words
                    std::iter::once(t)
                })
                .filter(|t| !t.is_empty() && *t != "AND" && *t != "OR" && *t != "WITH")
                .collect();

            let all_known = tokens.iter().all(|t| SPDX_IDENTIFIERS.contains(t));
            if all_known {
                pass(
                    "license",
                    format!("license '{}' is a recognized SPDX expression", lic),
                )
            } else {
                warn("license", "license may not be a recognized SPDX expression")
            }
        }
        (None, Some(lf)) => {
            let lf_path = manifest_dir.join(lf);
            if lf_path.exists() {
                pass("license", format!("license-file '{}' exists", lf))
            } else {
                fail("license", "license-file path does not exist")
            }
        }
    }
}

// ── Optional fields ───────────────────────────────────────────────────────────

fn check_optional_fields(manifest: &toml::Value, manifest_dir: &Path) -> Vec<ValidationResult> {
    let mut results = Vec::new();

    // readme
    match get_str(manifest, "readme") {
        None => results.push(warn("readme", "readme field is missing (recommended)")),
        Some(readme) => {
            let readme_path = manifest_dir.join(readme);
            if readme_path.exists() {
                results.push(pass("readme", format!("readme file '{}' exists", readme)));
            } else {
                results.push(fail("readme", "readme file path does not exist"));
            }
        }
    }

    // repository
    if get_str(manifest, "repository").is_none() {
        results.push(warn(
            "repository",
            "repository field is missing (recommended)",
        ));
    } else {
        results.push(pass("repository", "repository field is present"));
    }

    // homepage (optional, no warn required by spec but check presence)
    // Requirement 5.3 says check whether it's present; no specific warn message required
    // The spec only mandates warn for readme and repository, so homepage is informational
    // We'll add a pass if present, skip if absent (no warn required per requirements)

    // keywords
    match get_array(manifest, "keywords") {
        None => {
            // keywords absent — no explicit warn required by requirements for absence
            // Req 5.4 says check whether present with at least one entry; no fail/warn message specified for absence
        }
        Some(kws) => {
            if kws.len() > 5 {
                results.push(fail("keywords", "keywords must not exceed 5 entries"));
            } else {
                results.push(pass(
                    "keywords",
                    format!("{} keyword(s) present", kws.len()),
                ));
            }
        }
    }

    // categories
    match get_array(manifest, "categories") {
        None => {
            // categories absent — same as keywords, no explicit warn for absence
        }
        Some(cats) => {
            if cats.len() > 5 {
                results.push(fail("categories", "categories must not exceed 5 entries"));
            } else {
                results.push(pass(
                    "categories",
                    format!("{} categor(y/ies) present", cats.len()),
                ));
            }
        }
    }

    results
}

// ── Entry point ───────────────────────────────────────────────────────────────

/// New manifest checks from the release checker: publish disabled, and
/// dependencies crates.io would refuse (git-only or path-only).
fn check_publishability(manifest: &toml::Value) -> Vec<ValidationResult> {
    let mut results = Vec::new();
    match manifest.get("package").and_then(|p| p.get("publish")) {
        Some(toml::Value::Boolean(false)) => results.push(fail(
            "publish-false",
            "publish = false; this crate cannot be published",
        )),
        Some(toml::Value::Array(a)) if a.is_empty() => results.push(fail(
            "publish-false",
            "publish = []; this crate cannot be published",
        )),
        _ => {}
    }
    let mut deps: Vec<(String, &toml::Value)> = Vec::new();
    for sect in ["dependencies", "build-dependencies"] {
        if let Some(t) = manifest.get(sect).and_then(|v| v.as_table()) {
            deps.extend(t.iter().map(|(k, v)| (format!("{}.{}", sect, k), v)));
        }
    }
    if let Some(targets) = manifest.get("target").and_then(|v| v.as_table()) {
        for (tname, tbl) in targets {
            for sect in ["dependencies", "build-dependencies"] {
                if let Some(t) = tbl.get(sect).and_then(|v| v.as_table()) {
                    deps.extend(
                        t.iter()
                            .map(|(k, v)| (format!("target.{}.{}.{}", tname, sect, k), v)),
                    );
                }
            }
        }
    }
    for (name, spec) in deps {
        let Some(spec) = spec.as_table() else {
            continue;
        };
        if spec.get("workspace").and_then(|v| v.as_bool()) == Some(true)
            || spec.contains_key("version")
        {
            continue;
        }
        if spec.contains_key("git") {
            results.push(fail(
                "dep-git",
                format!("{} is git-only; crates.io needs a version", name),
            ));
        } else if spec.contains_key("path") {
            results.push(fail(
                "dep-path-only",
                format!("{} is path-only; crates.io needs a version", name),
            ));
        }
    }
    results
}

/// The manifest checks alone, plus the crate version for the workflow checks.
/// Returns early with a single Fail when Cargo.toml is missing or not TOML.
pub fn validate_manifest(manifest_dir: &Path) -> (Vec<ValidationResult>, CrateVersion, bool) {
    let manifest_path = manifest_dir.join("Cargo.toml");

    // 1.2.1 — Read and parse Cargo.toml
    let content = match std::fs::read_to_string(&manifest_path) {
        Ok(c) => c,
        Err(_) => {
            return (
                vec![fail("manifest", "Cargo.toml not found")],
                CrateVersion::Unusable,
                false,
            );
        }
    };

    let manifest: toml::Value = match toml::from_str(&content) {
        Ok(v) => v,
        Err(e) => {
            return (
                vec![fail(
                    "manifest",
                    format!("Cargo.toml is not valid TOML: {}", e),
                )],
                CrateVersion::Unusable,
                false,
            );
        }
    };

    let mut results = Vec::new();
    let mut version = CrateVersion::Unusable;

    // 1.2.2 — Required fields
    // name
    match get_str(&manifest, "name") {
        None => results.push(fail("name", "missing required field: name")),
        Some("") => results.push(fail("name", "missing required field: name")),
        Some(name) => results.extend(check_name(name)),
    }

    // version (a workspace-inherited version is not read, so it is NotChecked)
    let inherited = manifest
        .get("package")
        .and_then(|p| p.get("version"))
        .and_then(|v| v.get("workspace"))
        .and_then(|w| w.as_bool())
        == Some(true);
    if inherited {
        results.push(not_checked(
            "cargo-version",
            "version.workspace = true; the workspace root's version is not read",
        ));
    } else {
        match get_str(&manifest, "version") {
            None => results.push(fail("version", "missing required field: version")),
            Some("") => results.push(fail("version", "missing required field: version")),
            Some(v) => {
                // 1.2.4 — semver check
                if is_valid_semver(v) {
                    results.push(pass("version", format!("version '{}' is valid semver", v)));
                    version = CrateVersion::Known(v.to_string());
                } else {
                    results.push(fail("version", "version is not a valid semver string"));
                }
            }
        }
    }

    // description
    match get_str(&manifest, "description") {
        None => results.push(fail("description", "missing required field: description")),
        Some("") => results.push(fail("description", "missing required field: description")),
        Some(_) => results.push(pass("description", "description is present")),
    }

    // 1.2.5 — license / license-file
    results.push(check_license(&manifest, manifest_dir));

    // 1.2.6 — Optional recommended fields
    results.extend(check_optional_fields(&manifest, manifest_dir));

    // publish = false, git-only and path-only dependencies
    results.extend(check_publishability(&manifest));

    (results, version, true)
}

/// Reads and validates the `Cargo.toml` at `manifest_dir`, then the workflows
/// in `.github/workflows` beside it.
/// Never panics; always returns a `ValidationReport`.
pub fn run_validation(manifest_dir: &Path) -> ValidationReport {
    let (mut results, version, parsed) = validate_manifest(manifest_dir);
    if !parsed {
        return ValidationReport::new(results);
    }
    let (wf_results, evidence, _outcome) = workflow::check_workflows_dir(manifest_dir, &version);
    results.extend(wf_results);
    ValidationReport {
        results,
        publish_evidence: evidence,
    }
}

// ── Formatting ────────────────────────────────────────────────────────────────

/// Format a `ValidationReport` into colored ratatui `Line`s for the output panel.
pub fn format_report(report: &ValidationReport) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = report
        .results
        .iter()
        .map(|r| {
            let (symbol, color) = match r.status {
                ValidationStatus::Pass => ("✓", Color::Green),
                ValidationStatus::Warn => ("⚠", Color::Yellow),
                ValidationStatus::Fail => ("✗", Color::Red),
                ValidationStatus::NotChecked => ("?", Color::Magenta),
            };
            let symbol_span = Span::styled(symbol, Style::default().fg(color));
            let text_span = Span::raw(format!(" [{}] {}", r.check, r.message));
            Line::from(vec![symbol_span, text_span])
        })
        .collect();

    // What no offline check can settle (informational, not counted)
    lines.push(Line::from(Span::styled(
        OFFLINE_LIMITS_NOTE,
        Style::default().fg(Color::DarkGray),
    )));

    // Summary line
    let summary = report.summary();
    let summary_color = if report.fail_count() > 0 {
        Color::Red
    } else if report.not_checked_count() > 0 {
        Color::Magenta
    } else if report.warn_count() > 0 {
        Color::Yellow
    } else {
        Color::Green
    };
    lines.push(Line::from(Span::styled(
        summary,
        Style::default().fg(summary_color),
    )));

    lines
}

// ── Unit tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    // Helper: write a Cargo.toml with the given content and run validation
    fn validate_toml(content: &str) -> ValidationReport {
        let dir = tempdir().unwrap();
        let manifest_path = dir.path().join("Cargo.toml");
        fs::write(&manifest_path, content).unwrap();
        run_validation(dir.path())
    }

    fn has_fail(report: &ValidationReport, msg: &str) -> bool {
        report
            .results
            .iter()
            .any(|r| r.status == ValidationStatus::Fail && r.message.contains(msg))
    }

    fn has_any_fail(report: &ValidationReport) -> bool {
        report
            .results
            .iter()
            .any(|r| r.status == ValidationStatus::Fail)
    }

    // ── 4.1 All required fields present → no Fail results ────────────────────

    #[test]
    fn test_all_required_fields_no_fail() {
        let content = r#"
[package]
name = "my-crate"
version = "1.0.0"
description = "A test crate"
license = "MIT"
"#;
        let report = validate_toml(content);
        assert!(
            !has_any_fail(&report),
            "Expected no Fail results, got: {:?}",
            report.results
        );
    }

    // ── 4.2 Missing required fields → correct Fail messages ──────────────────

    #[test]
    fn test_missing_name() {
        let content = r#"
[package]
version = "1.0.0"
description = "A test crate"
license = "MIT"
"#;
        let report = validate_toml(content);
        assert!(has_fail(&report, "missing required field: name"));
    }

    #[test]
    fn test_missing_version() {
        let content = r#"
[package]
name = "my-crate"
description = "A test crate"
license = "MIT"
"#;
        let report = validate_toml(content);
        assert!(has_fail(&report, "missing required field: version"));
    }

    #[test]
    fn test_missing_description() {
        let content = r#"
[package]
name = "my-crate"
version = "1.0.0"
license = "MIT"
"#;
        let report = validate_toml(content);
        assert!(has_fail(&report, "missing required field: description"));
    }

    #[test]
    fn test_missing_license_and_license_file() {
        let content = r#"
[package]
name = "my-crate"
version = "1.0.0"
description = "A test crate"
"#;
        let report = validate_toml(content);
        assert!(has_fail(
            &report,
            "missing required field: license or license-file"
        ));
    }

    // ── 4.3 Invalid semver strings → Fail ────────────────────────────────────

    #[test]
    fn test_invalid_semver_two_parts() {
        assert!(!is_valid_semver("1.0"));
        let content = r#"
[package]
name = "my-crate"
version = "1.0"
description = "A test crate"
license = "MIT"
"#;
        let report = validate_toml(content);
        assert!(has_fail(&report, "version is not a valid semver string"));
    }

    #[test]
    fn test_invalid_semver_alpha() {
        assert!(!is_valid_semver("abc"));
        let content = r#"
[package]
name = "my-crate"
version = "abc"
description = "A test crate"
license = "MIT"
"#;
        let report = validate_toml(content);
        assert!(has_fail(&report, "version is not a valid semver string"));
    }

    #[test]
    fn test_invalid_semver_empty() {
        assert!(!is_valid_semver(""));
        let content = r#"
[package]
name = "my-crate"
version = ""
description = "A test crate"
license = "MIT"
"#;
        let report = validate_toml(content);
        // Empty version is caught as "missing required field: version" before semver check
        assert!(has_any_fail(&report));
    }

    // ── 4.4 Valid semver strings → Pass for version check ────────────────────

    #[test]
    fn test_valid_semver_basic() {
        assert!(is_valid_semver("1.0.0"));
        let content = r#"
[package]
name = "my-crate"
version = "1.0.0"
description = "A test crate"
license = "MIT"
"#;
        let report = validate_toml(content);
        let version_result = report
            .results
            .iter()
            .find(|r| r.check == "version")
            .unwrap();
        assert_eq!(version_result.status, ValidationStatus::Pass);
    }

    #[test]
    fn test_valid_semver_prerelease() {
        assert!(is_valid_semver("0.1.0-alpha"));
        let content = r#"
[package]
name = "my-crate"
version = "0.1.0-alpha"
description = "A test crate"
license = "MIT"
"#;
        let report = validate_toml(content);
        let version_result = report
            .results
            .iter()
            .find(|r| r.check == "version")
            .unwrap();
        assert_eq!(version_result.status, ValidationStatus::Pass);
    }

    // ── 4.5 Crate name edge cases ─────────────────────────────────────────────

    #[test]
    fn test_name_hyphen_pass() {
        let content = r#"
[package]
name = "my-crate"
version = "1.0.0"
description = "A test crate"
license = "MIT"
"#;
        let report = validate_toml(content);
        let name_result = report.results.iter().find(|r| r.check == "name").unwrap();
        assert_eq!(name_result.status, ValidationStatus::Pass);
    }

    #[test]
    fn test_name_underscore_pass() {
        let content = r#"
[package]
name = "my_crate"
version = "1.0.0"
description = "A test crate"
license = "MIT"
"#;
        let report = validate_toml(content);
        let name_result = report.results.iter().find(|r| r.check == "name").unwrap();
        assert_eq!(name_result.status, ValidationStatus::Pass);
    }

    #[test]
    fn test_name_starts_with_digit_fail() {
        let content = r#"
[package]
name = "1bad"
version = "1.0.0"
description = "A test crate"
license = "MIT"
"#;
        let report = validate_toml(content);
        let name_result = report.results.iter().find(|r| r.check == "name").unwrap();
        assert_eq!(name_result.status, ValidationStatus::Fail);
    }

    #[test]
    fn test_name_invalid_chars_fail() {
        let content = "[package]\nname = \"a!b\"\nversion = \"1.0.0\"\ndescription = \"A test crate\"\nlicense = \"MIT\"\n";
        let report = validate_toml(content);
        let name_result = report.results.iter().find(|r| r.check == "name").unwrap();
        assert_eq!(name_result.status, ValidationStatus::Fail);
    }

    #[test]
    fn test_name_65_chars_fail() {
        let long_name = "a".repeat(65);
        let content = format!(
            "[package]\nname = \"{}\"\nversion = \"1.0.0\"\ndescription = \"A test crate\"\nlicense = \"MIT\"\n",
            long_name
        );
        let report = validate_toml(&content);
        let name_result = report.results.iter().find(|r| r.check == "name").unwrap();
        assert_eq!(name_result.status, ValidationStatus::Fail);
        assert!(
            name_result
                .message
                .contains("must not exceed 64 characters")
        );
    }

    #[test]
    fn test_name_64_chars_pass() {
        let exact_name = "a".repeat(64);
        let content = format!(
            "[package]\nname = \"{}\"\nversion = \"1.0.0\"\ndescription = \"A test crate\"\nlicense = \"MIT\"\n",
            exact_name
        );
        let report = validate_toml(&content);
        let name_result = report.results.iter().find(|r| r.check == "name").unwrap();
        assert_eq!(name_result.status, ValidationStatus::Pass);
    }

    // ── 4.6 Keywords count ────────────────────────────────────────────────────

    #[test]
    fn test_keywords_6_entries_fail() {
        let content = r#"
[package]
name = "my-crate"
version = "1.0.0"
description = "A test crate"
license = "MIT"
keywords = ["a", "b", "c", "d", "e", "f"]
"#;
        let report = validate_toml(content);
        assert!(has_fail(&report, "keywords must not exceed 5 entries"));
    }

    #[test]
    fn test_keywords_5_entries_pass() {
        let content = r#"
[package]
name = "my-crate"
version = "1.0.0"
description = "A test crate"
license = "MIT"
keywords = ["a", "b", "c", "d", "e"]
"#;
        let report = validate_toml(content);
        let kw_result = report.results.iter().find(|r| r.check == "keywords");
        if let Some(r) = kw_result {
            assert_ne!(
                r.status,
                ValidationStatus::Fail,
                "5 keywords should not produce a Fail"
            );
        }
        // If no keywords result, that's also fine (no fail)
    }

    // ── 4.7 Non-existent license-file and readme paths ────────────────────────

    #[test]
    fn test_nonexistent_license_file_fail() {
        let dir = tempdir().unwrap();
        let manifest_path = dir.path().join("Cargo.toml");
        let content = r#"
[package]
name = "my-crate"
version = "1.0.0"
description = "A test crate"
license-file = "NONEXISTENT_LICENSE.txt"
"#;
        fs::write(&manifest_path, content).unwrap();
        let report = run_validation(dir.path());
        assert!(has_fail(&report, "license-file path does not exist"));
    }

    #[test]
    fn test_nonexistent_readme_fail() {
        let dir = tempdir().unwrap();
        let manifest_path = dir.path().join("Cargo.toml");
        let content = r#"
[package]
name = "my-crate"
version = "1.0.0"
description = "A test crate"
license = "MIT"
readme = "NONEXISTENT_README.md"
"#;
        fs::write(&manifest_path, content).unwrap();
        let report = run_validation(dir.path());
        assert!(has_fail(&report, "readme file path does not exist"));
    }

    // ── 4.8 Invalid TOML content → single Fail with parse error ──────────────

    #[test]
    fn test_invalid_toml_single_fail() {
        let dir = tempdir().unwrap();
        let manifest_path = dir.path().join("Cargo.toml");
        fs::write(&manifest_path, "this is not valid toml ][[[").unwrap();
        let report = run_validation(dir.path());
        assert_eq!(
            report.results.len(),
            1,
            "Expected exactly one result for invalid TOML"
        );
        assert_eq!(report.results[0].status, ValidationStatus::Fail);
        assert!(
            report.results[0]
                .message
                .contains("Cargo.toml is not valid TOML")
        );
    }

    // ── 4.9 format_report symbols ─────────────────────────────────────────────

    #[test]
    fn test_format_report_symbols() {
        let report = ValidationReport {
            publish_evidence: PublishEvidence::None,
            results: vec![
                ValidationResult {
                    check: "test",
                    status: ValidationStatus::Pass,
                    message: "all good".to_string(),
                },
                ValidationResult {
                    check: "test",
                    status: ValidationStatus::Warn,
                    message: "watch out".to_string(),
                },
                ValidationResult {
                    check: "test",
                    status: ValidationStatus::Fail,
                    message: "broken".to_string(),
                },
            ],
        };
        let lines = format_report(&report);
        // First 3 lines correspond to the 3 results; last line is summary
        let pass_line = lines[0]
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect::<String>();
        let warn_line = lines[1]
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect::<String>();
        let fail_line = lines[2]
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect::<String>();
        assert!(pass_line.contains('✓'), "Pass line should contain ✓");
        assert!(warn_line.contains('⚠'), "Warn line should contain ⚠");
        assert!(fail_line.contains('✗'), "Fail line should contain ✗");
    }

    // ── 4.10 summary() correctness ────────────────────────────────────────────

    #[test]
    fn test_summary_all_pass() {
        let report = ValidationReport {
            publish_evidence: PublishEvidence::None,
            results: vec![ValidationResult {
                check: "test",
                status: ValidationStatus::Pass,
                message: "ok".to_string(),
            }],
        };
        // No publish evidence: clean, but never "ready".
        assert_eq!(report.summary(), "Checks passed, publish not verified");
    }

    #[test]
    fn test_summary_mixed_warn_no_fail() {
        let report = ValidationReport {
            publish_evidence: PublishEvidence::None,
            results: vec![
                ValidationResult {
                    check: "test",
                    status: ValidationStatus::Pass,
                    message: "ok".to_string(),
                },
                ValidationResult {
                    check: "test",
                    status: ValidationStatus::Warn,
                    message: "watch out".to_string(),
                },
            ],
        };
        assert_eq!(
            report.summary(),
            "Checks passed with 1 warning(s), publish not verified"
        );
    }

    #[test]
    fn test_summary_any_fail() {
        let report = ValidationReport {
            publish_evidence: PublishEvidence::None,
            results: vec![ValidationResult {
                check: "test",
                status: ValidationStatus::Fail,
                message: "broken".to_string(),
            }],
        };
        assert_eq!(
            report.summary(),
            "Validation failed: 1 error(s), 0 warning(s)"
        );
    }

    // ── Headlines: one test per branch, plus the evidence and ruling tests ───

    fn rep(f: usize, w: usize, n: usize, evidence: PublishEvidence) -> ValidationReport {
        let mut results = vec![ValidationResult {
            check: "t",
            status: ValidationStatus::Pass,
            message: "p".into(),
        }];
        for (count, status) in [
            (f, ValidationStatus::Fail),
            (w, ValidationStatus::Warn),
            (n, ValidationStatus::NotChecked),
        ] {
            for _ in 0..count {
                results.push(ValidationResult {
                    check: "t",
                    status: status.clone(),
                    message: "x".into(),
                });
            }
        }
        ValidationReport {
            results,
            publish_evidence: evidence,
        }
    }

    #[test]
    fn headline_1_any_fail() {
        assert_eq!(
            rep(2, 1, 0, PublishEvidence::FoundWithToken).summary(),
            fill(HEADLINE_FAILED, 2, 1, 0)
        );
        assert_eq!(
            rep(1, 0, 0, PublishEvidence::None).summary(),
            "Validation failed: 1 error(s), 0 warning(s)"
        );
        assert_eq!(
            rep(1, 0, 3, PublishEvidence::None).summary(),
            "Validation failed: 1 error(s), 0 warning(s), 3 not checked"
        );
    }

    #[test]
    fn headline_2_any_not_checked() {
        assert_eq!(
            rep(0, 0, 2, PublishEvidence::None).summary(),
            fill(HEADLINE_INCOMPLETE, 0, 0, 2)
        );
        assert_eq!(
            rep(0, 1, 2, PublishEvidence::FoundWithToken).summary(),
            "Validation incomplete: 2 item(s) not checked, 1 warning(s)"
        );
    }

    #[test]
    fn headline_3_warn_publish_verified() {
        assert_eq!(
            rep(0, 2, 0, PublishEvidence::FoundWithToken).summary(),
            fill(HEADLINE_WARN_VERIFIED, 0, 2, 0)
        );
    }

    #[test]
    fn headline_4_warn_publish_not_verified() {
        assert_eq!(
            rep(0, 2, 0, PublishEvidence::None).summary(),
            fill(HEADLINE_WARN_NOT_VERIFIED, 0, 2, 0)
        );
        assert_eq!(
            rep(0, 2, 0, PublishEvidence::FoundNoToken).summary(),
            fill(HEADLINE_WARN_NOT_VERIFIED, 0, 2, 0)
        );
    }

    #[test]
    fn headline_5_clean_and_verified_is_ready() {
        assert_eq!(
            rep(0, 0, 0, PublishEvidence::FoundWithToken).summary(),
            HEADLINE_READY
        );
        assert_eq!(HEADLINE_READY, "All checks passed, ready to publish");
    }

    #[test]
    fn headline_6_clean_not_verified() {
        assert_eq!(
            rep(0, 0, 0, PublishEvidence::None).summary(),
            HEADLINE_CLEAN_NOT_VERIFIED
        );
    }

    /// Evidence case 1: zero fails, warnings and not-checked, no evidence: never "ready".
    #[test]
    fn evidence_none_clean_report_is_never_ready() {
        let s = rep(0, 0, 0, PublishEvidence::None).summary().to_lowercase();
        assert!(!s.contains("ready"), "{}", s);
    }

    /// Evidence case 2: a publish step with no token: never "ready".
    #[test]
    fn evidence_found_no_token_clean_report_is_never_ready() {
        let s = rep(0, 0, 0, PublishEvidence::FoundNoToken)
            .summary()
            .to_lowercase();
        assert!(!s.contains("ready"), "{}", s);
    }

    /// Pins the wording ruling: warnings plus a verified publish say "passed with", never "ready".
    #[test]
    fn ruling_warnings_with_verified_publish_are_passed_with_never_ready() {
        let s = rep(0, 3, 0, PublishEvidence::FoundWithToken).summary();
        assert!(s.contains("passed with"), "{}", s);
        assert!(!s.to_lowercase().contains("ready"), "{}", s);
    }

    /// "passed" never appears while anything is NotChecked, for any evidence or counts.
    #[test]
    fn not_checked_never_says_passed() {
        for ev in [
            PublishEvidence::None,
            PublishEvidence::FoundNoToken,
            PublishEvidence::FoundWithToken,
        ] {
            for f in 0..2 {
                for w in 0..3 {
                    let s = rep(f, w, 1, ev).summary().to_lowercase();
                    assert!(!s.contains("passed"), "{}", s);
                    assert!(!s.contains("ready"), "{}", s);
                }
            }
        }
    }

    /// "ready" appears in exactly one template.
    #[test]
    fn ready_appears_in_exactly_one_template() {
        let all = [
            HEADLINE_FAILED,
            HEADLINE_FAILED_NOT_CHECKED_SUFFIX,
            HEADLINE_INCOMPLETE,
            HEADLINE_INCOMPLETE_WARN_SUFFIX,
            HEADLINE_WARN_VERIFIED,
            HEADLINE_WARN_NOT_VERIFIED,
            HEADLINE_READY,
            HEADLINE_CLEAN_NOT_VERIFIED,
        ];
        assert_eq!(
            all.iter()
                .filter(|t| t.to_lowercase().contains("ready"))
                .count(),
            1
        );
    }

    #[test]
    fn not_checked_has_its_own_glyph() {
        let report = rep(0, 0, 1, PublishEvidence::None);
        let lines = format_report(&report);
        let s: String = lines[1].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(s.starts_with('?'), "{}", s);
    }

    #[test]
    fn publish_false_and_bad_dependencies_fail() {
        let report = validate_toml(
            "[package]\nname = \"a\"\nversion = \"1.0.0\"\ndescription = \"d\"\nlicense = \"MIT\"\npublish = false\n\n[dependencies]\nx = { git = \"https://example.test/x.git\" }\ny = { path = \"y\" }\nz = { path = \"z\", version = \"1\" }\n",
        );
        for id in ["publish-false", "dep-git", "dep-path-only"] {
            assert!(
                report
                    .results
                    .iter()
                    .any(|r| r.check == id && r.status == ValidationStatus::Fail),
                "{}",
                id
            );
        }
        assert_eq!(
            report
                .results
                .iter()
                .filter(|r| r.check == "dep-path-only")
                .count(),
            1
        );
    }

    #[test]
    fn workspace_version_is_not_checked_not_failed() {
        let report = validate_toml(
            "[package]\nname = \"a\"\nversion.workspace = true\ndescription = \"d\"\nlicense = \"MIT\"\n",
        );
        assert!(
            report
                .results
                .iter()
                .any(|r| r.check == "cargo-version" && r.status == ValidationStatus::NotChecked)
        );
        assert!(
            !report
                .results
                .iter()
                .any(|r| r.check == "version" && r.status == ValidationStatus::Fail)
        );
    }

    #[test]
    fn manifest_without_workflows_is_never_ready() {
        let report = validate_toml(
            "[package]\nname = \"a\"\nversion = \"1.0.0\"\ndescription = \"d\"\nlicense = \"MIT\"\nreadme = \"Cargo.toml\"\nrepository = \"https://example.test/a\"\n",
        );
        assert_eq!(report.publish_evidence, PublishEvidence::None);
        assert!(
            !report.summary().to_lowercase().contains("ready"),
            "{}",
            report.summary()
        );
    }

    // ── 4.11 COMMAND_TREE validate node ───────────────────────────────────────

    #[test]
    fn test_command_tree_validate_node() {
        use crate::cargo::{COMMAND_TREE, CommandAction};

        let publish_node = COMMAND_TREE
            .iter()
            .find(|n| n.name == "Publish")
            .expect("Publish node must exist in COMMAND_TREE");

        let submenu = match &publish_node.action {
            CommandAction::Submenu(items) => items,
            _ => panic!("Publish node action must be a Submenu"),
        };

        let validate_node = submenu
            .iter()
            .find(|n| n.name == "validate")
            .expect("validate node must exist in Publish submenu");

        assert_eq!(
            validate_node.description,
            "Check crates.io publishing requirements (offline)"
        );
    }
}

#[cfg(test)]
mod prop_tests {
    use super::*;
    use proptest::prelude::*;
    use std::fs;
    use tempfile::tempdir;

    fn validate_toml_str(content: &str) -> ValidationReport {
        let dir = tempdir().unwrap();
        let manifest_path = dir.path().join("Cargo.toml");
        fs::write(&manifest_path, content).unwrap();
        run_validation(dir.path())
    }

    fn has_fail_for_check(report: &ValidationReport, check: &str) -> bool {
        report
            .results
            .iter()
            .any(|r| r.status == ValidationStatus::Fail && r.check == check)
    }

    fn has_fail_containing(report: &ValidationReport, msg: &str) -> bool {
        report
            .results
            .iter()
            .any(|r| r.status == ValidationStatus::Fail && r.message.contains(msg))
    }

    fn line_to_string(line: &ratatui::text::Line) -> String {
        line.spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect::<String>()
    }

    // ── Property 1 ────────────────────────────────────────────────────────────
    // Feature: publish-validation, Property 1: Missing required fields produce Fail results

    proptest! {
        #[test]
        fn prop_missing_required_fields_produce_fail(
            include_name in proptest::bool::ANY,
            include_version in proptest::bool::ANY,
            include_description in proptest::bool::ANY,
            include_license in proptest::bool::ANY,
        ) {
            // At least one field must be missing for this property to be interesting
            // But we test all combinations — if all included, no fail expected for those fields
            let name_line = if include_name { "name = \"my-crate\"\n" } else { "" };
            let version_line = if include_version { "version = \"1.0.0\"\n" } else { "" };
            let description_line = if include_description { "description = \"A test crate\"\n" } else { "" };
            let license_line = if include_license { "license = \"MIT\"\n" } else { "" };

            let content = format!(
                "[package]\n{}{}{}{}",
                name_line, version_line, description_line, license_line
            );

            let report = validate_toml_str(&content);

            if !include_name {
                prop_assert!(
                    has_fail_containing(&report, "missing required field: name")
                        || has_fail_containing(&report, "name"),
                    "Expected Fail for missing name, got: {:?}", report.results
                );
            }
            if !include_version {
                prop_assert!(
                    has_fail_containing(&report, "missing required field: version")
                        || has_fail_for_check(&report, "version"),
                    "Expected Fail for missing version, got: {:?}", report.results
                );
            }
            if !include_description {
                prop_assert!(
                    has_fail_containing(&report, "missing required field: description")
                        || has_fail_for_check(&report, "description"),
                    "Expected Fail for missing description, got: {:?}", report.results
                );
            }
            if !include_license {
                prop_assert!(
                    has_fail_containing(&report, "missing required field: license or license-file")
                        || has_fail_for_check(&report, "license"),
                    "Expected Fail for missing license, got: {:?}", report.results
                );
            }
        }
    }

    // ── Property 2 ────────────────────────────────────────────────────────────
    // Feature: publish-validation, Property 2: Valid required fields produce Pass results

    proptest! {
        #[test]
        fn prop_valid_required_fields_no_fail(
            // valid name: starts with alpha, alphanumeric/hyphen/underscore, 1-64 chars
            name in proptest::string::string_regex("[a-zA-Z][a-zA-Z0-9_-]{0,63}").unwrap(),
            // valid semver: 3 numeric parts
            major in 0u32..=99u32,
            minor in 0u32..=99u32,
            patch in 0u32..=99u32,
            // non-empty description
            description in proptest::string::string_regex("[a-zA-Z0-9 ]{1,50}").unwrap(),
            // known SPDX license
            license_idx in 0usize..12usize,
        ) {
            let licenses = [
                "MIT", "Apache-2.0", "GPL-2.0-only", "GPL-3.0-only",
                "BSD-2-Clause", "BSD-3-Clause", "ISC", "MPL-2.0",
                "LGPL-2.1-only", "LGPL-3.0-only", "CC0-1.0", "Unlicense",
            ];
            let license = licenses[license_idx];
            let version = format!("{}.{}.{}", major, minor, patch);

            let content = format!(
                "[package]\nname = \"{}\"\nversion = \"{}\"\ndescription = \"{}\"\nlicense = \"{}\"\n",
                name, version, description, license
            );

            let report = validate_toml_str(&content);

            // No Fail results for required-field checks
            let required_checks = ["name", "version", "description", "license"];
            for check in &required_checks {
                prop_assert!(
                    !has_fail_for_check(&report, check),
                    "Expected no Fail for check '{}', got: {:?}", check, report.results
                );
            }
        }
    }

    // ── Property 3 ────────────────────────────────────────────────────────────
    // Feature: publish-validation, Property 3: Crate name validity consistent with allowed charset

    proptest! {
        #[test]
        fn prop_name_validity_consistent_with_charset(
            name in proptest::string::string_regex("[a-zA-Z0-9_!@#$%-]{0,70}").unwrap(),
        ) {
            // Determine expected result based on the regex rule
            let expected_pass = !name.is_empty()
                && name.len() <= 64
                && name.chars().next().map(|c| c.is_ascii_alphabetic()).unwrap_or(false)
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');

            if name.is_empty() {
                // Empty name is caught as "missing required field: name" — skip detailed check
                return Ok(());
            }

            let content = format!(
                "[package]\nname = \"{}\"\nversion = \"1.0.0\"\ndescription = \"A test crate\"\nlicense = \"MIT\"\n",
                name
            );
            let report = validate_toml_str(&content);
            let name_result = report.results.iter().find(|r| r.check == "name");

            if let Some(result) = name_result {
                if expected_pass {
                    prop_assert_eq!(
                        result.status.clone(), ValidationStatus::Pass,
                        "Expected Pass for name '{}', got {:?}: {}", name, result.status, result.message
                    );
                } else {
                    prop_assert_eq!(
                        result.status.clone(), ValidationStatus::Fail,
                        "Expected Fail for name '{}', got {:?}: {}", name, result.status, result.message
                    );
                }
            } else {
                // No name result means it was caught as missing — only valid if name is empty
                prop_assert!(name.is_empty(), "Expected name result for non-empty name '{}'", name);
            }
        }
    }

    // ── Property 4 ────────────────────────────────────────────────────────────
    // Feature: publish-validation, Property 4: Semver validation round-trip

    proptest! {
        #[test]
        fn prop_semver_round_trip(
            s in proptest::string::string_regex("[0-9]{1,5}\\.[0-9]{1,5}\\.[0-9]{1,5}(-[a-z0-9]+)?(\\+[a-z0-9]+)?").unwrap(),
        ) {
            if is_valid_semver(&s) {
                // Strip pre-release/build metadata to get core
                let core = s.split(['-', '+']).next().unwrap_or(&s);
                let parts: Vec<&str> = core.split('.').collect();
                prop_assert_eq!(parts.len(), 3, "Expected 3 parts in semver core '{}' from '{}'", core, s);
                for part in &parts {
                    prop_assert!(
                        part.parse::<u64>().is_ok(),
                        "Expected part '{}' to be parseable as u64 in semver '{}'", part, s
                    );
                }
            }
        }
    }

    // ── Property 5 ────────────────────────────────────────────────────────────
    // Feature: publish-validation, Property 5: Keywords and categories count enforcement

    proptest! {
        #[test]
        fn prop_keywords_categories_count_enforcement(
            keywords_count in 0usize..=10usize,
            categories_count in 0usize..=10usize,
        ) {
            let keywords: Vec<String> = (0..keywords_count).map(|i| format!("\"kw{}\"", i)).collect();
            let categories: Vec<String> = (0..categories_count).map(|i| format!("\"cat{}\"", i)).collect();

            let kw_line = if keywords_count > 0 {
                format!("keywords = [{}]\n", keywords.join(", "))
            } else {
                String::new()
            };
            let cat_line = if categories_count > 0 {
                format!("categories = [{}]\n", categories.join(", "))
            } else {
                String::new()
            };

            let content = format!(
                "[package]\nname = \"my-crate\"\nversion = \"1.0.0\"\ndescription = \"A test crate\"\nlicense = \"MIT\"\n{}{}",
                kw_line, cat_line
            );

            let report = validate_toml_str(&content);

            // Keywords enforcement
            if keywords_count > 5 {
                prop_assert!(
                    has_fail_containing(&report, "keywords must not exceed 5 entries"),
                    "Expected Fail for {} keywords, got: {:?}", keywords_count, report.results
                );
            } else if keywords_count > 0 {
                prop_assert!(
                    !has_fail_for_check(&report, "keywords"),
                    "Expected no Fail for {} keywords, got: {:?}", keywords_count, report.results
                );
            }

            // Categories enforcement
            if categories_count > 5 {
                prop_assert!(
                    has_fail_containing(&report, "categories must not exceed 5 entries"),
                    "Expected Fail for {} categories, got: {:?}", categories_count, report.results
                );
            } else if categories_count > 0 {
                prop_assert!(
                    !has_fail_for_check(&report, "categories"),
                    "Expected no Fail for {} categories, got: {:?}", categories_count, report.results
                );
            }
        }
    }

    // ── Property 6 ────────────────────────────────────────────────────────────
    // Feature: publish-validation, Property 6: Unparseable manifest halts further checks

    proptest! {
        #[test]
        fn prop_invalid_toml_single_fail(
            suffix in proptest::string::string_regex("[a-zA-Z0-9 \t\n_-]{0,50}").unwrap(),
        ) {
            // Prepend "][ " to guarantee invalid TOML
            let content = format!("][{}", suffix);

            let dir = tempdir().unwrap();
            let manifest_path = dir.path().join("Cargo.toml");
            fs::write(&manifest_path, &content).unwrap();
            let report = run_validation(dir.path());

            prop_assert_eq!(
                report.results.len(), 1,
                "Expected exactly 1 result for invalid TOML, got: {:?}", report.results
            );
            prop_assert_eq!(
                report.results[0].status.clone(), ValidationStatus::Fail,
                "Expected Fail status for invalid TOML, got: {:?}", report.results[0].status
            );
            prop_assert!(
                report.results[0].message.contains("Cargo.toml is not valid TOML"),
                "Expected message to contain 'Cargo.toml is not valid TOML', got: {}", report.results[0].message
            );
        }
    }

    // ── Property 7 ────────────────────────────────────────────────────────────
    // Feature: publish-validation, Property 7: Format report output contains check name and status symbol

    proptest! {
        #[test]
        fn prop_format_report_symbols(
            statuses in proptest::collection::vec(
                prop_oneof![
                    Just(ValidationStatus::Pass),
                    Just(ValidationStatus::Warn),
                    Just(ValidationStatus::Fail),
                    Just(ValidationStatus::NotChecked),
                ],
                0..=20,
            ),
        ) {
            let results: Vec<ValidationResult> = statuses.iter().enumerate().map(|(i, s)| {
                ValidationResult {
                    check: "test",
                    status: s.clone(),
                    message: format!("message {}", i),
                }
            }).collect();

            let report = ValidationReport { publish_evidence: PublishEvidence::None, results: results.clone() };
            let lines = format_report(&report);

            // The last line is the summary; only check the first results.len() lines
            for (i, result) in results.iter().enumerate() {
                let line_str = line_to_string(&lines[i]);
                match result.status {
                    ValidationStatus::Pass => prop_assert!(
                        line_str.contains('✓'),
                        "Pass line {} should contain ✓, got: {}", i, line_str
                    ),
                    ValidationStatus::Warn => prop_assert!(
                        line_str.contains('⚠'),
                        "Warn line {} should contain ⚠, got: {}", i, line_str
                    ),
                    ValidationStatus::Fail => prop_assert!(
                        line_str.contains('✗'),
                        "Fail line {} should contain ✗, got: {}", i, line_str
                    ),
                    ValidationStatus::NotChecked => prop_assert!(
                        line_str.starts_with('?'),
                        "NotChecked line {} should start with ?, got: {}", i, line_str
                    ),
                }
            }
        }
    }

    // ── Property 8 ────────────────────────────────────────────────────────────
    // Feature: publish-validation, Property 8: Summary line correctness

    proptest! {
        #[test]
        fn prop_summary_correctness(
            fail_count in 0usize..=10usize,
            warn_count in 0usize..=10usize,
            pass_count in 0usize..=10usize,
        ) {
            let mut results = Vec::new();
            for _ in 0..fail_count {
                results.push(ValidationResult { check: "t", status: ValidationStatus::Fail, message: "f".to_string() });
            }
            for _ in 0..warn_count {
                results.push(ValidationResult { check: "t", status: ValidationStatus::Warn, message: "w".to_string() });
            }
            for _ in 0..pass_count {
                results.push(ValidationResult { check: "t", status: ValidationStatus::Pass, message: "p".to_string() });
            }

            let report = ValidationReport { publish_evidence: PublishEvidence::None, results };
            let summary = report.summary();

            // No publish evidence here, so no branch may say "ready".
            if fail_count == 0 && warn_count == 0 {
                prop_assert_eq!(summary, "Checks passed, publish not verified");
            } else if fail_count == 0 {
                prop_assert_eq!(summary, format!("Checks passed with {} warning(s), publish not verified", warn_count));
            } else {
                prop_assert_eq!(
                    summary,
                    format!("Validation failed: {} error(s), {} warning(s)", fail_count, warn_count)
                );
            }
        }
    }

    // ── Property 9 ────────────────────────────────────────────────────────────
    // Feature: publish-validation, Property 9: Manifest file is never modified

    proptest! {
        #[test]
        fn prop_manifest_file_never_modified(
            content in proptest::string::string_regex("[a-zA-Z0-9 \t\n=\\[\\]\"._-]{0,200}").unwrap(),
        ) {
            let dir = tempdir().unwrap();
            let manifest_path = dir.path().join("Cargo.toml");
            fs::write(&manifest_path, &content).unwrap();

            let bytes_before = fs::read(&manifest_path).unwrap();
            let _ = run_validation(dir.path());
            let bytes_after = fs::read(&manifest_path).unwrap();

            prop_assert_eq!(bytes_before, bytes_after, "File was modified during validation");
        }
    }

    // ── Property 10 ───────────────────────────────────────────────────────────
    // Feature: publish-validation, Property 10: TOML round-trip integrity

    proptest! {
        #[test]
        fn prop_toml_round_trip(
            name in proptest::string::string_regex("[a-zA-Z][a-zA-Z0-9_]{0,20}").unwrap(),
            version in proptest::string::string_regex("[a-zA-Z][a-zA-Z0-9_]{0,20}").unwrap(),
            description in proptest::string::string_regex("[a-zA-Z][a-zA-Z0-9_ ]{0,30}").unwrap(),
        ) {
            let toml_str = format!(
                "[package]\nname = \"{}\"\nversion = \"{}\"\ndescription = \"{}\"\n",
                name, version, description
            );

            let parsed: toml::Value = match toml::from_str(&toml_str) {
                Ok(v) => v,
                Err(_) => return Ok(()), // skip if not valid TOML (shouldn't happen with our regex)
            };

            let serialized = toml::to_string(&parsed).expect("serialization should succeed");

            let re_parsed: toml::Value = toml::from_str(&serialized)
                .expect("re-parsing serialized TOML should succeed");

            prop_assert_eq!(parsed, re_parsed, "TOML round-trip failed for input: {}", toml_str);
        }
    }
}
