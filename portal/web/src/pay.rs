//! `POST /pay/cryptobot` — CryptoBot webhook. The core checks
//! `crypto-pay-api-signature` (HMAC-SHA256 with key SHA-256(token) over the
//! raw body, constant time) and credits `invoice_paid` once; a repeated
//! delivery answers 200 without crediting again.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use nyqorix_portal_core::payments::cryptobot::SIGNATURE_HEADER;
use nyqorix_portal_core::{AppState, PortalError};

pub(crate) async fn cryptobot(
    State(app): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let sig = headers
        .get(SIGNATURE_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    match app.portal.cryptobot_webhook(&body, sig).await {
        Ok(Some(out)) => {
            if out.newly_paid {
                tracing::info!(payment = %out.payment.id, "CryptoBot payment credited (webhook)");
            }
            (StatusCode::OK, "ok").into_response()
        }
        Ok(None) => (StatusCode::OK, "ok").into_response(),
        Err(PortalError::Forbidden) => (StatusCode::FORBIDDEN, "bad signature").into_response(),
        Err(PortalError::PaymentProviderUnavailable) => {
            (StatusCode::NOT_FOUND, "cryptobot is not enabled").into_response()
        }
        // An invoice that is not ours: retrying will not help.
        Err(PortalError::NotFound) => {
            tracing::warn!(
                code = "not_found",
                "CryptoBot webhook for an unknown payment"
            );
            (StatusCode::OK, "ok").into_response()
        }
        Err(e @ (PortalError::InvalidInput(_) | PortalError::Blocked)) => {
            tracing::warn!(code = e.code(), error = %e, "CryptoBot webhook refused");
            (StatusCode::BAD_REQUEST, "bad request").into_response()
        }
        // Database trouble: let CryptoBot retry later.
        Err(e) => {
            tracing::error!(code = e.code(), error = %e, "CryptoBot webhook failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "retry later").into_response()
        }
    }
}
