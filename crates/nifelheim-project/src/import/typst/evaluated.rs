//! Typst, evaluation mode (ADR 0019 F1, mode 2): reads the result of `typst eval`.
//!
//! The process call itself is not here (this crate never starts a program). The caller runs
//! `typst eval` under its sandbox on a small wrapper file that includes the manuscript files and
//! returns, per file, the content tree after the evaluation of the code (macros, `#include`,
//! loops, conditions) and before the layout, as the JSON of `query(<nifelheim-doc>)`. The
//! function set of the package `nifelheim` is replaced by its evaluation variant, which keeps
//! each call with its arguments and its content as a `metadata` element, so that the extent of
//! `say`, `em`, `skip` and `pronounce` is known.
//!
//! The tree is read like the syntax tree of the static mode: the same blocks, the same character
//! rules, the same direction. Show rules are applied by Typst only when it lays out the
//! document; they are not applied here. The text is compared with the static reading of the same
//! files (blocks with equal text, in order): where both agree, the map keeps the byte span of the
//! static reading; every other block is marked `evaluated` and has no byte span.

use std::collections::HashMap;

use serde_json::{Map, Value};

use super::*;

/// Name of the label the wrapper puts on the content of each file.
pub const TYPST_EVAL_LABEL: &str = "nifelheim-doc";
/// Value of `kind` of the wrapper elements.
pub const TYPST_EVAL_FILE_KIND: &str = "nifelheim-file";

/// Versions of the package `nifelheim` the file imports (`@local/nifelheim:1.0.x`), sorted. Any other
/// package import (`@preview/...`, other names, other versions of the function set) is an error
/// with the code `unsupported_package`: the evaluation never loads a package from elsewhere.
pub fn typst_package_imports(bytes: &[u8]) -> Result<Vec<String>, ProjectError> {
    let body = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let bom = bytes.len() - body.len();
    check_source_len(bytes)?;
    let src = std::str::from_utf8(body).map_err(|_| ImportError::InvalidEncoding)?;
    let root = typst_syntax::parse(src);
    if root.diagnosis().errors {
        let (offset, code) = first_error(&root);
        return Err(fail(code, bom + offset));
    }
    let mut versions: Vec<String> = Vec::new();
    // Walk without recursion: the tree can be deep.
    let mut stack: Vec<(&SyntaxNode, usize)> = vec![(&root, 0)];
    let mut visited = 0usize;
    while let Some((node, off)) = stack.pop() {
        visited += 1;
        if visited > MAX_TYPST_NODES {
            return Err(fail("input_too_large", 0));
        }
        if node.kind() == SyntaxKind::ModuleImport {
            let spec = node
                .children()
                .find(|c| c.kind() == SyntaxKind::Str)
                .and_then(|c| c.cast::<ast::Str>())
                .map(|s| s.get().to_string());
            if let Some(spec) = spec.filter(|s| s.starts_with('@')) {
                let version = spec
                    .strip_prefix("@local/")
                    .and_then(|r| r.strip_prefix(TYPST_PACKAGE_NAME))
                    .and_then(|r| r.strip_prefix(':'))
                    .filter(|v| supported_version(v));
                match version {
                    Some(v) => {
                        if !versions.iter().any(|x| x == v) {
                            versions.push(v.to_owned());
                        }
                    }
                    None => return Err(fail("unsupported_package", bom + off)),
                }
            }
        }
        let mut o = off;
        for c in node.children() {
            stack.push((c, o));
            o += c.len();
        }
    }
    versions.sort();
    Ok(versions)
}

