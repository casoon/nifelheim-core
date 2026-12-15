//! Errors. Display strings are static: never manuscript text, file names or paths (NFR-08).

/// Why a manuscript could not be imported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ImportError {
    #[error("input exceeds the size limit")]
    TooLarge,
    #[error("unsupported manuscript format")]
    UnsupportedFormat,
    #[error("text is not valid UTF-8")]
    InvalidEncoding,
    #[error("no text found")]
    Empty,
    #[error("unsafe archive: {0}")]
    UnsafeArchive(&'static str),
    #[error("unsafe XML: {0}")]
    UnsafeXml(&'static str),
    #[error("malformed XML")]
    MalformedXml,
    #[error("invalid EPUB: {0}")]
    InvalidEpub(&'static str),
    #[error("invalid DOCX: {0}")]
    InvalidDocx(&'static str),
    #[error("limit reached: {0}")]
    Limit(&'static str),
    /// Typst source that cannot be read: `code` is one of `syntax_error`, `unterminated_content`,
    /// `depth_exceeded`, `input_too_large`; `offset` is a byte offset in the file.
    #[error("invalid Typst: {code} at byte {offset}")]
    Typst { code: &'static str, offset: usize },
}

impl ImportError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::TooLarge => "import_too_large",
            Self::UnsupportedFormat => "import_unsupported_format",
            Self::InvalidEncoding => "import_invalid_encoding",
            Self::Empty => "import_empty",
            Self::UnsafeArchive(_) => "import_unsafe_archive",
            Self::UnsafeXml(_) => "import_unsafe_xml",
            Self::MalformedXml => "import_malformed_xml",
            Self::InvalidEpub(_) => "import_invalid_epub",
            Self::InvalidDocx(_) => "import_invalid_docx",
            Self::Limit(_) => "import_limit",
            Self::Typst { .. } => "import_invalid_typst",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProjectError {
    #[error("i/o error: {0:?}")]
    Io(std::io::ErrorKind),
    #[error("invalid input: {0}")]
    InvalidInput(&'static str),
    #[error("project.json schema v{found} is newer than supported v{supported}")]
    TooNew { found: u32, supported: u32 },
    #[error("project.json is invalid: {0}")]
    Invalid(&'static str),
    #[error(transparent)]
    Import(#[from] ImportError),
    #[error("manuscript: {0}")]
    Manuscript(&'static str),
    #[error("source map: {0}")]
    SourceMap(&'static str),
    #[error("character bible: {0}")]
    Bible(&'static str),
}

impl ProjectError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Io(_) => "io_error",
            Self::InvalidInput(_) => "invalid_input",
            Self::TooNew { .. } | Self::Invalid(_) => "project_invalid",
            Self::Import(e) => e.code(),
            Self::Manuscript(_) => "manuscript_invalid",
            Self::SourceMap(_) => "source_map_invalid",
            Self::Bible(_) => "bible_invalid",
        }
    }
}

impl From<std::io::Error> for ProjectError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e.kind())
    }
}
