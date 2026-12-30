use super::unique_temp_dir;

use std::fs;
use std::path::Path;

use tekai::compiler::{BibMode, BuildOptions, DraftPrepass, Engine, Runner, build};

const SILENT_GENERATED_CHANGE_DOC: &str = r#"\documentclass{article}
\newwrite\stageout
\newcommand{\stagevalue}{0}
\IfFileExists{\jobname.stage}{\input{\jobname.stage}}{}
\begin{document}
Stage \stagevalue.
\ifnum\stagevalue=0
  \typeout{Rerun to get generated stage}
  \immediate\openout\stageout=\jobname.stage
  \immediate\write\stageout{\gdef\string\stagevalue{1}}
  \immediate\closeout\stageout
\else
  \immediate\openout\stageout=\jobname.stage
  \immediate\write\stageout{\gdef\string\stagevalue{2}}
  \immediate\closeout\stageout
\fi
\end{document}
"#;

const STALE_DRAFT_FILE_CHANGE_DOC: &str = r#"\documentclass{article}
\usepackage{graphicx}
\AtEndDocument{%
  \ifnum\pdfdraftmode=1
    \PackageWarningNoLine{rerunfilecheck}{File "main.out" has changed}%
  \fi
}
\begin{document}
See Figure~\ref{fig:box}.
\begin{figure}
\includegraphics[width=1cm]{example-image}
\caption{Box}\label{fig:box}
\end{figure}
\end{document}
"#;

