use thiserror::Error;

/// Errors produced by scanner discovery, transport, protocol, imaging, and export operations.
#[derive(Debug, Error)]
pub enum ScanError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("USB error: {0}")]
    Usb(String),

    #[error("Protocol error: {0}")]
    Protocol(String),

    #[error("Epson interpreter error: {0}")]
    Interpreter(String),

    #[error("Image error: {0}")]
    Image(String),

    #[error("No scanner available: {0}")]
    NoScanner(String),

    #[error("Invalid scan rectangle: {0}")]
    InvalidRect(String),

    #[error("Scan cancelled")]
    Cancelled,
}

impl From<image::ImageError> for ScanError {
    fn from(err: image::ImageError) -> Self {
        Self::Image(err.to_string())
    }
}
