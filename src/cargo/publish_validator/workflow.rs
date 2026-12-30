//! Offline checks of the GitHub Actions workflows that publish a crate.
//!
//! Ported from the reviewed "release checker v2" rules. The YAML is read with
//! `yaml-rust2` (YAML 1.2, so a bare `on:` key is the string "on"). `run:`
//! blocks are split into commands by a small hand-written splitter that
//! treats each `${{ ... }}` expression as one opaque piece of a word, so an
//! env prefix such as `CARGO_REGISTRY_TOKEN=${{ secrets.X }} cargo publish`
//! is read correctly.
//!
//! Anything the reader cannot read (a YAML value it can't resolve, a node of
//! the wrong shape, a run block it can't split, a publish action it doesn't
//! understand, a file it can't open) is reported as `NotChecked`, with the
//! file, the job and step where known, and the construct. A NotChecked item is
//! never produced by a pass path, and it is reported even when a publish
//! command was found elsewhere in the same file.

use super::{PublishEvidence, ValidationResult, ValidationStatus};
use std::path::{Path, PathBuf};
use yaml_rust2::{Yaml, YamlLoader};

/// What the crate version looks like, for the tag filter check.
#[derive(Debug, Clone, PartialEq)]
pub enum CrateVersion {
    /// A plain semver version from `[package] version`.
    Known(String),
    /// Missing, invalid, inherited from the workspace, or the manifest did not parse.
    Unusable,
}

/// The result of checking one workflow file.
#[derive(Debug, Clone)]
pub struct FileCheck {
    pub results: Vec<ValidationResult>,
    pub evidence: PublishEvidence,
    /// True when any step runs `cargo publish` as a command (dry runs included).
    pub has_publish_command: bool,
}

/// How publish detection over `.github/workflows` came out.
#[derive(Debug, Clone, PartialEq)]
pub enum DetectionOutcome {
    /// There is no `.github/workflows` folder.
    NoWorkflowsDir,
    /// Every workflow file was read in full and none publishes.
    ParsedNoPublish,
    /// At least one file runs a real `cargo publish`.
    Found,
    /// No publish command was positively found, and something was not read.
    Unrecognised,
}

pub const MANUAL_PUBLISH_MSG: &str = "no workflow publishes, so publishing is by hand";

const TRUSTED_ACTION: &str = "rust-lang/crates-io-auth-action";

fn r(
    check: &'static str,
    status: ValidationStatus,
    message: impl Into<String>,
) -> ValidationResult {
    ValidationResult {
        check,
        status,
        message: message.into(),
    }
}

fn fail(check: &'static str, m: impl Into<String>) -> ValidationResult {
    r(check, ValidationStatus::Fail, m)
}
fn warn(check: &'static str, m: impl Into<String>) -> ValidationResult {
    r(check, ValidationStatus::Warn, m)
}
fn not_checked(check: &'static str, m: impl Into<String>) -> ValidationResult {
    r(check, ValidationStatus::NotChecked, m)
}
fn pass(check: &'static str, m: impl Into<String>) -> ValidationResult {
    r(check, ValidationStatus::Pass, m)
}

// ── Run-block splitting ──────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub enum SplitError {
    UnbalancedQuote,
    UnterminatedExpression,
    CommandSubstitution,
}

impl SplitError {
    fn construct(&self) -> &'static str {
        match self {
            SplitError::UnbalancedQuote => "unbalanced quote in run block",
            SplitError::UnterminatedExpression => "${{ expression with no closing }} in run block",
            SplitError::CommandSubstitution => {
                "command substitution in a line that mentions publish"
            }
        }
    }
}

fn is_op_char(c: char) -> bool {
    matches!(c, '&' | '|' | ';' | '(' | ')' | '<' | '>')
}