/// `1.0.<digits>`: a version of the function set this importer reads.
fn supported_version(v: &str) -> bool {
    let mut parts = v.split('.');
    let major_minor = format!(
        "{}.{}",
        parts.next().unwrap_or(""),
        parts.next().unwrap_or("")
    );
    major_minor == TYPST_PACKAGE_MAJOR_MINOR
        && parts
            .next()
            .is_some_and(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
        && parts.next().is_none()
}

fn bad_output() -> ProjectError {
    fail("eval_invalid_output", 0)
}

/// Imports `files` from the result of the evaluation (`dump`: the JSON of
/// `query(<nifelheim-doc>).map(e => e.value)`, one entry per file in order).
pub fn import_typst_evaluated(
    files: &[TypstSource<'_>],
    dump: &[u8],
) -> Result<TypstImport, ProjectError> {
    if dump.len() > MAX_TYPST_EVAL_DUMP_BYTES {
        return Err(limit("typst_eval_dump_bytes"));
    }
    // The static reading comes first: syntax errors stop the import here, and it is what the
    // map is aligned with.
    let stat = analyze_files(files)?;
    let names: Vec<&str> = files.iter().map(|f| f.name).collect();
    let package_version = stat.package_version.clone();
    let static_resolved = resolve(
        &names,
        combined_sha(files),
        stat.raw,
        stat.pieces,
        stat.marks,
        &stat.file_of,
        stat.roles,
        stat.styles,
    )?;

    let tree: Value = serde_json::from_slice(dump).map_err(|_| bad_output())?;
    let entries = tree.as_array().filter(|a| a.len() == files.len());
    let entries = entries.ok_or_else(bad_output)?;
    let mut w = Walker::new(0);
    let mut file_of: Vec<usize> = Vec::new();
    for (i, entry) in entries.iter().enumerate() {
        let obj = entry.as_object().ok_or_else(bad_output)?;
        let is_file = obj.get("kind").and_then(Value::as_str) == Some(TYPST_EVAL_FILE_KIND)
            && obj.get("index").and_then(Value::as_u64) == Some(i as u64);
        if !is_file {
            return Err(bad_output());
        }
        let before = w.out.len();
        if let Some(body) = obj.get("body") {
            w.eval_node(body)?;
        }
        w.flush();
        w.check()?;
        file_of.extend(std::iter::repeat_n(i, w.out.len() - before));
    }
    let mut raw = Vec::with_capacity(w.out.len());
    let mut pieces = Vec::with_capacity(w.out.len());
    let mut marks = Vec::with_capacity(w.out.len());
    for done in w.out {
        raw.push(RawBlock {
            kind: done.kind,
            text: done.pieces.iter().map(|p| p.text.as_str()).collect(),
            chapter: 0,
            lines: None,
        });
        pieces.push(done.pieces);
        marks.push(done.marks);
    }
    let mut evaluated = resolve(
        &names,
        combined_sha(files),
        raw,
        pieces,
        marks,
        &file_of,
        w.roles,
        w.styles,
    )?;

    // Blocks with equal text, in order, take the byte spans of the static reading.
    let theirs = &static_resolved.manuscript;
    let mut by_text: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, b) in theirs.blocks.iter().enumerate() {
        by_text.entry(theirs.block_text(b)).or_default().push(i);
    }
    let mut cursor = 0usize;
    for (i, b) in evaluated.manuscript.blocks.iter().enumerate() {
        let Some(list) = by_text.get(evaluated.manuscript.block_text(b)) else {
            continue;
        };
        let at = list.partition_point(|&j| j < cursor);
        let Some(&j) = list.get(at) else { continue };
        cursor = j + 1;
        evaluated.entries[i] = static_resolved.entries[j]
            .iter()
            .map(|e| TypstMapEntry {
                block: b.id.clone(),
                ..e.clone()
            })
            .collect();
    }

    // Findings the shared reading raised (an empty `direction`, direction a heading cannot
    // carry) have no offset here.
    let mut eval_findings = w.eval_findings;
    for (code, _) in w.findings {
        let element = match code {
            TypstFindingCode::UnmappedDirection => "heading",
            _ => "direction",
        };
        if eval_findings.len() < MAX_TYPST_FINDINGS {
            eval_findings.push(EvalFinding {
                code,
                element: element.to_owned(),
            });
        }
    }
    let map = build_map(files, &evaluated, true);
    Ok(TypstImport {
        findings: Vec::new(),
        findings_truncated: w.truncated,
        package_version,
        map,
        direction: evaluated.direction,
        manuscript: evaluated.manuscript,
        evaluated: true,
        eval_findings,
    })
}

fn text_field<'a>(o: &'a Map<String, Value>, key: &str) -> &'a str {
    o.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Text of the leaves of a content tree (editorial content such as `direction[...]`).
