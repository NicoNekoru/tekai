use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use walkdir::{DirEntry, WalkDir};

#[derive(Debug, Clone)]
pub struct LintConfig {
    pub indent_size: usize,
    pub indent_style: IndentStyle,
    pub indent_environments: bool,
    pub indent_display_math: bool,
    pub ignored_indent_environments: Vec<String>,
    pub prefer_paren_inline_math: bool,
    pub prefer_bracket_display_math: bool,
    pub prefer_prime_command: bool,
    pub check_environment_stack: bool,
    pub max_line_length: Option<usize>,
    pub prose_wrap: Option<ProseWrap>,
    pub rule_levels: HashMap<String, RuleLevel>,
}

impl Default for LintConfig {
    fn default() -> Self {
        Self {
            indent_size: 4,
            indent_style: IndentStyle::Tabs,
            indent_environments: true,
            indent_display_math: true,
            ignored_indent_environments: vec!["document".to_string()],
            prefer_paren_inline_math: true,
            prefer_bracket_display_math: true,
            prefer_prime_command: false,
            check_environment_stack: true,
            max_line_length: None,
            prose_wrap: Some(ProseWrap::Unwrapped),
            rule_levels: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum IndentStyle {
    Spaces,
    Tabs,
}

impl std::str::FromStr for IndentStyle {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "space" | "spaces" => Ok(Self::Spaces),
            "tab" | "tabs" => Ok(Self::Tabs),
            _ => Err(format!(
                "invalid indentation style '{value}'; expected spaces or tabs"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum ProseWrap {
    Hard,
    Unwrapped,
}

impl std::str::FromStr for ProseWrap {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "hard" | "hardwrap" | "hard-wrapped" | "hardwrapped" => Ok(Self::Hard),
            "unwrapped" | "unwrap" => Ok(Self::Unwrapped),
            _ => Err(format!(
                "invalid prose wrap mode '{value}'; expected hardwrap or unwrapped"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum RuleLevel {
    Off,
    Warning,
    Error,
}

impl std::str::FromStr for RuleLevel {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "off" | "allow" | "ignore" => Ok(Self::Off),
            "warn" | "warning" => Ok(Self::Warning),
            "error" | "deny" => Ok(Self::Error),
            _ => Err(format!(
                "invalid rule level '{value}'; expected off, warn, or error"
            )),
        }
    }
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub enum Severity {
    Warning,
    Error,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct Diagnostic {
    pub path: PathBuf,
    pub line: usize,
    pub column: usize,
    pub severity: Severity,
    pub rule: &'static str,
    pub message: String,
    pub help: Option<String>,
}

#[derive(Debug, Clone, Eq, PartialEq, Default)]
pub struct FixReport {
    pub fixes_applied: usize,
    pub files_changed: Vec<PathBuf>,
}

#[derive(Debug, Clone, Eq, PartialEq, Default)]
pub struct FixPreview {
    pub fixes_available: usize,
    pub files_would_change: Vec<PathBuf>,
}

#[derive(Debug, Clone, Eq, PartialEq)]
struct TextEdit {
    start: usize,
    end: usize,
    replacement: String,
}

/// Byte coordinates for every scalar and line, built once per fix pass.
/// Columns count Unicode scalars, including CR before LF, as diagnostics do.
struct SourceIndex<'a> {
    source: &'a str,
    scalar_bytes: Vec<usize>,
    lines: Vec<(usize, usize)>,
}

impl<'a> SourceIndex<'a> {
    fn new(source: &'a str) -> Self {
        let mut scalar_bytes = Vec::new();
        let mut lines = Vec::new();
        let mut line_start = 0;
        for (byte, scalar) in source.char_indices() {
            #[cfg(test)]
            record_scan_steps(1);
            let index = scalar_bytes.len();
            scalar_bytes.push(byte);
            if scalar == '\n' {
                lines.push((line_start, index));
                line_start = index + 1;
            }
        }
        scalar_bytes.push(source.len());
        lines.push((line_start, scalar_bytes.len() - 1));
        Self {
            source,
            scalar_bytes,
            lines,
        }
    }

    fn line_bounds(&self, line: usize) -> Option<(usize, usize)> {
        let &(start, end) = self.lines.get(line.checked_sub(1)?)?;
        Some((self.scalar_bytes[start], self.scalar_bytes[end]))
    }

    fn byte_offset(&self, line: usize, column: usize) -> Option<usize> {
        let &(start, end) = self.lines.get(line.checked_sub(1)?)?;
        let scalar = start.checked_add(column.checked_sub(1)?)?;
        (scalar <= end).then(|| self.scalar_bytes[scalar])
    }
}

/// A forward scan retains its scalar column and preceding-backslash parity.
/// Parser jumps consume the skipped span once rather than rescanning prefixes.
struct LineCursor<'a> {
    line: &'a str,
    byte: usize,
    column: usize,
    escaped: bool,
    missing_name_close_from: Option<usize>,
    brace_matches: Option<DelimiterMatches>,
}

impl<'a> LineCursor<'a> {
    fn new(line: &'a str) -> Self {
        Self {
            line,
            byte: 0,
            column: 1,
            escaped: false,
            missing_name_close_from: None,
            brace_matches: None,
        }
    }

    fn advance_to(&mut self, end: usize) {
        for scalar in self.line[self.byte..end].chars() {
            #[cfg(test)]
            record_scan_steps(1);
            self.column += 1;
            self.escaped = scalar == '\\' && !self.escaped;
        }
        self.byte = end;
    }

    fn advance(&mut self) {
        self.advance_to(self.byte + char_width_at(self.line, self.byte));
    }

    fn braced_name(&mut self, start: usize) -> Option<(String, usize)> {
        if self
            .missing_name_close_from
            .is_some_and(|failed| start >= failed)
        {
            return None;
        }
        let rest = self.line.get(start..)?;
        let Some(close) = rest.find('}') else {
            #[cfg(test)]
            record_scan_steps(rest.len());
            // Every later name probe sees a suffix of the same failed search.
            self.missing_name_close_from = Some(start);
            return None;
        };
        #[cfg(test)]
        record_scan_steps(close + 1);
        let name = &rest[..close];
        (!name.is_empty()).then(|| (name.to_owned(), start + close + 1))
    }

    fn braced_end(&mut self, open: usize) -> Option<usize> {
        if !self.line.get(open..)?.starts_with('{') {
            return None;
        }
        self.brace_matches
            .get_or_insert_with(|| {
                DelimiterMatches::new(self.line.char_indices(), self.line.len(), '{', '}')
            })
            .end(open)
    }
}

/// Pair one delimiter family in a single escape-aware stack traversal. A zero
/// table entry means no pair. Every real end is at least one, so byte/scalar
/// coordinates can use the same compact table representation.
struct DelimiterMatches {
    ends: Vec<usize>,
}

impl DelimiterMatches {
    fn new(
        scalars: impl Iterator<Item = (usize, char)>,
        length: usize,
        left: char,
        right: char,
    ) -> Self {
        #[cfg(test)]
        record_scan_steps(length);
        let mut ends = vec![0; length];
        let mut stack = Vec::new();
        let mut escaped = false;
        for (index, scalar) in scalars {
            #[cfg(test)]
            record_scan_steps(1);
            if !escaped {
                if scalar == left {
                    stack.push(index);
                } else if scalar == right
                    && let Some(open) = stack.pop()
                {
                    // All supported delimiters are one-byte ASCII scalars.
                    ends[open] = index + 1;
                }
            }
            escaped = scalar == '\\' && !escaped;
        }
        Self { ends }
    }

    fn end(&self, open: usize) -> Option<usize> {
        self.ends.get(open).copied().filter(|&end| end != 0)
    }
}

#[derive(Default)]
struct VerbatimMatches {
    square: Option<DelimiterMatches>,
    braces: Option<DelimiterMatches>,
}

impl VerbatimMatches {
    fn end(&mut self, chars: &[char], open: usize, left: char, right: char) -> Option<usize> {
        if chars.get(open) != Some(&left) {
            return None;
        }
        let cache = if left == '[' {
            &mut self.square
        } else {
            &mut self.braces
        };
        cache
            .get_or_insert_with(|| {
                DelimiterMatches::new(chars.iter().copied().enumerate(), chars.len(), left, right)
            })
            .end(open)
    }
}

#[cfg(test)]
thread_local! {
    static SCAN_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn record_scan_steps(count: usize) {
    SCAN_STEPS.with(|steps| steps.set(steps.get() + count));
}

impl Diagnostic {
    fn warning(
        path: &Path,
        line: usize,
        column: usize,
        rule: &'static str,
        message: impl Into<String>,
        help: impl Into<Option<String>>,
    ) -> Self {
        Self {
            path: path.to_path_buf(),
            line,
            column,
            severity: Severity::Warning,
            rule,
            message: message.into(),
            help: help.into(),
        }
    }

    fn error(
        path: &Path,
        line: usize,
        column: usize,
        rule: &'static str,
        message: impl Into<String>,
        help: impl Into<Option<String>>,
    ) -> Self {
        Self {
            path: path.to_path_buf(),
            line,
            column,
            severity: Severity::Error,
            rule,
            message: message.into(),
            help: help.into(),
        }
    }
}

#[derive(Debug, Clone, Eq, PartialEq)]
enum MathMode {
    InlineDollar {
        line: usize,
        column: usize,
    },
    DisplayDollar {
        line: usize,
        column: usize,
    },
    InlineParen {
        line: usize,
        column: usize,
    },
    DisplayBracket {
        line: usize,
        column: usize,
    },
    Environment {
        stack: Vec<String>,
        line: usize,
        column: usize,
    },
}

impl MathMode {
    fn start(&self) -> (usize, usize) {
        match self {
            Self::InlineDollar { line, column }
            | Self::DisplayDollar { line, column }
            | Self::InlineParen { line, column }
            | Self::DisplayBracket { line, column }
            | Self::Environment { line, column, .. } => (*line, *column),
        }
    }
}

#[derive(Debug, Clone, Eq, PartialEq)]
struct MathFenceFrame {
    family: MathFenceFamily,
    token: String,
    line: usize,
    column: usize,
}

#[derive(Debug, Clone, Eq, PartialEq)]
struct MathFence {
    family: MathFenceFamily,
    token: String,
}

#[derive(Debug, Clone, Eq, PartialEq)]
enum MathFenceFamily {
    Invisible,
    Paren,
    Bracket,
    Brace,
    Angle,
    Floor,
    Ceiling,
    Vert,
    DoubleVert,
    Other(String),
}

#[derive(Debug)]
struct LintState {
    math_mode: Option<MathMode>,
    math_fence_stack: Vec<MathFenceFrame>,
    nested_math_env_stack: Vec<EnvFrame>,
    env_stack: Vec<EnvFrame>,
    indent_level: usize,
    brace_depth: usize,
    bracket_indent: usize,
    verbatim_env: Option<String>,
}

#[derive(Debug, Clone)]
struct EnvFrame {
    name: String,
    line: usize,
    column: usize,
}

#[derive(Debug, Clone, Eq, PartialEq)]
enum EnvKind {
    Begin,
    End,
}

#[derive(Debug, Clone)]
struct EnvEvent {
    kind: EnvKind,
    name: String,
    column: usize,
}

#[derive(Copy, Clone)]
struct LintLine<'a> {
    source: &'a str,
    scan: &'a str,
    display_math_indent: Option<usize>,
}

pub fn lint_paths(paths: &[PathBuf], config: &LintConfig) -> Result<Vec<Diagnostic>> {
    let files = lint_files(paths)?;

    let mut diagnostics = Vec::new();
    for file in files {
        let source = fs::read_to_string(&file)
            .with_context(|| format!("failed to read TeX source {}", file.display()))?;
        diagnostics.extend(lint_source(&file, &source, config));
    }
    Ok(diagnostics)
}

pub fn fix_paths(paths: &[PathBuf], config: &LintConfig) -> Result<FixReport> {
    let preview = process_fixes(paths, config, true)?;
    Ok(FixReport {
        fixes_applied: preview.fixes_available,
        files_changed: preview.files_would_change,
    })
}

/// The complete fixed source and the number of fixes, for text that may not be
/// on disk yet. `path` only names the source in diagnostics.
pub fn fix_text(path: &Path, source: &str, config: &LintConfig) -> (String, usize) {
    if !is_lintable(path) {
        return (source.to_string(), 0);
    }
    fix_source(path, source, config)
}

/// Whether lint and format apply to a file with this name.
pub fn is_lintable(path: &Path) -> bool {
    is_tex_like(path)
}

/// Compute the same fixes as `fix_paths` without writing any source files.
pub fn preview_fixes(paths: &[PathBuf], config: &LintConfig) -> Result<FixPreview> {
    process_fixes(paths, config, false)
}

fn process_fixes(paths: &[PathBuf], config: &LintConfig, write: bool) -> Result<FixPreview> {
    let files = lint_files(paths)?;
    let mut report = FixPreview::default();

    for file in files {
        let source = fs::read_to_string(&file)
            .with_context(|| format!("failed to read TeX source {}", file.display()))?;
        let (fixed, fixes_applied) = fix_source(&file, &source, config);
        if fixes_applied == 0 {
            continue;
        }
        if write {
            fs::write(&file, fixed)
                .with_context(|| format!("failed to write fixed TeX source {}", file.display()))?;
        }
        report.fixes_available += fixes_applied;
        report.files_would_change.push(file);
    }

    Ok(report)
}

fn lint_files(paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let targets = if paths.is_empty() {
        vec![std::env::current_dir()?]
    } else {
        paths.to_vec()
    };
    let mut files = Vec::new();
    for target in targets {
        collect_tex_files(&target, &mut files)?;
    }
    files.sort();
    let mut seen = HashSet::new();
    let mut unique = Vec::new();
    for file in files {
        let canonical = file
            .canonicalize()
            .with_context(|| format!("failed to resolve TeX source {}", file.display()))?;
        if seen.insert(canonical) {
            unique.push(file);
        }
    }
    Ok(unique)
}

fn fix_source(path: &Path, source: &str, config: &LintConfig) -> (String, usize) {
    let mut fixed = source.to_string();
    let mut fixes_applied = 0;

    // A tab rewrite can expose the final indentation fix on the next pass.
    for _ in 0..8 {
        let (next, pass_fixes) = fix_source_once(path, &fixed, config);
        if pass_fixes == 0 {
            break;
        }
        fixed = next;
        fixes_applied += pass_fixes;
    }

    (fixed, fixes_applied)
}

fn fix_source_once(path: &Path, source: &str, config: &LintConfig) -> (String, usize) {
    let index = SourceIndex::new(source);
    let diagnostics = lint_source(path, source, config);
    let suppressions = lint_suppressions(source);
    let verbatim_lines = verbatim_content_lines(source);
    let mut edits = Vec::new();
    let indentation_size_lines = diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.rule == "indent/size")
        .map(|diagnostic| diagnostic.line)
        .collect::<HashSet<_>>();

    for diagnostic in &diagnostics {
        if !matches!(diagnostic.rule, "indent/tabs" | "indent/spaces")
            || indentation_size_lines.contains(&diagnostic.line)
            || verbatim_lines.contains(&diagnostic.line)
        {
            continue;
        }
        let Some((start, end)) = index.line_bounds(diagnostic.line) else {
            continue;
        };
        let line = &source[start..end];
        let prefix_end = leading_indentation_end(line);
        let prefix = &line[..prefix_end];
        let replacement = normalize_indentation_style(prefix, config);
        if replacement == prefix {
            continue;
        }
        edits.push(TextEdit {
            start,
            end: start + prefix_end,
            replacement,
        });
    }

    for diagnostic in &diagnostics {
        if diagnostic.rule != "indent/size" {
            continue;
        }
        let Some(expected) = expected_indentation_units(&diagnostic.message) else {
            continue;
        };
        let Some((start, end)) = index.line_bounds(diagnostic.line) else {
            continue;
        };
        let line = &source[start..end];
        let actual = leading_indentation_end(line);
        edits.push(TextEdit {
            start,
            end: start + actual,
            replacement: match config.indent_style {
                IndentStyle::Spaces => " ".repeat(expected),
                IndentStyle::Tabs => "\t".repeat(expected),
            },
        });
    }

    let mut structural_config = config.clone();
    structural_config.rule_levels.clear();
    let has_structural_math_error =
        lint_source(path, source, &structural_config)
            .iter()
            .any(|diagnostic| {
                diagnostic.rule.starts_with("math/")
                    && !matches!(
                        diagnostic.rule,
                        "math/inline-dollar" | "math/display-dollar" | "math/prime-command"
                    )
            });
    if !has_structural_math_error && !suppressions.has_math_suppression() {
        add_dollar_math_edits(
            &index,
            &diagnostics,
            "math/inline-dollar",
            "$",
            r"\(",
            r"\)",
            &mut edits,
        );
        add_dollar_math_edits(
            &index,
            &diagnostics,
            "math/display-dollar",
            "$$",
            r"\[",
            r"\]",
            &mut edits,
        );
    }

    edits.sort_by_key(|edit| (edit.start, edit.end));
    edits.dedup();
    if edits.windows(2).any(|pair| pair[0].end > pair[1].start) {
        return (source.to_string(), 0);
    }

    let fixes_applied = edits.len();
    (apply_text_edits(source, &edits), fixes_applied)
}

/// Edits are sorted, deduplicated and nonoverlapping before reaching here.
/// Equal-position insertions retain their stable order, matching reverse edits.
fn apply_text_edits(source: &str, edits: &[TextEdit]) -> String {
    let mut fixed = String::with_capacity(source.len());
    let mut cursor = 0;
    for edit in edits {
        #[cfg(test)]
        record_scan_steps(edit.start - cursor + edit.replacement.len());
        fixed.push_str(&source[cursor..edit.start]);
        fixed.push_str(&edit.replacement);
        cursor = edit.end;
    }
    #[cfg(test)]
    record_scan_steps(source.len() - cursor);
    fixed.push_str(&source[cursor..]);
    fixed
}

fn add_dollar_math_edits(
    index: &SourceIndex<'_>,
    diagnostics: &[Diagnostic],
    rule: &str,
    token: &str,
    opener: &str,
    closer: &str,
    edits: &mut Vec<TextEdit>,
) {
    let matching = diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.rule == rule)
        .collect::<Vec<_>>();
    if matching.len() % 2 != 0 {
        return;
    }

    let mut candidate_edits = Vec::new();
    for (ordinal, diagnostic) in matching.into_iter().enumerate() {
        let Some(start) = index.byte_offset(diagnostic.line, diagnostic.column) else {
            return;
        };
        let end = start + token.len();
        if index.source.get(start..end) != Some(token) {
            return;
        }
        candidate_edits.push(TextEdit {
            start,
            end,
            replacement: if ordinal % 2 == 0 { opener } else { closer }.to_string(),
        });
    }
    edits.extend(candidate_edits);
}

fn expected_indentation_units(message: &str) -> Option<usize> {
    message
        .strip_prefix("expected ")?
        .split_once(" leading ")?
        .0
        .parse()
        .ok()
}

fn normalize_indentation_style(prefix: &str, config: &LintConfig) -> String {
    match config.indent_style {
        IndentStyle::Spaces => prefix.replace('\t', &" ".repeat(config.indent_size)),
        IndentStyle::Tabs => {
            let width = config.indent_size.max(1);
            let columns = prefix
                .chars()
                .map(|ch| if ch == '\t' { width } else { 1 })
                .sum::<usize>();
            "\t".repeat(columns.div_ceil(width))
        }
    }
}

fn leading_indentation_end(line: &str) -> usize {
    line.char_indices()
        .find_map(|(index, ch)| (!matches!(ch, ' ' | '\t')).then_some(index))
        .unwrap_or(line.len())
}

fn verbatim_content_lines(source: &str) -> HashSet<usize> {
    let mut lines = HashSet::new();
    let mut active: Option<String> = None;

    for (index, raw_line) in source.lines().enumerate() {
        let line_no = index + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let masked = mask_inline_verbatim(line);
        let uncommented = strip_comment(&masked);
        let events = env_events(uncommented);

        if let Some(name) = active.as_deref() {
            if events
                .iter()
                .any(|event| event.kind == EnvKind::End && event.name == name)
            {
                active = None;
            } else {
                lines.insert(line_no);
                continue;
            }
        }

        for event in events {
            match event.kind {
                EnvKind::Begin if is_verbatim_environment(&event.name) => {
                    active = Some(event.name);
                }
                EnvKind::End if active.as_deref() == Some(event.name.as_str()) => {
                    active = None;
                }
                _ => {}
            }
        }
    }

    lines
}

// Record only matched spans. An unfinished '[' must not shift every later
// line. Range deltas keep deeply nested brackets linear in the source size.
fn bracket_indentation(source: &str) -> Vec<usize> {
    if !source.contains('[') || !source.contains(']') {
        return Vec::new();
    }

    let verbatim = if source.contains(r"\begin{") {
        verbatim_content_lines(source)
    } else {
        HashSet::new()
    };
    let mut opens = Vec::new();
    let mut brace_floors = Vec::new();
    let mut changes = vec![0_isize];
    for (index, line) in source.lines().enumerate() {
        changes.push(0);
        if !line.contains(['[', ']', '{', '}']) || verbatim.contains(&(index + 1)) {
            continue;
        }
        let masked = mask_inline_verbatim(line);
        let mut leading = true;
        let mut escaped = false;
        for byte in strip_comment(&masked).bytes() {
            #[cfg(test)]
            record_scan_steps(1);
            if !escaped {
                match byte {
                    // A bracket inside a braced group can only match another
                    // bracket in the same group.
                    b'{' => brace_floors.push(opens.len()),
                    b'}' => {
                        if let Some(floor) = brace_floors.pop() {
                            opens.truncate(floor);
                        }
                    }
                    b'[' => opens.push(index),
                    b']' if opens.len() > brace_floors.last().copied().unwrap_or(0) => {
                        let open = opens.pop().expect("at least one open bracket");
                        if open < index {
                            changes[open + 1] += 1;
                            // Content before ']' still belongs to the body.
                            changes[index + usize::from(!leading)] -= 1;
                        }
                    }
                    _ => {}
                }
            }
            leading &= byte.is_ascii_whitespace() || matches!(byte, b']' | b'}');
            escaped = byte == b'\\' && !escaped;
        }
    }

    let mut depth = 0_usize;
    changes
        .into_iter()
        .map(|change| {
            depth = depth.saturating_add_signed(change);
            depth
        })
        .collect()
}

pub fn lint_source(path: &Path, source: &str, config: &LintConfig) -> Vec<Diagnostic> {
    let suppressions = lint_suppressions(source);
    let ignored: HashSet<&str> = config
        .ignored_indent_environments
        .iter()
        .map(String::as_str)
        .collect();
    let mut diagnostics = Vec::new();
    let mut state = LintState {
        math_mode: None,
        math_fence_stack: Vec::new(),
        nested_math_env_stack: Vec::new(),
        env_stack: Vec::new(),
        indent_level: 0,
        brace_depth: 0,
        bracket_indent: 0,
        verbatim_env: None,
    };
    let bracket_indents = if config.indent_environments {
        bracket_indentation(source)
    } else {
        Vec::new()
    };
    let mut previous_line_is_prose = false;

    for (index, raw_line) in source.lines().enumerate() {
        let line_no = index + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let masked = mask_inline_verbatim(line);
        let uncommented = strip_comment(&masked);
        state.bracket_indent = bracket_indents.get(index).copied().unwrap_or(0);
        let line_is_prose = state.verbatim_env.is_none()
            && state.math_mode.is_none()
            && state.brace_depth == 0
            && is_prose_line(uncommented);
        let starts_new_prose_paragraph = starts_new_prose_paragraph(uncommented);
        lint_line_length(path, line, line_no, config, line_is_prose, &mut diagnostics);
        lint_prose_wrap(
            path,
            uncommented,
            line_no,
            config,
            line_is_prose,
            previous_line_is_prose,
            starts_new_prose_paragraph,
            &mut diagnostics,
        );
        lint_indentation_style(
            path,
            line,
            line_no,
            config,
            state.verbatim_env.is_some(),
            &mut diagnostics,
        );
        if state.verbatim_env.is_some() {
            previous_line_is_prose = false;
            lint_verbatim_line(
                path,
                line,
                line_no,
                config,
                &ignored,
                &mut state,
                &mut diagnostics,
            );
            continue;
        }

        // Only this scalar result depends on the pre-scan mode. Retaining it
        // avoids cloning a potentially deep owned math-environment stack.
        let display_math_indent =
            display_math_indent_extra(state.math_mode.as_ref(), uncommented, config);
        lint_math(
            path,
            uncommented,
            line_no,
            config,
            &mut state,
            &mut diagnostics,
        );
        lint_environments_and_indent(
            path,
            LintLine {
                source: line,
                scan: uncommented,
                display_math_indent,
            },
            line_no,
            config,
            &ignored,
            &mut state,
            &mut diagnostics,
        );
        update_verbatim_state(uncommented, &mut state);
        previous_line_is_prose = line_is_prose && !uncommented.trim_end().ends_with(r"\par");
        state.brace_depth = updated_brace_depth(uncommented, state.brace_depth);
    }

    if let Some(mode) = state.math_mode.take() {
        flush_unclosed_nested_math_environments(path, &mut state, &mut diagnostics);
        flush_unclosed_math_fences(path, &mut state, &mut diagnostics);
        let (line, column) = mode.start();
        diagnostics.push(Diagnostic::error(
            path,
            line,
            column,
            "math/unclosed",
            "math mode delimiter is not closed",
            Some("Close the math span with the matching delimiter.".to_string()),
        ));
    }
    if config.check_environment_stack {
        for frame in state.env_stack {
            diagnostics.push(Diagnostic::error(
                path,
                frame.line,
                frame.column,
                "env/unclosed",
                format!("environment '{}' is not closed", frame.name),
                Some(format!("Add \\end{{{}}}.", frame.name)),
            ));
        }
    }
    apply_rule_levels(&mut diagnostics, config);
    diagnostics.retain(|diagnostic| !suppressions.suppresses(diagnostic.line, diagnostic.rule));
    diagnostics
}

fn apply_rule_levels(diagnostics: &mut Vec<Diagnostic>, config: &LintConfig) {
    diagnostics.retain_mut(|diagnostic| match config.rule_levels.get(diagnostic.rule) {
        Some(RuleLevel::Off) => false,
        Some(RuleLevel::Warning) => {
            diagnostic.severity = Severity::Warning;
            true
        }
        Some(RuleLevel::Error) => {
            diagnostic.severity = Severity::Error;
            true
        }
        None => true,
    });
}

pub fn format_diagnostic(diagnostic: &Diagnostic) -> String {
    let severity = match diagnostic.severity {
        Severity::Warning => "warning",
        Severity::Error => "error",
    };
    let mut out = format!(
        "{}:{}:{}: {}[{}]: {}",
        diagnostic.path.display(),
        diagnostic.line,
        diagnostic.column,
        severity,
        diagnostic.rule,
        diagnostic.message
    );
    if let Some(help) = &diagnostic.help {
        out.push_str("\n  help: ");
        out.push_str(help);
    }
    out
}

pub fn has_errors(diagnostics: &[Diagnostic]) -> bool {
    diagnostics
        .iter()
        .any(|diagnostic| diagnostic.severity == Severity::Error)
}

fn collect_tex_files(path: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    if path.is_file() {
        if is_tex_like(path) {
            files.push(path.to_path_buf());
        }
        return Ok(());
    }
    for entry in WalkDir::new(path)
        .into_iter()
        .filter_entry(|entry| !is_ignored_dir(entry))
    {
        let entry = entry?;
        if entry.file_type().is_file() && is_tex_like(entry.path()) {
            files.push(entry.path().to_path_buf());
        }
    }
    Ok(())
}

#[derive(Debug, Default)]
struct LintSuppressions {
    all_by_line: HashSet<usize>,
    rules_by_line: HashMap<usize, HashSet<String>>,
}

impl LintSuppressions {
    fn suppress_all(&mut self, line: usize) {
        self.all_by_line.insert(line);
    }

    fn suppress_rules(&mut self, line: usize, rules: Vec<String>) {
        if rules.is_empty() {
            self.suppress_all(line);
            return;
        }
        self.rules_by_line.entry(line).or_default().extend(rules);
    }

    fn suppresses(&self, line: usize, rule: &str) -> bool {
        self.all_by_line.contains(&line)
            || self
                .rules_by_line
                .get(&line)
                .is_some_and(|rules| rules.contains(rule))
    }

    fn has_math_suppression(&self) -> bool {
        !self.all_by_line.is_empty()
            || self
                .rules_by_line
                .values()
                .any(|rules| rules.iter().any(|rule| rule.starts_with("math/")))
    }
}

#[derive(Debug, Eq, PartialEq)]
enum LintSuppressionTarget {
    Line,
    NextLine,
}

fn lint_suppressions(source: &str) -> LintSuppressions {
    let mut suppressions = LintSuppressions::default();
    for (index, raw_line) in source.lines().enumerate() {
        let line_no = index + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if !line.contains('%') {
            continue;
        }
        let masked = mask_inline_verbatim(line);
        let Some(comment) = tex_comment_text(&masked) else {
            continue;
        };
        let Some((target, rules)) = parse_lint_suppression(comment) else {
            continue;
        };
        let target_line = match target {
            LintSuppressionTarget::Line => line_no,
            LintSuppressionTarget::NextLine => line_no + 1,
        };
        suppressions.suppress_rules(target_line, rules);
    }
    suppressions
}

fn parse_lint_suppression(comment: &str) -> Option<(LintSuppressionTarget, Vec<String>)> {
    let comment = comment.trim_start();
    if let Some(rest) = comment.strip_prefix("tekai-ignore-line") {
        return Some((LintSuppressionTarget::Line, parse_suppression_rules(rest)));
    }
    if let Some(rest) = comment.strip_prefix("tekai-ignore-next-line") {
        return Some((
            LintSuppressionTarget::NextLine,
            parse_suppression_rules(rest),
        ));
    }
    None
}

fn parse_suppression_rules(rest: &str) -> Vec<String> {
    rest.trim_start_matches(|ch: char| ch == ':' || ch.is_ascii_whitespace())
        .split(|ch: char| ch == ',' || ch.is_ascii_whitespace())
        .filter(|rule| !rule.is_empty())
        .map(str::to_string)
        .collect()
}

fn is_ignored_dir(entry: &DirEntry) -> bool {
    if !entry.file_type().is_dir() {
        return false;
    }
    let name = entry.file_name().to_string_lossy();
    matches!(
        name.as_ref(),
        ".git" | "target" | "build" | ".latexmk" | ".tekai"
    )
}

fn is_tex_like(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ["tex", "ltx", "cls"]
                .iter()
                .any(|candidate| ext.eq_ignore_ascii_case(candidate))
        })
}

fn lint_line_length(
    path: &Path,
    line: &str,
    line_no: usize,
    config: &LintConfig,
    line_is_prose: bool,
    diagnostics: &mut Vec<Diagnostic>,
) {
    if line_is_prose && config.prose_wrap.is_some() {
        return;
    }
    let Some(limit) = config.max_line_length else {
        return;
    };
    let len = line.chars().count();
    if len > limit {
        diagnostics.push(Diagnostic::warning(
            path,
            line_no,
            limit + 1,
            "line/length",
            format!("line is {len} characters; configured maximum is {limit}"),
            None,
        ));
    }
}

fn lint_prose_wrap(
    path: &Path,
    line: &str,
    line_no: usize,
    config: &LintConfig,
    line_is_prose: bool,
    previous_line_is_prose: bool,
    starts_new_prose_paragraph: bool,
    diagnostics: &mut Vec<Diagnostic>,
) {
    if !line_is_prose {
        return;
    }
    match config.prose_wrap {
        Some(ProseWrap::Hard) => {
            let Some(limit) = config.max_line_length else {
                return;
            };
            let len = line.trim_end().chars().count();
            if len > limit {
                diagnostics.push(Diagnostic::warning(
                    path,
                    line_no,
                    limit + 1,
                    "prose/wrap",
                    format!(
                        "prose line is {len} characters; configured hard-wrap width is {limit}"
                    ),
                    Some(format!("Wrap prose at or before column {limit}.")),
                ));
            }
        }
        Some(ProseWrap::Unwrapped) if previous_line_is_prose && !starts_new_prose_paragraph => {
            diagnostics.push(Diagnostic::warning(
                path,
                line_no,
                1,
                "prose/wrap",
                "prose paragraph is split across physical lines",
                Some("Keep each prose paragraph on one source line.".to_string()),
            ));
        }
        Some(ProseWrap::Unwrapped) | None => {}
    }
}

fn is_prose_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('%')
        || matches!(trimmed.chars().next(), Some('{' | '}' | '[' | ']'))
        || trimmed.contains("\\begin{")
        || trimmed.contains("\\end{")
        || trimmed.contains('&')
        || trimmed.contains('=')
        || trimmed.ends_with(r"\\")
        || (trimmed.ends_with(',') && trimmed.split_whitespace().count() == 1)
    {
        return false;
    }

    let payload = if let Some(rest) = trimmed.strip_prefix(r"\item") {
        strip_optional_item_label(rest).trim_start()
    } else if let Some(rest) = trimmed.strip_prefix(r"\noindent") {
        rest.trim_start()
    } else if trimmed.starts_with('\\') {
        return false;
    } else {
        trimmed
    };

    !payload.is_empty() && payload.chars().any(char::is_alphabetic)
}

fn updated_brace_depth(line: &str, mut depth: usize) -> usize {
    let mut escaped = false;
    for byte in line.bytes() {
        #[cfg(test)]
        record_scan_steps(1);
        if !escaped {
            match byte {
                b'{' => depth += 1,
                b'}' => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        escaped = byte == b'\\' && !escaped;
    }
    depth
}

fn starts_new_prose_paragraph(line: &str) -> bool {
    let trimmed = line.trim_start();
    starts_with_latex_command(trimmed.as_bytes(), 0, br"\item")
        || starts_with_latex_command(trimmed.as_bytes(), 0, br"\noindent")
}

fn strip_optional_item_label(value: &str) -> &str {
    let value = value.trim_start();
    let Some(rest) = value.strip_prefix('[') else {
        return value;
    };
    let Some(end) = rest.find(']') else {
        return value;
    };
    &rest[end + 1..]
}

fn lint_indentation_style(
    path: &Path,
    line: &str,
    line_no: usize,
    config: &LintConfig,
    in_verbatim: bool,
    diagnostics: &mut Vec<Diagnostic>,
) {
    if in_verbatim {
        return;
    }
    let prefix_end = leading_indentation_end(line);
    let prefix = &line[..prefix_end];
    match config.indent_style {
        IndentStyle::Spaces => {
            if let Some(column) = line.chars().position(|ch| ch == '\t').map(|idx| idx + 1) {
                diagnostics.push(Diagnostic::warning(
                    path,
                    line_no,
                    column,
                    "indent/tabs",
                    "tab indentation is not allowed",
                    Some("Use spaces for deterministic TeX diffs.".to_string()),
                ));
            }
        }
        IndentStyle::Tabs => {
            if prefix.contains(' ') {
                diagnostics.push(Diagnostic::warning(
                    path,
                    line_no,
                    1,
                    "indent/spaces",
                    "space indentation is not allowed",
                    Some("Use one tab per indentation level.".to_string()),
                ));
            }
            if let Some(column) = line[prefix_end..]
                .chars()
                .position(|ch| ch == '\t')
                .map(|index| prefix.chars().count() + index + 1)
            {
                diagnostics.push(Diagnostic::warning(
                    path,
                    line_no,
                    column,
                    "indent/tabs",
                    "tab character appears outside indentation",
                    Some("Use tabs only for leading indentation.".to_string()),
                ));
            }
        }
    }
}

fn lint_math(
    path: &Path,
    line: &str,
    line_no: usize,
    config: &LintConfig,
    state: &mut LintState,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let bytes = line.as_bytes();
    let mut cursor = LineCursor::new(line);
    while cursor.byte < bytes.len() {
        let byte = cursor.byte;
        let column = cursor.column;
        if bytes[byte] == b'\\' {
            if config.prefer_prime_command
                && state.math_mode.is_some()
                && let Some(end) = math_text_command_payload_end(&mut cursor, byte)
            {
                cursor.advance_to(end);
                continue;
            }
            if starts_with_at(bytes, byte, br"\begin{")
                && let Some((name, end)) = cursor.braced_name(byte + br"\begin{".len())
            {
                if is_math_environment(&name) {
                    open_math_environment(path, line_no, column, name, state, diagnostics);
                }
                cursor.advance_to(end);
                continue;
            }
            if starts_with_at(bytes, byte, br"\end{")
                && let Some((name, end)) = cursor.braced_name(byte + br"\end{".len())
            {
                if is_math_environment(&name) {
                    close_math_environment(path, line_no, column, &name, state, diagnostics);
                }
                cursor.advance_to(end);
                continue;
            }
            if state.math_mode.is_some()
                && starts_with_latex_command(bytes, byte, br"\left")
                && let Some((fence, end)) = math_fence_after_command(line, byte + br"\left".len())
            {
                state.math_fence_stack.push(MathFenceFrame {
                    family: fence.family,
                    token: fence.token,
                    line: line_no,
                    column,
                });
                cursor.advance_to(end);
                continue;
            }
            if state.math_mode.is_some()
                && starts_with_latex_command(bytes, byte, br"\right")
                && let Some((fence, end)) = math_fence_after_command(line, byte + br"\right".len())
            {
                close_math_fence(path, line_no, column, fence, state, diagnostics);
                cursor.advance_to(end);
                continue;
            }
            if !cursor.escaped && starts_with_at(bytes, byte, br"\(") {
                open_command_math(
                    path,
                    line_no,
                    column,
                    MathMode::InlineParen {
                        line: line_no,
                        column,
                    },
                    state,
                    diagnostics,
                );
                cursor.advance_to(byte + 2);
                continue;
            }
            if !cursor.escaped && starts_with_at(bytes, byte, br"\)") {
                close_command_math(
                    path,
                    line_no,
                    column,
                    "math/unmatched-paren",
                    |mode| matches!(mode, MathMode::InlineParen { .. }),
                    state,
                    diagnostics,
                );
                cursor.advance_to(byte + 2);
                continue;
            }
            if !cursor.escaped && starts_with_at(bytes, byte, br"\[") {
                open_command_math(
                    path,
                    line_no,
                    column,
                    MathMode::DisplayBracket {
                        line: line_no,
                        column,
                    },
                    state,
                    diagnostics,
                );
                cursor.advance_to(byte + 2);
                continue;
            }
            if !cursor.escaped && starts_with_at(bytes, byte, br"\]") {
                close_command_math(
                    path,
                    line_no,
                    column,
                    "math/unmatched-bracket",
                    |mode| matches!(mode, MathMode::DisplayBracket { .. }),
                    state,
                    diagnostics,
                );
                cursor.advance_to(byte + 2);
                continue;
            }
        }

        if bytes[byte] == b'$' && !cursor.escaped {
            if byte + 1 < bytes.len() && bytes[byte + 1] == b'$' {
                if config.prefer_bracket_display_math {
                    diagnostics.push(Diagnostic::warning(
                        path,
                        line_no,
                        column,
                        "math/display-dollar",
                        "display math uses $$ delimiter",
                        Some("Use \\[ ... \\] for LaTeX display math.".to_string()),
                    ));
                }
                toggle_dollar_math(
                    path,
                    line_no,
                    column,
                    MathMode::DisplayDollar {
                        line: line_no,
                        column,
                    },
                    state,
                    diagnostics,
                );
                cursor.advance_to(byte + 2);
                continue;
            }
            if config.prefer_paren_inline_math {
                diagnostics.push(Diagnostic::warning(
                    path,
                    line_no,
                    column,
                    "math/inline-dollar",
                    "inline math uses $ delimiter",
                    Some("Use \\( ... \\) for LaTeX inline math.".to_string()),
                ));
            }
            toggle_dollar_math(
                path,
                line_no,
                column,
                MathMode::InlineDollar {
                    line: line_no,
                    column,
                },
                state,
                diagnostics,
            );
            cursor.advance_to(byte + 1);
            continue;
        }

        if bytes[byte] == b'\''
            && config.prefer_prime_command
            && state.math_mode.is_some()
            && !cursor.escaped
        {
            diagnostics.push(Diagnostic::warning(
                path,
                line_no,
                column,
                "math/prime-command",
                "ASCII prime mark used in math mode",
                Some(
                    "Use ^{\\prime} or a project-approved prime macro for explicitness."
                        .to_string(),
                ),
            ));
        }

        cursor.advance();
    }
}

fn open_command_math(
    path: &Path,
    line: usize,
    column: usize,
    mode: MathMode,
    state: &mut LintState,
    diagnostics: &mut Vec<Diagnostic>,
) {
    if state.math_mode.is_some() {
        diagnostics.push(Diagnostic::error(
            path,
            line,
            column,
            "math/nested",
            "new math delimiter opened before closing the previous math span",
            Some("Close the current math span before opening another one.".to_string()),
        ));
    } else {
        state.math_mode = Some(mode);
    }
}

fn close_command_math<F>(
    path: &Path,
    line: usize,
    column: usize,
    rule: &'static str,
    matches_open: F,
    state: &mut LintState,
    diagnostics: &mut Vec<Diagnostic>,
) where
    F: FnOnce(&MathMode) -> bool,
{
    match state.math_mode.take() {
        Some(mode) if matches_open(&mode) => {
            flush_unclosed_nested_math_environments(path, state, diagnostics);
            flush_unclosed_math_fences(path, state, diagnostics);
        }
        Some(mode) => {
            state.math_mode = Some(mode);
            diagnostics.push(Diagnostic::error(
                path,
                line,
                column,
                rule,
                "math delimiter closes a different delimiter kind",
                Some("Use the delimiter matching the currently open math span.".to_string()),
            ));
        }
        None => diagnostics.push(Diagnostic::error(
            path,
            line,
            column,
            rule,
            "closing math delimiter has no opener",
            None,
        )),
    }
}

fn open_math_environment(
    _path: &Path,
    line: usize,
    column: usize,
    name: String,
    state: &mut LintState,
    _diagnostics: &mut Vec<Diagnostic>,
) {
    match &mut state.math_mode {
        None => {
            state.math_mode = Some(MathMode::Environment {
                stack: vec![name],
                line,
                column,
            });
        }
        Some(MathMode::Environment { stack, .. }) => {
            stack.push(name);
        }
        Some(_) => state
            .nested_math_env_stack
            .push(EnvFrame { name, line, column }),
    }
}

fn close_math_environment(
    path: &Path,
    line: usize,
    column: usize,
    name: &str,
    state: &mut LintState,
    diagnostics: &mut Vec<Diagnostic>,
) {
    match state.math_mode.take() {
        Some(MathMode::Environment {
            mut stack,
            line: start_line,
            column: start_column,
        }) => match stack.pop() {
            Some(open_name) if open_name == name => {
                if !stack.is_empty() {
                    state.math_mode = Some(MathMode::Environment {
                        stack,
                        line: start_line,
                        column: start_column,
                    });
                } else {
                    flush_unclosed_math_fences(path, state, diagnostics);
                }
            }
            Some(open_name) => {
                stack.push(open_name);
                state.math_mode = Some(MathMode::Environment {
                    stack,
                    line: start_line,
                    column: start_column,
                });
                diagnostics.push(Diagnostic::error(
                    path,
                    line,
                    column,
                    "math/mixed-delimiters",
                    format!("\\end{{{name}}} closes a different math environment"),
                    Some(
                        "Close the current math environment before ending another one.".to_string(),
                    ),
                ));
            }
            None => {
                state.math_mode = Some(MathMode::Environment {
                    stack,
                    line: start_line,
                    column: start_column,
                });
                diagnostics.push(Diagnostic::error(
                    path,
                    line,
                    column,
                    "math/unmatched-environment",
                    format!("\\end{{{name}}} has no matching math opener"),
                    None,
                ));
            }
        },
        Some(mode) => {
            state.math_mode = Some(mode);
            close_nested_math_environment(path, line, column, name, state, diagnostics);
        }
        None => diagnostics.push(Diagnostic::error(
            path,
            line,
            column,
            "math/unmatched-environment",
            format!("\\end{{{name}}} has no matching math opener"),
            None,
        )),
    }
}

fn toggle_dollar_math(
    path: &Path,
    line: usize,
    column: usize,
    opener: MathMode,
    state: &mut LintState,
    diagnostics: &mut Vec<Diagnostic>,
) {
    match (&state.math_mode, &opener) {
        (None, _) => state.math_mode = Some(opener),
        (Some(MathMode::InlineDollar { .. }), MathMode::InlineDollar { .. })
        | (Some(MathMode::DisplayDollar { .. }), MathMode::DisplayDollar { .. }) => {
            flush_unclosed_nested_math_environments(path, state, diagnostics);
            flush_unclosed_math_fences(path, state, diagnostics);
            state.math_mode = None;
        }
        (Some(_), _) => diagnostics.push(Diagnostic::error(
            path,
            line,
            column,
            "math/mixed-delimiters",
            "dollar delimiter appears inside another math span",
            Some("Close the current math span before changing delimiter styles.".to_string()),
        )),
    }
}

fn close_nested_math_environment(
    path: &Path,
    line: usize,
    column: usize,
    name: &str,
    state: &mut LintState,
    diagnostics: &mut Vec<Diagnostic>,
) {
    match state.nested_math_env_stack.pop() {
        Some(frame) if frame.name == name => {}
        Some(frame) => {
            diagnostics.push(Diagnostic::error(
                path,
                line,
                column,
                "math/mixed-delimiters",
                format!(
                    "\\end{{{name}}} closes \\begin{{{}}} from line {}",
                    frame.name, frame.line
                ),
                Some(format!(
                    "Use \\end{{{}}} or close '{}' first.",
                    frame.name, name
                )),
            ));
            state.nested_math_env_stack.push(frame);
        }
        None => diagnostics.push(Diagnostic::error(
            path,
            line,
            column,
            "math/unmatched-environment",
            format!("\\end{{{name}}} has no matching math opener"),
            None,
        )),
    }
}

fn flush_unclosed_nested_math_environments(
    path: &Path,
    state: &mut LintState,
    diagnostics: &mut Vec<Diagnostic>,
) {
    for frame in state.nested_math_env_stack.drain(..) {
        diagnostics.push(Diagnostic::error(
            path,
            frame.line,
            frame.column,
            "math/unclosed-environment",
            format!("math environment '{}' is not closed", frame.name),
            Some(format!(
                "Add \\end{{{}}} before closing the math span.",
                frame.name
            )),
        ));
    }
}

fn close_math_fence(
    path: &Path,
    line: usize,
    column: usize,
    right: MathFence,
    state: &mut LintState,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let Some(left) = state.math_fence_stack.pop() else {
        diagnostics.push(Diagnostic::error(
            path,
            line,
            column,
            "math/left-right",
            "\\right delimiter has no matching \\left",
            Some("Add a matching \\left delimiter or remove the \\right.".to_string()),
        ));
        return;
    };

    if !math_fences_match(&left.family, &right.family) {
        diagnostics.push(Diagnostic::error(
            path,
            line,
            column,
            "math/left-right",
            format!(
                "\\right{} does not match \\left{} from line {}",
                right.token, left.token, left.line
            ),
            Some("Use a matching \\right delimiter for the active \\left.".to_string()),
        ));
    }
}

fn flush_unclosed_math_fences(
    path: &Path,
    state: &mut LintState,
    diagnostics: &mut Vec<Diagnostic>,
) {
    for frame in state.math_fence_stack.drain(..) {
        diagnostics.push(Diagnostic::error(
            path,
            frame.line,
            frame.column,
            "math/left-right",
            format!("\\left{} has no matching \\right", frame.token),
            Some("Close the scalable delimiter with a matching \\right.".to_string()),
        ));
    }
}

fn math_fences_match(left: &MathFenceFamily, right: &MathFenceFamily) -> bool {
    matches!(left, MathFenceFamily::Invisible)
        || matches!(right, MathFenceFamily::Invisible)
        || left == right
}

fn math_fence_after_command(line: &str, start: usize) -> Option<(MathFence, usize)> {
    let mut byte = skip_ascii_whitespace(line, start);
    if byte >= line.len() {
        return None;
    }
    let token_start = byte;
    let token = if line.as_bytes()[byte] == b'\\' {
        byte += 1;
        if byte >= line.len() {
            return None;
        }
        if line.as_bytes()[byte].is_ascii_alphabetic() {
            while byte < line.len() && line.as_bytes()[byte].is_ascii_alphabetic() {
                byte += 1;
            }
        } else {
            byte += char_width_at(line, byte);
        }
        &line[token_start..byte]
    } else {
        byte += char_width_at(line, byte);
        &line[token_start..byte]
    };
    Some((
        MathFence {
            family: math_fence_family(token),
            token: token.to_string(),
        },
        byte,
    ))
}

fn math_fence_family(token: &str) -> MathFenceFamily {
    match token {
        "." => MathFenceFamily::Invisible,
        "(" | ")" => MathFenceFamily::Paren,
        "[" | "]" => MathFenceFamily::Bracket,
        r"\{" | r"\}" | r"\lbrace" | r"\rbrace" => MathFenceFamily::Brace,
        r"\langle" | r"\rangle" => MathFenceFamily::Angle,
        r"\lfloor" | r"\rfloor" => MathFenceFamily::Floor,
        r"\lceil" | r"\rceil" => MathFenceFamily::Ceiling,
        "|" | r"\vert" | r"\lvert" | r"\rvert" | r"\|" => MathFenceFamily::Vert,
        r"\Vert" | r"\lVert" | r"\rVert" => MathFenceFamily::DoubleVert,
        _ => MathFenceFamily::Other(token.to_string()),
    }
}

fn is_math_environment(name: &str) -> bool {
    matches!(
        name,
        "equation"
            | "equation*"
            | "align"
            | "align*"
            | "aligned"
            | "alignedat"
            | "alignat"
            | "alignat*"
            | "flalign"
            | "flalign*"
            | "gather"
            | "gather*"
            | "gathered"
            | "multline"
            | "multline*"
            | "split"
            | "matrix"
            | "pmatrix"
            | "bmatrix"
            | "Bmatrix"
            | "vmatrix"
            | "Vmatrix"
            | "smallmatrix"
            | "cases"
            | "dcases"
            | "array"
    )
}

fn lint_environments_and_indent(
    path: &Path,
    line: LintLine<'_>,
    line_no: usize,
    config: &LintConfig,
    ignored: &HashSet<&str>,
    state: &mut LintState,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let trimmed = line.scan.trim_start();
    if trimmed.is_empty() {
        return;
    }

    let events = env_events(line.scan);
    let display_math_indent = line.display_math_indent;
    if state
        .math_mode
        .as_ref()
        .is_some_and(|mode| !matches!(mode, MathMode::Environment { .. }))
        && events.is_empty()
        && display_math_indent.is_none()
    {
        return;
    }
    if config.indent_environments {
        let prefix_closes = leading_closing_indent_events(&events, ignored);
        let base_level = state.indent_level.saturating_sub(prefix_closes)
            + state.bracket_indent
            + display_math_indent.unwrap_or(0);
        let actual_end = leading_indentation_end(line.source);
        let actual = &line.source[..actual_end];
        let width = config.indent_size.max(1);
        let actual_width = indentation_visual_width(actual, width);

        // Braced arguments may add a continuation level per open brace without
        // requiring it in existing unindented macro bodies. Closing braces align
        // with their opener, and environment/display-math indentation still applies.
        let closing_braces = trimmed
            .chars()
            .take_while(|&ch| matches!(ch, '}' | ']') || ch.is_whitespace())
            .filter(|ch| *ch == '}')
            .count();
        let continuation_depth = state.brace_depth.saturating_sub(closing_braces);
        let expected_level =
            (actual_width / width).clamp(base_level, base_level + continuation_depth);
        let expected_width = expected_level * width;
        if actual_width != expected_width {
            let (expected_units, actual_units, unit_name, help) = match config.indent_style {
                IndentStyle::Spaces => (
                    expected_level * config.indent_size,
                    actual_width,
                    "spaces",
                    format!(
                        "Indent nested environments and multiline brackets by {} spaces per level. Braced continuations allow up to one extra level per open brace.",
                        config.indent_size
                    ),
                ),
                IndentStyle::Tabs => (
                    expected_level,
                    actual_width / width,
                    "tabs",
                    "Indent nested environments and multiline brackets with one tab per level. Braced continuations allow up to one extra level per open brace.".to_string(),
                ),
            };
            diagnostics.push(Diagnostic::warning(
                path,
                line_no,
                1,
                "indent/size",
                format!("expected {expected_units} leading {unit_name}, found {actual_units}"),
                Some(help),
            ));
        }
    }
    if state.math_mode.is_some() && events.is_empty() {
        return;
    }

    for event in events {
        match event.kind {
            EnvKind::Begin => {
                if config.check_environment_stack {
                    state.env_stack.push(EnvFrame {
                        name: event.name.clone(),
                        line: line_no,
                        column: event.column,
                    });
                }
                if config.indent_environments && !ignored.contains(event.name.as_str()) {
                    state.indent_level += 1;
                }
            }
            EnvKind::End => {
                if config.check_environment_stack {
                    match state.env_stack.pop() {
                        Some(frame) if frame.name == event.name => {}
                        Some(frame) => {
                            diagnostics.push(Diagnostic::error(
                                path,
                                line_no,
                                event.column,
                                "env/mismatch",
                                format!(
                                    "\\end{{{}}} closes \\begin{{{}}} from line {}",
                                    event.name, frame.name, frame.line
                                ),
                                Some(format!(
                                    "Use \\end{{{}}} or close '{}' first.",
                                    frame.name, event.name
                                )),
                            ));
                            state.env_stack.push(frame);
                        }
                        None => diagnostics.push(Diagnostic::error(
                            path,
                            line_no,
                            event.column,
                            "env/unmatched-end",
                            format!("\\end{{{}}} has no matching \\begin", event.name),
                            None,
                        )),
                    }
                }
                if config.indent_environments && !ignored.contains(event.name.as_str()) {
                    state.indent_level = state.indent_level.saturating_sub(1);
                }
            }
        }
    }
}

fn indentation_visual_width(prefix: &str, tab_width: usize) -> usize {
    prefix
        .chars()
        .map(|ch| if ch == '\t' { tab_width } else { 1 })
        .sum()
}

fn lint_verbatim_line(
    path: &Path,
    line: &str,
    line_no: usize,
    config: &LintConfig,
    ignored: &HashSet<&str>,
    state: &mut LintState,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let Some(verbatim_env) = state.verbatim_env.clone() else {
        return;
    };
    if env_events(line)
        .iter()
        .any(|event| event.kind == EnvKind::End && event.name == verbatim_env)
    {
        lint_environments_and_indent(
            path,
            LintLine {
                source: line,
                scan: line,
                display_math_indent: display_math_indent_extra(None, line, config),
            },
            line_no,
            config,
            ignored,
            state,
            diagnostics,
        );
        state.verbatim_env = None;
    }
}

fn update_verbatim_state(line: &str, state: &mut LintState) {
    let mut active = None;
    for event in env_events(line) {
        match event.kind {
            EnvKind::Begin if is_verbatim_environment(&event.name) => {
                active = Some(event.name);
            }
            EnvKind::End if active.as_deref() == Some(event.name.as_str()) => {
                active = None;
            }
            _ => {}
        }
    }
    if active.is_some() {
        state.verbatim_env = active;
    }
}

fn is_verbatim_environment(name: &str) -> bool {
    matches!(
        name,
        "verbatim"
            | "verbatim*"
            | "Verbatim"
            | "BVerbatim"
            | "LVerbatim"
            | "lstlisting"
            | "minted"
            | "filecontents"
            | "filecontents*"
            | "comment"
            | "tcblisting"
    )
}

fn display_math_indent_extra(
    math_mode_before: Option<&MathMode>,
    line: &str,
    config: &LintConfig,
) -> Option<usize> {
    if !config.indent_display_math {
        return None;
    }
    match math_mode_before {
        Some(MathMode::DisplayBracket { .. }) => {
            Some(usize::from(!line_starts_with_display_bracket_close(line)))
        }
        Some(MathMode::DisplayDollar { .. }) => {
            Some(usize::from(!line_starts_with_display_dollar(line)))
        }
        _ => {
            if line_starts_with_display_bracket_open(line) || line_starts_with_display_dollar(line)
            {
                Some(0)
            } else {
                None
            }
        }
    }
}

fn line_starts_with_display_bracket_open(line: &str) -> bool {
    line.trim_start().starts_with(r"\[")
}

fn line_starts_with_display_bracket_close(line: &str) -> bool {
    line.trim_start().starts_with(r"\]")
}

fn line_starts_with_display_dollar(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.starts_with("$$")
}

fn mask_inline_verbatim(line: &str) -> Cow<'_, str> {
    // Most lines need no masking. Avoid allocating a character buffer on
    // each indentation, suppression and environment scan of ordinary TeX.
    if !line.contains(r"\verb") && !line.contains(r"\lstinline") && !line.contains(r"\mint") {
        return Cow::Borrowed(line);
    }
    let mut chars: Vec<char> = line.chars().collect();
    let mut matches = VerbatimMatches::default();
    let mut index = 0;
    let mut escaped = false;
    while index < chars.len() {
        #[cfg(test)]
        record_scan_steps(1);
        if chars[index] == '\\'
            && !escaped
            && let Some(end) = inline_verbatim_span_end(&chars, index, &mut matches)
        {
            #[cfg(test)]
            record_scan_steps(end - index);
            for ch in &mut chars[index..end] {
                *ch = ' ';
            }
            index = end;
            escaped = false;
            continue;
        }
        escaped = chars[index] == '\\' && !escaped;
        index += 1;
    }
    Cow::Owned(chars.into_iter().collect())
}

fn inline_verbatim_span_end(
    chars: &[char],
    start: usize,
    matches: &mut VerbatimMatches,
) -> Option<usize> {
    if starts_with_command_chars(chars, start, r"\verb") {
        let mut delimiter = start + r"\verb".chars().count();
        if chars.get(delimiter) == Some(&'*') {
            delimiter += 1;
        }
        return delimited_inline_span_end(chars, delimiter);
    }

    if starts_with_command_chars(chars, start, r"\lstinline") {
        let mut delimiter = start + r"\lstinline".chars().count();
        delimiter = skip_ascii_whitespace_chars(chars, delimiter);
        if chars.get(delimiter) == Some(&'[') {
            delimiter = matches.end(chars, delimiter, '[', ']')?;
            delimiter = skip_ascii_whitespace_chars(chars, delimiter);
        }
        return delimited_inline_span_end(chars, delimiter);
    }

    for command in [r"\mintinline", r"\mint"] {
        if starts_with_command_chars(chars, start, command) {
            let mut delimiter = start + command.chars().count();
            delimiter = skip_ascii_whitespace_chars(chars, delimiter);
            if chars.get(delimiter) == Some(&'[') {
                delimiter = matches.end(chars, delimiter, '[', ']')?;
                delimiter = skip_ascii_whitespace_chars(chars, delimiter);
            }
            delimiter = matches.end(chars, delimiter, '{', '}')?;
            delimiter = skip_ascii_whitespace_chars(chars, delimiter);
            return delimited_inline_span_end(chars, delimiter);
        }
    }

    None
}

fn delimited_inline_span_end(chars: &[char], delimiter_index: usize) -> Option<usize> {
    let delimiter = *chars.get(delimiter_index)?;
    if delimiter.is_ascii_alphanumeric() || delimiter == '\\' {
        return None;
    }
    chars[delimiter_index + 1..]
        .iter()
        .position(|ch| *ch == delimiter)
        .map_or(Some(chars.len()), |offset| {
            Some(delimiter_index + 1 + offset + 1)
        })
}

fn starts_with_command_chars(chars: &[char], index: usize, command: &str) -> bool {
    let mut cursor = index;
    for expected in command.chars() {
        if chars.get(cursor) != Some(&expected) {
            return false;
        }
        cursor += 1;
    }
    chars.get(cursor).is_none_or(|ch| !ch.is_ascii_alphabetic())
}

fn skip_ascii_whitespace_chars(chars: &[char], mut index: usize) -> usize {
    while chars.get(index).is_some_and(|ch| ch.is_ascii_whitespace()) {
        index += 1;
    }
    index
}

#[cfg(test)]
fn bracketed_chars_end(chars: &[char], open: usize) -> Option<usize> {
    balanced_chars_end(chars, open, '[', ']')
}

#[cfg(test)]
fn braced_chars_end(chars: &[char], open: usize) -> Option<usize> {
    balanced_chars_end(chars, open, '{', '}')
}

#[cfg(test)]
fn balanced_chars_end(chars: &[char], open: usize, left: char, right: char) -> Option<usize> {
    if chars.get(open) != Some(&left) {
        return None;
    }
    let mut depth = 0_u32;
    for (index, ch) in chars.iter().enumerate().skip(open) {
        if *ch == left && !is_escaped_chars(chars, index) {
            depth += 1;
        } else if *ch == right && !is_escaped_chars(chars, index) {
            depth = depth.checked_sub(1)?;
            if depth == 0 {
                return Some(index + 1);
            }
        }
    }
    None
}

fn leading_closing_indent_events(events: &[EnvEvent], ignored: &HashSet<&str>) -> usize {
    events
        .iter()
        .take_while(|event| event.kind == EnvKind::End && !ignored.contains(event.name.as_str()))
        .count()
}

fn env_events(line: &str) -> Vec<EnvEvent> {
    let bytes = line.as_bytes();
    let mut events = Vec::new();
    let mut cursor = LineCursor::new(line);
    while cursor.byte < bytes.len() {
        let byte = cursor.byte;
        if bytes[byte] == b'\\' && !cursor.escaped {
            if starts_with_at(bytes, byte, br"\begin{")
                && let Some((name, end)) = cursor.braced_name(byte + br"\begin{".len())
            {
                events.push(EnvEvent {
                    kind: EnvKind::Begin,
                    name,
                    column: cursor.column,
                });
                cursor.advance_to(end);
                continue;
            }
            if starts_with_at(bytes, byte, br"\end{")
                && let Some((name, end)) = cursor.braced_name(byte + br"\end{".len())
            {
                events.push(EnvEvent {
                    kind: EnvKind::End,
                    name,
                    column: cursor.column,
                });
                cursor.advance_to(end);
                continue;
            }
        }
        cursor.advance();
    }
    events
}

#[cfg(test)]
fn read_braced_name(line: &str, start: usize) -> Option<(String, usize)> {
    let rest = line.get(start..)?;
    let close = rest.find('}')?;
    let name = &rest[..close];
    if name.is_empty() {
        return None;
    }
    Some((name.to_string(), start + close + 1))
}

fn math_text_command_payload_end(
    cursor: &mut LineCursor<'_>,
    command_start: usize,
) -> Option<usize> {
    let line = cursor.line;
    let commands = [
        r"\text",
        r"\textnormal",
        r"\textrm",
        r"\textit",
        r"\textbf",
        r"\textsf",
        r"\texttt",
        r"\mbox",
        r"\hbox",
    ];
    for command in commands {
        let command_bytes = command.as_bytes();
        let bytes = line.as_bytes();
        if !starts_with_at(bytes, command_start, command_bytes) {
            continue;
        }
        let after_command = command_start + command_bytes.len();
        if line[after_command..]
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphabetic())
        {
            continue;
        }
        let payload_start = skip_ascii_whitespace(line, after_command);
        return cursor.braced_end(payload_start);
    }
    None
}

fn skip_ascii_whitespace(line: &str, mut byte: usize) -> usize {
    while line[byte..]
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_whitespace())
    {
        byte += char_width_at(line, byte);
    }
    byte
}

#[cfg(test)]
fn balanced_braced_end(line: &str, open: usize) -> Option<usize> {
    if !line[open..].starts_with('{') {
        return None;
    }
    let bytes = line.as_bytes();
    let mut depth = 0_u32;
    let mut byte = open;
    while byte < bytes.len() {
        match bytes[byte] {
            b'{' if !is_escaped(bytes, byte) => depth += 1,
            b'}' if !is_escaped(bytes, byte) => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(byte + 1);
                }
            }
            _ => {}
        }
        byte += char_width_at(line, byte);
    }
    None
}

