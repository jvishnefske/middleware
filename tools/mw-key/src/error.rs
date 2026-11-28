//! Errors named after the `DOMException`s WebCrypto throws.

use std::fmt;

/// A failed call, named after the `DOMException` a browser's
/// `crypto.subtle` would throw for the same mistake.
///
/// Messages never carry key material or PINs.
#[derive(Debug, Clone, PartialEq, Eq)]
// The variant names are the DOMException names, `Error` suffix included.
#[allow(clippy::enum_variant_names)]
pub enum Error {
    /// The algorithm, format, curve, parameter value or token mechanism is
    /// not supported (`NotSupportedError`).
    NotSupportedError(String),
    /// The key may not be used this way: missing usage, wrong algorithm,
    /// wrong key type, or not extractable (`InvalidAccessError`).
    InvalidAccessError(String),
    /// The key data or parameters are malformed (`DataError`).
    DataError(String),
    /// The operation failed: a tag that does not verify, a token error,
    /// an input of the wrong length for the mechanism (`OperationError`).
    OperationError(String),
    /// The arguments are invalid for the algorithm: usages it does not
    /// allow, no usages for a secret or private key, an extractable HKDF
    /// key (`SyntaxError`).
    SyntaxError(String),
    /// No key has the label (`NotFoundError`). Token backends only.
    NotFoundError(String),
}

impl Error {
    /// The DOMException name, e.g. `"InvalidAccessError"`.
    pub fn name(&self) -> &'static str {
        match self {
            Error::NotSupportedError(_) => "NotSupportedError",
            Error::InvalidAccessError(_) => "InvalidAccessError",
            Error::DataError(_) => "DataError",
            Error::OperationError(_) => "OperationError",
            Error::SyntaxError(_) => "SyntaxError",
            Error::NotFoundError(_) => "NotFoundError",
        }
    }

    /// The message, without the name.
    pub fn message(&self) -> &str {
        match self {
            Error::NotSupportedError(m)
            | Error::InvalidAccessError(m)
            | Error::DataError(m)
            | Error::OperationError(m)
            | Error::SyntaxError(m)
            | Error::NotFoundError(m) => m,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.name(), self.message())
    }
}

impl std::error::Error for Error {}

/// `Result` with [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn not_supported(m: impl Into<String>) -> Error {
    Error::NotSupportedError(m.into())
}
pub(crate) fn invalid_access(m: impl Into<String>) -> Error {
    Error::InvalidAccessError(m.into())
}
pub(crate) fn data(m: impl Into<String>) -> Error {
    Error::DataError(m.into())
}
pub(crate) fn operation(m: impl Into<String>) -> Error {
    Error::OperationError(m.into())
}
pub(crate) fn syntax(m: impl Into<String>) -> Error {
    Error::SyntaxError(m.into())
}
