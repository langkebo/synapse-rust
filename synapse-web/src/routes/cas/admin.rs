//! CAS service registry and user-attribute admin endpoints.

use super::*;
use crate::routes::extractors::MatrixPath;
use crate::routes::extractors::UserId;

pub(super) async fn register_service(
    State(ctx): State<SsoContext>,
    _admin: AdminUser,
    MatrixJson(body): MatrixJson<RegisterServiceBody>,
) -> Result<impl IntoResponse, ApiError> {
    let request = RegisterServiceRequest {
        service_id: body.service_id,
        name: body.name,
        description: body.description,
        service_url_pattern: body.service_url_pattern,
        allowed_attributes: body.allowed_attributes,
        allowed_proxy_callbacks: body.allowed_proxy_callbacks,
        is_require_secure: body.require_secure,
        is_single_logout: body.single_logout,
    };

    let service = ctx.cas_service.register_service(request).await?;

    Ok((StatusCode::CREATED, Json(ServiceResponse::from(service))))
}

pub(super) async fn list_services(
    State(ctx): State<SsoContext>,
    _admin: AdminUser,
) -> Result<impl IntoResponse, ApiError> {
    let services: Vec<ServiceResponse> =
        ctx.cas_service.list_services().await?.into_iter().map(ServiceResponse::from).collect();
    let total = services.len();
    Ok(Json(ServiceListResponse { services, total }))
}

pub(super) async fn delete_service(
    State(ctx): State<SsoContext>,
    _admin: AdminUser,
    MatrixPath(service_id): MatrixPath<String>,
) -> Result<impl IntoResponse, ApiError> {
    let deleted = ctx.cas_service.delete_service(&service_id).await?;

    if deleted {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found("Service not found"))
    }
}

pub(super) async fn set_user_attribute(
    State(ctx): State<SsoContext>,
    _admin: AdminUser,
    MatrixPath(user_id): MatrixPath<UserId>,
    MatrixJson(body): MatrixJson<SetAttributeBody>,
) -> Result<impl IntoResponse, ApiError> {
    let attr = ctx.cas_service.set_user_attribute(&user_id, &body.attribute_name, &body.attribute_value).await?;

    Ok(Json(serde_json::json!({
        "user_id": attr.user_id,
        "attribute_name": attr.attribute_name,
        "attribute_value": attr.attribute_value,
    })))
}

pub(super) async fn get_user_attributes(
    State(ctx): State<SsoContext>,
    _admin: AdminUser,
    MatrixPath(user_id): MatrixPath<UserId>,
) -> Result<impl IntoResponse, ApiError> {
    let attrs = ctx.cas_service.get_user_attributes(&user_id).await?;

    let response: Vec<serde_json::Value> = attrs
        .into_iter()
        .map(|a| {
            serde_json::json!({
                "name": a.attribute_name,
                "value": a.attribute_value,
            })
        })
        .collect();

    Ok(Json(response))
}
