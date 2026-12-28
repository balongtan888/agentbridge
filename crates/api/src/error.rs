//! API error type mapped onto JSON HTTP responses.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

use agentbridge_core::CoreError;
use agentbridge_device::DeviceError;
use agentbridge_model_gateway::GatewayError;
use agentbridge_session::SessionError;

#[derive(Debug)]
pub enum ApiError {
    BadRequest(String),
    Unauthorized(String),
    Forbidden(String),
    NotFound(String),
    Conflict(String),
    TooManyRequests(u64),
    BadGateway(String),
    Internal(String),
}

impl ApiError {
    pub fn message(&self) -> String {
        match self {
            ApiError::BadRequest(m)
            | ApiError::Unauthorized(m)
            | ApiError::Forbidden(m)
            | ApiError::NotFound(m)
            | ApiError::Conflict(m)
            | ApiError::BadGateway(m)
            | ApiError::Internal(m) => m.clone(),
            ApiError::TooManyRequests(secs) => format!("rate limit exceeded; retry in {secs}s"),
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            ApiError::BadRequest(_) => "bad_request",
            ApiError::Unauthorized(_) => "unauthorized",
            ApiError::Forbidden(_) => "forbidden",
            ApiError::NotFound(_) => "not_found",
            ApiError::Conflict(_) => "conflict",
            ApiError::TooManyRequests(_) => "rate_limited",
            ApiError::BadGateway(_) => "bad_gateway",
            ApiError::Internal(_) => "internal_error",
        }
    }

    pub fn status(&self) -> StatusCode {
        match self {
            ApiError::BadRequest(_) => StatusCode::BAD_REQUEST,
            ApiError::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            ApiError::Forbidden(_) => StatusCode::FORBIDDEN,
            ApiError::NotFound(_) => StatusCode::NOT_FOUND,
            ApiError::Conflict(_) => StatusCode::CONFLICT,
            ApiError::TooManyRequests(_) => StatusCode::TOO_MANY_REQUESTS,
            ApiError::BadGateway(_) => StatusCode::BAD_GATEWAY,
            ApiError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message())
    }
}

impl std::error::Error for ApiError {}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = self.status();
        let body = Json(json!({
            "error": { "code": self.code(), "message": self.message() }
        }));
        if let ApiError::TooManyRequests(secs) = &self {
            let mut resp = (status, body).into_response();
            resp.headers_mut().insert(
                "retry-after",
                secs.to_string().parse().unwrap_or_else(|_| "1".parse().unwrap()),
            );
            return resp;
        }
        (status, body).into_response()
    }
}

impl From<CoreError> for ApiError {
    fn from(err: CoreError) -> Self {
        match err {
            CoreError::Workspace(m) | CoreError::InvalidInput(m) => ApiError::BadRequest(m),
            CoreError::Forbidden(m) => ApiError::Forbidden(m),
            CoreError::NotFound(m) => ApiError::NotFound(m),
            CoreError::Device(e) => ApiError::from(e),
            CoreError::Session(e) => ApiError::from(e),
            CoreError::Gateway(e) => ApiError::from(e),
            CoreError::Storage(e) => ApiError::Internal(format!("storage error: {e}")),
            CoreError::Security(e) => ApiError::Internal(format!("security error: {e}")),
            CoreError::Io(e) => ApiError::Internal(format!("i/o error: {e}")),
        }
    }
}

impl From<DeviceError> for ApiError {
    fn from(err: DeviceError) -> Self {
        match err {
            DeviceError::InvalidPairingCode => {
                ApiError::Unauthorized("invalid or expired pairing code".into())
            }
            DeviceError::Unauthorized => ApiError::Unauthorized("invalid or revoked device token".into()),
            DeviceError::Storage(e) => ApiError::Internal(format!("storage error: {e}")),
            DeviceError::Security(e) => ApiError::Internal(format!("security error: {e}")),
        }
    }
}

impl From<SessionError> for ApiError {
    fn from(err: SessionError) -> Self {
        match err {
            SessionError::NotFound(m) => ApiError::NotFound(format!("session not found: {m}")),
            SessionError::AdapterNotFound(m) => ApiError::BadRequest(format!("unknown agent adapter: {m}")),
            SessionError::Agent(m) => ApiError::BadGateway(format!("agent error: {m}")),
            SessionError::InvalidCwd(m) => ApiError::BadRequest(format!("invalid working directory: {m}")),
            SessionError::Invalid(m) => ApiError::BadRequest(m),
            SessionError::Storage(e) => ApiError::Internal(format!("storage error: {e}")),
        }
    }
}

impl From<GatewayError> for ApiError {
    fn from(err: GatewayError) -> Self {
        match err {
            GatewayError::NotFound(m) => ApiError::NotFound(m),
            GatewayError::Invalid(m) => ApiError::BadRequest(m),
            GatewayError::Http(m) => ApiError::BadGateway(m),
            GatewayError::Upstream { status, message } => {
                ApiError::BadGateway(format!("provider returned {status}: {message}"))
            }
            GatewayError::Storage(e) => ApiError::Internal(format!("storage error: {e}")),
            GatewayError::Security(e) => ApiError::Internal(format!("security error: {e}")),
        }
    }
}
