//! `nifelheim onml`: validate, schema, ssml. Thin adapter over `nifelheim-onml`.
//!
//! File names and file contents never appear in errors (NFR-08).

use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

use nifelheim_core::manuscript::{
    DraftOptions, ImportFormat, MAX_ORIGINAL_BYTES, Manuscript, SourceMap, check_document,
    draft_document, draft_document_with_direction, import,
};
use nifelheim_core::typst_eval::{EvalFile, EvalOptions, TypstEvalError, import_evaluated};
use nifelheim_onml::{
    Diagnostic, Document, Json, MAX_INPUT_BYTES, analyze_bytes, diagnostics_json, schema_json,
    to_ssml, write,
};
use nifelheim_project::{TypstImport, TypstSource, import_typst_files};
use serde_json::json;

use crate::{
    cli::{OnmlCheckArgs, OnmlCommand, OnmlImportArgs, TypstSourceArgs},
    error::{CliError, EXIT_INVALID_INPUT, EXIT_RESOURCES},
};

pub fn run(cmd: OnmlCommand, json: bool) -> Result<(), CliError> {
    match cmd {
        OnmlCommand::Validate { file } => {
            let doc = load(&file, json)?;
            if json {
                if let Some(kind) = doc.legacy.0 {
                    print_json_doc(&Json::obj([
                        ("ok", Json::Bool(true)),
                        ("valid", Json::Bool(true)),
                        ("diagnostics", Json::arr([])),
                        (
                            "warnings",
                            Json::arr([Json::obj([
                                ("code", Json::str(kind.warning_code())),
                                ("message", Json::str(kind.warning_message())),
                            ])]),
                        ),
                    ]));
                } else {
                    print_json_doc(&Json::obj([
                        ("ok", Json::Bool(true)),
                        ("valid", Json::Bool(true)),
                        ("diagnostics", Json::arr([])),
                    ]));
                }
            } else {
                println!("valid");
            }
            Ok(())
        }
        OnmlCommand::Migrate { file, out } => migrate(&file, &out, json),
        OnmlCommand::Schema => {
            print_json_doc(&schema_json());
            Ok(())
        }
        OnmlCommand::Ssml { file } => {
            let doc = load(&file, json)?;
            let export = to_ssml(&doc);
            if json {
                print_json_doc(&Json::obj([
                    ("ok", Json::Bool(true)),
                    ("ssml", Json::str(export.ssml)),
                    ("loss_report", export.report.to_json()),
                ]));
            } else {
                print!("{}", export.ssml);
                eprint!("{}", export.report.to_text());
            }
            Ok(())
        }
        OnmlCommand::Import(args) => import_manuscript(args, json),
        OnmlCommand::Check(args) => check(args, json),
        OnmlCommand::TypstPackage { dir } => typst_package(&dir, json),
        OnmlCommand::Figuren(args) => crate::figuren_cmd::run(args, json),
    }
}

/// Writes a valid document (legacy or current) as ONML 1.0 to a new file.
fn migrate(file: &Path, out: &Path, json: bool) -> Result<(), CliError> {
    let doc = load(file, json)?;
    if out.exists() {
        return Err(CliError::invalid("the output file already exists"));
    }
    let xml = write(&doc);
    // Never write a file the parser would not accept as the same document.
    match analyze_bytes(xml.as_bytes()) {
        (Some(back), diags) if diags.is_empty() && back == doc => {}
        _ => {
            return Err(CliError::failure(
                "migration_failed",
                "the migrated document does not equal the original",
            ));
        }
    }
    crate::files::write_atomic(out, "onml file", xml.as_bytes())?;
    if json {
        print_json_doc(&Json::obj([
            ("ok", Json::Bool(true)),
            ("migrated", Json::Bool(doc.legacy.0.is_some())),
        ]));
    } else if doc.legacy.0.is_some() {
        println!("migrated to ONML 1.0");
    } else {
        println!("already ONML 1.0; written normalized");
    }
    Ok(())
}

