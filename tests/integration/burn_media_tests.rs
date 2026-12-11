#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! B4：焚毁事件的媒体清理。
//!
//! 覆盖两条契约：
//! 1. 同一 `mxc://` 被多个焚毁事件共享时，只有**最后一个**引用解除才删除文件；
//! 2. 登记的上传者与 `media_metadata.uploader_user_id` 不一致时，绝不删除文件
//!    （防止客户端把别人的媒体挂到自己的事件上借焚毁流程删掉）。

use std::sync::Arc;

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::{json, Value};
use synapse_services::burn_after_read_service::{BurnAfterReadService, RoomMediaDeleter};
use synapse_storage::admin_media::AdminMediaStorage;
use synapse_storage::burn_after_read::{BurnAfterReadStorage, BurnAfterReadStoreApi};
use tower::ServiceExt;

fn upload(uri: &str, token: &str, bytes: Vec<u8>) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/octet-stream")
        .body(Body::from(bytes))
        .unwrap()
}

async fn call(app: &axum::Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(super::with_local_connect_info(request)).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

/// 注册用户并返回 `(access_token, user_id)`。
async fn register(app: &axum::Router, username: &str) -> (String, String) {
    let request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/register")
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "username": username,
                "password": "Password123!",
                "auth": { "type": "m.login.dummy" }
            })
            .to_string(),
        ))
        .unwrap();
    let (status, value) = call(app, request).await;
    assert_eq!(status, StatusCode::OK, "注册必须是 200：{value}");
    let token = value["access_token"].as_str().expect("注册必须返回 access_token").to_string();
    let user_id = value["user_id"].as_str().expect("注册必须返回 user_id").to_string();
    (token, user_id)
}

async fn upload_mxc(app: &axum::Router, token: &str) -> String {
    let (status, uploaded) =
        call(app, upload("/_matrix/media/v3/upload?filename=burn.bin", token, vec![0x42u8; 64])).await;
    assert_eq!(status, StatusCode::OK, "上传必须 200：{uploaded}");
    uploaded["content_uri"].as_str().expect("必须返回 content_uri").to_string()
}

fn burn_media_service(ctx: &super::TestContext) -> BurnAfterReadService {
    let storage: Arc<dyn BurnAfterReadStoreApi> = Arc::new(BurnAfterReadStorage::new(&ctx.pool));
    let media = Arc::new(ctx.state.services.core.media_service.clone());
    let media_storage = Arc::new(AdminMediaStorage::new(&ctx.pool));
    BurnAfterReadService::new(storage).with_media_deleter(Arc::new(RoomMediaDeleter::new(media, media_storage)))
}

async fn media_metadata_rows(ctx: &super::TestContext, mxc_url: &str) -> i64 {
    let media_id = mxc_url.rsplit('/').next().expect("mxc url");
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM media_metadata WHERE media_id = $1")
        .bind(media_id)
        .fetch_one(&*ctx.pool)
        .await
        .unwrap()
}

/// 共享媒体：解除第一个事件的引用时不删文件；解除最后一个引用时删除。
#[tokio::test]
async fn burn_media_purge_deletes_only_after_last_reference() {
    let Some(ctx) = super::TestContext::new().await else {
        return;
    };
    let (token, user_id) = register(&ctx.app, "burn_media_shared").await;
    let mxc_url = upload_mxc(&ctx.app, &token).await;

    let storage = Arc::new(BurnAfterReadStorage::new(&ctx.pool));
    storage.add_burn_media("$burn_media_e1", &mxc_url, None, &user_id).await.unwrap();
    storage.add_burn_media("$burn_media_e2", &mxc_url, None, &user_id).await.unwrap();

    let service = burn_media_service(&ctx);

    assert!(!service.purge_event_media("$burn_media_e1").await.unwrap(), "e2 仍引用同一媒体时不得删除文件");
    assert!(storage.list_burn_media("$burn_media_e1").await.unwrap().is_empty(), "e1 自己的登记必须解除");
    assert_eq!(media_metadata_rows(&ctx, &mxc_url).await, 1, "共享媒体的元数据必须保留");

    assert!(service.purge_event_media("$burn_media_e2").await.unwrap(), "最后一个引用解除时必须删除文件");
    assert_eq!(media_metadata_rows(&ctx, &mxc_url).await, 0, "删除后媒体元数据必须消失");
    assert!(storage.list_burn_media("$burn_media_e2").await.unwrap().is_empty(), "e2 的登记必须解除");
}