/// Split a run block into words and command separators. Newlines outside
/// quotes end a command; quoted strings may span lines.
/// Returns the simple commands, comments removed.
fn split_text(line: &str) -> Result<Vec<Vec<String>>, SplitError> {
    let chars: Vec<char> = line.chars().collect();
    let mut cmds: Vec<Vec<String>> = Vec::new();
    let mut cur_cmd: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut i = 0;

    // Command substitution can hide a publish command we cannot read: refuse
    // it on any line that mentions publish.
    {
        let mut in_single = false;
        let mut line_start = 0;
        for (k, c) in chars.iter().enumerate() {
            if *c == '\n' {
                line_start = k + 1;
                continue;
            }
            let line_has_publish = || {
                let end = chars[k..]
                    .iter()
                    .position(|&x| x == '\n')
                    .map_or(chars.len(), |p| k + p);
                chars[line_start..end]
                    .iter()
                    .collect::<String>()
                    .contains("publish")
            };
            match c {
                '\'' => in_single = !in_single,
                '`' if !in_single && line_has_publish() => {
                    return Err(SplitError::CommandSubstitution);
                }
                '$' if !in_single && chars.get(k + 1) == Some(&'(') && line_has_publish() => {
                    return Err(SplitError::CommandSubstitution);
                }
                _ => {}
            }
        }
    }

    let end_word = |word: &mut String, in_word: &mut bool, cur: &mut Vec<String>| {
        if *in_word {
            cur.push(std::mem::take(word));
            *in_word = false;
        }
    };

    while i < chars.len() {
        let c = chars[i];
        // ${{ ... }} is one opaque piece of the current word.
        if c == '$' && chars.get(i + 1) == Some(&'{') && chars.get(i + 2) == Some(&'{') {
            let rest: String = chars[i..].iter().collect();
            match rest.find("}}").filter(|&pos| !rest[..pos].contains('\n')) {
                Some(pos) => {
                    let n = rest[..pos + 2].chars().count();
                    word.extend(&chars[i..i + n]);
                    in_word = true;
                    i += n;
                    continue;
                }
                None => return Err(SplitError::UnterminatedExpression),
            }
        }
        if c == '\n' {
            end_word(&mut word, &mut in_word, &mut cur_cmd);
            if !cur_cmd.is_empty() {
                cmds.push(std::mem::take(&mut cur_cmd));
            }
            i += 1;
            continue;
        }
        if c.is_whitespace() {
            end_word(&mut word, &mut in_word, &mut cur_cmd);
            i += 1;
            continue;
        }
        if c == '#' && !in_word {
            // comment to end of line
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if is_op_char(c) {
            end_word(&mut word, &mut in_word, &mut cur_cmd);
            while i < chars.len() && is_op_char(chars[i]) {
                i += 1;
            }
            if !cur_cmd.is_empty() {
                cmds.push(std::mem::take(&mut cur_cmd));
            }
            continue;
        }
        if c == '\'' {
            let close = chars[i + 1..].iter().position(|&x| x == '\'');
            match close {
                Some(p) => {
                    word.extend(&chars[i + 1..i + 1 + p]);
                    in_word = true;
                    i += p + 2;
                    continue;
                }
                None => return Err(SplitError::UnbalancedQuote),
            }
        }
        if c == '"' {
            let mut j = i + 1;
            let mut closed = false;
            in_word = true;
            while j < chars.len() {
                match chars[j] {
                    '\\' if j + 1 < chars.len() => {
                        word.push(chars[j + 1]);
                        j += 2;
                    }
                    '"' => {
                        closed = true;
                        j += 1;
                        break;
                    }
                    '$' if chars.get(j + 1) == Some(&'{') && chars.get(j + 2) == Some(&'{') => {
                        let rest: String = chars[j..].iter().collect();
                        match rest.find("}}").filter(|&pos| !rest[..pos].contains('\n')) {
                            Some(pos) => {
                                let n = rest[..pos + 2].chars().count();
                                word.extend(&chars[j..j + n]);
                                j += n;
                            }
                            None => return Err(SplitError::UnterminatedExpression),
                        }
                    }
                    x => {
                        word.push(x);
                        j += 1;
                    }
                }
            }
            if !closed {
                return Err(SplitError::UnbalancedQuote);
            }
            i = j;
            continue;
        }
        if c == '\\' && i + 1 < chars.len() {
            word.push(chars[i + 1]);
            in_word = true;
            i += 2;
            continue;
        }
        word.push(c);
        in_word = true;
        i += 1;
    }
    end_word(&mut word, &mut in_word, &mut cur_cmd);
    if !cur_cmd.is_empty() {
        cmds.push(cur_cmd);
    }
    Ok(cmds)
}

/// Return each simple command in a run block as a word list, comments removed.
pub fn split_commands(run: &str) -> Result<Vec<Vec<String>>, SplitError> {
    split_text(&run.replace("\\\n", " "))
}

fn is_env_assignment(word: &str) -> bool {
    let Some(eq) = word.find('=') else {
        return false;
    };
    let name = &word[..eq];
    let mut cs = name.chars();
    matches!(cs.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && cs.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn strip_env_prefix(cmd: &[String]) -> (&[String], &[String]) {
    let n = cmd.iter().take_while(|w| is_env_assignment(w)).count();
    cmd.split_at(n)
}

/// `Some((subcommand, args))` when `cmd` invokes cargo.
fn cargo_subcommand(cmd: &[String]) -> Option<(String, Vec<String>)> {
    let (_, mut rest) = strip_env_prefix(cmd);
    if rest.first().map(String::as_str) == Some("env") {
        rest = strip_env_prefix(&rest[1..]).1;
    }
    let prog = rest.first()?;
    if Path::new(prog).file_name()?.to_str()? != "cargo" {
        return None;
    }
    let mut args = &rest[1..];
    while let Some(a) = args.first() {
        if a.starts_with('+')
            || matches!(
                a.as_str(),
                "--locked" | "--frozen" | "--offline" | "-q" | "-v"
            )
        {
            args = &args[1..];
        } else {
            break;
        }
    }
    let sub = args.first()?.clone();
    Some((sub, args[1..].to_vec()))
}

fn is_dry_run(args: &[String]) -> bool {
    args.iter().any(|a| a == "--dry-run" || a == "-n")
}

// ── GitHub tag filter globs ──────────────────────────────────────────────────

#[derive(Debug, Clone)]
enum Atom {
    Lit(char),
    Class(Vec<(char, char)>),
    AnyNoSlash,
    AnyAll,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Quant {
    One,
    ZeroOrOne,
    OneOrMore,
    ZeroOrMore,
}

fn compile_glob(pat: &str) -> Vec<(Atom, Quant)> {
    let cs: Vec<char> = pat.chars().collect();
    let mut out: Vec<(Atom, Quant)> = Vec::new();
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        if c == '*' && cs.get(i + 1) == Some(&'*') {
            out.push((Atom::AnyAll, Quant::ZeroOrMore));
            i += 2;
            continue;
        }
        match c {
            '*' => out.push((Atom::AnyNoSlash, Quant::ZeroOrMore)),
            // As GitHub documents: ? and + apply to the preceding character.
            '?' | '+' if matches!(out.last(), Some((_, Quant::One))) => {
                if let Some(last) = out.last_mut() {
                    last.1 = if c == '?' {
                        Quant::ZeroOrOne
                    } else {
                        Quant::OneOrMore
                    };
                }
            }
            '[' => {
                if let Some(off) = cs[i + 1..].iter().position(|&x| x == ']') {
                    let body = &cs[i + 1..i + 1 + off];
                    let mut ranges = Vec::new();
                    let mut k = 0;
                    while k < body.len() {
                        if k + 2 < body.len() && body[k + 1] == '-' {
                            ranges.push((body[k], body[k + 2]));
                            k += 3;
                        } else {
                            ranges.push((body[k], body[k]));
                            k += 1;
                        }
                    }
                    out.push((Atom::Class(ranges), Quant::One));
                    i += off + 2;
                    continue;
                }
                out.push((Atom::Lit('['), Quant::One));
            }
            _ => out.push((Atom::Lit(c), Quant::One)),
        }
        i += 1;
    }
    out
}

fn atom_matches(a: &Atom, c: char) -> bool {
    match a {
        Atom::Lit(l) => *l == c,
        Atom::Class(rs) => rs.iter().any(|(lo, hi)| *lo <= c && c <= *hi),
        Atom::AnyNoSlash => c != '/',
        Atom::AnyAll => true,
    }
}

fn glob_match(p: &[(Atom, Quant)], s: &[char]) -> bool {
    let Some(((atom, q), rest)) = p.split_first() else {
        return s.is_empty();
    };
    let (min, max) = match q {
        Quant::One => (1, 1),
        Quant::ZeroOrOne => (0, 1),
        Quant::OneOrMore => (1, usize::MAX),
        Quant::ZeroOrMore => (0, usize::MAX),
    };
    let mut n = 0;
    while n < min {
        if n >= s.len() || !atom_matches(atom, s[n]) {
            return false;
        }
        n += 1;
    }
    loop {
        if glob_match(rest, &s[n..]) {
            return true;
        }
        if n >= max || n >= s.len() || !atom_matches(atom, s[n]) {
            return false;
        }
        n += 1;
    }
}

/// Whether `tag` passes GitHub's tag filter list (later `!` patterns exclude).
pub fn tag_matches(tag: &str, patterns: &[String]) -> bool {
    let chars: Vec<char> = tag.chars().collect();
    let mut ok = false;
    for p in patterns {
        if let Some(neg) = p.strip_prefix('!') {
            if glob_match(&compile_glob(neg), &chars) {
                ok = false;
            }
        } else if glob_match(&compile_glob(p), &chars) {
            ok = true;
        }
    }
    ok
}

// ── YAML helpers ─────────────────────────────────────────────────────────────

fn get<'a>(y: &'a Yaml, key: &str) -> Option<&'a Yaml> {
    match y {
        Yaml::Hash(h) => h.get(&Yaml::String(key.to_string())),
        _ => None,
    }
}

fn scalar_string(y: &Yaml) -> Option<String> {
    match y {
        Yaml::String(s) | Yaml::Real(s) => Some(s.clone()),
        Yaml::Integer(i) => Some(i.to_string()),
        Yaml::Boolean(b) => Some(b.to_string()),
        _ => None,
    }
}

fn as_list(y: Option<&Yaml>) -> Vec<&Yaml> {
    match y {
        None | Some(Yaml::Null) => vec![],
        Some(Yaml::Array(a)) => a.iter().collect(),
        Some(other) => vec![other],
    }
}

/// Collects NotChecked items while the workflow is read.
struct Skips<'a> {
    file: &'a str,
    items: Vec<ValidationResult>,
}