fn strip_comment(line: &str) -> &str {
    comment_start_byte(line).map_or(line, |byte| &line[..byte])
}

fn tex_comment_text(line: &str) -> Option<&str> {
    let byte = comment_start_byte(line)?;
    line.get(byte + 1..)
}

fn comment_start_byte(line: &str) -> Option<usize> {
    let mut escaped = false;
    for (byte, scalar) in line.char_indices() {
        #[cfg(test)]
        record_scan_steps(1);
        if scalar == '%' && !escaped {
            return Some(byte);
        }
        escaped = scalar == '\\' && !escaped;
    }
    None
}

fn starts_with_at(haystack: &[u8], index: usize, needle: &[u8]) -> bool {
    haystack
        .get(index..index + needle.len())
        .is_some_and(|slice| slice == needle)
}

fn starts_with_latex_command(haystack: &[u8], index: usize, command: &[u8]) -> bool {
    starts_with_at(haystack, index, command)
        && haystack
            .get(index + command.len())
            .is_none_or(|byte| !byte.is_ascii_alphabetic())
}

#[cfg(test)]
fn is_escaped(bytes: &[u8], index: usize) -> bool {
    let mut count = 0;
    let mut cursor = index;
    while cursor > 0 && bytes[cursor - 1] == b'\\' {
        count += 1;
        cursor -= 1;
    }
    count % 2 == 1
}

