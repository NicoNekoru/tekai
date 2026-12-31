//! The event stream behind the editor integrations.
mod common;

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use serde_json::Value;

const SOURCE: &str = "\\documentclass{article}\n\\begin{document}\n\\section{One}\\label{one}\nSee \\ref{one}. Marker.\n\\end{document}\n";

/// Keep TeX busy for a second or more, so that a file changed just after a build
/// starts is noticed before that build ends. The default suits an unoptimized
/// engine. Set `TEKAI_TEST_STALL_STEPS` higher when testing an optimized one.
fn stall() -> String {
    let steps = std::env::var("TEKAI_TEST_STALL_STEPS").unwrap_or_else(|_| "600000".into());
    format!("\\newcount\\n\\loop\\advance\\n by1\\ifnum\\n<{steps}\\repeat")
}

struct Watch {
    root: PathBuf,
    child: Child,
    events: Receiver<Value>,
}

impl Watch {
    fn start(source: &str, args: &[&str]) -> Self {
        let root = common::unique_temp_dir("tekai-cli-watch")
            .canonicalize()
            .unwrap();
        fs::write(root.join("main.tex"), source).unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_tekai"))
            .current_dir(&root)
            .args(["watch", "main.tex", "--report-json"])
            .args(args)
            .env("TEKAI_TEXMF_MODE", "bundled")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let (sender, events) = channel();
        std::thread::spawn(move || {
            for line in output.lines().map_while(Result::ok) {
                let event = serde_json::from_str(&line)
                    .unwrap_or_else(|error| panic!("stdout must be JSON lines: {error}: {line}"));
                if sender.send(event).is_err() {
                    break;
                }
            }
        });
        let watch = Self {
            root,
            child,
            events,
        };
        assert_eq!(watch.next()["event"], "watching");
        watch
    }

    fn next(&self) -> Value {
        self.events
            .recv_timeout(Duration::from_secs(120))
            .expect("watch stopped sending events")
    }

    /// Some systems report a change late, or twice, and tekai then confirms that
    /// nothing is new. Let that pass so the next event answers the next change.
    fn settle(&self) {
        while self
            .events
            .recv_timeout(Duration::from_millis(1_000))
            .is_ok()
        {}
    }

    fn save(&self, source: &str) {
        self.settle();
        fs::write(self.root.join("main.tex"), source).unwrap();
    }

    /// The result that settles the latest change, skipping superseded builds.
    fn built(&self) -> Value {
        loop {
            let event = self.next();
            if event["event"] == "build_finished" && event["superseded"] == false {
                return event;
            }
        }
    }