/// Sidecar next to `file`: `buch.onml` -> `buch.sourcemap.json`.
fn default_map_path(file: &Path) -> PathBuf {
    file.with_extension("sourcemap.json")
}

/// Reads a manuscript file of bounded size (format by extension).
fn read_manuscript_bytes(path: &Path) -> Result<(ImportFormat, Vec<u8>), CliError> {
    let format = path
        .extension()
        .and_then(|e| e.to_str())
        .and_then(ImportFormat::from_extension)
        .ok_or_else(|| {
            CliError::invalid(
                "unsupported manuscript format (use .txt, .md, .epub, .html, .docx or .typ)",
            )
        })?;
    let unreadable = || CliError::invalid("cannot read the file");
    let meta = std::fs::metadata(path).map_err(|_| unreadable())?;
    if !meta.is_file() {
        return Err(CliError::invalid("not a regular file"));
    }
    if meta.len() > MAX_ORIGINAL_BYTES as u64 {
        return Err(CliError::invalid("file exceeds the manuscript size limit"));
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|f| {
            f.take(MAX_ORIGINAL_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(|_| unreadable())?;
    Ok((format, bytes))
}

/// Reads a manuscript file of bounded size and imports it (format by extension).
pub(crate) fn read_manuscript(
    path: &Path,
) -> Result<
    (
        ImportFormat,
        Vec<u8>,
        nifelheim_core::manuscript::Manuscript,
    ),
    CliError,
> {
    let (format, bytes) = read_manuscript_bytes(path)?;
    let manuscript = import(format, &bytes).map_err(nifelheim_core::CoreError::from)?;
    Ok((format, bytes, manuscript))
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), CliError> {
    std::fs::write(path, bytes).map_err(|_| CliError::invalid("cannot write the file"))
}

/// A Typst manuscript as read (statically or evaluated).
struct TypstLoad {
    import: TypstImport,
    /// Version of `typst` (evaluation only) and whether it is newer than the tested one.
    typst_version: Option<(String, bool)>,
    files: usize,
}

fn eval_error(e: TypstEvalError) -> CliError {
    let (code, message) = (e.code(), e.to_string());
    match e {
        TypstEvalError::Import(p) => nifelheim_core::CoreError::from(p).into(),
        TypstEvalError::Timeout | TypstEvalError::OutputTooLarge | TypstEvalError::MemoryLimit => {
            CliError::new(EXIT_RESOURCES, code, message)
        }
        TypstEvalError::Failed | TypstEvalError::Input(_) => {
            CliError::new(EXIT_INVALID_INPUT, code, message)
        }
        TypstEvalError::Unavailable(_)
        | TypstEvalError::UnsupportedVersion
        | TypstEvalError::Io(_) => CliError::failure(code, message),
    }
}

/// Reads the manuscript `.typ` file and the files of `args.files` and imports them: the syntax
/// trees, or with `--evaluate` the result of `typst eval` under the sandbox (ADR 0019).
fn load_typst(manuscript: &Path, args: &TypstSourceArgs) -> Result<TypstLoad, CliError> {
    let mut paths: Vec<&Path> = vec![manuscript];
    paths.extend(args.files.iter().map(PathBuf::as_path));
    let mut read = Vec::with_capacity(paths.len());
    let mut total = 0usize;
    for p in &paths {
        let (format, bytes) = read_manuscript_bytes(p)?;
        if format != ImportFormat::Typst {
            return Err(CliError::invalid("--file and --evaluate take .typ files"));
        }
        total += bytes.len();
        if total > MAX_ORIGINAL_BYTES {
            return Err(CliError::invalid("files exceed the manuscript size limit"));
        }
        read.push(bytes);
    }
    // Labels of the files in the Typst map: relative to the root; a single file read statically
    // keeps its file name.
    let single = paths.len() == 1 && !args.evaluate && args.root.is_none();
    let base = match &args.root {
        Some(r) => r.clone(),
        None => manuscript
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .to_path_buf(),
    };
    let base = base
        .canonicalize()
        .map_err(|_| CliError::invalid("the root is not a folder"))?;
    let mut labels: Vec<String> = Vec::with_capacity(paths.len());
    for p in &paths {
        let label = if single {
            p.file_name().and_then(|n| n.to_str()).map(str::to_owned)
        } else {
            p.canonicalize().ok().and_then(|c| {
                c.strip_prefix(&base)
                    .ok()
                    .and_then(Path::to_str)
                    .map(str::to_owned)
            })
        };
        let label = label.ok_or_else(|| CliError::invalid("a file lies outside the root"))?;
        if labels.contains(&label) {
            return Err(CliError::invalid("the same file is given twice"));
        }
        labels.push(label);
    }
    if args.evaluate {
        let files: Vec<EvalFile<'_>> = paths
            .iter()
            .zip(&labels)
            .zip(&read)
            .map(|((path, name), bytes)| EvalFile { name, path, bytes })
            .collect();
        let done = import_evaluated(&files, &base, &EvalOptions::default()).map_err(eval_error)?;
        return Ok(TypstLoad {
            import: done.import,
            typst_version: Some((done.typst_version, done.newer_than_tested)),
            files: files.len(),
        });
    }
    let sources: Vec<TypstSource<'_>> = labels
        .iter()
        .zip(&read)
        .map(|(name, bytes)| TypstSource { name, bytes })
        .collect();
    let import = import_typst_files(&sources).map_err(nifelheim_core::CoreError::from)?;
    Ok(TypstLoad {
        import,
        typst_version: None,
        files: sources.len(),
    })
}

fn import_manuscript(args: OnmlImportArgs, json: bool) -> Result<(), CliError> {
    let format = args
        .manuscript
        .extension()
        .and_then(|e| e.to_str())
        .and_then(ImportFormat::from_extension);
    let typst = if format == Some(ImportFormat::Typst) {
        Some(load_typst(&args.manuscript, &args.typst)?)
    } else if args.typst.evaluate || !args.typst.files.is_empty() || args.typst.root.is_some() {
        return Err(CliError::invalid(
            "--file, --evaluate and --root apply to .typ manuscripts only",
        ));
    } else {
        None
    };
    // A `.typ` file also yields findings, direction and the byte map.
    let (format, manuscript) = match &typst {
        Some(t) => (ImportFormat::Typst, t.import.manuscript.clone()),
        None => {
            let (format, bytes) = read_manuscript_bytes(&args.manuscript)?;
            (
                format,
                import(format, &bytes).map_err(nifelheim_core::CoreError::from)?,
            )
        }
    };
    let options = DraftOptions {
        title: args.title,
        lang: args.lang,
    };
    let draft = match &typst {
        Some(t) => draft_document_with_direction(&manuscript, &options, &t.import.direction),
        None => draft_document(&manuscript, &options),
    };
    let typst_imports = typst.as_ref().map(|t| &t.import);
    // The baseline must be a valid document before anything is written.
    let xml = write(&draft.document);
    let (_, diags) = analyze_bytes(xml.as_bytes());
    if !diags.is_empty() {
        return Err(invalid(&diags, json));
    }
    let map_path = args.map.unwrap_or_else(|| default_map_path(&args.out));
    let map_json = draft
        .map
        .to_json()
        .map_err(nifelheim_core::CoreError::from)?;
    write_file(&args.out, xml.as_bytes())?;
    write_file(&map_path, &map_json)?;
    if let Some(t) = typst_imports {
        let typst_map_path = args
            .typst_map
            .unwrap_or_else(|| args.out.with_extension("typst-map.json"));
        let typst_map_json = t.map.to_json().map_err(nifelheim_core::CoreError::from)?;
        write_file(&typst_map_path, &typst_map_json)?;
    }
    if json {
        let mut doc = json!({
            "ok": true,
            "format": format,
            "chapters": manuscript.chapters.len(),
            "blocks": manuscript.blocks.len(),
            "original_sha256": manuscript.original_sha256,
            "extraction_sha256": manuscript.extraction_sha256,
        });
        if let Some(t) = &typst {
            let i = &t.import;
            doc["findings"] = json!(i.findings);
            doc["findings_truncated"] = json!(i.findings_truncated);
            doc["package_version"] = json!(i.package_version);
            doc["files"] = json!(t.files);
            doc["evaluated"] = json!(i.evaluated);
            if i.evaluated {
                doc["eval_findings"] = json!(i.eval_findings);
            }
            if let Some((version, newer)) = &t.typst_version {
                doc["typst_version"] = json!(version);
                doc["newer_than_tested"] = json!(newer);
            }
        }
        println!("{doc}");
    } else {
        println!(
            "imported {} blocks in {} chapters",
            manuscript.blocks.len(),
            manuscript.chapters.len()
        );
        if let Some(t) = &typst {
            let i = &t.import;
            // Codes and offsets (or Typst element names) only, never manuscript text.
            for f in &i.findings {
                println!(
                    "finding {} byte={} codepoint={}",
                    f.code.as_str(),
                    f.byte,
                    f.codepoint
                );
            }
            for f in &i.eval_findings {
                let code = serde_json::to_value(f.code)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default();
                println!("finding {code} element={}", f.element);
            }
            if i.findings_truncated {
                println!("finding list truncated");
            }
            if let Some((version, true)) = &t.typst_version {
                eprintln!(
                    "warning: typst {version} is newer than the version the evaluation was tested with"
                );
            }
        }
    }
    Ok(())
}

/// The Typst package `nifelheim`, generated from the ONML schema by
/// `scripts/gen-typst-package.py` (a test checks that the checked-in files are current).
const TYPST_PACKAGE_TOML: &str = include_str!("../../../packages/typst/nifelheim/1.0.0/typst.toml");
const TYPST_PACKAGE_SOURCE: &str =
    include_str!("../../../packages/typst/nifelheim/1.0.0/nifelheim.typ");

/// Version line of the embedded `typst.toml`.
fn typst_package_version() -> Option<&'static str> {
    TYPST_PACKAGE_TOML
        .lines()
        .find_map(|l| l.strip_prefix("version = \""))
        .and_then(|v| v.strip_suffix('"'))
}

fn typst_package(dir: &Path, json: bool) -> Result<(), CliError> {
    crate::ctx::check_user_path(dir, "package folder")?;
    let version = typst_package_version()
        .ok_or_else(|| CliError::failure("internal", "embedded package has no version"))?;
    let target = dir.join("local").join("nifelheim").join(version);
    if target.exists() {
        return Err(CliError::invalid(
            "the package version already exists in the folder",
        ));
    }
    std::fs::create_dir_all(&target)
        .map_err(|e| CliError::failure("io_error", format!("package folder: {:?}", e.kind())))?;
    crate::files::write_atomic(
        &target.join("typst.toml"),
        "package file",
        TYPST_PACKAGE_TOML.as_bytes(),
    )?;
    crate::files::write_atomic(
        &target.join("nifelheim.typ"),
        "package file",
        TYPST_PACKAGE_SOURCE.as_bytes(),
    )?;
    if json {
        println!(
            "{}",
            json!({"ok": true, "package": "@local/nifelheim", "version": version})
        );
    } else {
        println!("wrote @local/nifelheim:{version}");
    }
    Ok(())
}

/// The manuscript of `onml check --source`: a `.typ` file is read as at the import.
fn check_source(args: &OnmlCheckArgs) -> Result<Manuscript, CliError> {
    let is_typst = args
        .source
        .extension()
        .and_then(|e| e.to_str())
        .and_then(ImportFormat::from_extension)
        == Some(ImportFormat::Typst);
    if is_typst {
        return Ok(load_typst(&args.source, &args.typst)?.import.manuscript);
    }
    if args.typst.evaluate || !args.typst.files.is_empty() || args.typst.root.is_some() {
        return Err(CliError::invalid(
            "--file, --evaluate and --root apply to .typ manuscripts only",
        ));
    }
    Ok(read_manuscript(&args.source)?.2)
}

fn check(args: OnmlCheckArgs, json: bool) -> Result<(), CliError> {
    let doc = load(&args.file, json)?;
    let manuscript = check_source(&args)?;
    let map_path = args.map.unwrap_or_else(|| default_map_path(&args.file));
    let map_bytes = read_limited(&map_path)?;
    let map = SourceMap::from_json(&map_bytes).map_err(nifelheim_core::CoreError::from)?;
    map.validate(&manuscript)
        .map_err(nifelheim_core::CoreError::from)?;
    let report = check_document(&manuscript, &map, &doc)?;
    let complete = report.is_complete();
    if json {
        println!(
            "{}",
            json!({
                "ok": complete,
                "complete": complete,
                "findings": report.findings,
                "review_items": report.review_items,
                "segments_checked": report.segments_checked,
            })
        );
    } else {
        for f in &report.findings {
            println!(
                "{} element={} block={} range={}..{}",
                f.code.as_str(),
                f.element.as_deref().unwrap_or("-"),
                f.block.as_deref().unwrap_or("-"),
                f.start.map_or_else(|| "-".into(), |v| v.to_string()),
                f.end.map_or_else(|| "-".into(), |v| v.to_string()),
            );
        }
        for r in &report.review_items {
            println!(
                "review: intentional omission element={} block={} range={}..{}",
                r.element, r.block, r.start, r.end
            );
        }
        if complete {
            println!("complete");
        }
    }
    if complete {
        Ok(())
    } else {
        Err(CliError::new(
            EXIT_INVALID_INPUT,
            "source_mismatch",
            format!("{} finding(s) block the release", report.findings.len()),
        ))
    }
}

/// Reads a small sidecar file of bounded size. Messages carry no path.
fn read_limited(path: &Path) -> Result<Vec<u8>, CliError> {
    let unreadable = || CliError::invalid("cannot read the file");
    let meta = std::fs::metadata(path).map_err(|_| unreadable())?;
    if !meta.is_file() || meta.len() > 64 * 1024 * 1024 {
        return Err(CliError::invalid(
            "not a regular file within the size limit",
        ));
    }
    std::fs::read(path).map_err(|_| unreadable())
}

fn print_json_doc(doc: &Json) {
    println!("{doc}");
}

/// Reads a regular file of bounded size. Messages carry no path.
fn read_file(path: &Path) -> Result<Vec<u8>, CliError> {
    let unreadable = || CliError::invalid("cannot read the file");
    let meta = std::fs::metadata(path).map_err(|_| unreadable())?;
    if !meta.is_file() {
        return Err(CliError::invalid("not a regular file"));
    }
    if meta.len() > MAX_INPUT_BYTES as u64 {
        return Err(CliError::invalid("file exceeds the ONML size limit"));
    }
    let mut buf = Vec::new();
    File::open(path)
        .and_then(|f| f.take(MAX_INPUT_BYTES as u64 + 1).read_to_end(&mut buf))
        .map_err(|_| unreadable())?;
    Ok(buf)
}

/// Parses and validates; findings are printed and turned into exit code 3.
pub(crate) fn load(path: &Path, json: bool) -> Result<Document, CliError> {
    let bytes = read_file(path)?;
    let (doc, diags) = analyze_bytes(&bytes);
    match doc {
        Some(doc) if diags.is_empty() => {
            if let Some(kind) = doc.legacy.0 {
                eprintln!(
                    "warning: {}: {}",
                    kind.warning_code(),
                    kind.warning_message()
                );
            }
            Ok(doc)
        }
        _ => Err(invalid(&diags, json)),
    }
}

fn invalid(diags: &[Diagnostic], json: bool) -> CliError {
    if json {
        print_json_doc(&Json::obj([
            ("ok", Json::Bool(false)),
            ("valid", Json::Bool(false)),
            ("diagnostics", diagnostics_json(diags)),
        ]));
    } else {
        for d in diags {
            println!("{d}");
        }
    }
    CliError::new(
        EXIT_INVALID_INPUT,
        "invalid_onml",
        format!("{} validation error(s)", diags.len()),
    )
}
