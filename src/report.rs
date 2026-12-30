//! Machine-readable reports shared by the one-shot commands and live watch.
//! Editors and CI depend on these field names, so treat them as public API.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::compiler::BuildReport;
use crate::lint::{Diagnostic, Severity};

#[derive(Serialize)]
pub struct JsonBuildReport {
    pdf_path: Option<String>,
    elapsed_ms: f64,
    tex_runs: usize,
    draft_tex_runs: usize,
    final_tex_runs: usize,
    pdf_tex_runs: usize,
    passes: Vec<JsonTexPassReport>,
    bibliography_runs: usize,
    index_runs: usize,
    external_runs: usize,
    skipped: bool,
    draft_prepass_used: bool,
    aux_preflight_used: bool,
    preamble_format_used: bool,
    preamble_format_built: bool,
}

#[derive(Serialize)]
struct JsonTexPassReport {
    draft: bool,
    pdf_output: bool,
    elapsed_ms: f64,
    tex_elapsed_ms: f64,
    aux_elapsed_ms: f64,
    rerun_reasons: Vec<String>,
    aux_outputs_changed: bool,
    generated_outputs_changed: bool,
    generated_inputs_unread: bool,
    preamble_format_used: bool,
    preamble_format_built: bool,
    bibliography_runs: usize,
    index_runs: usize,
    external_runs: usize,
}

impl From<&BuildReport> for JsonBuildReport {
    fn from(report: &BuildReport) -> Self {
        Self {
            pdf_path: report
                .pdf_path
                .as_ref()
                .map(|path| path.display().to_string()),
            elapsed_ms: report.elapsed.as_secs_f64() * 1000.0,
            tex_runs: report.tex_runs,
            draft_tex_runs: report.draft_tex_runs,
            final_tex_runs: report.final_tex_runs,
            pdf_tex_runs: report.pdf_tex_runs,
            passes: report
                .passes
                .iter()
                .map(|pass| JsonTexPassReport {
                    draft: pass.draft,
                    pdf_output: pass.pdf_output,
                    elapsed_ms: pass.elapsed.as_secs_f64() * 1000.0,
                    tex_elapsed_ms: pass.tex_elapsed.as_secs_f64() * 1000.0,
                    aux_elapsed_ms: pass.aux_elapsed.as_secs_f64() * 1000.0,
                    rerun_reasons: pass.rerun_reasons.clone(),
                    aux_outputs_changed: pass.aux_outputs_changed,
                    generated_outputs_changed: pass.generated_outputs_changed,
                    generated_inputs_unread: pass.generated_inputs_unread,
                    preamble_format_used: pass.preamble_format_used,
                    preamble_format_built: pass.preamble_format_built,
                    bibliography_runs: pass.bibliography_runs,
                    index_runs: pass.index_runs,
                    external_runs: pass.external_runs,
                })
                .collect(),
            bibliography_runs: report.bibliography_runs,
            index_runs: report.index_runs,
            external_runs: report.external_runs,
            skipped: report.skipped,
            draft_prepass_used: report.draft_prepass_used,
            aux_preflight_used: report.aux_preflight_used,
            preamble_format_used: report.preamble_format_used,
            preamble_format_built: report.preamble_format_built,
        }
    }
}

#[derive(Serialize)]
pub struct JsonLintReport {
    diagnostics: Vec<JsonDiagnostic>,
    error_count: usize,
    warning_count: usize,
}

#[derive(Serialize)]
pub struct JsonFormatReport {
    pub check: bool,
    pub fixes_applied: usize,
    pub files_changed: Vec<PathBuf>,
    pub fixes_available: usize,
    pub files_would_change: Vec<PathBuf>,
    /// The complete result when the source came from standard input.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub formatted: Option<String>,
    #[serde(flatten)]
    pub lint: JsonLintReport,
}

#[derive(Serialize)]
struct JsonDiagnostic {
    path: String,
    line: usize,
    column: usize,
    severity: &'static str,
    rule: &'static str,
    message: String,
    help: Option<String>,
}

impl From<&Diagnostic> for JsonDiagnostic {
    fn from(diagnostic: &Diagnostic) -> Self {
        Self {
            path: diagnostic.path.display().to_string(),
            line: diagnostic.line,
            column: diagnostic.column,
            severity: match diagnostic.severity {
                Severity::Warning => "warning",
                Severity::Error => "error",
            },
            rule: diagnostic.rule,
            message: diagnostic.message.clone(),
            help: diagnostic.help.clone(),
        }
    }
}

impl From<&[Diagnostic]> for JsonLintReport {
    fn from(diagnostics: &[Diagnostic]) -> Self {
        Self {
            diagnostics: diagnostics.iter().map(JsonDiagnostic::from).collect(),
            error_count: diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.severity == Severity::Error)
                .count(),
            warning_count: diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.severity == Severity::Warning)
                .count(),
        }
    }
}

/// One line of `tekai watch --report-json`.
#[derive(Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub(crate) enum WatchEvent<'a> {
    /// The watcher is ready. Changes from now on are never missed.
    Watching {
        main: &'a Path,
        root: &'a Path,
    },
    LintFinished {
        ok: bool,
        /// Present when the sources or the lint configuration were unreadable.
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        #[serde(flatten)]
        lint: JsonLintReport,
    },
    BuildStarted {
        kind: BuildKind,
    },
    /// Exactly one of these follows each `build_started`.
    BuildFinished {
        kind: BuildKind,
        ok: bool,
        /// A source changed while TeX was reading it. The PDF is readable but
        /// already outdated, and another build starts right away.
        superseded: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        #[serde(flatten)]
        report: Option<JsonBuildReport>,
    },
}

/// What the PDF at `pdf_path` contains after this build.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BuildKind {
    /// The complete document, identical to `tekai build`.
    Exact,
    /// The complete document with placeholders for expensive content.
    Preview,
    /// Only the paragraphs around the latest edit.
    Fragment,
    /// Preparation. No reader should open its output.
    Prewarm,
}

/// A closed pipe means the reader is gone, which ends the watch.
pub(crate) fn emit(event: &WatchEvent<'_>) -> io::Result<()> {
    let mut line = serde_json::to_vec(event)?;
    line.push(b'\n');
    let mut output = io::stdout().lock();
    output.write_all(&line)?;
    output.flush()
}