    fn pdf(&self) -> PathBuf {
        self.root.join("build/main.pdf")
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn complete(pdf: &[u8]) -> bool {
    pdf.starts_with(b"%PDF-")
        && pdf[pdf.len().saturating_sub(64)..]
            .windows(5)
            .any(|part| part == b"%%EOF")
}

#[test]
fn exact_watch_reports_each_result_and_keeps_the_last_good_pdf() {
    let watch = Watch::start(SOURCE, &["--no-lint"]);
    let started = watch.next();
    assert_eq!(started["event"], "build_started");
    assert_eq!(started["kind"], "exact");
    let first = watch.built();
    assert_eq!(first["ok"], true, "{first:#}");
    assert_eq!(first["kind"], "exact");
    assert_eq!(first["pdf_path"], watch.pdf().display().to_string());
    assert!(first["elapsed_ms"].is_number());
    let good = fs::read(watch.pdf()).unwrap();
    assert!(complete(&good));

    watch.save(&SOURCE.replace("Marker", "\\UndefinedTekaiCommand"));
    let failed = watch.built();
    assert_eq!(failed["ok"], false, "{failed:#}");
    let error = failed["error"].as_str().unwrap();
    assert!(
        error.contains("main.tex:4: Undefined control sequence"),
        "{error}"
    );
    assert_eq!(
        fs::read(watch.pdf()).unwrap(),
        good,
        "a reader keeps its page"
    );
    assert!(!watch.root.join("build/main.pdf.partial").exists());

    watch.save(&SOURCE.replace("Marker", "Corrected"));
    let corrected = watch.built();
    assert_eq!(corrected["ok"], true, "{corrected:#}");
    assert_eq!(corrected["tex_runs"], 1, "{corrected:#}");
    let pdf = fs::read(watch.pdf()).unwrap();
    assert!(complete(&pdf) && pdf != good);
}

#[test]
fn a_change_during_a_build_is_superseded_and_rebuilt() {
    let slow = SOURCE.replace("Marker", &format!("{} First", stall()));
    let watch = Watch::start(&slow, &["--no-lint"]);
    assert_eq!(watch.built()["ok"], true);
    watch.save(&slow.replace("First", "Second"));
    while watch.next()["event"] != "build_started" {}
    // An editor's swap file changes the watched directory and nothing else.
    std::thread::sleep(Duration::from_millis(50));
    fs::write(watch.root.join(".main.tex.swp"), "").unwrap();
    let superseded = watch.next();
    assert_eq!(superseded["event"], "build_finished");
    assert_eq!(superseded["superseded"], true, "{superseded:#}");
    assert!(complete(&fs::read(watch.pdf()).unwrap()));
    let settled = watch.built();
    assert_eq!(settled["ok"], true, "{settled:#}");
    assert_eq!(settled["tex_runs"], 1, "{settled:#}");
}

#[test]
fn an_error_in_a_half_replaced_source_is_not_reported_as_the_authors() {
    let slow = SOURCE.replace("Marker", &format!("{} \\input{{late}}", stall()));
    let watch = Watch::start(&slow, &["--no-lint"]);
    let late = watch.root.join("late.tex");
    assert_eq!(watch.built()["ok"], false, "late.tex does not exist yet");
    watch.settle();
    fs::write(&late, "Good.").unwrap();
    assert_eq!(watch.built()["ok"], true);

    watch.save(&slow.replace("One", "Two"));
    while watch.next()["event"] != "build_started" {}
    std::thread::sleep(Duration::from_millis(50));
    fs::write(&late, "\\UndefinedTekaiCommand").unwrap();
    let mixture = watch.next();
    assert_eq!(mixture["event"], "build_finished");
    assert_eq!(mixture["superseded"], true, "{mixture:#}");
    // The same text is the author's error once a build has read all of it.
    let settled = watch.built();
    assert_eq!(settled["ok"], false, "{settled:#}");
    assert!(
        settled["error"].as_str().unwrap().contains("late.tex:1:"),
        "{settled:#}"
    );
}

#[test]
fn preview_and_lint_events_describe_what_the_reader_would_see() {
    let watch = Watch::start(
        &SOURCE.replace("Marker", "Inline $x$"),
        &["--preview", "--allow-warnings"],
    );
    let lint = watch.next();
    assert_eq!(lint["event"], "lint_finished");
    assert_eq!(lint["ok"], true);
    assert_eq!(lint["warning_count"], 2, "{lint:#}");
    assert_eq!(lint["diagnostics"][0]["rule"], "math/inline-dollar");
    assert_eq!(watch.built()["kind"], "preview");
    let prewarm = watch.built();
    assert_eq!(prewarm["kind"], "prewarm");
    assert_ne!(prewarm["pdf_path"], watch.pdf().display().to_string());
    watch.save(&SOURCE.replace("Marker", "Edited"));
    let fragment = watch.built();
    assert_eq!(fragment["kind"], "fragment", "{fragment:#}");
}

/// Each build can add folders to watch. That must not lose the author's saves.
#[test]
fn a_save_right_after_a_build_is_never_lost() {
    let watch = Watch::start(SOURCE, &["--no-lint"]);
    assert_eq!(watch.built()["ok"], true);
    for word in ["Second", "Third"] {
        fs::write(
            watch.root.join("main.tex"),
            SOURCE.replace("Marker", &format!("{word} \\typeout{{typeset {word}}}")),
        )
        .unwrap();
        let log = watch.root.join("build/main.log");
        while !String::from_utf8_lossy(&fs::read(&log).unwrap_or_default())
            .contains(&format!("typeset {word}"))
        {
            watch.next();
        }
    }
}