const CHANGED_STANDARD_SIDECAR_DOC: &str = r#"\documentclass{article}
\usepackage{graphicx}
\newcommand{\backref}[1]{#1}
\newwrite\sidecar
\AtEndDocument{%
  \PackageWarningNoLine{rerunfilecheck}{File `main.out' has changed}%
}
\begin{document}
See Figure~\ref{fig:box}.
\begin{figure}
\includegraphics[width=1cm]{figure}
\caption{Box}\label{fig:box}
\end{figure}
\makeatletter
\ifGin@draft
  \immediate\openout\sidecar=\jobname.out
  \immediate\write\sidecar{draft-sidecar}
  \immediate\closeout\sidecar
\else
  \immediate\openout\sidecar=\jobname.out
  \immediate\write\sidecar{final-sidecar}
  \immediate\closeout\sidecar
\fi
\makeatother
\end{document}
"#;

#[test]
fn direct_runner_tracks_generated_output_changes_even_when_log_is_silent() {
    let _test_guard = super::lock();
    let _environment = super::compiler_cache::bundled_environment();

    let root = unique_temp_dir("tekai-convergence-test");
    let main = root.join("main.tex");
    let out_dir = root.join("out");
    fs::write(&main, SILENT_GENERATED_CHANGE_DOC).expect("failed to write test document");

    let first = build(&options(&main, &out_dir)).expect("initial build failed");
    let log = fs::read_to_string(out_dir.join("main.log")).unwrap();
    assert_eq!(first.tex_runs, 3, "{first:#?}\n{log}");
    assert!(!first.skipped, "{first:#?}");

    // This stage file is generated and read back by TeX. Without consumed-byte
    // receipts, a successful settled build must not publish a fresh cache.
    let rebuilt = build(&options(&main, &out_dir)).expect("settled rebuild failed");
    assert!(!rebuilt.skipped, "{rebuilt:#?}");
    assert_eq!(rebuilt.tex_runs, 1, "{rebuilt:#?}");
    assert!(!out_dir.join(".tekai-main.state.json").exists());
    assert_eq!(
        fs::read_to_string(out_dir.join("main.stage")).unwrap(),
        "\\gdef \\stagevalue{2}\n"
    );
    assert!(out_dir.join("main.pdf").is_file());

    let _ = fs::remove_dir_all(root);
}

#[test]
fn direct_runner_promotes_after_stale_file_change_warning_without_standard_file_changes() {
    let _test_guard = super::lock();
    if !command_available("pdflatex") || !tex_file_available("example-image.pdf") {
        eprintln!(
            "skipping stale file-change convergence test; pdflatex or example-image is unavailable"
        );
        return;
    }

    let root = unique_temp_dir("tekai-stale-file-change-test");
    let main = root.join("main.tex");
    let out_dir = root.join("out");
    fs::write(&main, STALE_DRAFT_FILE_CHANGE_DOC).expect("failed to write test document");

    let first = build(&BuildOptions {
        draft_prepass: DraftPrepass::Auto,
        max_runs: 4,
        ..options(&main, &out_dir)
    })
    .expect("stale file-change warning should settle within the promoted PDF pass");

    assert_eq!(first.tex_runs, 2, "{first:#?}");
    assert_eq!(first.draft_tex_runs, 1, "{first:#?}");
    assert_eq!(first.final_tex_runs, 1, "{first:#?}");
    assert_eq!(first.pdf_tex_runs, 1, "{first:#?}");
    assert_eq!(first.passes.len(), 2, "{first:#?}");
    assert!(first.passes[0].draft, "{first:#?}");
    assert!(!first.passes[1].draft, "{first:#?}");
    assert!(first.passes[1].pdf_output, "{first:#?}");
    assert!(
        first.passes[0]
            .rerun_reasons
            .iter()
            .any(|reason| reason == "file-changed"),
        "{first:#?}"
    );
    assert!(out_dir.join("main.pdf").exists());

    let _ = fs::remove_dir_all(root);
}

#[test]
fn direct_runner_reruns_when_promoted_pdf_changes_standard_sidecars() {
    let _test_guard = super::lock();
    let _environment = super::compiler_cache::bundled_environment();

    let root = unique_temp_dir("tekai-changed-standard-sidecar-test");
    let main = root.join("main.tex");
    let out_dir = root.join("out");
    fs::write(&main, CHANGED_STANDARD_SIDECAR_DOC).expect("failed to write test document");
    fs::write(root.join("figure.png"), super::RED_PIXEL).unwrap();

    let first = build(&BuildOptions {
        draft_prepass: DraftPrepass::Auto,
        max_runs: 4,
        ..options(&main, &out_dir)
    })
    .expect("changed standard sidecar should force one settling final pass");

    assert_eq!(first.tex_runs, 3, "{first:#?}");
    assert_eq!(first.draft_tex_runs, 1, "{first:#?}");
    assert_eq!(first.final_tex_runs, 2, "{first:#?}");
    assert_eq!(first.pdf_tex_runs, 1, "{first:#?}");
    assert_eq!(first.passes.len(), 3, "{first:#?}");
    assert!(first.passes[0].draft, "{first:#?}");
    assert!(!first.passes[1].draft, "{first:#?}");
    assert!(!first.passes[1].pdf_output, "{first:#?}");
    assert!(!first.passes[2].draft, "{first:#?}");
    assert!(first.passes[2].pdf_output, "{first:#?}");
    assert!(first.passes[1].preamble_format_used, "{first:#?}");
    assert!(first.passes[1].preamble_format_built, "{first:#?}");
    assert!(first.passes[2].preamble_format_used, "{first:#?}");
    assert!(!first.passes[2].preamble_format_built, "{first:#?}");
    assert!(
        first.passes[1]
            .rerun_reasons
            .iter()
            .any(|reason| reason == "file-changed"),
        "{first:#?}"
    );
    assert_eq!(
        fs::read_to_string(out_dir.join("main.out")).expect("failed to read standard sidecar"),
        "final-sidecar\n"
    );
    assert!(out_dir.join("main.pdf").exists());

    let _ = fs::remove_dir_all(root);
}

/// The body reports what the previous pass left in the aux file, as counter
/// totals and TikZ positions do. LaTeX says nothing when it changes.
fn aux_feedback_document(value: &str) -> String {
    format!(
        r"\documentclass{{article}}
\begin{{document}}
\makeatletter
\typeout{{typeset: \ifx\kept\undefined nothing\else\kept\fi}}
\immediate\write\@auxout{{\gdef\string\kept{{{value}}}}}
Words.
\end{{document}}
"
    )
}

fn assert_logged(out_dir: &Path, expected: &str) {
    let log = fs::read(out_dir.join("main.log")).unwrap();
    assert!(
        String::from_utf8_lossy(&log)
            .lines()
            .any(|line| line == expected),
        "expected {expected:?} in the log"
    );
}

#[test]
fn a_silent_change_in_the_aux_file_reaches_the_pdf() {
    let _test_guard = super::lock();
    let _environment = super::compiler_cache::bundled_environment();
    let root = unique_temp_dir("tekai-silent-aux-change");
    let (main, out_dir) = (root.join("main.tex"), root.join("out"));

    fs::write(&main, aux_feedback_document("one")).unwrap();
    build(&options(&main, &out_dir)).unwrap();
    assert_logged(&out_dir, "typeset: one");

    fs::write(&main, aux_feedback_document("two")).unwrap();
    let changed = build(&options(&main, &out_dir)).unwrap();
    assert_logged(&out_dir, "typeset: two");
    assert_eq!(changed.tex_runs, 2, "{changed:#?}");

    let edited = aux_feedback_document("two").replace("Words.", "Other words.");
    fs::write(&main, edited).unwrap();
    let body_edit = build(&options(&main, &out_dir)).unwrap();
    assert_eq!(body_edit.tex_runs, 1, "{body_edit:#?}");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn moved_pages_are_followed_even_when_a_duplicate_label_hides_the_warning() {
    let _test_guard = super::lock();
    let _environment = super::compiler_cache::bundled_environment();
    let root = unique_temp_dir("tekai-duplicate-label");
    let (main, out_dir) = (root.join("main.tex"), root.join("out"));
    let document = |before: &str| {
        format!(
            "\\documentclass{{article}}\n\\begin{{document}}\n\\label{{twice}}\\label{{twice}}\n\
             \\typeout{{typeset: \\pageref{{target}}}}{before}\n\\label{{target}}Here.\n\\end{{document}}\n"
        )
    };

    fs::write(&main, document("Start.")).unwrap();
    build(&options(&main, &out_dir)).unwrap();
    fs::write(&main, document("Start.\\newpage")).unwrap();
    build(&options(&main, &out_dir)).unwrap();

    let aux = fs::read_to_string(out_dir.join("main.aux")).unwrap();
    assert!(aux.contains("\\newlabel{target}{{}{2}"), "{aux}");
    let log = String::from_utf8_lossy(&fs::read(out_dir.join("main.log")).unwrap()).to_string();
    assert!(!log.contains("Label(s) may have changed"));
    assert!(log.contains("multiply"), "the duplicate label is reported");
    let shown = log
        .lines()
        .skip_while(|line| !line.starts_with("typeset: "))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(shown.contains("{2}") || shown.contains(" 2"), "{shown}");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_document_that_never_repeats_itself_still_finishes() {
    let _test_guard = super::lock();
    let _environment = super::compiler_cache::bundled_environment();
    let root = unique_temp_dir("tekai-restless-aux");
    let (main, out_dir) = (root.join("main.tex"), root.join("out"));
    fs::write(
        &main,
        aux_feedback_document("\\pdfuniformdeviate 100000000"),
    )
    .unwrap();
    let report = build(&options(&main, &out_dir)).unwrap();
    assert!(report.tex_runs <= 4, "{report:#?}");
    let _ = fs::remove_dir_all(root);
}

/// Leftovers of an earlier run can stop TeX before it rewrites them.
#[test]
fn references_that_no_longer_fit_the_document_do_not_block_it() {
    const HEADING: &str = r"\documentclass{article}
\newcommand\mine{X}
\begin{document}
\tableofcontents
\section{Title \protect\mine}\label{a}See \ref{a}.
\end{document}
";
    let _test_guard = super::lock();
    let _environment = super::compiler_cache::bundled_environment();
    let root = unique_temp_dir("tekai-unreadable-leftovers");
    let (main, out_dir) = (root.join("main.tex"), root.join("out"));
    fs::create_dir(&out_dir).unwrap();
    let authored = out_dir.join("notes.toc");
    let other_job = out_dir.join("other.aux");
    fs::write(&authored, "kept").unwrap();
    fs::write(&other_job, "kept").unwrap();
    fs::write(&main, HEADING).unwrap();
    build(&options(&main, &out_dir)).unwrap();
    let settled = fs::read(out_dir.join("main.aux")).unwrap();

    fs::write(&main, HEADING.replace("\\mine", "\\yours")).unwrap();
    build(&options(&main, &out_dir)).expect("the old name is only in the contents list");

    fs::write(&main, HEADING).unwrap();
    build(&options(&main, &out_dir)).unwrap();
    // A killed run leaves an aux file that ends anywhere.
    let label = b"\\newlabel";
    let cut = settled
        .windows(label.len())
        .rposition(|bytes| bytes == label)
        .unwrap();
    fs::write(out_dir.join("main.aux"), &settled[..cut + 7]).unwrap();
    fs::write(&main, HEADING.replace("See", "Read")).unwrap();
    build(&options(&main, &out_dir)).unwrap();
    assert_eq!(fs::read(out_dir.join("main.aux")).unwrap(), settled);

    let broken = HEADING.replace("\\newcommand\\mine{X}", "");
    fs::write(&main, broken).unwrap();
    let error = build(&options(&main, &out_dir)).expect_err("the source itself is wrong");
    assert!(format!("{error:#}").contains("Undefined control sequence"));
    assert!(authored.exists() && other_job.exists());
    let _ = fs::remove_dir_all(root);
}

fn options(main: &Path, out_dir: &Path) -> BuildOptions {
    BuildOptions {
        main: main.to_path_buf(),
        job_name: None,
        engine: Engine::PdfLatex,
        runner: Runner::Direct,
        bib_mode: BibMode::Auto,
        out_dir: out_dir.to_path_buf(),
        fast: false,
        draft_prepass: DraftPrepass::Never,
        once: false,
        max_runs: 8,
        force: false,
        precompile_preamble: false,
        synctex: false,
        shell_escape: false,
        external_tools: true,
        quiet: true,
        print_command: false,
    }
}

fn command_available(program: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths).any(|directory| directory.join(program).is_file())
        })
        .unwrap_or(false)
}

fn tex_file_available(name: &str) -> bool {
    std::process::Command::new("kpsewhich")
        .arg(name)
        .output()
        .map(|output| output.status.success() && !output.stdout.is_empty())
        .unwrap_or(false)
}
