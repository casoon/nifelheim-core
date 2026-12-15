//! Structured validation errors. Codes are stable strings; messages are static and never
//! contain user text (NFR-08).

use std::fmt;

use crate::{ast::Pos, json::Json};

macro_rules! error_codes {
    ($($variant:ident => $code:literal, $message:literal;)+) => {
        /// Stable error code. `as_str` is the contract; never rename a released code.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum ErrorCode { $($variant),+ }

        impl ErrorCode {
            /// Every code, for schema export and exhaustiveness tests.
            pub const ALL: &'static [ErrorCode] = &[$(ErrorCode::$variant),+];

            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $code),+ }
            }

            pub const fn message(self) -> &'static str {
                match self { $(Self::$variant => $message),+ }
            }
        }
    };
}

error_codes! {
    XmlSyntax => "xml_syntax", "the document is not well-formed XML";
    InvalidEncoding => "invalid_encoding", "the document is not valid UTF-8";
    UnsupportedEncoding => "unsupported_encoding", "only UTF-8 is supported";
    InputTooLarge => "input_too_large", "the document exceeds the size limit";
    DepthExceeded => "depth_exceeded", "the document is nested too deeply";
    TooManyNodes => "too_many_nodes", "the document contains too many nodes";
    DtdForbidden => "dtd_forbidden", "DTDs and document type declarations are not allowed";
    EntityForbidden => "entity_forbidden", "only the five predefined entities and character references are allowed";
    ProcessingInstructionForbidden => "processing_instruction_forbidden", "processing instructions are not allowed";
    XincludeForbidden => "xinclude_forbidden", "XInclude is not allowed";
    UnsupportedVersion => "unsupported_version", "unsupported ONML version";
    WrongNamespace => "wrong_namespace", "the namespace must be urn:opennarration:onml:1";
    WrongRoot => "wrong_root", "the root element must be book";
    EmptyDocument => "empty_document", "the document has no root element";
    UnexpectedElement => "unexpected_element", "unknown element or element in the wrong place";
    UnexpectedText => "unexpected_text", "text is not allowed here";
    MissingElement => "missing_element", "a required element is missing";
    UnknownAttribute => "unknown_attribute", "unknown attribute";
    MissingAttribute => "missing_attribute", "a required attribute is missing";
    DuplicateAttribute => "duplicate_attribute", "duplicate attribute";
    InvalidValue => "invalid_value", "invalid attribute value";
    InvalidChar => "invalid_char", "the document contains a character that XML does not allow";
    InvalidId => "invalid_id", "ids must be ASCII, start with a letter and use only letters, digits, _ and -";
    DuplicateId => "duplicate_id", "id is not unique in the document";
    MissingNarratorRole => "missing_narrator_role", "the role narrator is required";
    UnknownRole => "unknown_role", "reference to an undeclared role";
    UnknownStyle => "unknown_style", "reference to an undeclared style";
    StyleCycle => "style_cycle", "style inheritance contains a cycle";
    ReservedStyleId => "reserved_style_id", "the id is a standard style and cannot be redeclared";
    NestedScene => "nested_scene", "scenes cannot be nested";
    OutOfRange => "out_of_range", "value is outside the allowed range";
    EmptyContent => "empty_content", "the element has no content";
}

/// One finding. Position is 1-based; `0:0` means unknown (e.g. programmatic AST).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub code: ErrorCode,
    pub line: u32,
    pub column: u32,
    /// Name of the element, only if it is a known ONML element.
    pub element: Option<&'static str>,
    /// `id` of the element, only if it is a syntactically valid id.
    pub element_id: Option<String>,
    /// Name of the offending attribute, only if it is a known ONML attribute.
    pub attribute: Option<&'static str>,
}

impl Diagnostic {
    pub fn new(code: ErrorCode, pos: Pos) -> Self {
        Self {
            code,
            line: pos.line,
            column: pos.column,
            element: None,
            element_id: None,
            attribute: None,
        }
    }

    pub fn message(&self) -> &'static str {
        self.code.message()
    }

    pub fn to_json(&self) -> Json {
        Json::obj([
            ("code", Json::str(self.code.as_str())),
            ("message", Json::str(self.message())),
            ("line", Json::Int(self.line.into())),
            ("column", Json::Int(self.column.into())),
            ("element", Json::opt_str(self.element)),
            ("element_id", Json::opt_str(self.element_id.as_deref())),
            ("attribute", Json::opt_str(self.attribute)),
        ])
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}: {}: {}",
            self.line,
            self.column,
            self.code.as_str(),
            self.message()
        )?;
        if let Some(e) = self.element {
            write!(f, " [element {e}")?;
            if let Some(id) = &self.element_id {
                write!(f, " id={id}")?;
            }
            if let Some(a) = self.attribute {
                write!(f, " attribute {a}")?;
            }
            f.write_str("]")?;
        } else if let Some(a) = self.attribute {
            write!(f, " [attribute {a}]")?;
        }
        Ok(())
    }
}

/// JSON array of diagnostics.
pub fn diagnostics_json(diags: &[Diagnostic]) -> Json {
    Json::arr(diags.iter().map(Diagnostic::to_json))
}
