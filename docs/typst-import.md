# Typst import

Nifelheim reads manuscripts as Typst source (`.typ`): `nifelheim onml import book.typ --out book.onml` and `nifelheim onml check book.onml --source book.typ`. Implemented are **static reading**, the directing annotations in the ONML draft and an **evaluation mode** (`--evaluate`, `typst eval` under a sandbox; `typst query` is deprecated as of Typst 0.15 and is not used). Writing back into the `.typ` does not exist yet.

## Principle

The importer **only parses** (`typst-syntax`, pinned to `=0.15.1`) and executes nothing. It opens no second file, knows no network and starts no program. Anything that would be code is reported as a finding and not read. Findings carry only a code and an offset (byte and codepoint in the original file), never manuscript text. A syntax error anywhere in the file aborts the import (`import_invalid_typst` with code and byte offset); there is no "best effort".

## Mapping

| Typst | Block |
| --- | --- |
| `= …`, `== …` | Heading with level; chapters at the flattest level that occurs, deeper levels stay headings |
| Text, blank line as separator | Paragraph |
| `\` (hard line break), `#linebreak()` in a paragraph | Verse (`\n` in the block) |
| `#quote[…]` | Quote |
| `-` and `+` | List item |
| `#footnote[…]` | Footnote, as a block directly after the referring paragraph |
| `*bold*`, `_italic_`, `#emph`, `#strong`, `#underline`, `#strike`, `#overline`, `#highlight`, `#smallcaps`, `#sub`, `#super`, `#text` | Text stays, markup is dropped |
| `#parbreak()` | Paragraph boundary |

Characters stay as in the source (no `"` → `„…“`). Only escapes (`\#`, `\u{…}`) and these shorthands are resolved: `~` → non-breaking space, `--` → –, `---` → —, `...` → …, `-?` is dropped. Consecutive spaces (also around comments) collapse into one. Comments are skipped silently.

## Findings

| Code | Meaning |
| --- | --- |
| `unsupported_construct` | Code or unknown function, not evaluated, content not read: `#let`, `#show`, `#if`, `#for`, `#while`, `{…}`, `(…)`, variables, `#read`, `#image`, `#csv`/`#json`/…, `#plugin`, `#eval`, `#sys.inputs`, `#datetime.today()`, every `#import` except the line of the function set, term lists (`/ Term: …`) |
| `unsupported_include` | `#include` (never resolved) |
| `ignored_construct` | deliberately left out: `#set`, raw, formulas, labels, references, links, `#pagebreak`, `#outline`, `#figure`, `#table`, spacing, `attribution:` of a quote |
| `unsupported_package_version` | Import of `nifelheim` without a version or with one other than `1.0.x`; or function set without an import line |
| `bad_function_argument` | Call of the function set with a non-literal, unknown, missing or out-of-range argument; the content is then not read |
| `unmapped_direction` | a valid directing annotation that a block cannot carry: a partial `say`/`skip`/`pronounce` or a `direction` in the middle of a heading (the annotation is dropped) |

Hard aborts (error code `import_invalid_typst`): `syntax_error`, `unterminated_content`, `depth_exceeded` (nesting above 256), `input_too_large` (more than 5 million nodes, more than 4096 argument nodes on one call, a string above 64 KiB). In addition, the general import limits (128 MiB, block count, text size). There are at most 10,000 findings; further ones are reported as truncated.

## Function set `nifelheim`

Directing sits directly in the source and stays invisible in the PDF. The functions are the ONML elements 1:1 and are generated from the schema (`scripts/gen-typst-package.py`; the source of truth is `nifelheim onml schema --json`); the package version has the ONML version as `MAJOR.MINOR` (ONML 1.0 → package `1.0.x`).

| Function | ONML | in the PDF |
| --- | --- | --- |
| `role(id, name, description:, default-style:)` | `<role>` | invisible |
| `style(id, description:, extends:)` | `<style>` | invisible |
| `say(role, style:, intensity:, rate:, pitch:, gain:)[…]` | `<say>` | content visible |
| `em(level:)[…]` | `<em>` | emphasised |
| `pause(ms)` | `<pause>` | invisible |
| `direction[…]` | `<direction>` | invisible, content is **not** read as text |
| `skip(type, reason)[…]` | `<skip>` | content visible |
| `pronounce(spoken)[…]` | `<pronounce as>` | content visible |
| `verse[…]` | `<verse>` | content visible |

Ranges: `intensity` 0 to 1, `rate` 0.5 to 2, `pitch` −6 to 6, `gain` −12 to 6, `pause ms` integer 0 to 30000, `em level` ∈ `none`, `reduced`, `moderate`, `strong`. Deviation from ONML: `as` is a keyword in Typst, so the argument of `pronounce` is **positional** only (`spoken` in the package). With `#import "@local/nifelheim:1.0.0"` (without `*`) the functions are also available as `nifelheim.say(…)`.

