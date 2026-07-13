//! Error classification

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorClass {
    Ok,
    Timeout,
    Connect,
    Auth,
    HttpStatus,
    ApiError,
    Parse,
    VersionUnsupported,
    TooLarge,
    Io,
    Internal,
}

impl ErrorClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Timeout => "timeout",
            Self::Connect => "connect",
            Self::Auth => "auth",
            Self::HttpStatus => "http_status",
            Self::ApiError => "api_error",
            Self::Parse => "parse",
            Self::VersionUnsupported => "version_unsupported",
            Self::TooLarge => "too_large",
            Self::Io => "io",
            Self::Internal => "internal",
        }
    }
}
