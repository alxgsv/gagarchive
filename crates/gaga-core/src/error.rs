use std::{error, fmt};

pub type Result<T> = std::result::Result<T, Error>;

/// Shared failure categories from section 6.4, plus explicit cancellation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ErrorKind {
    /// A completed lookup established that the path is absent.
    NotFound,
    /// Required data could not be obtained, including short reads.
    Unavailable,
    Malformed,
    Integrity,
    Unsupported,
    ResourceLimit,
    Cancelled,
    AlreadyExists,
    SourceChanged,
}

pub struct Error {
    kind: ErrorKind,
    operation: &'static str,
    cause: Option<Box<dyn error::Error + Send + Sync>>,
}

impl Error {
    /// Use a fixed, non-sensitive operation description. Keep external
    /// diagnostics in the source, which callers must treat as sensitive.
    pub fn new(kind: ErrorKind, operation: &'static str) -> Self {
        Self {
            kind,
            operation,
            cause: None,
        }
    }

    pub fn with_source(mut self, cause: impl error::Error + Send + Sync + 'static) -> Self {
        self.cause = Some(Box::new(cause));
        self
    }

    pub fn kind(&self) -> ErrorKind {
        self.kind
    }

    pub fn operation(&self) -> &'static str {
        self.operation
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({:?})", self.operation, self.kind)
    }
}

// Transport errors can contain signed URLs. Only explicit source access
// should reveal their contents, even when a test or host logs Debug output.
impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Error")
            .field("kind", &self.kind)
            .field("operation", &self.operation)
            .finish_non_exhaustive()
    }
}

impl error::Error for Error {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        self.cause.as_deref().map(|cause| cause as _)
    }
}