```typst
#import "@local/nifelheim:1.0.0": *
#role("anna", "Anna", default-style: "friendly")

= First chapter

The lighthouse stood alone. #say("anna", rate: 1.1)[Who is there?] #pause(600)
```

Install the package (not needed for the import, only for Typst itself):

```sh
nifelheim onml typst-package "$HOME/Library/Application Support/typst/packages"
```

This writes `local/nifelheim/1.0.0/{typst.toml,nifelheim.typ}` into the given folder and overwrites nothing. The checked-in source is in `packages/typst/nifelheim/1.0.0/`; a test checks that it matches the generator. Publishing under `@preview` is not part of this stage.

The importer reads the calls itself from the syntax tree (a fixed function table in the core, checked against the schema by a test). Text in the content of `say`, `em`, `skip`, `pronounce` and `verse` ends up in the paragraph; `verse` turns the block into a verse. **Directing in ONML:** `say` becomes a `<say role=…>` with style, rate, pitch and level; `em`, `pronounce`, `verse` and `pause` within the text become the inline elements of the same name, `skip` becomes `<skip>`, a pause between blocks becomes `<pause>`, `direction` becomes `<direction>`; `role` and `style` fill `<roles>` and `<styles>` (the role `narrator` is always there and can be overridden). The text between the calls stays `narrator`. A block is split into several elements at these boundaries; each carries the block's `src` and a range in `sourcemap.json`. Unknown roles and styles are reported only by the ONML validator (`unknown_role`, `unknown_style`). A `say` across paragraph boundaries is split per paragraph; pauses and directions without text of their own attach to the end of the previous block. In a heading, only a `say` over the whole text takes effect; parts of it or a `direction` in the middle are dropped with `unmapped_direction`.

## Source map

Next to `book.sourcemap.json` (ONML element → block and codepoints), `onml import` writes a second sidecar `book.typst-map.json` for `.typ` input (`--typst-map` changes the path): pieces of a block (`text`, codepoints relative to the block start) mapped to byte spans of the `.typ` file (`bytes`, in the original file, a BOM counts). It belongs to the extraction hash and the file hash; `TypstMap::validate` checks hashes, character boundaries and ascending, non-overlapping pieces. The same input yields the same files.

Several files (`--file`, repeatable) and the evaluation mode write version 2 with `files` (name, SHA-256) and `file` per entry; a single statically read file stays version 1. Entries that only the evaluation produces carry `evaluated: true` and `bytes: [0, 0]`; they are blocked for later write-back.

## Evaluation mode

```sh
nifelheim onml import book.typ --evaluate --out book.onml
nifelheim onml import book.typ --evaluate --root . --file ch2.typ --file ch3.typ --out book.onml
nifelheim onml check book.onml --source book.typ --evaluate --file ch2.typ --file ch3.typ
```

Only on explicit instruction (`--evaluate`, macOS only, needs `typst` 0.15.1 or later on the `PATH` and `sandbox-exec`); there is no silent switch and no fallback without a sandbox. Typst then executes the document so that macros, custom functions, loops, `#let` and `#include` can be read. `--file` names further files in book order (they must lie under `--root`, default: the folder of the first file); `check --source` needs the same arguments as the import.

- **Sandbox:** no network; writing only into an empty temporary directory; reading only under `--root` (also across symlinks), the temporary directory, the `typst` binary and system paths; empty environment. `#read`/`#include`/`#image` outside the root fail (`eval_failed`).
- **Packages:** only `@local/nifelheim:1.0.x`, provided locally by the core; every other import, including `@preview`, aborts up front with `unsupported_package`.
- **Limits:** 30 s, 64 MiB output, 2 GiB memory (by polling, with a short delay); `eval_timeout`, `eval_output_too_large`, `eval_memory_limit`. `typst` versions older than 0.15.1 are rejected, newer ones accepted with a warning (`newer_than_tested`).
- **What is read is the content tree before the `#show` rules.** Macro expansion, loops and includes are visible, a `#show` rule that replaces text is not. The text can therefore differ from the typeset PDF.
- **Source map:** blocks whose text also occurs statically keep their byte span; everything else is `evaluated: true` and blocked for write-back. Findings of the evaluation (`eval_findings`) name only the Typst element name and the finding code, never text.

## Limits

Statically, `#include` is not resolved (use `--evaluate` for that), there is no scene level (`--scene-level` is not implemented), no write-back into the `.typ` (blocked until released) and no time budget for the analysis (the parser is linear, size is bounded by node count and input size).