impl Skips<'_> {
    fn add(&mut self, check: &'static str, location: &str, construct: &str) {
        self.items.push(not_checked(
            check,
            format!("{}: {}: {}", self.file, location, construct),
        ));
    }
}

/// Flag values the loader could not resolve, and merge keys outside the
/// places where they are applied.
fn scan_unresolved(y: &Yaml, path: &str, merge_ok: bool, skips: &mut Skips) {
    match y {
        Yaml::BadValue => skips.add(
            "wf-yaml-skipped",
            path,
            "YAML value the reader could not resolve (bad tag or unknown alias)",
        ),
        Yaml::Alias(_) => skips.add("wf-yaml-skipped", path, "unresolved YAML alias"),
        Yaml::Array(a) => {
            for (i, v) in a.iter().enumerate() {
                scan_unresolved(v, &format!("{}[{}]", path, i), false, skips);
            }
        }
        Yaml::Hash(h) => {
            for (k, v) in h {
                let ks = scalar_string(k).unwrap_or_else(|| "?".to_string());
                if ks == "<<" && !merge_ok {
                    skips.add(
                        "wf-yaml-skipped",
                        path,
                        "YAML merge key (<<) where it is not applied",
                    );
                }
                let child_merge_ok = ks == "env" || (path == "jobs");
                scan_unresolved(v, &format!("{}.{}", path, ks), child_merge_ok, skips);
            }
        }
        _ => {}
    }
}

/// A mapping as (key, value) string pairs, with `<<` merge keys applied.
/// Returns None when the node is not a mapping of scalars.
fn string_map(y: &Yaml) -> Option<Vec<(String, String)>> {
    let Yaml::Hash(h) = y else { return None };
    let mut out: Vec<(String, String)> = Vec::new();
    let mut merged: Vec<(String, String)> = Vec::new();
    for (k, v) in h {
        let ks = scalar_string(k)?;
        if ks == "<<" {
            for src in as_list(Some(v)) {
                merged.extend(string_map(src)?);
            }
            continue;
        }
        out.push((ks, scalar_string(v).unwrap_or_default()));
    }
    // Explicit keys win over merged ones.
    for (k, v) in merged {
        if !out.iter().any(|(ok, _)| *ok == k) {
            out.push((k, v));
        }
    }
    Some(out)
}

/// A job mapping with `<<` merge keys applied.
fn merged_job(y: &Yaml) -> Option<Yaml> {
    let Yaml::Hash(h) = y else { return None };
    let mut out = yaml_rust2::yaml::Hash::new();
    let merge_key = Yaml::String("<<".to_string());
    for (k, v) in h {
        if *k != merge_key {
            out.insert(k.clone(), v.clone());
        }
    }
    if let Some(src) = h.get(&merge_key) {
        for s in as_list(Some(src)) {
            if let Yaml::Hash(sh) = s {
                for (k, v) in sh {
                    if !out.contains_key(k) {
                        out.insert(k.clone(), v.clone());
                    }
                }
            } else {
                return None;
            }
        }
    }
    Some(Yaml::Hash(out))
}

fn find_line(text: &str, needle: &str) -> Option<usize> {
    let needle = needle.lines().find(|l| !l.trim().is_empty())?.trim();
    text.lines().position(|l| l.contains(needle)).map(|i| i + 1)
}

fn is_token_env(name: &str) -> bool {
    name == "CARGO_REGISTRY_TOKEN"
        || (name.starts_with("CARGO_REGISTRIES_")
            && name.ends_with("_TOKEN")
            && name.len() > "CARGO_REGISTRIES__TOKEN".len()
            && name["CARGO_REGISTRIES_".len()..name.len() - "_TOKEN".len()]
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'))
}

/// Names `X` from every `${{ <kind>.X... }}` expression in `s`, where kind is a
/// dotted prefix such as `secrets` or `steps`.
fn expression_refs(s: &str, kind: &str) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(start) = rest.find("${{") {
        let after = &rest[start + 3..];
        let Some(end) = after.find("}}") else { break };
        let expr = after[..end].trim();
        let parts: Vec<String> = expr.split('.').map(|p| p.trim().to_string()).collect();
        let valid = parts.len() >= 2
            && parts[0] == kind
            && parts[1..].iter().all(|p| {
                !p.is_empty()
                    && p.chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            });
        if valid {
            out.push(parts[1..].to_vec());
        }
        rest = &after[end + 2..];
    }
    out
}