#[cfg(test)]
fn is_escaped_chars(chars: &[char], index: usize) -> bool {
    let mut count = 0;
    let mut cursor = index;
    while cursor > 0 && chars[cursor - 1] == '\\' {
        count += 1;
        cursor -= 1;
    }
    count % 2 == 1
}

fn char_width_at(line: &str, byte: usize) -> usize {
    line[byte..].chars().next().map(char::len_utf8).unwrap_or(1)
}

#[cfg(test)]
fn column_for_byte(line: &str, byte: usize) -> usize {
    line[..byte].chars().count() + 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    // Retain bounded prefix/reverse-edit models independently of indexed and
    // streaming implementations. These are deliberately not production paths.
    fn oracle_byte_offset(source: &str, line: usize, column: usize) -> Option<usize> {
        let start = if line == 1 {
            0
        } else {
            source
                .match_indices('\n')
                .nth(line.checked_sub(2)?)
                .map(|(byte, _)| byte + 1)?
        };
        let end = source[start..]
            .find('\n')
            .map_or(source.len(), |byte| start + byte);
        let content = &source[start..end];
        if column == content.chars().count() + 1 {
            Some(end)
        } else {
            content
                .char_indices()
                .nth(column.checked_sub(1)?)
                .map(|(byte, _)| start + byte)
        }
    }

    fn oracle_mask_inline_verbatim(line: &str) -> String {
        let mut chars: Vec<char> = line.chars().collect();
        let mut index = 0;
        while index < chars.len() {
            if chars[index] == '\\'
                && !is_escaped_chars(&chars, index)
                && let Some(end) = oracle_inline_verbatim_span_end(&chars, index)
            {
                chars[index..end].fill(' ');
                index = end;
            } else {
                index += 1;
            }
        }
        chars.into_iter().collect()
    }

    fn oracle_inline_verbatim_span_end(chars: &[char], start: usize) -> Option<usize> {
        if starts_with_command_chars(chars, start, r"\verb") {
            let mut delimiter = start + r"\verb".chars().count();
            if chars.get(delimiter) == Some(&'*') {
                delimiter += 1;
            }
            return delimited_inline_span_end(chars, delimiter);
        }
        if starts_with_command_chars(chars, start, r"\lstinline") {
            let mut delimiter =
                skip_ascii_whitespace_chars(chars, start + r"\lstinline".chars().count());
            if chars.get(delimiter) == Some(&'[') {
                delimiter =
                    skip_ascii_whitespace_chars(chars, bracketed_chars_end(chars, delimiter)?);
            }
            return delimited_inline_span_end(chars, delimiter);
        }
        for command in [r"\mintinline", r"\mint"] {
            if starts_with_command_chars(chars, start, command) {
                let mut delimiter =
                    skip_ascii_whitespace_chars(chars, start + command.chars().count());
                if chars.get(delimiter) == Some(&'[') {
                    delimiter =
                        skip_ascii_whitespace_chars(chars, bracketed_chars_end(chars, delimiter)?);
                }
                delimiter = skip_ascii_whitespace_chars(chars, braced_chars_end(chars, delimiter)?);
                return delimited_inline_span_end(chars, delimiter);
            }
        }
        None
    }

    fn oracle_math_text_payload_end(line: &str, command_start: usize) -> Option<usize> {
        for command in [
            r"\text",
            r"\textnormal",
            r"\textrm",
            r"\textit",
            r"\textbf",
            r"\textsf",
            r"\texttt",
            r"\mbox",
            r"\hbox",
        ] {
            if !starts_with_at(line.as_bytes(), command_start, command.as_bytes()) {
                continue;
            }
            let after = command_start + command.len();
            if line[after..]
                .chars()
                .next()
                .is_some_and(|scalar| scalar.is_ascii_alphabetic())
            {
                continue;
            }
            return balanced_braced_end(line, skip_ascii_whitespace(line, after));
        }
        None
    }

    fn oracle_env_events(line: &str) -> Vec<(EnvKind, String, usize)> {
        let bytes = line.as_bytes();
        let mut events = Vec::new();
        let mut byte = 0;
        while byte < bytes.len() {
            if bytes[byte] == b'\\' && !is_escaped(bytes, byte) {
                let mut parsed = false;
                for (command, kind) in [
                    (br"\begin{".as_slice(), EnvKind::Begin),
                    (br"\end{".as_slice(), EnvKind::End),
                ] {
                    if starts_with_at(bytes, byte, command)
                        && let Some((name, end)) = read_braced_name(line, byte + command.len())
                    {
                        events.push((kind, name, column_for_byte(line, byte)));
                        byte = end;
                        parsed = true;
                        break;
                    }
                }
                if parsed {
                    continue;
                }
            }
            byte += char_width_at(line, byte);
        }
        events
    }

    fn oracle_brace_depth(line: &str, mut depth: usize) -> usize {
        for (index, byte) in line.bytes().enumerate() {
            if !is_escaped(line.as_bytes(), index) {
                match byte {
                    b'{' => depth += 1,
                    b'}' => depth = depth.saturating_sub(1),
                    _ => {}
                }
            }
        }
        depth
    }

    fn scanner_fragments() -> impl Strategy<Value = Vec<String>> {
        prop::collection::vec(
            prop_oneof![
                Just("\\".to_owned()),
                Just("\\\\".to_owned()),
                Just("\\\\\\".to_owned()),
                Just("é界🦀\r\n".to_owned()),
                Just("$x$ {}%".to_owned()),
                Just(r"\begin{equation}".to_owned()),
                Just(r"\end{equation}".to_owned()),
                Just(r"\verb|$x$é|".to_owned()),
                Just(r"\verb*+\begin{x}+".to_owned()),
                Just(r"\lstinline[language=TeX]|🦀%$|".to_owned()),
                Just(r"\mintinline[breaklines]{tex}{é\{x\}}".to_owned()),
                Just(r"\begin{".to_owned()),
                Just(r"\text{".to_owned()),
                Just(r"\lstinline[".to_owned()),
                Just(r"\mintinline{".to_owned()),
                Just("[{}]".to_owned()),
                any::<char>().prop_map(|scalar| scalar.to_string()),
            ],
            0..32,
        )
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 128,
            max_shrink_iters: 4096,
            ..ProptestConfig::default()
        })]

        // Build coordinates in one forward scalar traversal, independently of
        // the production newline/column searches. Include CRLF and UTF-8 so
        // diagnostic columns cannot accidentally become byte offsets.
        #[test]
        fn property_scalar_coordinates_round_trip(
            chars in prop::collection::vec(
                prop_oneof![Just('\n'), Just('\r'), Just('é'), Just('界'), Just('🦀'), any::<char>()],
                0..192,
            ),
        ) {
            let source: String = chars.into_iter().collect();
            let index = SourceIndex::new(&source);
            let (mut line, mut column) = (1, 1);
            for (offset, ch) in source.char_indices() {
                prop_assert_eq!(index.byte_offset(line, column), Some(offset));
                if ch == '\n' {
                    line += 1;
                    column = 1;
                } else {
                    column += 1;
                }
            }
            prop_assert_eq!(index.byte_offset(line, column), Some(source.len()));
            prop_assert_eq!(index.byte_offset(line, column + 1), None);
            prop_assert_eq!(index.byte_offset(line + 1, 1), None);
            prop_assert_eq!(index.byte_offset(0, 1), None);
            prop_assert_eq!(index.byte_offset(1, 0), None);
        }

        #[test]
        fn property_indexed_coordinates_match_bounded_prefix_oracle(
            chars in prop::collection::vec(any::<char>(), 0..128),
            line in 0usize..132, column in 0usize..132,
        ) {
            let source: String = chars.into_iter().collect();
            let index = SourceIndex::new(&source);
            prop_assert_eq!(index.byte_offset(line, column), oracle_byte_offset(&source, line, column));
        }

        #[test]
        fn property_forward_cursors_masks_and_events_match_bounded_oracles(
            fragments in scanner_fragments(), jumps in prop::collection::vec(0usize..1024, 0..32),
            initial_depth in 0usize..16,
        ) {
            let source = fragments.concat();
            let boundaries = source.char_indices().map(|(byte, _)| byte).chain([source.len()]).collect::<Vec<_>>();
            let mut selected = jumps.into_iter().map(|jump| boundaries[jump % boundaries.len()]).collect::<Vec<_>>();
            selected.extend([0, source.len()]);
            selected.sort_unstable();
            selected.dedup();
            let mut cursor = LineCursor::new(&source);
            for byte in selected {
                cursor.advance_to(byte);
                prop_assert_eq!(cursor.byte, byte);
                prop_assert_eq!(cursor.column, column_for_byte(&source, byte));
                prop_assert_eq!(cursor.escaped, is_escaped(source.as_bytes(), byte));
            }
            prop_assert_eq!(mask_inline_verbatim(&source), oracle_mask_inline_verbatim(&source));
            let mut names = LineCursor::new(&source);
            let mut payloads = LineCursor::new(&source);
            for &byte in &boundaries {
                prop_assert_eq!(names.braced_name(byte), read_braced_name(&source, byte));
                prop_assert_eq!(math_text_command_payload_end(&mut payloads, byte), oracle_math_text_payload_end(&source, byte));
            }
            prop_assert_eq!(comment_start_byte(&source), source.char_indices().find_map(|(byte, scalar)| (scalar == '%' && !is_escaped(source.as_bytes(), byte)).then_some(byte)));
            let events = env_events(&source).into_iter().map(|event| (event.kind, event.name, event.column)).collect::<Vec<_>>();
            prop_assert_eq!(events, oracle_env_events(&source));
            prop_assert_eq!(updated_brace_depth(&source, initial_depth), oracle_brace_depth(&source, initial_depth));
        }

        #[test]
        fn property_forward_edits_match_bounded_reverse_replacement_oracle(
            chars in prop::collection::vec(any::<char>(), 0..128),
            changes in prop::collection::vec((0usize..8, 0usize..8, ".{0,16}"), 0..32),
        ) {
            let source: String = chars.into_iter().collect();
            let boundaries = source.char_indices().map(|(byte, _)| byte).chain([source.len()]).collect::<Vec<_>>();
            let mut cursor = 0;
            let mut edits = Vec::new();
            for (gap, removed, replacement) in changes {
                let start = (cursor + gap).min(boundaries.len() - 1);
                let end = (start + removed).min(boundaries.len() - 1);
                edits.push(TextEdit { start: boundaries[start], end: boundaries[end], replacement });
                cursor = end;
            }
            edits.sort_by_key(|edit| (edit.start, edit.end));
            edits.dedup();
            prop_assert!(edits.windows(2).all(|pair| pair[0].end <= pair[1].start));
            let mut expected = source.clone();
            for edit in edits.iter().rev() {
                expected.replace_range(edit.start..edit.end, &edit.replacement);
            }
            prop_assert_eq!(apply_text_edits(&source, &edits), expected);
        }

        #[test]
        fn property_safe_math_fixes_preserve_unicode_and_reach_a_fixed_point(
            fragments in prop::collection::vec(
                ("[a-zé界🦀]{0,16}", "[a-zé界🦀+ =]{1,24}", any::<bool>(), any::<bool>()),
                0..24,
            ),
        ) {
            let mut source = String::new();
            let mut expected = String::new();
            for (prefix, body, display, crlf) in fragments {
                let newline = if crlf { "\r\n" } else { "\n" };
                let (dollar, open, close) = if display { ("$$", r"\[", r"\]") } else { ("$", r"\(", r"\)") };
                source.push_str(&format!("Text {prefix} {dollar}{body}{dollar}.{newline}"));
                expected.push_str(&format!("Text {prefix} {open}{body}{close}.{newline}"));
            }
            let config = LintConfig { prose_wrap: None, ..LintConfig::default() };
            let path = Path::new("property.tex");
            let (fixed, _) = fix_source(path, &source, &config);
            prop_assert_eq!(&fixed, &expected);
            prop_assert!(lint_source(path, &fixed, &config).is_empty());
            let (again, edits) = fix_source(path, &fixed, &config);
            prop_assert_eq!(again, fixed);
            prop_assert_eq!(edits, 0);
        }
    }

    #[test]
    fn heavy_fix_and_scan_fixtures_have_bounded_forward_work() {
        let path = Path::new("heavy.tex");
        let config = LintConfig {
            max_line_length: Some(120),
            prose_wrap: None,
            ..LintConfig::default()
        };
        for size in [5_000, 80_000] {
            let source = "$x$\n".repeat(size);
            SCAN_STEPS.with(|steps| steps.set(0));
            let (fixed, count) = fix_source(path, &source, &config);
            assert_eq!(count, 2 * size);
            assert_eq!(fixed, "\\(x\\)\n".repeat(size));
            let work = SCAN_STEPS.with(std::cell::Cell::get);
            assert!(
                work <= 80 * source.len(),
                "nonlinear indexed/cursor/edit work: {work}"
            );

            for line in ["\\".repeat(size), "é界🦀".repeat(size)] {
                SCAN_STEPS.with(|steps| steps.set(0));
                let diagnostics = lint_source(path, &line, &config);
                assert_eq!(diagnostics.len(), 1);
                assert_eq!(diagnostics[0].rule, "line/length");
                assert_eq!(diagnostics[0].column, 121);
                let work = SCAN_STEPS.with(std::cell::Cell::get);
                assert!(
                    work <= 12 * line.len(),
                    "nonlinear forward line work: {work}"
                );
            }
        }
    }

    #[test]
    fn deep_math_environment_lines_do_not_copy_stacks_or_build_indentation_prefixes() {
        let size = 4096;
        let mut source = "\\begin{aligned}\n".repeat(size);
        source.push_str(&"\\end{aligned}\n".repeat(size));
        SCAN_STEPS.with(|steps| steps.set(0));
        let diagnostics = lint_source(Path::new("nested.tex"), &source, &LintConfig::default());
        assert_eq!(diagnostics.len(), 2 * (size - 1));
        assert!(
            diagnostics
                .iter()
                .all(|diagnostic| diagnostic.rule == "indent/size")
        );
        assert_eq!(diagnostics[1].message, "expected 2 leading tabs, found 0");
        assert!(SCAN_STEPS.with(std::cell::Cell::get) <= 12 * source.len());
    }

    #[test]
    fn malformed_name_and_balanced_arguments_have_bounded_forward_work() {
        let config = LintConfig {
            prefer_prime_command: true,
            max_line_length: Some(120),
            prose_wrap: None,
            ..LintConfig::default()
        };
        for size in [5_000, 80_000] {
            for source in [
                r"\begin{".repeat(size),
                format!("${}", r"\text{".repeat(size)),
                r"\lstinline[".repeat(size),
                r"\mintinline{".repeat(size),
            ] {
                SCAN_STEPS.with(|steps| steps.set(0));
                let diagnostics = lint_source(Path::new("malformed.tex"), &source, &config);
                assert!(!diagnostics.is_empty());
                let work = SCAN_STEPS.with(std::cell::Cell::get);
                assert!(
                    work <= 32 * source.len(),
                    "nonlinear malformed-argument scans: {work}"
                );
            }
        }
    }

    #[test]
    fn catches_dollar_math_and_ascii_prime() {
        let config = LintConfig {
            prefer_prime_command: true,
            ..LintConfig::default()
        };
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            r"Let $f'(x)$ and $$x^2$$ be old style.",
            &config,
        );
        assert!(diagnostics.iter().any(|d| d.rule == "math/inline-dollar"));
        assert!(diagnostics.iter().any(|d| d.rule == "math/display-dollar"));
        assert!(diagnostics.iter().any(|d| d.rule == "math/prime-command"));
    }

    #[test]
    fn catches_ascii_prime_inside_math_environments() {
        let config = LintConfig {
            prefer_prime_command: true,
            ..LintConfig::default()
        };
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            "\\begin{align}\n  f'(x) &= x\n\\end{align}\n\\begin{equation}g'(x)=1\\end{equation}\n",
            &config,
        );

        assert_eq!(
            diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.rule == "math/prime-command")
                .count(),
            2,
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn checks_indentation_inside_math_environments() {
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            "\\begin{align}\nx &= y\n\\end{align}\n",
            &LintConfig::default(),
        );

        assert!(
            diagnostics.iter().any(|diagnostic| {
                diagnostic.rule == "indent/size"
                    && diagnostic.line == 2
                    && diagnostic.message.contains("expected 1 leading tabs")
            }),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn accepts_indentation_inside_math_environments() {
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            "\\begin{align}\n\tx &= y\n\\end{align}\n",
            &LintConfig::default(),
        );

        assert!(
            !diagnostics
                .iter()
                .any(|diagnostic| diagnostic.rule == "indent/size"),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn checks_indentation_inside_display_math_delimiters() {
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            "\\[\nx = y\n\\]\n",
            &LintConfig::default(),
        );

        assert!(
            diagnostics.iter().any(|diagnostic| {
                diagnostic.rule == "indent/size"
                    && diagnostic.line == 2
                    && diagnostic.message.contains("expected 1 leading tabs")
            }),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn accepts_indentation_inside_display_math_delimiters() {
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            "\\begin{theorem}\n\t\\[\n\t\tx = y\n\t\\]\n\\end{theorem}\n",
            &LintConfig::default(),
        );

        assert!(
            !diagnostics
                .iter()
                .any(|diagnostic| diagnostic.rule == "indent/size"),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn display_math_indentation_can_be_disabled() {
        let config = LintConfig {
            indent_display_math: false,
            ..LintConfig::default()
        };
        let diagnostics = lint_source(Path::new("sample.tex"), "\\[\nx = y\n\\]\n", &config);

        assert!(
            !diagnostics
                .iter()
                .any(|diagnostic| diagnostic.rule == "indent/size"),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn checks_display_math_closer_indentation() {
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            "\\[\n\tx = y\n\t\\]\n",
            &LintConfig::default(),
        );

        assert!(
            diagnostics.iter().any(|diagnostic| {
                diagnostic.rule == "indent/size"
                    && diagnostic.line == 3
                    && diagnostic.message.contains("expected 0 leading tabs")
            }),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn allows_aligned_environment_inside_display_math_delimiters() {
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            "\\[\n\t\\begin{aligned}\n\t\tx &= y\n\t\\end{aligned}\n\\]\n",
            &LintConfig::default(),
        );

        assert!(
            !diagnostics.iter().any(|diagnostic| matches!(
                diagnostic.rule,
                "indent/size" | "math/nested" | "math/mixed-delimiters"
            )),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn catches_unclosed_nested_math_environment_inside_display_math() {
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            "\\[\n  \\begin{aligned}\n    x &= y\n\\]\n",
            &LintConfig::default(),
        );

        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.rule == "math/unclosed-environment"
                    && diagnostic.line == 2),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn ignores_ascii_apostrophe_inside_math_text_commands() {
        let config = LintConfig {
            prefer_prime_command: true,
            ..LintConfig::default()
        };
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            r"\( \text{Alice's note} + f'(x) + \mbox{Bob's label} \)",
            &config,
        );

        assert_eq!(
            diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.rule == "math/prime-command")
                .count(),
            1,
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn does_not_treat_text_environments_as_math() {
        let config = LintConfig {
            prefer_prime_command: true,
            ..LintConfig::default()
        };
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            "\\begin{quote}\nAlice's text.\n\\end{quote}\n",
            &config,
        );

        assert!(
            !diagnostics
                .iter()
                .any(|diagnostic| diagnostic.rule == "math/prime-command"),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn ignores_math_and_environment_syntax_inside_verbatim_blocks() {
        let config = LintConfig {
            prefer_prime_command: true,
            ..LintConfig::default()
        };
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            "\\begin{verbatim}\n\
             $f'(x)$ and \\begin{proof}\n\
             \\end{verbatim}\n\
             \\begin{lstlisting}\n\
             $$y$$ and \\end{theorem}\n\
             \\end{lstlisting}\n",
            &config,
        );

        assert!(
            !diagnostics.iter().any(|diagnostic| matches!(
                diagnostic.rule,
                "math/inline-dollar"
                    | "math/display-dollar"
                    | "math/prime-command"
                    | "env/mismatch"
                    | "env/unclosed"
                    | "env/unmatched-end"
            )),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn ignores_math_and_environment_syntax_inside_inline_verbatim() {
        let config = LintConfig {
            prefer_prime_command: true,
            ..LintConfig::default()
        };
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            r"\verb|$f'(x)$ \begin{proof}| and \lstinline!\end{theorem} $$x$$! and \mintinline{tex}|\[x'\]|",
            &config,
        );

        assert!(
            !diagnostics.iter().any(|diagnostic| matches!(
                diagnostic.rule,
                "math/inline-dollar"
                    | "math/display-dollar"
                    | "math/prime-command"
                    | "env/mismatch"
                    | "env/unclosed"
                    | "env/unmatched-end"
            )),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn inline_verbatim_percent_does_not_hide_later_lintable_text() {
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            r"Literal \verb|% not a comment| then $x$.",
            &LintConfig::default(),
        );

        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.rule == "math/inline-dollar"),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn suppression_comments_can_target_specific_rules() {
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            "% tekai-ignore-next-line math/inline-dollar\n\
             Text $x$ and $$y$$.\n",
            &LintConfig::default(),
        );

        assert!(
            !diagnostics
                .iter()
                .any(|diagnostic| diagnostic.rule == "math/inline-dollar"),
            "{diagnostics:#?}"
        );
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.rule == "math/display-dollar"),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn suppression_comments_without_rules_suppress_the_target_line() {
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            "Text $x$ and $$y$$. % tekai-ignore-line\n",
            &LintConfig::default(),
        );

        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn suppression_comments_are_ignored_inside_inline_verbatim() {
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            r"\verb|% tekai-ignore-line| then $x$.",
            &LintConfig::default(),
        );

        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.rule == "math/inline-dollar"),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn rule_levels_can_disable_promote_and_downgrade_diagnostics() {
        let config = LintConfig {
            rule_levels: HashMap::from([
                ("math/inline-dollar".to_string(), RuleLevel::Off),
                ("math/display-dollar".to_string(), RuleLevel::Error),
                ("env/unclosed".to_string(), RuleLevel::Warning),
            ]),
            ..LintConfig::default()
        };
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            "\\begin{proof}\nText $x$ and $$y$$.\n",
            &config,
        );

        assert!(
            !diagnostics
                .iter()
                .any(|diagnostic| diagnostic.rule == "math/inline-dollar"),
            "{diagnostics:#?}"
        );
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.rule == "math/display-dollar"
                    && diagnostic.severity == Severity::Error),
            "{diagnostics:#?}"
        );
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.rule == "env/unclosed"
                    && diagnostic.severity == Severity::Warning),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn allows_nested_math_environments() {
        let config = LintConfig {
            prefer_prime_command: true,
            ..LintConfig::default()
        };
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            "\\begin{equation}\n\\begin{split}\n  f'(x) &= x\n\\end{split}\n\\end{equation}\n",
            &config,
        );

        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.rule == "math/prime-command"),
            "{diagnostics:#?}"
        );
        assert!(
            !diagnostics
                .iter()
                .any(|diagnostic| diagnostic.rule == "math/nested"
                    || diagnostic.rule == "math/mixed-delimiters"),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn checks_left_right_delimiter_pairs_inside_math() {
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            r"\[ \left( x + \left\langle y \right\rangle \right) \]",
            &LintConfig::default(),
        );

        assert!(
            !diagnostics
                .iter()
                .any(|diagnostic| diagnostic.rule == "math/left-right"),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn catches_mismatched_left_right_delimiters() {
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            r"\( \left( x \right] \)",
            &LintConfig::default(),
        );

        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.rule == "math/left-right"
                    && diagnostic.message.contains("\\right]")),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn catches_unmatched_right_delimiter() {
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            r"\( x \right) \)",
            &LintConfig::default(),
        );

        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.rule == "math/left-right"
                    && diagnostic.message.contains("no matching \\left")),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn catches_unclosed_left_delimiter_at_math_close() {
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            "\\begin{equation}\n  \\left( x\n\\end{equation}\n",
            &LintConfig::default(),
        );

        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.rule == "math/left-right"
                    && diagnostic.line == 2
                    && diagnostic.message.contains("has no matching \\right")),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn catches_environment_mismatch_and_indent() {
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            "\\begin{proof}\n\\begin{align}\n  x &= y\n\\end{proof}\n",
            &LintConfig::default(),
        );
        assert!(diagnostics.iter().any(|d| d.rule == "indent/size"));
        assert!(diagnostics.iter().any(|d| d.rule == "env/mismatch"));
    }

    #[test]
    fn environment_stack_check_can_be_disabled_without_disabling_indentation() {
        let config = LintConfig {
            check_environment_stack: false,
            ..LintConfig::default()
        };
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            "\\begin{proof}\nBad indent.\n\\end{quote}\n",
            &config,
        );

        assert!(
            !diagnostics.iter().any(|diagnostic| matches!(
                diagnostic.rule,
                "env/mismatch" | "env/unclosed" | "env/unmatched-end"
            )),
            "{diagnostics:#?}"
        );
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.rule == "indent/size"),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn ignores_escaped_dollars_and_comments() {
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            r"Cost is \$5. % $not math$",
            &LintConfig::default(),
        );
        assert!(diagnostics.is_empty());
    }

    #[test]
    fn latex_line_break_spacing_is_not_a_display_math_opener() {
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            "First line\\\\[0.5em]\nSecond line\\\\[-1pt]\n",
            &LintConfig::default(),
        );

        assert!(
            !diagnostics
                .iter()
                .any(|diagnostic| diagnostic.rule.starts_with("math/")),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn hard_wrap_policy_checks_prose_with_its_own_rule() {
        let config = LintConfig {
            max_line_length: Some(24),
            prose_wrap: Some(ProseWrap::Hard),
            ..LintConfig::default()
        };
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            "This prose line is intentionally longer than the configured width.\n\\newcommand{\\averylongcommandname}{value}\n",
            &config,
        );

        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| { diagnostic.rule == "prose/wrap" && diagnostic.line == 1 })
        );
        assert!(
            !diagnostics
                .iter()
                .any(|diagnostic| { diagnostic.rule == "line/length" && diagnostic.line == 1 })
        );
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| { diagnostic.rule == "line/length" && diagnostic.line == 2 })
        );
    }

    #[test]
    fn unwrapped_policy_checks_continuation_lines_not_line_length() {
        let config = LintConfig {
            max_line_length: Some(20),
            prose_wrap: Some(ProseWrap::Unwrapped),
            ..LintConfig::default()
        };
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            "First prose line\ncontinues on this line.\n\nA separate paragraph can be arbitrarily long in unwrapped mode without a line-length warning.\n\\begin{itemize}\n  \\item Item prose starts here\n    and continues here.\n\\end{itemize}\n",
            &config,
        );

        let wrap_lines = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.rule == "prose/wrap")
            .map(|diagnostic| diagnostic.line)
            .collect::<Vec<_>>();
        assert_eq!(wrap_lines, vec![2, 7], "{diagnostics:#?}");
        assert!(
            !diagnostics
                .iter()
                .any(|diagnostic| { diagnostic.rule == "line/length" && diagnostic.line == 4 })
        );
    }

    #[test]
    fn unwrapped_policy_respects_paragraph_and_structural_boundaries() {
        let config = LintConfig {
            prose_wrap: Some(ProseWrap::Unwrapped),
            ..LintConfig::default()
        };
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            "First paragraph ends here.\\par\nSecond paragraph.\n% source comment boundary\nThird paragraph.\n\\section{Heading}\nFourth paragraph.\n\\[\n  x = y\n\\]\nFifth paragraph.\n\\begin{verbatim}\nliteral prose-looking lines\nremain untouched\n\\end{verbatim}\nSixth paragraph.\n",
            &config,
        );

        assert!(
            !diagnostics
                .iter()
                .any(|diagnostic| diagnostic.rule == "prose/wrap"),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn unwrapped_policy_ignores_multiline_command_arguments_and_option_blocks() {
        let config = LintConfig {
            prose_wrap: Some(ProseWrap::Unwrapped),
            ..LintConfig::default()
        };
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            "\\authors{%\n  Alice Example\\\\\n  Bob Example\n}\n\\begin{tikzpicture}[\n  font=\\small,\n  enhanced,\n]\n\\end{tikzpicture}\n",
            &config,
        );

        assert!(
            !diagnostics
                .iter()
                .any(|diagnostic| diagnostic.rule == "prose/wrap"),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn prose_wrap_policy_is_unwrapped_by_default() {
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            "This prose paragraph\nuses two source lines.\n",
            &LintConfig::default(),
        );

        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.rule == "prose/wrap" && diagnostic.line == 2),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn default_config_accepts_tabs_paren_math_and_unlimited_line_lengths() {
        let config = LintConfig::default();
        assert_eq!(config.indent_size, 4);
        assert_eq!(config.indent_style, IndentStyle::Tabs);
        assert!(config.prefer_paren_inline_math);
        assert_eq!(config.max_line_length, None);
        assert_eq!(config.prose_wrap, Some(ProseWrap::Unwrapped));

        let source = format!(
            "\\begin{{proof}}\n\tProse with \\(x\\) {}.\n\\end{{proof}}\n\\newcommand{{\\longvalue}}{{{}}}\n",
            "word ".repeat(100),
            "x".repeat(500),
        );
        let diagnostics = lint_source(Path::new("sample.tex"), &source, &config);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn tab_indentation_accepts_one_tab_per_environment_level() {
        let config = LintConfig {
            indent_style: IndentStyle::Tabs,
            ..LintConfig::default()
        };
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            "\\begin{itemize}\n\t\\item First\n\t\\begin{enumerate}\n\t\t\\item Nested\n\t\\end{enumerate}\n\\end{itemize}\n",
            &config,
        );

        assert!(
            !diagnostics.iter().any(|diagnostic| matches!(
                diagnostic.rule,
                "indent/spaces" | "indent/tabs" | "indent/size"
            )),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn twocolumn_indents_the_title_block_and_nested_environments() {
        let path = Path::new("paper.tex");
        let source = concat!(
            "\\twocolumn[\n",
            "\\icmltitle{Title}\n\n",
            "\\begin{icmlauthorlist}\n",
            "\t\\icmlauthor{Author}{uw}\n",
            "\\end{icmlauthorlist}\n\n",
            "\\vskip 0.3in\n",
            "\t]\n",
            "\\section{Introduction}\n",
        );
        let expected = concat!(
            "\\twocolumn[\n",
            "\t\\icmltitle{Title}\n\n",
            "\t\\begin{icmlauthorlist}\n",
            "\t\t\\icmlauthor{Author}{uw}\n",
            "\t\\end{icmlauthorlist}\n\n",
            "\t\\vskip 0.3in\n",
            "]\n",
            "\\section{Introduction}\n",
        );
        for (style, unit) in [(IndentStyle::Tabs, "\t"), (IndentStyle::Spaces, "  ")] {
            let config = LintConfig {
                indent_style: style,
                indent_size: 2,
                ..LintConfig::default()
            };
            let source = source.replace('\t', unit);
            let diagnostics = lint_source(path, &source, &config);
            let lines = diagnostics
                .iter()
                .filter(|d| d.rule == "indent/size")
                .map(|d| d.line)
                .collect::<Vec<_>>();
            assert_eq!(lines, [2, 4, 5, 6, 8, 9]);
            let (fixed, edits) = fix_source(path, &source, &config);
            assert_eq!(edits, lines.len());
            assert_eq!(fixed, expected.replace('\t', unit));
            assert!(lint_source(path, &fixed, &config).is_empty());
            assert_eq!(fix_source(path, &fixed, &config).1, 0);
        }
    }

    #[test]
    fn multiline_brackets_nest_with_or_without_a_command() {
        let path = Path::new("paper.tex");
        let config = LintConfig::default();
        let cases = [
            (
                "\\usepackage[\ncolorlinks,\nbookmarks\n]{hyperref}\n",
                "\\usepackage[\n\tcolorlinks,\n\tbookmarks\n]{hyperref}\n",
            ),
            (
                "[\n\\custom[\nfirst value,\nsecond value\n] ]\n",
                "[\n\t\\custom[\n\t\tfirst value,\n\t\tsecond value\n] ]\n",
            ),
            ("[a\nb]\nc\n", "[a\n\tb]\nc\n"),
            ("[\n[\nx\n]\n", "[\n[\n\tx\n]\n"),
            ("\\setup{[\nx\n\t]}\n", "\\setup{[\n\tx\n]}\n"),
        ];
        for (source, expected) in cases {
            let (fixed, _) = fix_source(path, source, &config);
            assert_eq!(fixed, expected, "{source:?}");
            assert_eq!(fix_source(path, &fixed, &config).1, 0);
        }
    }

    #[test]
    fn multiline_brackets_respect_groups_math_and_surrounding_indentation() {
        let source = concat!(
            "\\twocolumn[Short title]\n",
            "\\begin{center}\n",
            "\t\\twocolumn [ % ]\n",
            "\t\t\\title{A ] in braces} % ]\n",
            "\t\tText \\verb|]|\n",
            "\t\t\\begin{verbatim}\n",
            "] [\n",
            "\t\t\\end{verbatim}\n",
            "\t\t\\includegraphics[width=1in]{logo}\n",
            "\t\t\\[\n",
            "\t\t\tx = y\n",
            "\t\t\\]\n",
            "\t\t\\vskip 0.3in\n",
            "\t]\n",
            "\\end{center}\n",
            "\\twocolumn\n",
            "Ordinary text [\n",
            "\\section{Next}\n",
        );
        let diagnostics = lint_source(Path::new("paper.tex"), source, &LintConfig::default());
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn brace_continuations_accept_tabs_and_spaces() {
        let cases = [
            "\\hypersetup{\n\tcolorlinks=true,\n\tpdfborder={0 0 0}\n}\n",
            "\\setup{\n\tnested={\n\t\tvalue\n\t},\n\tother=true\n}\n",
            "\\setup{{\n\t\tvalue\n}}\n",
            "\\newcommand{\\example}[1]{%\nUnindented body #1.\n}\n",
            "\\begin{theorem}\n\t\\textbf{\n\t\tClaim.\n\t}\n\\end{theorem}\n",
            "\\wrapper{\n\t\\begin{itemize}\n\t\t\\item Nested\n\t\\end{itemize}\n}\n",
            "\\setup{\n\t\\verb|}| \\{ literal \\} % }\n\t% }\n\t\n\tvalue\n}\n",
            "\\wrapper{\n\t\\begin{verbatim}\n{{{ literal }\n\t\\end{verbatim}\n\tvalue\n}\n",
            "\\[\n\t\\frac{\n\t\ta + b\n\t}{\n\t\tc + d\n\t}\n\\]\n",
            "\\wrapper{\n\t\\[\n\t\tx = y\n\t\\]\n}\n",
        ];
        for (style, size) in [
            (IndentStyle::Spaces, 2),
            (IndentStyle::Spaces, 4),
            (IndentStyle::Tabs, 1),
            (IndentStyle::Tabs, 2),
            (IndentStyle::Tabs, 4),
        ] {
            let config = LintConfig {
                indent_style: style,
                indent_size: size,
                ..LintConfig::default()
            };
            for case in cases {
                let source = match style {
                    IndentStyle::Spaces => case.replace('\t', &" ".repeat(size)),
                    IndentStyle::Tabs => case.to_string(),
                };
                let diagnostics = lint_source(Path::new("sample.tex"), &source, &config);
                assert!(
                    diagnostics.is_empty(),
                    "{style:?}/{size} {source:?}\n{diagnostics:#?}"
                );
            }
        }
    }

    #[test]
    fn brace_continuations_still_reject_wrong_indentation() {
        let config = LintConfig {
            indent_size: 2,
            indent_style: IndentStyle::Spaces,
            ..LintConfig::default()
        };
        let cases: &[(&str, &[(usize, usize)])] = &[
            (
                "\\setup{\n    too deep\n  }\n  outside\n",
                &[(2, 2), (3, 0), (4, 0)],
            ),
            (
                "\\begin{theorem}\n  \\textbf{\nClaim.\n  }\n\\end{theorem}\n",
                &[(3, 2)],
            ),
            ("\\setup{\n   partial level\n}\n", &[(2, 2)]),
            ("\\command{balanced}\n  outside\n", &[(2, 0)]),
            ("\\{ % {\n  outside\n", &[(2, 0)]),
            ("\\verb|{|\n  outside\n", &[(2, 0)]),
            (
                "\\begin{verbatim}\n{\n\\end{verbatim}\n  outside\n",
                &[(4, 0)],
            ),
        ];
        for (source, expected) in cases {
            let diagnostics = lint_source(Path::new("sample.tex"), source, &config);
            let actual = diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.rule == "indent/size")
                .map(|diagnostic| {
                    (
                        diagnostic.line,
                        expected_indentation_units(&diagnostic.message).unwrap(),
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(&actual, expected, "{source:?}\n{diagnostics:#?}");
        }
    }

    #[test]
    fn tab_indentation_rejects_leading_spaces_and_wrong_depth() {
        let config = LintConfig {
            indent_style: IndentStyle::Tabs,
            ..LintConfig::default()
        };
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            "\\begin{itemize}\n    \\item Spaces\n\t\t\\item Too deep\n\\end{itemize}\n",
            &config,
        );

        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| { diagnostic.rule == "indent/spaces" && diagnostic.line == 2 })
        );
        assert!(
            !diagnostics
                .iter()
                .any(|diagnostic| { diagnostic.rule == "indent/size" && diagnostic.line == 2 })
        );
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| { diagnostic.rule == "indent/size" && diagnostic.line == 3 })
        );
    }

    #[test]
    fn tab_indentation_rejects_tabs_outside_the_leading_prefix() {
        let config = LintConfig {
            indent_style: IndentStyle::Tabs,
            ..LintConfig::default()
        };
        let diagnostics = lint_source(
            Path::new("sample.tex"),
            "Text\twith an internal tab.\n",
            &config,
        );

        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| { diagnostic.rule == "indent/tabs" && diagnostic.column == 5 })
        );
    }
}
