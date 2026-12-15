//! Typst evaluation mode (ADR 0019 F1, mode 2): command line, sandbox profile, limits and, where
//! `typst` and `sandbox-exec` exist, real runs. Synthetic fixtures only.
//!
//! Tests that need `typst` and the sandbox print a `SKIPPED` line and return when they are
//! missing; with `NIFELHEIM_REQUIRE_TYPST=1` a missing tool fails the test instead.

use std::{
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

use nifelheim_core::typst_eval::{
    EvalFile, EvalOptions, Limits, TypstEvalError, check_typst_version, eval_arguments,
    import_evaluated, is_available, parse_typst_version, sandbox_profile, supervise,
    wrapper_source,
};
use nifelheim_project::{ImportError, ProjectError};

fn available() -> bool {
    let ok = is_available(&EvalOptions::default());
    if !ok {
        assert!(
            std::env::var_os("NIFELHEIM_REQUIRE_TYPST").is_none(),
            "typst or sandbox-exec is missing and NIFELHEIM_REQUIRE_TYPST is set"
        );
        eprintln!("SKIPPED: typst and sandbox-exec are needed for this test");
    }
    ok
}

const PRELUDE: &str = "#import \"@local/nifelheim:1.0.0\": *\n";

struct Project {
    dir: tempfile::TempDir,
}

impl Project {
    fn new(files: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        for (name, body) in files {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        Self { dir }
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("root")
    }

    fn run(
        &self,
        names: &[&str],
        options: &EvalOptions,
    ) -> Result<nifelheim_core::typst_eval::EvaluatedImport, TypstEvalError> {
        let root = self.root();
        let bytes: Vec<Vec<u8>> = names
            .iter()
            .map(|n| std::fs::read(root.join(n)).unwrap())
            .collect();
        let paths: Vec<PathBuf> = names.iter().map(|n| root.join(n)).collect();
        let files: Vec<EvalFile<'_>> = names
            .iter()
            .zip(&paths)
            .zip(&bytes)
            .map(|((name, path), bytes)| EvalFile { name, path, bytes })
            .collect();
        import_evaluated(&files, &root, options)
    }
}

fn typst_code(e: TypstEvalError) -> String {
    match e {
        TypstEvalError::Import(ProjectError::Import(ImportError::Typst { code, .. })) => {
            code.to_owned()
        }
        other => other.code().to_owned(),
    }
}

// --- without a process ------------------------------------------------------------------

#[test]
fn versions_are_parsed_and_checked() {
    assert_eq!(
        parse_typst_version("typst 0.15.1 (unknown commit)"),
        Some((0, 15, 1))
    );
    assert_eq!(
        parse_typst_version("typst 0.16.0-rc1 (abc)"),
        Some((0, 16, 0))
    );
    assert_eq!(parse_typst_version("typst 1.2.3\n"), Some((1, 2, 3)));
    for bad in ["", "typst", "typst x.y.z", "typst 0.15", "hello"] {
        assert_eq!(parse_typst_version(bad), None, "{bad}");
    }
    assert!(matches!(
        check_typst_version((0, 15, 0)),
        Err(TypstEvalError::UnsupportedVersion)
    ));
    assert!(matches!(
        check_typst_version((0, 14, 9)),
        Err(TypstEvalError::UnsupportedVersion)
    ));
    assert!(!check_typst_version((0, 15, 1)).unwrap());
    assert!(check_typst_version((0, 16, 0)).unwrap());
}

#[test]
fn the_profile_denies_network_and_writes_and_limits_reads() {
    let p = sandbox_profile(
        Path::new("/proj/root"),
        Path::new("/tmp/t"),
        Path::new("/usr/bin/typst"),
    )
    .unwrap();
    assert!(p.contains("(deny network*)"));
    assert!(p.contains("(deny file-write*)"));
    assert!(p.contains("(allow file-write* (subpath \"/tmp/t\")"));
    assert!(p.contains("(deny file-read-data)"));
    assert!(p.contains("(subpath \"/proj/root\")"));
    assert!(p.contains("(literal \"/usr/bin/typst\")"));
    // Nothing of the home folder or the system configuration is readable.
    assert!(!p.contains("/Users") && !p.contains("/etc"));
    for bad in ["/a\"b", "/a\\b", "/a\nb"] {
        let r = sandbox_profile(Path::new(bad), Path::new("/t"), Path::new("/x"));
        assert!(matches!(r, Err(TypstEvalError::Input(_))), "{bad:?}");
    }
}

#[test]
fn the_command_line_has_no_inputs_no_fonts_and_private_package_folders() {
    let args: Vec<String> = eval_arguments(Path::new("/r"), Path::new("/t/p"), Path::new("/t/c"))
        .into_iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(args[0], "eval");
    assert!(args.contains(&"--ignore-system-fonts".to_owned()));
    assert!(!args.iter().any(|a| a == "--input"));
    let at = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .map(|i| args[i + 1].as_str())
    };
    assert_eq!(at("--root"), Some("/r"));
    assert_eq!(at("--package-path"), Some("/t/p"));
    assert_eq!(at("--package-cache-path"), Some("/t/c"));
    assert_eq!(at("--in"), Some("-"));
    assert_eq!(at("--creation-timestamp"), Some("0"));
    assert_eq!(at("--format"), Some("json"));
}

#[test]
fn the_wrapper_includes_root_relative_files_only() {
    let w = wrapper_source(&["a.typ", "kap/b c.typ"]).unwrap();
    assert!(w.contains("include \"/a.typ\""));
    assert!(w.contains("include \"/kap/b c.typ\""));
    assert!(w.contains("index: 1"));
    for bad in [
        "../x.typ", "/abs.typ", "a\"b.typ", "a\\b.typ", "a//b.typ", "a\nb.typ", "",
    ] {
        assert!(wrapper_source(&[bad]).is_err(), "{bad:?}");
    }
}

#[test]
fn a_missing_typst_means_unavailable() {
    let options = EvalOptions {
        typst: Some(PathBuf::from("/nonexistent/typst")),
        ..Default::default()
    };
    assert!(!is_available(&options));
    let project = Project::new(&[("root/a.typ", "A\n")]);
    let e = project.run(&["a.typ"], &options).unwrap_err();
    assert!(matches!(e, TypstEvalError::Unavailable(_)), "{e:?}");
    assert_eq!(e.code(), "eval_unavailable");
}

fn limits(timeout_ms: u64, output: usize, memory: u64) -> Limits {
    Limits {
        timeout: Duration::from_millis(timeout_ms),
        max_output_bytes: output,
        max_memory_bytes: memory,
    }
}

#[test]
fn a_supervised_process_runs_with_an_empty_environment_and_stdin() {
    let mut cmd = Command::new("/usr/bin/env");
    cmd.arg("-0");
    // The environment is cleared: nothing of ours (PATH, HOME, ...) reaches the process.
    let out = supervise(cmd, b"", &limits(10_000, 1 << 20, 1 << 32)).unwrap();
    assert!(out.success);
    assert!(
        out.stdout.is_empty(),
        "{:?}",
        String::from_utf8_lossy(&out.stdout)
    );
    let cmd = Command::new("/bin/cat");
    let out = supervise(cmd, b"hello", &limits(10_000, 1 << 20, 1 << 32)).unwrap();
    assert_eq!(out.stdout, b"hello");
}

#[test]
fn the_time_limit_stops_the_process_group() {
    let mut cmd = Command::new("/bin/sh");
    // A child that starts its own child: the whole group goes.
    cmd.args(["-c", "sleep 30 & sleep 30; wait"]);
    let start = Instant::now();
    let e = supervise(cmd, b"", &limits(300, 1 << 20, 1 << 32)).unwrap_err();
    assert!(matches!(e, TypstEvalError::Timeout), "{e:?}");
    assert!(start.elapsed() < Duration::from_secs(10));
    assert_eq!(e.code(), "eval_timeout");
}

#[test]
fn the_output_limit_stops_the_process() {
    let cmd = Command::new("/usr/bin/yes");
    let start = Instant::now();
    let e = supervise(cmd, b"", &limits(20_000, 4096, 1 << 32)).unwrap_err();
    assert!(matches!(e, TypstEvalError::OutputTooLarge), "{e:?}");
    assert!(start.elapsed() < Duration::from_secs(10));
}

#[test]
fn the_memory_limit_stops_the_process() {
    let mut cmd = Command::new("/usr/bin/perl");
    cmd.args(["-e", "my $x = 'a' x 400_000_000; sleep 20;"]);
    let start = Instant::now();
    let e = supervise(cmd, b"", &limits(20_000, 4096, 100 * 1024 * 1024)).unwrap_err();
    assert!(matches!(e, TypstEvalError::MemoryLimit), "{e:?}");
    assert!(start.elapsed() < Duration::from_secs(15));
}

// --- the sandbox itself (sandbox-exec, no typst) -----------------------------------------

fn sandbox_exec_present() -> bool {
    let ok = cfg!(target_os = "macos") && Path::new("/usr/bin/sandbox-exec").exists();
    if !ok {
        assert!(
            std::env::var_os("NIFELHEIM_REQUIRE_TYPST").is_none(),
            "sandbox-exec is missing"
        );
        eprintln!("SKIPPED: sandbox-exec is needed for this test");
    }
    ok
}

/// Runs `program args` under the evaluation profile (`program` is the one binary that may be
/// read); returns the exit status.
fn under_profile(root: &Path, tmp: &Path, program: &Path, args: &[&str]) -> bool {
    let profile = sandbox_profile(root, tmp, program).unwrap();
    Command::new("/usr/bin/sandbox-exec")
        .arg("-p")
        .arg(profile)
        .arg(program)
        .args(args)
        .env_clear()
        .current_dir(tmp)
        .output()
        .unwrap()
        .status
        .success()
}

#[test]
fn the_sandbox_blocks_the_network_reads_outside_the_root_and_writes_outside_the_temp_folder() {
    if !sandbox_exec_present() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let (root, tmp, outside) = (base.join("root"), base.join("tmp"), base.join("outside"));
    for d in [&root, &tmp, &outside] {
        std::fs::create_dir(d).unwrap();
    }
    std::fs::write(root.join("in.txt"), "x").unwrap();
    std::fs::write(outside.join("out.txt"), "x").unwrap();
    let cat = Path::new("/bin/cat").canonicalize().unwrap();
    // Reading below the root works, everything else is denied.
    assert!(under_profile(
        &root,
        &tmp,
        &cat,
        &[root.join("in.txt").to_str().unwrap()]
    ));
    assert!(!under_profile(
        &root,
        &tmp,
        &cat,
        &[outside.join("out.txt").to_str().unwrap()]
    ));
    assert!(!under_profile(&root, &tmp, &cat, &["/etc/hosts"]));
    // A link below the root to a file outside is followed by the system, and denied.
    std::os::unix::fs::symlink(outside.join("out.txt"), root.join("link.txt")).unwrap();
    assert!(!under_profile(
        &root,
        &tmp,
        &cat,
        &[root.join("link.txt").to_str().unwrap()]
    ));
    // Writing: only into the temporary folder.
    let touch = Path::new("/usr/bin/touch").canonicalize().unwrap();
    assert!(under_profile(
        &root,
        &tmp,
        &touch,
        &[tmp.join("w").to_str().unwrap()]
    ));
    assert!(!under_profile(
        &root,
        &tmp,
        &touch,
        &[root.join("w").to_str().unwrap()]
    ));
    assert!(!under_profile(
        &root,
        &tmp,
        &touch,
        &[outside.join("w").to_str().unwrap()]
    ));
    assert!(!root.join("w").exists() && !outside.join("w").exists());
}

#[test]
fn the_sandbox_denies_network_connections() {
    if !sandbox_exec_present() || !Path::new("/usr/bin/python3").exists() {
        eprintln!("SKIPPED: python3 is needed for this test");
        return;
    }
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let script = format!(
        "import socket,sys\ntry:\n    socket.create_connection(('127.0.0.1',{port}),2).close()\nexcept OSError:\n    sys.exit(1)\n"
    );
    // The probe itself works outside the sandbox (the listener answers) ...
    assert!(
        Command::new("/usr/bin/python3")
            .args(["-c", &script])
            .status()
            .unwrap()
            .success()
    );
    // ... and fails under the profile (python needs its own files: the profile allows the
    // system libraries, the binary and nothing else).
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let python = Path::new("/usr/bin/python3").canonicalize().unwrap();
    let ran = Command::new("/usr/bin/sandbox-exec")
        .arg("-p")
        .arg(
            // The profile with the network open again must let the probe through, which proves
            // that the failure under the real profile is the network rule.
            sandbox_profile(&base, &base, &python)
                .unwrap()
                .replace("(deny network*)", ""),
        )
        .arg(&python)
        .args(["-c", &script])
        .env_clear()
        .current_dir(&base)
        .status()
        .unwrap()
        .success();
    if !ran {
        eprintln!("SKIPPED: python3 does not start under the evaluation profile here");
        return;
    }
    assert!(!under_profile(&base, &base, &python, &["-c", &script]));
}

// --- with typst -----------------------------------------------------------------------------

const MACRO_BOOK: &str = "\
#import \"@local/nifelheim:1.0.0\": *
#role(\"anna\", \"Anna\", default-style: \"friendly\")
#let dialog(who, body) = say(who)[„#body“]

= Erstes Kapitel

Der Leuchtturm stand allein. #dialog(\"anna\")[Wer ist da?] #pause(500)

#for i in range(3) [Welle #i. ]

#show heading: it => block(it)
#show \"Möwe\": \"Albatros\"

Eine Möwe flog #em(level: \"strong\")[hoch].

#include \"kap2.typ\"
";

const CHAPTER_TWO: &str = "\
#import \"@local/nifelheim:1.0.0\": *

= Zweites Kapitel

Niemand antwortete. #direction[Pause lassen] #skip(\"note\", \"Verlag\")[Anmerkung].
";

#[test]
fn macros_include_and_loops_are_read_only_by_the_evaluation() {
    if !available() {
        return;
    }
    let project = Project::new(&[
        ("root/buch.typ", MACRO_BOOK),
        ("root/kap2.typ", CHAPTER_TWO),
    ]);
    let done = project.run(&["buch.typ"], &EvalOptions::default()).unwrap();
    assert!(!done.newer_than_tested);
    let i = &done.import;
    let m = &i.manuscript;
    let texts: Vec<&str> = m.blocks.iter().map(|b| m.block_text(b)).collect();
    assert_eq!(
        texts,
        vec![
            "Erstes Kapitel",
            "Der Leuchtturm stand allein. „Wer ist da?“",
            "Welle 0. Welle 1. Welle 2.",
            "Eine Möwe flog hoch.",
            "Zweites Kapitel",
            "Niemand antwortete. Anmerkung.",
        ]
    );
    // The static reading cannot see the macro, the loop or the included file.
    let stat = nifelheim_project::import_typst_files(&[nifelheim_project::TypstSource {
        name: "buch.typ",
        bytes: MACRO_BOOK.as_bytes(),
    }])
    .unwrap();
    assert!(stat.manuscript.text.len() < m.text.len());
    assert!(
        stat.findings
            .iter()
            .any(|f| f.code == nifelheim_project::TypstFindingCode::UnsupportedInclude)
    );
    assert!(!stat.manuscript.text.contains("Welle"));
    // Direction came through the macro and the included file.
    let anna = i.direction.block("b0002").unwrap();
    assert!(
        matches!(&anna.spans[0].kind, nifelheim_project::SpanKind::Say { role, .. } if role == "anna")
    );
    assert_eq!(
        anna.points[0].kind,
        nifelheim_project::PointKind::Pause { ms: 500 }
    );
    let two = i.direction.block("b0006").unwrap();
    assert_eq!(two.spans.len(), 1);
    assert!(
        two.points
            .iter()
            .any(|p| matches!(&p.kind, nifelheim_project::PointKind::Direction { .. }))
    );
    assert_eq!(i.direction.roles[0].id, "anna");
    // Text from the evaluation has no byte span; text that is also in the source keeps it.
    assert!(i.evaluated && i.map.version == 2);
    let entry = |id: &str| i.map.entries.iter().find(|e| e.block == id).unwrap();
    assert!(!entry("b0001").evaluated);
    assert!(entry("b0003").evaluated && entry("b0003").bytes == [0, 0]);
    let src = [nifelheim_project::TypstSource {
        name: "buch.typ",
        bytes: MACRO_BOOK.as_bytes(),
    }];
    i.map.validate_files(m, &src).unwrap();
    // `#show` rules are applied by Typst only when it lays out the document: not here.
    assert!(texts.contains(&"Eine Möwe flog hoch."));
    // Nothing the evaluation found carries manuscript text.
    assert!(
        !serde_json::to_string(&i.eval_findings)
            .unwrap()
            .contains("Leuchtturm")
    );
}

#[test]
fn the_evaluated_text_equals_the_static_text_for_a_book_without_macros() {
    if !available() {
        return;
    }
    let src = "\
= Titel

Ein Absatz mit *fett*, _kursiv_ und \"Anführungszeichen\" -- Gedankenstrich~geschützt ... Ende.

Vers eins \\
Vers zwei

- Punkt A
+ Punkt B

#quote(block: true)[Zitiertes.]

Satz#footnote[Eine Anmerkung.] weiter.

== Unter

Text \\u{41}.
";
    let project = Project::new(&[("root/buch.typ", src)]);
    let done = project.run(&["buch.typ"], &EvalOptions::default()).unwrap();
    let stat = nifelheim_project::import_typst_files(&[nifelheim_project::TypstSource {
        name: "buch.typ",
        bytes: src.as_bytes(),
    }])
    .unwrap();
    assert_eq!(done.import.manuscript.text, stat.manuscript.text);
    assert_eq!(
        done.import.manuscript.extraction_sha256,
        stat.manuscript.extraction_sha256
    );
    let kinds =
        |m: &nifelheim_project::Manuscript| m.blocks.iter().map(|b| b.kind).collect::<Vec<_>>();
    assert_eq!(kinds(&done.import.manuscript), kinds(&stat.manuscript));
    // Everything agrees, so every entry keeps the byte span of the static reading.
    assert!(done.import.map.entries.iter().all(|e| !e.evaluated));
    assert_eq!(
        done.import
            .map
            .entries
            .iter()
            .map(|e| e.bytes)
            .collect::<Vec<_>>(),
        stat.map.entries.iter().map(|e| e.bytes).collect::<Vec<_>>()
    );
}

#[test]
fn several_files_are_evaluated_in_order_and_the_run_is_reproducible() {
    if !available() {
        return;
    }
    let a = format!("{PRELUDE}= Eins\n\nErste Datei. #datetime.today().year()\n");
    let b = format!("{PRELUDE}= Zwei\n\nZweite Datei.\n");
    let project = Project::new(&[("root/a.typ", &a), ("root/kap/b.typ", &b)]);
    let one = project
        .run(&["a.typ", "kap/b.typ"], &EvalOptions::default())
        .unwrap();
    let two = project
        .run(&["a.typ", "kap/b.typ"], &EvalOptions::default())
        .unwrap();
    let m = &one.import.manuscript;
    assert_eq!(m.chapters.len(), 2);
    assert_eq!(m.block_text(&m.blocks[1]), "Erste Datei. 1970");
    assert_eq!(m.extraction_sha256, two.import.manuscript.extraction_sha256);
    let files: Vec<&str> = one
        .import
        .map
        .files
        .iter()
        .map(|f| f.name.as_str())
        .collect();
    assert_eq!(files, vec!["a.typ", "kap/b.typ"]);
}

#[test]
fn reading_outside_the_root_fails() {
    if !available() {
        return;
    }
    let project = Project::new(&[
        ("secret.txt", "GEHEIMER-INHALT"),
        ("root/inside.txt", "innen"),
        ("root/ok.typ", "Innen: #read(\"inside.txt\").\n"),
        ("root/parent.typ", "#read(\"../secret.txt\")\n"),
        ("root/abs.typ", "#read(\"/etc/hosts\")\n"),
        (
            "root/abs2.typ",
            &format!("#read(\"{}\")\n", "/private/etc/hosts"),
        ),
        ("root/inc.typ", "#include \"../secret.txt\"\n"),
    ]);
    // Control: below the root it works.
    let ok = project.run(&["ok.typ"], &EvalOptions::default()).unwrap();
    assert_eq!(ok.import.manuscript.text, "Innen: innen.");
    std::os::unix::fs::symlink(
        project.dir.path().join("secret.txt"),
        project.root().join("link.txt"),
    )
    .unwrap();
    std::fs::write(project.root().join("link.typ"), "#read(\"link.txt\")\n").unwrap();
    for name in ["parent.typ", "abs.typ", "abs2.typ", "inc.typ", "link.typ"] {
        let e = project.run(&[name], &EvalOptions::default()).unwrap_err();
        assert!(matches!(e, TypstEvalError::Failed), "{name}: {e:?}");
        let shown = format!("{e} {e:?}");
        assert!(!shown.contains("GEHEIMER"), "{name}");
    }
}

#[test]
fn files_outside_the_root_and_other_packages_are_refused() {
    if !available() {
        return;
    }
    let project = Project::new(&[
        ("outside.typ", "Text.\n"),
        ("root/ok.typ", "Text.\n"),
        (
            "root/preview.typ",
            "#import \"@preview/cetz:0.3.0\": *\nText.\n",
        ),
        (
            "root/local.typ",
            "#import \"@local/anderes:1.0.0\": *\nText.\n",
        ),
        (
            "root/old.typ",
            "#import \"@local/nifelheim:2.0.0\": *\nText.\n",
        ),
    ]);
    let root = project.root();
    let bytes = b"Text.\n".to_vec();
    let path = project.dir.path().join("outside.typ");
    let files = [EvalFile {
        name: "outside.typ",
        path: &path,
        bytes: &bytes,
    }];
    let e = import_evaluated(&files, &root, &EvalOptions::default()).unwrap_err();
    assert!(matches!(e, TypstEvalError::Input(_)), "{e:?}");
    // The label of a file is its path below the root.
    let ok_path = root.join("ok.typ");
    let files = [EvalFile {
        name: "other.typ",
        path: &ok_path,
        bytes: &bytes,
    }];
    assert!(matches!(
        import_evaluated(&files, &root, &EvalOptions::default()),
        Err(TypstEvalError::Input(_))
    ));
    for name in ["preview.typ", "local.typ", "old.typ"] {
        let e = project.run(&[name], &EvalOptions::default()).unwrap_err();
        assert_eq!(typst_code(e), "unsupported_package", "{name}");
    }
}

#[test]
fn an_endless_computation_is_stopped_by_the_time_limit() {
    if !available() {
        return;
    }
    let project = Project::new(&[(
        "root/loop.typ",
        "#let n = 0\n#for i in range(20000) { for j in range(20000) { for k in range(20000) { n += 1 } } }\nText #n.\n",
    )]);
    let options = EvalOptions {
        timeout: Duration::from_secs(2),
        ..Default::default()
    };
    let start = Instant::now();
    let e = project.run(&["loop.typ"], &options).unwrap_err();
    assert!(matches!(e, TypstEvalError::Timeout), "{e:?}");
    assert!(start.elapsed() < Duration::from_secs(20));
}

#[test]
fn output_and_memory_limits_stop_typst() {
    if !available() {
        return;
    }
    let project = Project::new(&[
        (
            "root/big.typ",
            "#for i in range(2000) [Zeile #i mit etwas Text. ]\n",
        ),
        // Memory is sampled every 10 ms: this file holds far more than the limit for far longer
        // than one interval, and writes almost nothing, so neither a fast finish nor the output
        // limit can come first.
        (
            "root/heavy.typ",
            "#let a = range(3000000).map(i => str(i) + \"-Zeile\")\n#a.len()\n",
        ),
    ]);
    let options = EvalOptions {
        max_output_bytes: 1024,
        ..Default::default()
    };
    let e = project.run(&["big.typ"], &options).unwrap_err();
    assert!(matches!(e, TypstEvalError::OutputTooLarge), "{e:?}");
    let options = EvalOptions {
        max_memory_bytes: 4 * 1024 * 1024,
        ..Default::default()
    };
    let e = project.run(&["heavy.typ"], &options).unwrap_err();
    assert!(matches!(e, TypstEvalError::MemoryLimit), "{e:?}");
}

#[test]
fn a_typst_error_is_a_code_without_text() {
    if !available() {
        return;
    }
    let project = Project::new(&[("root/bad.typ", "GEHEIMTEXT #undefined-function(1)\n")]);
    let e = project
        .run(&["bad.typ"], &EvalOptions::default())
        .unwrap_err();
    assert!(matches!(e, TypstEvalError::Failed));
    assert!(!format!("{e:?}{e}").contains("GEHEIM"));
    assert_eq!(e.code(), "eval_failed");
}
