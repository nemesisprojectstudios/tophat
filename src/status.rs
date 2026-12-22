// SPDX-License-Identifier: Apache-2.0

//! Status codes and messages (Nightcap's mocktail/status.h).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusCode {
    Ok,
    InvalidArgument,
    Unavailable,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    code: StatusCode,
    message: String,
}

impl Default for Status {
    fn default() -> Self {
        Status::ok()
    }
}

impl Status {
    pub fn ok() -> Status {
        Status {
            code: StatusCode::Ok,
            message: String::new(),
        }
    }

    pub fn error(code: StatusCode, message: impl Into<String>) -> Status {
        Status {
            code,
            message: message.into(),
        }
    }

    pub fn invalid(message: impl Into<String>) -> Status {
        Status::error(StatusCode::InvalidArgument, message)
    }

    pub fn is_ok(&self) -> bool {
        self.code == StatusCode::Ok
    }

    pub fn code(&self) -> StatusCode {
        self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_codes() {
        assert!(Status::ok().is_ok());
        let error = Status::error(StatusCode::InvalidArgument, "bad input");
        assert!(!error.is_ok());
        assert_eq!(error.code(), StatusCode::InvalidArgument);
        assert_eq!(error.message(), "bad input");
    }
}
