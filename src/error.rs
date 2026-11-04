//! API errors. Internal details are logged, never returned to the client.
use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::json;

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("Sign in to continue.")]
    Unauthorized,
    #[error("{0}")]
    Forbidden(String),
    #[error("Not found.")]
    NotFound,
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Rule(String),
    #[error("Too many attempts. Wait a few minutes and try again.")]
    TooMany,
    #[error("Something went wrong on the server.")]
    Internal(#[from] anyhow::Error),
}

pub type Result<T> = std::result::Result<T, AppError>;

pub fn rule<T>(msg: impl Into<String>) -> Result<T> {
    Err(AppError::Rule(msg.into()))
}

impl From<sqlx::Error> for AppError {
    fn from(e: sqlx::Error) -> Self {
        if matches!(e, sqlx::Error::RowNotFound) {
            return AppError::NotFound;
        }
        if let Some(db) = e.as_database_error() {
            let code = db.code().unwrap_or_default().to_string();
            if code.starts_with("LW") {
                return AppError::Rule(db.message().to_string());
            }
            match code.as_str() {
                "23505" => return AppError::Conflict("That code or number is already in use.".into()),
                "23503" => {
                    return AppError::Conflict(
                        "This record is used by other records, or refers to a record that does not exist.".into(),
                    );
                }
                "23514" => return AppError::Rule(format!("A value breaks a rule ({}).", db.constraint().unwrap_or("check"))),
                "23502" => return AppError::BadRequest("A required value is missing.".into()),
                "22P02" | "22007" | "22008" | "22003" | "22023" => {
                    return AppError::BadRequest(format!("A value has the wrong format: {}", db.message()));
                }
                "40001" | "40P01" => return AppError::Conflict("Another change got there first. Try again.".into()),
                _ => {}
            }
        }
        AppError::Internal(e.into())
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let status = match &self {
            AppError::Unauthorized => StatusCode::UNAUTHORIZED,
            AppError::Forbidden(_) => StatusCode::FORBIDDEN,
            AppError::NotFound => StatusCode::NOT_FOUND,
            AppError::BadRequest(_) => StatusCode::BAD_REQUEST,
            AppError::Conflict(_) => StatusCode::CONFLICT,
            AppError::Rule(_) => StatusCode::UNPROCESSABLE_ENTITY,
            AppError::TooMany => StatusCode::TOO_MANY_REQUESTS,
            AppError::Internal(e) => {
                tracing::error!("internal error: {e:#}");
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };
        (status, Json(json!({ "error": self.to_string() }))).into_response()
    }
}