fn json_text(v: &Value, out: &mut String, depth: usize) {
    if depth > MAX_TYPST_DEPTH {
        return;
    }
    match v {
        Value::Array(items) => items.iter().for_each(|i| json_text(i, out, depth + 1)),
        Value::Object(o) => match text_field(o, "func") {
            "text" | "symbol" => out.push_str(text_field(o, "text")),
            "space" | "linebreak" | "parbreak" => out.push(' '),
            "smartquote" => out.push(if o.get("double").and_then(Value::as_bool) == Some(true) {
                '"'
            } else {
                '\''
            }),
            _ => {
                for key in ["body", "child", "children"] {
                    if let Some(c) = o.get(key) {
                        json_text(c, out, depth + 1);
                    }
                }
            }
        },
        _ => {}
    }
}

/// Typst elements that are left out on purpose (reported as ignored).
const EVAL_IGNORED: &[&str] = &[
    "h",
    "v",
    "pagebreak",
    "colbreak",
    "outline",
    "figure",
    "table",
    "line",
    "place",
    "raw",
    "equation",
    "link",
    "ref",
    "image",
    "cite",
    "bibliography",
];
/// Elements whose `body` is plain text of the paragraph.
const EVAL_INLINE: &[&str] = &[
    "strong",
    "emph",
    "underline",
    "strike",
    "overline",
    "highlight",
    "smallcaps",
    "sub",
    "super",
];

impl Walker {
    fn eval_note(&mut self, code: TypstFindingCode, element: &str) {
        if self.eval_findings.len() >= MAX_TYPST_FINDINGS {
            self.truncated = true;
        } else {
            self.eval_findings.push(EvalFinding {
                code,
                element: element.chars().take(64).collect(),
            });
        }
    }

    pub(super) fn eval_node(&mut self, v: &Value) -> Res {
        self.enter()?;
        let r = self.eval_node_inner(v);
        self.depth -= 1;
        r
    }

    fn eval_body(&mut self, o: &Map<String, Value>, key: &str) -> Res {
        match o.get(key) {
            Some(b) => self.eval_node(b),
            None => Ok(()),
        }
    }

