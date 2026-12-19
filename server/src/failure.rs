//! Error answers of the website's API.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;

/// An error answer: a status, and a message for the user.
#[derive(Debug)]
pub struct Failure(pub StatusCode, pub String);

impl Failure {
    pub fn bad(message: impl Into<String>) -> Self {
        Self(StatusCode::BAD_REQUEST, message.into())
    }

    /// Something went wrong with the server's own files. The details, such as folder
    /// names, go to its log rather than to whoever is asking.
    pub fn unsaved(err: anyhow::Error) -> Self {
        eprintln!("warning: {err:#}");
        Self(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The server couldn't save that. Its log says why.".into(),
        )
    }
}

impl From<anyhow::Error> for Failure {
    fn from(err: anyhow::Error) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, format!("{err:#}"))
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (self.0, Json(serde_json::json!({ "error": self.1 }))).into_response()
    }
}