fn has_literal_crates_token(text: &str) -> bool {
    let b = text.as_bytes();
    let mut i = 0;
    while i + 35 <= b.len() {
        let boundary_before = i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_');
        if boundary_before
            && &b[i..i + 3] == b"cio"
            && b[i + 3..i + 35].iter().all(|c| c.is_ascii_alphanumeric())
        {
            let boundary_after =
                i + 35 == b.len() || !(b[i + 35].is_ascii_alphanumeric() || b[i + 35] == b'_');
            if boundary_after {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn has_id_token_write(perm: Option<&Yaml>) -> bool {
    match perm {
        Some(Yaml::String(s)) => s == "write-all",
        Some(p @ Yaml::Hash(_)) => {
            get(p, "id-token").and_then(scalar_string).as_deref() == Some("write")
        }
        _ => false,
    }
}

// ── One workflow file ────────────────────────────────────────────────────────

struct PublishCmd {
    job_name: String,
    job: Yaml,
    step_index: usize,
    step: Yaml,
    cmd: Vec<String>,
    run_text: String,
}

/// Check one workflow file's text. `repo_path` is its path relative to the
/// repository root, used for the location check and in messages.
///
/// This is the function-level check: a file with no real publish command
/// gets `wf-publish-step` as a Fail, as in v2.
pub fn check_workflow_text(
    text: &str,
    repo_path: &str,
    version: &CrateVersion,
    expected_env: Option<&str>,
) -> FileCheck {
    let mut results = Vec::new();
    let mut evidence = PublishEvidence::None;
    let mut has_publish_command = false;
    let mut skips = Skips {
        file: repo_path,
        items: Vec::new(),
    };

    // Location: directly under .github/workflows with a .yml/.yaml name.
    let parts: Vec<&str> = repo_path.split('/').filter(|p| !p.is_empty()).collect();
    let in_dir = parts.len() >= 3
        && parts[parts.len() - 3] == ".github"
        && parts[parts.len() - 2] == "workflows";
    let ext_ok = repo_path.ends_with(".yml") || repo_path.ends_with(".yaml");
    if !(in_dir && ext_ok) {
        results.push(fail(
            "wf-location",
            format!("{} is not directly under .github/workflows/ with a .yml or .yaml name; GitHub will not run it", repo_path),
        ));
    }

    if has_literal_crates_token(text) {
        results.push(fail(
            "wf-literal-token",
            format!(
                "{}: a literal crates.io token appears in the file",
                repo_path
            ),
        ));
    }

    let docs = match YamlLoader::load_from_str(text) {
        Ok(d) => d,
        Err(e) => {
            results.push(fail(
                "wf-parse",
                format!(
                    "{}: does not parse at line {} column {}: {}",
                    repo_path,
                    e.marker().line(),
                    e.marker().col() + 1,
                    e.info()
                ),
            ));
            return FileCheck {
                results,
                evidence,
                has_publish_command,
            };
        }
    };
    if docs.len() > 1 {
        results.push(fail(
            "wf-parse",
            format!(
                "{}: holds {} YAML documents; GitHub reads one",
                repo_path,
                docs.len()
            ),
        ));
        return FileCheck {
            results,
            evidence,
            has_publish_command,
        };
    }
    let Some(wf @ Yaml::Hash(_)) = docs.first() else {
        results.push(fail(
            "wf-parse",
            format!("{}: the workflow is not a mapping", repo_path),
        ));
        return FileCheck {
            results,
            evidence,
            has_publish_command,
        };
    };

    scan_unresolved(wf, "workflow", false, &mut skips);

    // Triggers.
    let on: Vec<(String, Option<&Yaml>)> = match get(wf, "on") {
        Some(Yaml::String(s)) => vec![(s.clone(), None)],
        Some(Yaml::Array(a)) => a
            .iter()
            .filter_map(scalar_string)
            .map(|k| (k, None))
            .collect(),
        Some(Yaml::Hash(h)) => h
            .iter()
            .filter_map(|(k, v)| scalar_string(k).map(|k| (k, Some(v))))
            .collect(),
        _ => vec![],
    };
    let has_trigger = |n: &str| on.iter().any(|(k, _)| k == n);
    let push = on.iter().find(|(k, _)| k == "push").map(|(_, v)| *v);
    let mut tag_patterns: Vec<String> = Vec::new();
    let mut branch_push = false;
    if let Some(push) = push {
        let push = push.filter(|p| !matches!(p, Yaml::Null));
        let field = |n: &str| push.and_then(|p| get(p, n));
        tag_patterns = as_list(field("tags"))
            .into_iter()
            .filter_map(scalar_string)
            .collect();
        let nonempty = |y: Option<&Yaml>| !as_list(y).is_empty();
        if nonempty(field("branches"))
            || nonempty(field("branches-ignore"))
            || !(!tag_patterns.is_empty() || nonempty(field("tags-ignore")))
        {
            branch_push = true;
        }
    }
    let gated =
        !tag_patterns.is_empty() || has_trigger("release") || has_trigger("workflow_dispatch");

    // Jobs and steps.
    let mut publishes: Vec<PublishCmd> = Vec::new();
    let mut dry_only = false;
    let mut publish_actions: Vec<String> = Vec::new();
    match get(wf, "jobs") {
        Some(Yaml::Hash(h)) => {
            for (jk, jv) in h {
                let Some(jname) = scalar_string(jk) else {
                    skips.add("wf-yaml-skipped", "jobs", "job with a non-scalar name");
                    continue;
                };
                if jname == "<<" {
                    continue; // already reported by scan_unresolved
                }
                let Some(job) = merged_job(jv) else {
                    skips.add(
                        "wf-yaml-skipped",
                        &format!("job '{}'", jname),
                        "job is not a mapping",
                    );
                    continue;
                };
                let steps_node = get(&job, "steps");
                if let Some(s) = steps_node
                    && !matches!(s, Yaml::Array(_) | Yaml::Null)
                {
                    skips.add(
                        "wf-yaml-skipped",
                        &format!("job '{}'", jname),
                        "steps is not a list",
                    );
                    continue;
                }
                for (idx, step) in as_list(steps_node).into_iter().enumerate() {
                    let loc = format!("job '{}' step {}", jname, idx + 1);
                    if !matches!(step, Yaml::Hash(_)) {
                        skips.add("wf-yaml-skipped", &loc, "step is not a mapping");
                        continue;
                    }
                    if let Some(uses) = get(step, "uses").and_then(scalar_string) {
                        let action = uses.split('@').next().unwrap_or("").to_lowercase();
                        if action != TRUSTED_ACTION && action.contains("publish") {
                            publish_actions.push(format!("{} ({})", uses, loc));
                        }
                    }
                    let run = match get(step, "run") {
                        None => continue,
                        Some(Yaml::String(s)) => s.clone(),
                        Some(_) => {
                            skips.add("wf-yaml-skipped", &loc, "run is not a string");
                            continue;
                        }
                    };
                    match split_commands(&run) {
                        Err(e) => {
                            let line = find_line(text, &run)
                                .map(|l| format!(" (line {})", l))
                                .unwrap_or_default();
                            skips.add(
                                "wf-run-unreadable",
                                &format!("{}{}", loc, line),
                                e.construct(),
                            );
                        }
                        Ok(cmds) => {
                            for cmd in cmds {
                                if let Some((sub, args)) = cargo_subcommand(&cmd)
                                    && sub == "publish"
                                {
                                    has_publish_command = true;
                                    if is_dry_run(&args) {
                                        dry_only = true;
                                    } else {
                                        publishes.push(PublishCmd {
                                            job_name: jname.clone(),
                                            job: job.clone(),
                                            step_index: idx,
                                            step: step.clone(),
                                            cmd,
                                            run_text: run.clone(),
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        None | Some(Yaml::Null) => {}
        Some(_) => skips.add("wf-yaml-skipped", "jobs", "jobs is not a mapping"),
    }

    if !gated {
        results.push(fail(
            "wf-trigger",
            format!("{}: no tag, release or manual trigger", repo_path),
        ));
    }
    if branch_push {
        results.push(warn(
            "wf-trigger-every-push",
            format!(
                "{}: a branch push trigger would try to publish on every push",
                repo_path
            ),
        ));
    }

    if publishes.is_empty() {
        let msg = if dry_only {
            "cargo publish only runs as --dry-run; nothing would be published"
        } else {
            "no step runs cargo publish as a command"
        };
        results.push(fail("wf-publish-step", format!("{}: {}", repo_path, msg)));
        for a in &publish_actions {
            skips.add(
                "wf-publish-action",
                a,
                "publish action the checker does not read",
            );
        }
        check_tag_version(&tag_patterns, version, repo_path, &mut results);
        results.extend(skips.items);
        return FileCheck {
            results,
            evidence,
            has_publish_command,
        };
    }
    if publishes.len() > 1 {
        results.push(warn(
            "wf-publish-multiple",
            format!(
                "{}: {} cargo publish commands; only the first is checked",
                repo_path,
                publishes.len()
            ),
        ));
    }
    let p = &publishes[0];
    let job = &p.job;
    let steps: Vec<&Yaml> = as_list(get(job, "steps"));
    let line = find_line(text, &p.run_text)
        .map(|l| format!(", line {}", l))
        .unwrap_or_default();
    results.push(pass(
        "wf-publish-step",
        format!(
            "{}: job '{}' step {}{} runs cargo publish",
            repo_path,
            p.job_name,
            p.step_index + 1,
            line
        ),
    ));

    // cargo test before publishing, or a needs: dependency.
    let tested = steps[..p.step_index].iter().any(|s| {
        get(s, "run")
            .and_then(scalar_string)
            .and_then(|r| split_commands(&r).ok())
            .map(|cmds| {
                cmds.iter().any(|c| {
                    cargo_subcommand(c)
                        .map(|(s, _)| s == "test")
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false)
    });
    let has_needs = get(job, "needs")
        .map(|n| !as_list(Some(n)).is_empty())
        .unwrap_or(false);
    if !tested && !has_needs {
        results.push(warn(
            "wf-test-before",
            format!(
                "{}: job '{}' does not run cargo test before publishing and has no needs:",
                repo_path, p.job_name
            ),
        ));
    }

    // Auth: env keys cargo reads, an env prefix, or --token. Comments never count.
    let mut env: Vec<(String, String)> = Vec::new();
    let set_env = |pairs: Vec<(String, String)>, env: &mut Vec<(String, String)>| {
        for (k, v) in pairs {
            env.retain(|(ek, _)| *ek != k);
            env.push((k, v));
        }
    };
    for (scope_name, scope) in [
        ("workflow env", get(wf, "env")),
        ("job env", get(job, "env")),
        ("step env", get(&p.step, "env")),
    ] {
        match scope {
            None | Some(Yaml::Null) => {}
            Some(s) => match string_map(s) {
                Some(pairs) => set_env(pairs, &mut env),
                None => skips.add(
                    "wf-yaml-skipped",
                    &format!("job '{}' {}", p.job_name, scope_name),
                    "env is not a mapping of plain values",
                ),
            },
        }
    }
    let (prefix, rest) = strip_env_prefix(&p.cmd);
    set_env(
        prefix
            .iter()
            .map(|a| {
                let (k, v) = a.split_once('=').unwrap_or((a.as_str(), ""));
                (k.to_string(), v.to_string())
            })
            .collect(),
        &mut env,
    );
    let mut token_values: Vec<String> = env
        .iter()
        .filter(|(k, _)| is_token_env(k))
        .map(|(_, v)| v.clone())
        .collect();
    for (i, a) in rest.iter().enumerate() {
        if a == "--token" && i + 1 < rest.len() {
            token_values.push(rest[i + 1..].join(" "));
        } else if let Some(v) = a.strip_prefix("--token=") {
            token_values.push(format!("{} {}", v, rest[i + 1..].join(" ")));
        }
    }
    let trusted_ids: Vec<String> = steps[..p.step_index]
        .iter()
        .filter(|s| {
            get(s, "uses")
                .and_then(scalar_string)
                .map(|u| u.split('@').next() == Some(TRUSTED_ACTION))
                .unwrap_or(false)
        })
        .filter_map(|s| get(s, "id").and_then(scalar_string))
        .collect();
    let via_trusted = token_values.iter().any(|v| {
        expression_refs(v, "steps")
            .iter()
            .any(|r| r.len() >= 3 && r[1] == "outputs" && trusted_ids.contains(&r[0]))
    });
    let via_secret = token_values
        .iter()
        .any(|v| !expression_refs(v, "secrets").is_empty());
    if via_trusted {
        evidence = PublishEvidence::FoundWithToken;
        if !(has_id_token_write(get(job, "permissions"))
            || has_id_token_write(get(wf, "permissions")))
        {
            results.push(fail(
                "wf-trusted-id-token",
                format!(
                    "{}: trusted publishing needs permissions: id-token: write",
                    repo_path
                ),
            ));
        }
    } else if via_secret {
        evidence = PublishEvidence::FoundWithToken;
        results.push(warn(
            "wf-auth-stored-token",
            format!(
                "{}: publishes with a stored secrets token; trusted publishing is preferred",
                repo_path
            ),
        ));
    } else {
        evidence = PublishEvidence::FoundNoToken;
        results.push(fail(
            "wf-auth",
            format!("{}: the publish command gets no token cargo would read (CARGO_REGISTRY_TOKEN env, --token, or trusted publishing)", repo_path),
        ));
    }

    if let Some(expected) = expected_env {
        let name = match get(job, "environment") {
            Some(e @ Yaml::Hash(_)) => get(e, "name").and_then(scalar_string),
            Some(e) => scalar_string(e),
            None => None,
        };
        if name.as_deref() != Some(expected) {
            results.push(fail(
                "wf-environment",
                format!(
                    "{}: publish job environment is {:?}, expected {:?}",
                    repo_path, name, expected
                ),
            ));
        }
    }
    check_tag_version(&tag_patterns, version, repo_path, &mut results);
    results.extend(skips.items);
    FileCheck {
        results,
        evidence,
        has_publish_command,
    }
}

fn check_tag_version(
    patterns: &[String],
    version: &CrateVersion,
    repo_path: &str,
    results: &mut Vec<ValidationResult>,
) {
    if patterns.is_empty() {
        return;
    }
    match version {
        CrateVersion::Unusable => results.push(not_checked(
            "wf-tag-version",
            format!(
                "{}: no usable crate version to compare with the tag filter",
                repo_path
            ),
        )),
        CrateVersion::Known(v) => {
            if !(tag_matches(&format!("v{}", v), patterns) || tag_matches(v, patterns)) {
                results.push(fail(
                    "wf-tag-version",
                    format!(
                        "{}: version {} (tag v{} or {}) matches none of the tag filters {:?}",
                        repo_path, v, v, v, patterns
                    ),
                ));
            }
        }
    }
}

/// Read one workflow file from disk and check it (function level).
pub fn check_workflow_file(
    path: &Path,
    repo_path: &str,
    version: &CrateVersion,
    expected_env: Option<&str>,
) -> FileCheck {
    match std::fs::read_to_string(path) {
        Ok(text) => check_workflow_text(&text, repo_path, version, expected_env),
        Err(e) => FileCheck {
            results: vec![not_checked(
                "wf-read",
                format!("{}: could not be read: {}", repo_path, e),
            )],
            evidence: PublishEvidence::None,
            has_publish_command: false,
        },
    }
}

// ── App level: every workflow in .github/workflows ──────────────────────────

/// Check every `.yml`/`.yaml` file in `<root>/.github/workflows`.
///
/// Files that run `cargo publish` (dry runs included) get the full rules.
/// Files that do not are only reported for what could not be read, a literal
/// token, or a parse failure. When no file publishes, the outcome decides:
/// read in full gives the manual-publish Warn, anything unread gives NotChecked.
pub fn check_workflows_dir(
    root: &Path,
    version: &CrateVersion,
) -> (Vec<ValidationResult>, PublishEvidence, DetectionOutcome) {
    let dir = root.join(".github").join("workflows");
    let mut files: Vec<PathBuf> = match std::fs::read_dir(&dir) {
        Ok(rd) => rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.is_file()
                    && matches!(p.extension().and_then(|e| e.to_str()), Some("yml" | "yaml"))
            })
            .collect(),
        Err(_) => {
            return (
                vec![warn("workflow", MANUAL_PUBLISH_MSG)],
                PublishEvidence::None,
                DetectionOutcome::NoWorkflowsDir,
            );
        }
    };
    files.sort();

    let mut results = Vec::new();
    let mut evidence = PublishEvidence::None;
    let mut any_publish = false;
    let mut any_unread = false;
    for f in &files {
        let name = f.file_name().and_then(|n| n.to_str()).unwrap_or("?");
        let repo_path = format!(".github/workflows/{}", name);
        let fc = check_workflow_file(f, &repo_path, version, None);
        if fc.has_publish_command {
            any_publish = true;
            evidence = evidence.max(fc.evidence);
            results.extend(fc.results);
        } else {
            for res in fc.results {
                let keep = res.status == ValidationStatus::NotChecked
                    || matches!(res.check, "wf-parse" | "wf-literal-token");
                if res.status == ValidationStatus::NotChecked {
                    any_unread = true;
                }
                if keep {
                    results.push(res);
                }
            }
        }
    }
    let outcome = if any_publish {
        DetectionOutcome::Found
    } else if any_unread {
        DetectionOutcome::Unrecognised
    } else {
        results.push(warn("workflow", MANUAL_PUBLISH_MSG));
        DetectionOutcome::ParsedNoPublish
    };
    (results, evidence, outcome)
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn words(s: &str) -> Vec<Vec<String>> {
        split_commands(s).unwrap()
    }

    #[test]
    fn splitter_drops_comments_and_splits_operators() {
        let c =
            words("# cargo publish --token x\ncargo build && cargo publish; echo done # trailing");
        assert_eq!(
            c,
            vec![
                vec!["cargo", "build"],
                vec!["cargo", "publish"],
                vec!["echo", "done"]
            ]
        );
    }

    #[test]
    fn splitter_keeps_spaced_expression_in_one_word() {
        let c = words("CARGO_REGISTRY_TOKEN=${{ secrets.CARGO_TOKEN }} cargo publish");
        assert_eq!(c[0][0], "CARGO_REGISTRY_TOKEN=${{ secrets.CARGO_TOKEN }}");
        assert_eq!(cargo_subcommand(&c[0]).unwrap().0, "publish");
    }

    #[test]
    fn splitter_refuses_what_it_cannot_read() {
        assert_eq!(
            split_commands("echo \"open"),
            Err(SplitError::UnbalancedQuote)
        );
        assert_eq!(
            split_commands("X=${{ secrets.A cargo publish"),
            Err(SplitError::UnterminatedExpression)
        );
        assert_eq!(
            split_commands("$(echo cargo) publish"),
            Err(SplitError::CommandSubstitution)
        );
    }

    /// Quoted strings may span lines, as in an inline awk script.
    #[test]
    fn splitter_reads_multiline_quotes() {
        let c = words(
            "v=\"${GITHUB_REF_NAME#v}\"\nawk -v v=\"${v}\" '\n  /^## / { p = 1 }\n' CHANGELOG.md > notes.md\ncargo publish --locked",
        );
        assert_eq!(c.len(), 4, "{:?}", c);
        assert_eq!(c[3], vec!["cargo", "publish", "--locked"]);
    }

    #[test]
    fn splitter_does_not_close_an_expression_on_a_later_line() {
        assert_eq!(
            split_commands("X=${{ secrets.A\necho }}"),
            Err(SplitError::UnterminatedExpression)
        );
    }

    #[test]
    fn echoed_and_quoted_publish_is_not_a_command() {
        let c = words("echo 'cargo publish would run here'");
        assert!(cargo_subcommand(&c[0]).is_none());
    }

    #[test]
    fn tag_globs_follow_github_rules() {
        let p = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(tag_matches("v0.2.0", &p(&["v*"])));
        assert!(!tag_matches("v0.2.0", &p(&["v1.*"])));
        assert!(tag_matches("v0.2.0", &p(&["v0.2.*"])));
        assert!(!tag_matches("v0.2.0", &p(&["v*", "!v0.*"])));
        assert!(tag_matches("v10.0.0", &p(&["v[0-9]+.*"])));
        assert!(!tag_matches("a/b", &p(&["*"])));
        assert!(tag_matches("a/b", &p(&["**"])));
    }

    #[test]
    fn literal_token_detection() {
        let tok = format!("cio{}", "a".repeat(32));
        assert!(has_literal_crates_token(&format!("token: {}\n", tok)));
        assert!(!has_literal_crates_token(&format!("token: x{}\n", tok)));
    }

    #[test]
    fn multi_document_file_fails_parse() {
        let fc = check_workflow_text(
            "on: push\n---\non: push\n",
            ".github/workflows/a.yml",
            &CrateVersion::Unusable,
            None,
        );
        assert!(
            fc.results
                .iter()
                .any(|r| r.check == "wf-parse" && r.status == ValidationStatus::Fail)
        );
    }

    #[test]
    fn merge_key_in_env_is_applied() {
        let text = "on:\n  release:\nx-env: &tok\n  CARGO_REGISTRY_TOKEN: ${{ secrets.T }}\njobs:\n  p:\n    runs-on: x\n    env:\n      <<: *tok\n    steps:\n      - run: cargo test\n      - run: cargo publish\n";
        let fc = check_workflow_text(
            text,
            ".github/workflows/a.yml",
            &CrateVersion::Known("1.0.0".into()),
            None,
        );
        assert_eq!(
            fc.evidence,
            PublishEvidence::FoundWithToken,
            "{:?}",
            fc.results
        );
        assert!(
            !fc.results
                .iter()
                .any(|r| r.status == ValidationStatus::NotChecked),
            "{:?}",
            fc.results
        );
    }

    #[test]
    fn merge_key_elsewhere_is_not_checked() {
        let text = "on:\n  <<: {release: null}\njobs:\n  p:\n    runs-on: x\n    steps:\n      - run: cargo test\n      - run: cargo publish --token ${{ secrets.T }}\n";
        let fc = check_workflow_text(
            text,
            ".github/workflows/a.yml",
            &CrateVersion::Known("1.0.0".into()),
            None,
        );
        assert!(
            fc.results
                .iter()
                .any(|r| r.status == ValidationStatus::NotChecked && r.check == "wf-yaml-skipped")
        );
    }

    // ── App level ────────────────────────────────────────────────────────────

    fn dir_with(files: &[(&str, &str)]) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        for (name, text) in files {
            let p = d.path().join(".github/workflows").join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        d
    }

    #[test]
    fn app_no_workflows_dir_is_manual_publish_warn() {
        let d = tempfile::tempdir().unwrap();
        let (res, ev, out) = check_workflows_dir(d.path(), &CrateVersion::Known("1.0.0".into()));
        assert_eq!(out, DetectionOutcome::NoWorkflowsDir);
        assert_eq!(ev, PublishEvidence::None);
        assert!(
            res.iter()
                .any(|r| r.status == ValidationStatus::Warn && r.message == MANUAL_PUBLISH_MSG)
        );
    }

    #[test]
    fn app_parsed_without_publish_is_manual_publish_warn() {
        let d = dir_with(&[(
            "ci.yml",
            "on: push\njobs:\n  t:\n    runs-on: x\n    steps:\n      - run: cargo build --release\n",
        )]);
        let (res, _, out) = check_workflows_dir(d.path(), &CrateVersion::Known("1.0.0".into()));
        assert_eq!(out, DetectionOutcome::ParsedNoPublish);
        assert!(res.iter().any(|r| r.message == MANUAL_PUBLISH_MSG));
        assert!(
            !res.iter().any(|r| r.status == ValidationStatus::Fail),
            "{:?}",
            res
        );
    }

    /// Fixtures 08 and 16 fail at function level; in the app a workflow with
    /// no publish command (an echo included) is read as publishing by hand.
    #[test]
    fn app_echoed_publish_is_manual_publish_not_fail() {
        let d = dir_with(&[(
            "r.yml",
            "on:\n  release:\njobs:\n  p:\n    runs-on: x\n    steps:\n      - run: echo 'cargo publish would run here'\n",
        )]);
        let (res, _, out) = check_workflows_dir(d.path(), &CrateVersion::Known("1.0.0".into()));
        assert_eq!(out, DetectionOutcome::ParsedNoPublish);
        assert!(
            !res.iter().any(|r| r.status == ValidationStatus::Fail),
            "{:?}",
            res
        );
    }

    #[test]
    fn app_unreadable_step_is_not_checked_never_manual_publish() {
        let d = dir_with(&[(
            "r.yml",
            "on:\n  release:\njobs:\n  p:\n    runs-on: x\n    steps:\n      - run: echo \"open\n",
        )]);
        let (res, ev, out) = check_workflows_dir(d.path(), &CrateVersion::Known("1.0.0".into()));
        assert_eq!(out, DetectionOutcome::Unrecognised);
        assert_eq!(ev, PublishEvidence::None);
        assert!(res.iter().any(|r| r.status == ValidationStatus::NotChecked));
        assert!(!res.iter().any(|r| r.message == MANUAL_PUBLISH_MSG));
    }

    #[test]
    fn app_publish_action_is_not_checked() {
        let d = dir_with(&[(
            "r.yml",
            "on:\n  release:\njobs:\n  p:\n    runs-on: x\n    steps:\n      - uses: someone/publish-crates@v1\n",
        )]);
        let (res, _, out) = check_workflows_dir(d.path(), &CrateVersion::Known("1.0.0".into()));
        assert_eq!(out, DetectionOutcome::Unrecognised);
        assert!(res.iter().any(|r| r.check == "wf-publish-action" && r.status == ValidationStatus::NotChecked));
    }

    #[test]
    fn app_found_in_one_file_unread_in_another_stays_incomplete() {
        let d = dir_with(&[
            (
                "a.yml",
                "on:\n  release:\njobs:\n  p:\n    runs-on: x\n    steps:\n      - run: cargo test\n      - run: cargo publish --token ${{ secrets.T }}\n",
            ),
            (
                "b.yml",
                "on: push\njobs:\n  t:\n    runs-on: x\n    steps:\n      - run: echo \"open\n",
            ),
        ]);
        let (res, ev, out) = check_workflows_dir(d.path(), &CrateVersion::Known("1.0.0".into()));
        assert_eq!(out, DetectionOutcome::Found);
        assert_eq!(ev, PublishEvidence::FoundWithToken);
        assert!(res.iter().any(|r| r.status == ValidationStatus::NotChecked));
    }

    // ── The release-checker fixtures (tests/fixtures/publish/NN) ─────────────
    //
    // Each fixture holds a Cargo.toml, a workflow at the path named in
    // expected.json, and expected.json with the v2 fail and warn id sets.
    // The manifest checks that cargotui already had keep their own check
    // names, so they are mapped onto the v2 ids here; NotChecked items are
    // compared against the optional "not_checked" list (absent means none).

    fn v2_id(r: &ValidationResult) -> String {
        use ValidationStatus::*;
        match (r.check, &r.status) {
            ("version", Fail) => "version-semver",
            ("keywords", Fail) => "keywords-max",
            ("categories", Fail) => "categories-max",
            ("readme", Fail) => "readme-file",
            ("readme", Warn) => "readme",
            ("repository", Warn) => "links",
            (c, _) => c,
        }
        .to_string()
    }

    fn sorted_ids(results: &[ValidationResult], status: ValidationStatus) -> Vec<String> {
        let mut v: Vec<String> = results
            .iter()
            .filter(|r| r.status == status)
            .map(v2_id)
            .collect();
        v.sort();
        v.dedup();
        v
    }

    fn str_list(v: &serde_json::Value, key: &str) -> Vec<String> {
        let mut out: Vec<String> = v
            .get(key)
            .and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|s| s.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        out.sort();
        out
    }

    /// Run one fixture at function level: manifest checks plus the one workflow file.
    fn run_fixture(dir: &Path) -> Result<(), String> {
        let exp: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("expected.json")).unwrap())
                .unwrap();
        let wf_rel = exp["workflow"].as_str().unwrap();
        let expected_env = exp["expected_env"].as_str();
        let (mut results, version, _) = super::super::validate_manifest(dir);
        let fc = check_workflow_file(&dir.join(wf_rel), wf_rel, &version, expected_env);
        results.extend(fc.results);
        let got = (
            sorted_ids(&results, ValidationStatus::Fail),
            sorted_ids(&results, ValidationStatus::Warn),
            sorted_ids(&results, ValidationStatus::NotChecked),
        );
        let want = (
            str_list(&exp, "fail"),
            str_list(&exp, "warn"),
            str_list(&exp, "not_checked"),
        );
        let verdict_ok = (exp["verdict"] == "not-ready") == !got.0.is_empty();
        let evidence_ok = match exp.get("evidence").and_then(|e| e.as_str()) {
            None => true,
            Some(e) => format!("{:?}", fc.evidence) == e,
        };
        if got == want && verdict_ok && evidence_ok {
            Ok(())
        } else {
            Err(format!(
                "{}: want fail/warn/not_checked {:?}, got {:?}; evidence {:?}",
                dir.display(),
                want,
                got,
                fc.evidence
            ))
        }
    }

    fn fixtures_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/publish")
    }

    #[test]
    fn release_checker_fixtures_all_pass() {
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(fixtures_root())
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        assert_eq!(dirs.len(), 26, "expected fixtures 01 to 26");
        let failures: Vec<String> = dirs.iter().filter_map(|d| run_fixture(d).err()).collect();
        assert!(
            failures.is_empty(),
            "fixture failures:\n{}",
            failures.join("\n")
        );
    }

    /// Fixture 25: the spaced env prefix, a known limit in v2, now reads correctly.
    #[test]
    fn fixture_25_spaced_env_prefix() {
        run_fixture(&fixtures_root().join("25")).unwrap();
    }

    /// Fixture 26: a skipped step beside a found publish still surfaces as NotChecked.
    #[test]
    fn fixture_26_skip_beside_found_publish() {
        run_fixture(&fixtures_root().join("26")).unwrap();
    }
}
