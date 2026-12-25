use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

/// An error as the API answers it.
#[derive(Clone, Debug)]
pub(crate) struct Refusal {
    status: u16,
    code: String,
    message: String,
    retry_after: Option<u64>,
    /// What else the error says.
    more: Option<Box<(&'static str, Value)>>,
}

impl Refusal {
    pub fn new(status: u16, code: &str) -> Self {
        Self {
            status,
            code: code.to_owned(),
            message: format!("The fake server says {code}."),
            retry_after: None,
            more: None,
        }
    }

    /// What a removed device is told, and whether to keep what it received.
    pub fn revoked(keep_received: bool) -> Self {
        Self {
            more: keep_received.then(|| Box::new(("keep_received", true.into()))),
            ..Self::new(403, "device_revoked")
        }
    }

    pub fn missing_chunks(ranges: &[[u64; 2]]) -> Self {
        Self {
            more: Some(Box::new(("missing", json!(ranges)))),
            ..Self::new(409, "missing_chunks")
        }
    }

    pub fn cut_short() -> Self {
        Self {
            message: "The chunk's upload was cut short.".into(),
            ..Self::new(400, "invalid_request")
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
        let mut body = json!({"error": {"code": self.code, "message": self.message}});
        if let Some(more) = self.more {
            body["error"][more.0] = more.1;
        }
        let mut response = (status, Json(body)).into_response();
        if let Some(seconds) = self.retry_after {
            response.headers_mut().insert("retry-after", seconds.into());
        }
        response
    }
}