/// 上传者不匹配时不得删除文件（越权删除防护）。
#[tokio::test]
async fn burn_media_purge_refuses_foreign_uploader() {
    let Some(ctx) = super::TestContext::new().await else {
        return;
    };
    let (owner_token, _owner_id) = register(&ctx.app, "burn_media_owner").await;
    let (_intruder_token, intruder_id) = register(&ctx.app, "burn_media_intruder").await;
    let mxc_url = upload_mxc(&ctx.app, &owner_token).await;

    let storage = Arc::new(BurnAfterReadStorage::new(&ctx.pool));
    storage.add_burn_media("$burn_media_foreign", &mxc_url, None, &intruder_id).await.unwrap();

    let service = burn_media_service(&ctx);
    assert!(!service.purge_event_media("$burn_media_foreign").await.unwrap(), "上传者不匹配时不得删除文件");
    assert_eq!(media_metadata_rows(&ctx, &mxc_url).await, 1, "别人的媒体元数据必须保留");
}

/// 创建房间并返回 room_id。
async fn create_room(app: &axum::Router, token: &str) -> String {
    let request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/createRoom")
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "name": "media ref", "preset": "private_chat" }).to_string()))
        .unwrap();
    let (status, value) = call(app, request).await;
    assert_eq!(status, StatusCode::OK, "createRoom 必须 200：{value}");
    value["room_id"].as_str().expect("必须返回 room_id").to_string()
}

/// 发送一条在 `content.url` 中引用该媒体的房间事件。
async fn send_message_referencing(app: &axum::Router, token: &str, room_id: &str, mxc_url: &str) {
    let txn = format!("txn_{}", rand::random::<u32>());
    let request = Request::builder()
        .method("PUT")
        .uri(format!("/_matrix/client/v3/rooms/{room_id}/send/m.room.message/{txn}"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "msgtype": "m.image", "body": "burn.bin", "url": mxc_url }).to_string()))
        .unwrap();
    let (status, value) = call(app, request).await;
    assert_eq!(status, StatusCode::OK, "发送引用媒体的消息必须 200：{value}");
}

/// B5：房间事件图仍引用同一媒体时，不能只因为焚毁登记清空就删文件。
#[tokio::test]
async fn burn_media_purge_keeps_media_referenced_by_room_event() {
    let Some(ctx) = super::TestContext::new().await else {
        return;
    };
    let (token, user_id) = register(&ctx.app, "burn_media_event_ref").await;
    let mxc_url = upload_mxc(&ctx.app, &token).await;
    let room_id = create_room(&ctx.app, &token).await;
    send_message_referencing(&ctx.app, &token, &room_id, &mxc_url).await;

    let storage = Arc::new(BurnAfterReadStorage::new(&ctx.pool));
    storage.add_burn_media("$burn_media_event_ref", &mxc_url, None, &user_id).await.unwrap();

    let service = burn_media_service(&ctx);
    assert!(
        !service.purge_event_media("$burn_media_event_ref").await.unwrap(),
        "普通房间事件仍引用该媒体时不得删除文件"
    );
    assert_eq!(media_metadata_rows(&ctx, &mxc_url).await, 1, "被其它事件引用的媒体必须保留");
}

/// B6：缩略图与主媒体一起统计引用并清理，不能永久残留。
#[tokio::test]
async fn burn_media_purge_deletes_thumbnail_too() {
    let Some(ctx) = super::TestContext::new().await else {
        return;
    };
    let (token, user_id) = register(&ctx.app, "burn_media_thumb").await;
    let main_url = upload_mxc(&ctx.app, &token).await;
    let thumb_url = upload_mxc(&ctx.app, &token).await;

    let storage = Arc::new(BurnAfterReadStorage::new(&ctx.pool));
    storage.add_burn_media("$burn_media_thumb", &main_url, Some(&thumb_url), &user_id).await.unwrap();

    let service = burn_media_service(&ctx);
    assert!(service.purge_event_media("$burn_media_thumb").await.unwrap(), "无人引用时主媒体必须被删除");
    assert_eq!(media_metadata_rows(&ctx, &main_url).await, 0, "主媒体元数据必须消失");
    assert_eq!(media_metadata_rows(&ctx, &thumb_url).await, 0, "缩略图元数据也必须消失");
}
