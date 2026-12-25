use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    NotFound,
    StaleRef,
    FocusLost,
    ModifiersHeld,
    ElevationMismatch,
    Minimized,
    BlankCapture,
    Timeout,
    Unsupported,
    InvalidInput,
    IpcError,
    Win32Error,
    UiaError,
    CdpError,
    IoError,
    Internal,
    PolicyDenied,
}

impl ErrorCode {
    pub fn as_abi_status(self) -> i32 {
        match self {
            ErrorCode::NotFound => 1,
            ErrorCode::StaleRef => 2,
            ErrorCode::FocusLost => 3,
            ErrorCode::ModifiersHeld => 4,
            ErrorCode::ElevationMismatch => 5,
            ErrorCode::Minimized => 6,
            ErrorCode::BlankCapture => 7,
            ErrorCode::Timeout => 8,
            ErrorCode::Unsupported => 9,
            ErrorCode::InvalidInput => 10,
            ErrorCode::IpcError => 11,
            ErrorCode::Win32Error => 12,
            ErrorCode::UiaError => 13,
            ErrorCode::CdpError => 14,
            ErrorCode::IoError => 15,
            ErrorCode::Internal => 16,
            ErrorCode::PolicyDenied => 17,
        }
    }
}

#[derive(Debug, Error)]
#[error("[{code:?}] {message}")]
pub struct WinCtlError {
    pub code: ErrorCode,
    pub message: String,
}

impl WinCtlError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn not_found(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::NotFound, msg)
    }

    pub fn stale_ref(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::StaleRef, msg)
    }

    pub fn invalid(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidInput, msg)
    }

    pub fn uia(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::UiaError, msg)
    }

    pub fn cdp(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::CdpError, msg)
    }

    pub fn win32(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::Win32Error, msg)
    }

    pub fn ipc(msg: impl Into<String>) -> Self {
        Self::new(ErrorCode::IpcError, msg)
    }
}

impl From<std::io::Error> for WinCtlError {
    fn from(e: std::io::Error) -> Self {
        Self::new(ErrorCode::IoError, e.to_string())
    }
}

impl From<windows::core::Error> for WinCtlError {
    fn from(e: windows::core::Error) -> Self {
        Self::new(ErrorCode::Win32Error, format!("{e} (0x{:08X})", e.code().0 as u32))
    }
}

pub type Result<T> = std::result::Result<T, WinCtlError>;
