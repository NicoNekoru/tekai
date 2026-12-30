//! Editors format and lint text that may not be on disk yet.
mod common;

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use serde_json::Value;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        Self(common::unique_temp_dir("tekai-cli-stdin"))
    }

    fn write(&self, name: &str, source: &str) {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, source).unwrap();
    }

    fn run(&self, args: &[&str], source: &str) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_tekai"))
            .current_dir(&self.0)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(source.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const SOURCE: &str = "\\begin{itemize}\r\n  \\item Café $x$\r\n\\end{itemize}\r\nLeft $open";

#[test]
fn format_filters_stdin_like_the_same_file_on_disk() {
    let fixture = Fixture::new();
    let source = "\\begin{itemize}\r\n  \\item Café $x$\r\n\\end{itemize}\r\n$$y$$";
    let expected = "\\begin{itemize}\r\n\t\\item Café \\(x\\)\r\n\\end{itemize}\r\n\\[y\\]";
    let output = fixture.run(&["format", "--stdin-filepath", "paper.tex"], source);
    assert_eq!(output.status.code(), Some(0), "{output:#?}");
    assert_eq!(String::from_utf8(output.stdout).unwrap(), expected);
    assert!(output.stderr.is_empty());
    assert!(
        !fixture.0.join("paper.tex").exists(),
        "the named file is only a label"
    );

    fixture.write("paper.tex", source);
    let output = fixture.run(&["format", "paper.tex", "--quiet"], "");
    assert_eq!(output.status.code(), Some(0), "{output:#?}");
    assert_eq!(
        fs::read_to_string(fixture.0.join("paper.tex")).unwrap(),
        expected
    );
    let again = fixture.run(&["format", "--stdin-filepath", "paper.tex"], expected);
    assert_eq!(String::from_utf8(again.stdout).unwrap(), expected);
}

#[test]
fn unfixable_diagnostics_are_reported_without_failing_the_filter() {
    let fixture = Fixture::new();
    let output = fixture.run(
        &["format", "--stdin-filepath", "paper.tex", "--report-json"],
        SOURCE,
    );
    assert_eq!(output.status.code(), Some(0), "{output:#?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let formatted = report["formatted"].as_str().unwrap();
    assert!(formatted.contains("\r\n\t\\item"), "{formatted:?}");
    assert!(report["fixes_applied"].as_u64().unwrap() > 0);
    assert_eq!(report["files_changed"], serde_json::json!([]));
    assert!(
        report["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["rule"] == "math/unclosed" && item["path"] == "paper.tex"),
        "{report:#}"
    );
}

#[test]
fn check_reports_needed_changes_without_printing_the_source() {
    let fixture = Fixture::new();
    let args = ["format", "--stdin-filepath", "paper.tex", "--check"];
    let output = fixture.run(&args, "Inline $x$.\n");
    assert_eq!(output.status.code(), Some(1), "{output:#?}");
    assert!(output.stdout.is_empty());
    let output = fixture.run(&args, "Inline \\(x\\).\n");
    assert_eq!(output.status.code(), Some(0), "{output:#?}");
}

#[test]
fn stdin_uses_the_nearest_project_config_from_any_directory() {
    let fixture = Fixture::new();
    fixture.write(
        "paper/tekai.toml",
        "[lint.rules]\n\"math/inline-dollar\" = \"off\"\n",
    );
    let nested = ["--stdin-filepath", "paper/sections/intro.tex"];
    let output = fixture.run(&["format", nested[0], nested[1]], "Inline $x$.\n");
    assert_eq!(output.stdout, b"Inline $x$.\n");
    let output = fixture.run(&["lint", nested[0], nested[1]], "Inline $x$.\n");
    assert_eq!(output.status.code(), Some(0), "{output:#?}");
    let output = fixture.run(
        &["lint", "--stdin-filepath", "other.tex", "--report-json"],
        "Inline $x$.\n",
    );
    assert_eq!(output.status.code(), Some(1), "{output:#?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["diagnostics"][0]["path"], "other.tex");
}

#[test]
fn unsupported_sources_pass_through_unchanged() {
    let fixture = Fixture::new();
    let source = "  \\def\\x{$y$}\n";
    let output = fixture.run(&["format", "--stdin-filepath", "style.sty"], source);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout, source.as_bytes());
    let output = fixture.run(&["format", "paper.tex", "--stdin-filepath", "a.tex"], "");
    assert_eq!(output.status.code(), Some(2), "one source at a time");
}
