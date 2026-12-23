use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::json;

/// An error as the API answers it.
#[derive(Clone, Debug)]
pub(crate) struct Refusal {
    status: u16,
    code: String,
    retry_after: Option<u64>,
    keep_received: bool,
}

impl Refusal {
    pub fn new(status: u16, code: &str) -> Self {
        Self {
            status,
            code: code.to_owned(),
            retry_after: None,
            keep_received: false,
        }
    }

    /// What a removed device is told, and whether to keep what it received.
    pub fn revoked(keep_received: bool) -> Self {
        Self {
            keep_received,
            ..Self::new(403, "device_revoked")
        }
    }

    pub fn after(mut self, seconds: u64) -> Self {
        self.retry_after = Some(seconds);
        self
    }
}

pub(crate) fn refuse<T>(status: u16, code: &str) -> Result<T, Refusal> {
    Err(Refusal::new(status, code))
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.status).expect("written in this crate");
        let message = format!("The fake server says {}.", self.code);
        let mut body = json!({"error": {"code": self.code, "message": message}});
        if self.keep_received {
            body["error"]["keep_received"] = true.into();
        }
        let mut response = (status, Json(body)).into_response();
        if let Some(seconds) = self.retry_after {
            response.headers_mut().insert("retry-after", seconds.into());
        }
        response
    }
}
