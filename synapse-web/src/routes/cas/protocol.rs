//! CAS ticket-validation protocol endpoints (`serviceValidate`, `proxy*`, `logout`).

use super::*;
use crate::routes::extractors::MatrixQuery;
use axum::http::header;

pub(super) async fn service_validate(
    State(ctx): State<SsoContext>,
    MatrixQuery(query): MatrixQuery<ValidateQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let result = ctx.cas_service.validate_service_ticket(&query.ticket, &query.service).await.unwrap_or_else(|e| {
        tracing::warn!("CAS service ticket validation error: {}", e);
        None
    });

    match result {
        Some(ticket) => {
            let response = format!("yes\n{}\n", ticket.user_id);
            Ok(([(header::CONTENT_TYPE, "text/plain")], response))
        }
        None => Ok(([(header::CONTENT_TYPE, "text/plain")], "no\n\n".to_string())),
    }
}

pub(super) async fn proxy_validate(
    State(ctx): State<SsoContext>,
    MatrixQuery(query): MatrixQuery<ProxyValidateQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let result = ctx.cas_service.validate_proxy_ticket(&query.ticket, &query.service).await.unwrap_or_else(|e| {
        tracing::warn!("CAS proxy ticket validation error: {}", e);
        None
    });

    match result {
        Some(ticket) => {
            let response = CasValidationResponse::Success {
                user: ticket.user_id,
                attributes: std::collections::HashMap::new(),
                proxy_granting_ticket: None,
            };
            Ok(([(header::CONTENT_TYPE, "application/xml; charset=utf-8")], response.to_xml()))
        }
        None => {
            let response = CasValidationResponse::Failure {
                code: "INVALID_TICKET".to_string(),
                description: "Proxy ticket not found or invalid".to_string(),
            };
            Ok(([(header::CONTENT_TYPE, "application/xml; charset=utf-8")], response.to_xml()))
        }
    }
}

pub(super) async fn proxy(
    State(ctx): State<SsoContext>,
    MatrixQuery(query): MatrixQuery<ProxyQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let ticket = ctx.cas_service.create_proxy_ticket(&query.pgt, &query.target_service).await?;

    let response = CasValidationResponse::Success {
        user: ticket.user_id.clone(),
        attributes: std::collections::HashMap::new(),
        proxy_granting_ticket: Some(ticket.proxy_ticket_id),
    };

    Ok(([(header::CONTENT_TYPE, "application/xml; charset=utf-8")], response.to_xml()))
}

pub(super) async fn p3_service_validate(
    State(ctx): State<SsoContext>,
    MatrixQuery(query): MatrixQuery<P3ServiceValidateQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let response = ctx
        .cas_service
        .validate_service_ticket_v3(
            &query.ticket,
            &query.service,
            query.pgt_url.as_deref(),
            query.renew.unwrap_or(false),
        )
        .await?;

    Ok(([(header::CONTENT_TYPE, "application/xml; charset=utf-8")], response.to_xml()))
}

pub(super) async fn logout(
    State(_ctx): State<SsoContext>,
    MatrixQuery(query): MatrixQuery<LogoutQuery>,
) -> Result<impl IntoResponse, ApiError> {
    match query.service {
        Some(service_url) => {
            // 重定向到指定的 service URL
            Ok((StatusCode::FOUND, [(header::LOCATION, service_url)], ""))
        }
        None => {
            // 显示登出成功页面
            Ok((
                StatusCode::OK,
                [(header::CONTENT_TYPE, "text/html; charset=utf-8".to_string())],
                "<!doctype html><html><head><meta charset=\"utf-8\"></head><body><h1>Logged out successfully</h1></body></html>",
            ))
        }
    }
}