    fn eval_node_inner(&mut self, v: &Value) -> Res {
        let Some(o) = v.as_object() else {
            return Ok(());
        };
        let func = text_field(o, "func");
        match func {
            "sequence" => {
                if let Some(children) = o.get("children").and_then(Value::as_array) {
                    for c in children {
                        self.eval_node(c)?;
                    }
                }
            }
            "text" | "symbol" => {
                let t = text_field(o, "text");
                if t.len() > MAX_TYPST_STRING_BYTES * 16 {
                    return Err(fail("input_too_large", 0));
                }
                self.push(t, 0, 0);
            }
            "space" => self.push(" ", 0, 0),
            "parbreak" => self.flush(),
            "linebreak" => {
                self.has_break = true;
                self.push("\n", 0, 0);
            }
            "smartquote" => {
                let double = o.get("double").and_then(Value::as_bool) == Some(true);
                self.push(if double { "\"" } else { "'" }, 0, 0);
            }
            "heading" => {
                self.flush();
                let level = o.get("depth").and_then(Value::as_u64).unwrap_or(1);
                self.heading = Some(u8::try_from(level).unwrap_or(u8::MAX));
                self.eval_body(o, "body")?;
                self.flush();
                self.heading = None;
            }
            "item" => {
                if o.contains_key("term") {
                    self.eval_note(TypstFindingCode::UnsupportedConstruct, "term");
                } else {
                    self.flush();
                    self.item += 1;
                    self.eval_body(o, "body")?;
                    self.flush();
                    self.item -= 1;
                }
            }
            "quote" => {
                if o.get("attribution").is_some_and(|a| !a.is_null()) {
                    self.eval_note(TypstFindingCode::IgnoredConstruct, "quote");
                }
                self.flush();
                self.quote += 1;
                self.eval_body(o, "body")?;
                self.flush();
                self.quote -= 1;
            }
            "footnote" => {
                if self.footnote > 0 {
                    self.eval_note(TypstFindingCode::UnsupportedConstruct, "footnote");
                } else {
                    self.in_footnote(&mut |w| w.eval_body(o, "body"))?;
                }
            }
            "styled" => self.eval_body(o, "child")?,
            f if EVAL_INLINE.contains(&f) => self.eval_body(o, "body")?,
            "metadata" => {
                if let Some(value) = o.get("value") {
                    self.eval_metadata(value)?;
                }
            }
            f if EVAL_IGNORED.contains(&f) => {
                self.eval_note(TypstFindingCode::IgnoredConstruct, f);
            }
            f => self.eval_note(TypstFindingCode::UnsupportedConstruct, f),
        }
        Ok(())
    }

    /// A call of the function set as the evaluation variant of the package keeps it. Other
    /// metadata is not ours and ignored.
    fn eval_metadata(&mut self, value: &Value) -> Res {
        let Some(o) = value.as_object() else {
            return Ok(());
        };
        let Some(kind) = o.get("kind").and_then(Value::as_str) else {
            return Ok(());
        };
        let Some(sig) = SIGNATURES.iter().find(|s| s.name == kind) else {
            return Ok(());
        };
        let mut ok = true;
        let mut vals: Vec<(&'static str, Val)> = Vec::new();
        for (key, v) in o {
            if key == "kind" || key == "body" {
                continue;
            }
            let Some(name) = sig
                .positional
                .iter()
                .chain(sig.named)
                .find(|n| **n == key.as_str())
            else {
                ok = false;
                continue;
            };
            match v {
                Value::Null => {}
                Value::String(s) if s.len() > MAX_TYPST_STRING_BYTES => {
                    return Err(fail("input_too_large", 0));
                }
                Value::String(s) => vals.push((name, Val::Str(s.clone()))),
                Value::Number(n) => match (n.as_i64(), n.as_f64()) {
                    (Some(i), _) => vals.push((name, Val::Int(i))),
                    (None, Some(f)) => vals.push((name, Val::Float(f))),
                    _ => ok = false,
                },
                _ => ok = false,
            }
        }
        let body = o.get("body").filter(|b| !b.is_null());
        ok = ok
            && sig
                .positional
                .iter()
                .all(|p| vals.iter().any(|(g, _)| g == p))
            && vals.iter().all(|(k, v)| valid_arg(k, v));
        match sig.content {
            Content::None => ok = ok && body.is_none(),
            Content::Read | Content::Editorial => ok = ok && body.is_some(),
        }
        if !ok {
            self.eval_note(TypstFindingCode::BadFunctionArgument, kind);
            return Ok(());
        }
        let given: Vec<(&str, &Val)> = vals.iter().map(|(k, v)| (*k, v)).collect();
        let mut editorial = None;
        if sig.content == Content::Editorial {
            let mut words = String::new();
            if let Some(b) = body {
                json_text(b, &mut words, 0);
            }
            if words.len() > MAX_TYPST_STRING_BYTES {
                return Err(fail("input_too_large", 0));
            }
            editorial = Some(words);
        }
        let node = body.unwrap_or(&Value::Null);
        self.apply(sig.name, &given, 0, editorial, &mut |w| w.eval_node(node))
    }
}
