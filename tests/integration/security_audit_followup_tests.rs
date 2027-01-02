//! Regression tests for the second-round security audit follow-ups.

use std::sync::Arc;

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use base64::engine::general_purpose::STANDARD_NO_PAD;
use base64::Engine as _;
use ed25519_dalek::Signer;
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{json, Value};
use sha1::Sha1;
use synapse_web::federation::signing::canonical_federation_request_bytes;
use tower::ServiceExt;

async fn setup_federation_app(
) -> (axum::Router, Arc<sqlx::PgPool>, String, ed25519_dalek::SigningKey, Arc<synapse_rust::cache::CacheManager>) {
    let key_id = "ed25519:test";
    let signing_key_seed = [23u8; 32];
    let signing_key_b64 = STANDARD_NO_PAD.encode(signing_key_seed);
    let signing_key = ed25519_dalek::SigningKey::from_bytes(&signing_key_seed);

    let pool = super::require_test_pool().await;
    let mut container = synapse_services::ServiceContainer::new_test_with_pool(pool.clone()).await;
    super::config_mut(&mut container).server.name = "localhost".to_string();
    container.core.server_name = "localhost".to_string();
    super::config_mut(&mut container).federation.enabled = true;
    super::config_mut(&mut container).federation.allow_ingress = true;
    super::config_mut(&mut container).federation.server_name = "localhost".to_string();
    super::config_mut(&mut container).federation.key_id = Some(key_id.to_string());
    super::config_mut(&mut container).federation.signing_key = Some(signing_key_b64.clone());
    let _ = container.federation.key_rotation_manager.initialize(&signing_key_b64, key_id).await;
    assert!(container.federation.key_rotation_manager.get_current_key().await.expect("key read").is_some());
    let cache = Arc::new(synapse_rust::cache::CacheManager::new(&synapse_rust::cache::CacheConfig::default()));
    let state = synapse_web::routes::state::AppState::new(container, cache.clone());
    let app = synapse_web::create_router(state);
    (app, pool, key_id.to_string(), signing_key, cache)
}

async fn register_remote_verify_key(
    cache: &synapse_rust::cache::CacheManager,
    origin: &str,
    key_id: &str,
    signing_key: &ed25519_dalek::SigningKey,
) {
    let public_key_b64 = STANDARD_NO_PAD.encode(signing_key.verifying_key().to_bytes());
    let cache_key = format!("federation:verify_key:{origin}:{key_id}");
    let _ = cache.set::<String>(&cache_key, public_key_b64, 3600).await;
}

fn signed_fed_request_as(
    method: &str,
    uri: &str,
    origin: &str,
    destination: &str,
    key_id: &str,
    signing_key: &ed25519_dalek::SigningKey,
    content: Option<&Value>,
) -> Request<Body> {
    let signed_bytes = canonical_federation_request_bytes(method, uri, origin, destination, content).unwrap();
    let sig = signing_key.sign(&signed_bytes);
    let sig_b64 = STANDARD_NO_PAD.encode(sig.to_bytes());
    let mut builder = Request::builder().method(method).uri(uri).header(
        "Authorization",
        format!("X-Matrix origin=\"{origin}\",destination=\"{destination}\",key=\"{key_id}\",sig=\"{sig_b64}\""),
    );
    if content.is_some() {
        builder = builder.header("Content-Type", "application/json");
    }
    builder.body(Body::from(content.map(Value::to_string).unwrap_or_default())).unwrap()
}

async fn register_user(app: &axum::Router, username: &str) -> (String, String) {
    let request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/register")
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "username": format!("{}_{}", username, rand::random::<u32>()),
                "password": "Password123!",
                "auth": { "type": "m.login.dummy" }
            })
            .to_string(),
        ))
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    (json["access_token"].as_str().unwrap().to_string(), json["user_id"].as_str().unwrap().to_string())
}

fn totp_code_now(secret: &[u8]) -> String {
    let step = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("clock").as_secs() / 30;
    let mut mac = Hmac::<Sha1>::new_from_slice(secret).expect("hmac");
    mac.update(&step.to_be_bytes());
    let hash = mac.finalize().into_bytes();
    let offset = (hash[19] & 0x0f) as usize;
    let binary = ((u32::from(hash[offset]) & 0x7f) << 24)
        | (u32::from(hash[offset + 1]) << 16)
        | (u32::from(hash[offset + 2]) << 8)
        | u32::from(hash[offset + 3]);
    format!("{:06}", binary % 1_000_000)
}

async fn create_room_with_version(app: &axum::Router, token: &str, room_version: &str) -> String {
    let request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/createRoom")
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "preset": "public_chat", "room_version": room_version }).to_string()))
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 2048).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    json["room_id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn registration_dummy_stage_cannot_bypass_required_token() {
    let (app, _state) = super::setup_fresh_test_app_with_raw_config(|config| {
        config.server.enable_registration = true;
        config.server.registration_requires_token = true;
        config.server.enable_registration_without_verification = true;
    })
    .await;

    let request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/register")
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "username": format!("bypass_{}", rand::random::<u32>()),
                "password": "Password123!",
                "auth": { "type": "m.login.dummy" }
            })
            .to_string(),
        ))
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app, request).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST, "dummy UIA stage must not bypass a required token");
    let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
    let body = String::from_utf8_lossy(&body);
    assert!(body.contains("Registration token required"), "unexpected body: {body}");
}

#[tokio::test]
async fn notary_query_rejects_invalid_key_id() {
    let app = super::setup_fresh_test_app().await;
    let request = Request::builder()
        .method("GET")
        .uri("/_matrix/key/v2/query/localhost/ed25519:bad..id")
        .body(Body::empty())
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app, request).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST, "malformed key_id must be rejected before outbound fetch");
}

#[tokio::test]
async fn send_join_v2_rejects_origin_blocked_by_server_acl() {
    let (app, _pool, _local_key_id, _local_signing_key, cache) = setup_federation_app().await;
    let remote_origin = "evil.example";
    let remote_key_id = "ed25519:remote_acl_v2";
    let remote_signing_key = ed25519_dalek::SigningKey::from_bytes(&[67u8; 32]);
    register_remote_verify_key(&cache, remote_origin, remote_key_id, &remote_signing_key).await;

    let (token, _creator_id) = register_user(&app, "acl_v2_creator").await;
    let room_id = create_room_with_version(&app, &token, "12").await;
    let acl_request = Request::builder()
        .method("PUT")
        .uri(format!("/_matrix/client/v3/rooms/{room_id}/state/m.room.server_acl/"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "allow": ["localhost"], "deny": ["*"] }).to_string()))
        .unwrap();
    let acl_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), acl_request).await.unwrap();
    assert_eq!(acl_response.status(), StatusCode::OK);

    let remote_user = format!("@joiner:{remote_origin}");
    let event_id = format!("$join_acl_v2_{}:localhost", rand::random::<u32>());
    let body = json!({
        "type": "m.room.member",
        "content": { "membership": "join" },
        "sender": remote_user,
        "state_key": remote_user,
        "room_id": room_id,
        "event_id": event_id,
        "origin": remote_origin,
        "origin_server_ts": chrono::Utc::now().timestamp_millis()
    });
    let uri = format!("/_matrix/federation/v2/send_join/{room_id}/{event_id}");
    let request =
        signed_fed_request_as("PUT", &uri, remote_origin, "localhost", remote_key_id, &remote_signing_key, Some(&body));
    let response = ServiceExt::<Request<Body>>::oneshot(app, request).await.unwrap();
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "send_join_v2 from an origin denied by m.room.server_acl must be rejected"
    );
}

#[tokio::test]
async fn federation_media_download_denies_unreferenced_local_media() {
    let (app, _pool, _local_key_id, _local_signing_key, cache) = setup_federation_app().await;
    let remote_origin = "media.example";
    let remote_key_id = "ed25519:remote_media";
    let remote_signing_key = ed25519_dalek::SigningKey::from_bytes(&[71u8; 32]);
    register_remote_verify_key(&cache, remote_origin, remote_key_id, &remote_signing_key).await;

    let (token, _user_id) = register_user(&app, "media_uploader").await;
    let upload_request = Request::builder()
        .method("POST")
        .uri("/_matrix/media/v3/upload?filename=plain.txt")
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "text/plain")
        .body(Body::from("unreferenced local media bytes"))
        .unwrap();
    let upload_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), upload_request).await.unwrap();
    assert_eq!(upload_response.status(), StatusCode::OK);
    let upload_body = axum::body::to_bytes(upload_response.into_body(), 2048).await.unwrap();
    let upload_json: Value = serde_json::from_slice(&upload_body).unwrap();
    let content_uri = upload_json["content_uri"].as_str().expect("upload must return content_uri");
    let media_id = content_uri.rsplit('/').next().unwrap_or_default();

    let uri = format!("/_matrix/federation/v1/media/download/localhost/{media_id}");
    let request =
        signed_fed_request_as("GET", &uri, remote_origin, "localhost", remote_key_id, &remote_signing_key, None);
    let response = ServiceExt::<Request<Body>>::oneshot(app, request).await.unwrap();
    assert_eq!(
        response.status(),
        StatusCode::NOT_FOUND,
        "federation download must deny local media that is not referenced by any room"
    );
}

#[tokio::test]
async fn admin_self_deactivate_via_localpart_is_rejected() {
    let app = super::setup_fresh_test_app().await;
    let (admin_token, admin_localpart) = super::get_admin_token(&app).await;
    let request = Request::builder()
        .method("POST")
        .uri(format!("/_synapse/admin/v1/users/{admin_localpart}/deactivate"))
        .header("Authorization", format!("Bearer {admin_token}"))
        .body(Body::empty())
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app, request).await.unwrap();
    assert_eq!(
        response.status(),
        StatusCode::BAD_REQUEST,
        "bare localpart must resolve to the admin's MXID before the self-deactivate guard runs"
    );
}

#[tokio::test]
async fn plain_admin_cannot_update_super_admin_profile() {
    let app = super::setup_fresh_test_app().await;
    let (plain_admin_token, _) = super::get_admin_token(&app).await;
    let (_super_admin_token, super_localpart) = super::get_super_admin_token(&app).await;
    let request = Request::builder()
        .method("POST")
        .uri(format!("/_synapse/admin/v1/account/{super_localpart}"))
        .header("Authorization", format!("Bearer {plain_admin_token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "displayname": "hijacked", "avatar_url": "mxc://localhost/evil" }).to_string()))
        .unwrap();
    let response = ServiceExt::<Request<Body>>::oneshot(app, request).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN, "plain admin must not modify a super_admin's profile fields");
}

#[tokio::test]
async fn space_reinvite_of_joined_member_is_rejected_without_removal() {
    let app = super::setup_fresh_test_app().await;
    let (owner_token, owner_id) = register_user(&app, "space_owner").await;
    let (member_token, member_id) = register_user(&app, "space_member").await;
    let room_id = create_room_with_version(&app, &owner_token, "12").await;

    let create_request = Request::builder()
        .method("POST")
        .uri("/_matrix/vendor/v1/spaces")
        .header("Authorization", format!("Bearer {owner_token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(
            json!({
                "room_id": room_id,
                "name": "Existing Member Space",
                "join_rule": "invite",
                "visibility": "private",
                "is_public": false
            })
            .to_string(),
        ))
        .unwrap();
    let create_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), create_request).await.unwrap();
    assert_eq!(create_response.status(), StatusCode::CREATED);
    let create_body = axum::body::to_bytes(create_response.into_body(), 4096).await.unwrap();
    let create_json: Value = serde_json::from_slice(&create_body).unwrap();
    let space_id = create_json["space_id"].as_str().unwrap_or(room_id.as_str()).to_string();

    let invite = |user_id: &str| {
        Request::builder()
            .method("POST")
            .uri(format!("/_matrix/vendor/v1/spaces/{space_id}/invite"))
            .header("Authorization", format!("Bearer {owner_token}"))
            .header("Content-Type", "application/json")
            .body(Body::from(json!({ "user_id": user_id }).to_string()))
            .unwrap()
    };
    let invite_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), invite(&member_id)).await.unwrap();
    assert_eq!(invite_response.status(), StatusCode::CREATED);

    let join_request = Request::builder()
        .method("POST")
        .uri(format!("/_matrix/vendor/v1/spaces/{space_id}/join"))
        .header("Authorization", format!("Bearer {member_token}"))
        .body(Body::empty())
        .unwrap();
    let join_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), join_request).await.unwrap();
    assert_eq!(join_response.status(), StatusCode::OK);

    let reinvite_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), invite(&member_id)).await.unwrap();
    assert_eq!(
        reinvite_response.status(),
        StatusCode::FORBIDDEN,
        "inviting an existing joined member must be rejected instead of triggering leave-space compensation"
    );

    let members_request = Request::builder()
        .method("GET")
        .uri(format!("/_matrix/vendor/v1/spaces/{space_id}/members"))
        .header("Authorization", format!("Bearer {owner_token}"))
        .body(Body::empty())
        .unwrap();
    let members_response = ServiceExt::<Request<Body>>::oneshot(app, members_request).await.unwrap();
    assert_eq!(members_response.status(), StatusCode::OK);
    let members_body = axum::body::to_bytes(members_response.into_body(), 8192).await.unwrap();
    let members_json: Value = serde_json::from_slice(&members_body).unwrap();
    let joined = members_json["members"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["user_id"] == member_id.as_str()))
        .and_then(|row| row["membership"].as_str());
    assert_eq!(joined, Some("join"), "existing member must remain joined; owner={owner_id}");
}

#[tokio::test]
async fn thirdparty_invite_rejects_remote_invitee() {
    let (app, _pool, _local_key_id, _local_signing_key, cache) = setup_federation_app().await;
    let remote_key_id = "ed25519:evil";
    let remote_key = ed25519_dalek::SigningKey::from_bytes(&[51u8; 32]);
    register_remote_verify_key(&cache, "evil.example", remote_key_id, &remote_key).await;

    let content = json!({
        "room_id": "!room:localhost",
        "sender": "@attacker:evil.example",
        "invitee": "@target:evil.example"
    });
    let request = signed_fed_request_as(
        "POST",
        "/_matrix/federation/v1/thirdparty/invite",
        "evil.example",
        "localhost",
        remote_key_id,
        &remote_key,
        Some(&content),
    );
    let response = ServiceExt::<Request<Body>>::oneshot(app, request).await.unwrap();
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "thirdparty/invite must only target a local user on the receiving server"
    );
}

#[tokio::test]
async fn thirdparty_invite_requires_sender_membership() {
    let (app, _pool, local_key_id, local_signing_key, cache) = setup_federation_app().await;
    register_remote_verify_key(&cache, "localhost", &local_key_id, &local_signing_key).await;
    let (owner_token, _owner_id) = register_user(&app, "tp_owner").await;
    let (_outsider_token, outsider_id) = register_user(&app, "tp_outsider").await;
    let (_invitee_token, invitee_id) = register_user(&app, "tp_invitee").await;
    let room_id = create_room_with_version(&app, &owner_token, "12").await;

    let content = json!({
        "room_id": room_id,
        "sender": outsider_id,
        "invitee": invitee_id
    });
    let request = signed_fed_request_as(
        "POST",
        "/_matrix/federation/v1/thirdparty/invite",
        "localhost",
        "localhost",
        &local_key_id,
        &local_signing_key,
        Some(&content),
    );
    let response = ServiceExt::<Request<Body>>::oneshot(app, request).await.unwrap();
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "thirdparty/invite must reject a sender who is not joined to the room"
    );
}

fn exchange_invite_event_from(origin: &str, sender: &str, room_id: &str, state_key: &str, token: &str) -> Value {
    json!({
        "origin": origin,
        "sender": sender,
        "room_id": room_id,
        "type": "m.room.member",
        "state_key": state_key,
        "content": {
            "membership": "invite",
            "third_party_invite": {
                "signed": { "mxid": state_key, "token": token }
            }
        }
    })
}

fn exchange_invite_event(room_id: &str, state_key: &str, token: &str) -> Value {
    exchange_invite_event_from("evil.example", "@attacker:evil.example", room_id, state_key, token)
}

async fn seed_joined_member(pool: &sqlx::PgPool, room_id: &str, user_id: &str) {
    // room_memberships.user_id 外键指向 users，远端成员需先落一条最小用户记录。
    sqlx::query(
        "INSERT INTO users (user_id, username, created_ts) VALUES ($1, $1, $2) ON CONFLICT (user_id) DO NOTHING",
    )
    .bind(user_id)
    .bind(chrono::Utc::now().timestamp_millis())
    .execute(pool)
    .await
    .expect("seeding the federated user row must succeed");
    sqlx::query("INSERT INTO room_memberships (room_id, user_id, membership) VALUES ($1, $2, 'join')")
        .bind(room_id)
        .bind(user_id)
        .execute(pool)
        .await
        .expect("seeding joined membership must succeed");
}

async fn register_space_room(pool: &sqlx::PgPool, room_id: &str, creator: &str) {
    sqlx::query(
        "INSERT INTO spaces (space_id, room_id, creator, join_rule, visibility, is_public, created_ts) \
         VALUES ($1, $1, $2, 'public', 'public', TRUE, $3)",
    )
    .bind(room_id)
    .bind(creator)
    .bind(chrono::Utc::now().timestamp_millis())
    .execute(pool)
    .await
    .expect("registering a space for the room must succeed");
}

#[tokio::test]
async fn exchange_third_party_invite_rejects_foreign_state_key() {
    let (app, _pool, _local_key_id, _local_signing_key, cache) = setup_federation_app().await;
    let remote_key_id = "ed25519:evil";
    let remote_key = ed25519_dalek::SigningKey::from_bytes(&[52u8; 32]);
    register_remote_verify_key(&cache, "evil.example", remote_key_id, &remote_key).await;
    let (owner_token, _) = register_user(&app, "exchange_owner").await;
    let room_id = create_room_with_version(&app, &owner_token, "12").await;

    let event = exchange_invite_event(&room_id, "@victim:localhost", "any-token");
    let uri = format!("/_matrix/federation/v1/exchange_third_party_invite/{room_id}");
    let request =
        signed_fed_request_as("PUT", &uri, "evil.example", "localhost", remote_key_id, &remote_key, Some(&event));
    let response = ServiceExt::<Request<Body>>::oneshot(app, request).await.unwrap();
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "exchange_third_party_invite must only mint invites for a user on the requesting origin"
    );
}

#[tokio::test]
async fn exchange_third_party_invite_requires_existing_invite_token() {
    let (app, _pool, _local_key_id, _local_signing_key, cache) = setup_federation_app().await;
    let remote_key_id = "ed25519:evil";
    let remote_key = ed25519_dalek::SigningKey::from_bytes(&[53u8; 32]);
    register_remote_verify_key(&cache, "evil.example", remote_key_id, &remote_key).await;
    let (owner_token, _) = register_user(&app, "exchange_token_owner").await;
    let room_id = create_room_with_version(&app, &owner_token, "12").await;

    let event = exchange_invite_event(&room_id, "@user:evil.example", "missing-token");
    let uri = format!("/_matrix/federation/v1/exchange_third_party_invite/{room_id}");
    let request =
        signed_fed_request_as("PUT", &uri, "evil.example", "localhost", remote_key_id, &remote_key, Some(&event));
    let response = ServiceExt::<Request<Body>>::oneshot(app, request).await.unwrap();
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "exchange_third_party_invite must require the token to exist in m.room.third_party_invite state"
    );
}

#[tokio::test]
async fn thirdparty_invite_in_space_room_requires_space_creator() {
    let (app, pool, local_key_id, local_signing_key, cache) = setup_federation_app().await;
    register_remote_verify_key(&cache, "localhost", &local_key_id, &local_signing_key).await;
    let remote_key_id = "ed25519:evil_space_tp";
    let remote_key = ed25519_dalek::SigningKey::from_bytes(&[54u8; 32]);
    register_remote_verify_key(&cache, "evil.example", remote_key_id, &remote_key).await;

    let (owner_token, owner_id) = register_user(&app, "tp_space_owner").await;
    let (_invitee_token, invitee_id) = register_user(&app, "tp_space_invitee").await;
    let (_creator_invitee_token, creator_invitee_id) = register_user(&app, "tp_space_creator_invitee").await;
    let room_id = create_room_with_version(&app, &owner_token, "12").await;
    let attacker = "@attacker:evil.example";
    seed_joined_member(&pool, &room_id, attacker).await;
    register_space_room(&pool, &room_id, &owner_id).await;

    let content = json!({ "room_id": room_id, "sender": attacker, "invitee": invitee_id });
    let request = signed_fed_request_as(
        "POST",
        "/_matrix/federation/v1/thirdparty/invite",
        "evil.example",
        "localhost",
        remote_key_id,
        &remote_key,
        Some(&content),
    );
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "non-creator member must not invite through federated thirdparty/invite in a space room"
    );

    let creator_content = json!({ "room_id": room_id, "sender": owner_id, "invitee": creator_invitee_id });
    let creator_request = signed_fed_request_as(
        "POST",
        "/_matrix/federation/v1/thirdparty/invite",
        "localhost",
        "localhost",
        &local_key_id,
        &local_signing_key,
        Some(&creator_content),
    );
    let creator_response = ServiceExt::<Request<Body>>::oneshot(app, creator_request).await.unwrap();
    assert_eq!(creator_response.status(), StatusCode::OK, "space creator must still be able to invite");
}

#[tokio::test]
async fn exchange_third_party_invite_in_space_room_requires_space_creator() {
    let (app, pool, local_key_id, local_signing_key, cache) = setup_federation_app().await;
    register_remote_verify_key(&cache, "localhost", &local_key_id, &local_signing_key).await;
    let remote_key_id = "ed25519:evil_space_exchange";
    let remote_key = ed25519_dalek::SigningKey::from_bytes(&[55u8; 32]);
    register_remote_verify_key(&cache, "evil.example", remote_key_id, &remote_key).await;

    let (owner_token, owner_id) = register_user(&app, "exchange_space_owner").await;
    let (_target_token, local_target_id) = register_user(&app, "exchange_space_target").await;
    let room_id = create_room_with_version(&app, &owner_token, "12").await;
    let attacker = "@attacker:evil.example";
    seed_joined_member(&pool, &room_id, attacker).await;
    register_space_room(&pool, &room_id, &owner_id).await;

    let invite_token = format!("space_tpi_{}", rand::random::<u32>());
    let state_request = Request::builder()
        .method("PUT")
        .uri(format!("/_matrix/client/v3/rooms/{room_id}/state/m.room.third_party_invite/{invite_token}"))
        .header("Authorization", format!("Bearer {owner_token}"))
        .header("Content-Type", "application/json")
        .body(Body::from(json!({ "display_name": "invitee" }).to_string()))
        .unwrap();
    let state_response = ServiceExt::<Request<Body>>::oneshot(app.clone(), state_request).await.unwrap();
    assert_eq!(state_response.status(), StatusCode::OK, "owner must be able to seed the invite token state");

    let uri = format!("/_matrix/federation/v1/exchange_third_party_invite/{room_id}");
    let evil_event =
        exchange_invite_event_from("evil.example", attacker, &room_id, "@target:evil.example", &invite_token);
    let request =
        signed_fed_request_as("PUT", &uri, "evil.example", "localhost", remote_key_id, &remote_key, Some(&evil_event));
    let response = ServiceExt::<Request<Body>>::oneshot(app.clone(), request).await.unwrap();
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "non-creator member must not mint invites through exchange_third_party_invite in a space room"
    );

    let creator_event = exchange_invite_event_from("localhost", &owner_id, &room_id, &local_target_id, &invite_token);
    let creator_request = signed_fed_request_as(
        "PUT",
        &uri,
        "localhost",
        "localhost",
        &local_key_id,
        &local_signing_key,
        Some(&creator_event),
    );
    let creator_response = ServiceExt::<Request<Body>>::oneshot(app, creator_request).await.unwrap();
    assert_eq!(
        creator_response.status(),
        StatusCode::OK,
        "space creator must still be able to exchange third-party invites"
    );
}

#[tokio::test]
async fn admin_shared_totp_code_cannot_be_replayed() {
    let (app, _state) = super::setup_fresh_test_app_with_raw_config(|config| {
        config.security.admin_mfa_required = true;
        config.security.admin_mfa_shared_secret = "JBSWY3DPEHPK3PXP".to_string();
    })
    .await;
    let (admin_token, _) = super::get_admin_token(&app).await;
    let code = totp_code_now(b"Hello!\xde\xad\xbe\xef");
    let request = || {
        Request::builder()
            .method("GET")
            .uri("/_synapse/admin/v1/registration_tokens")
            .header("Authorization", format!("Bearer {admin_token}"))
            .header("x-admin-mfa-code", &code)
            .body(Body::empty())
            .unwrap()
    };
    let first = ServiceExt::<Request<Body>>::oneshot(app.clone(), request()).await.unwrap();
    assert_eq!(first.status(), StatusCode::OK, "first use of a valid shared-secret TOTP code must pass");
    let second = ServiceExt::<Request<Body>>::oneshot(app, request()).await.unwrap();
    assert_eq!(
        second.status(),
        StatusCode::FORBIDDEN,
        "shared-secret fallback TOTP codes must be claimed once per admin and step"
    );
}

#[tokio::test]
async fn email_claim_with_wrong_client_secret_keeps_used_token_row() {
    let pool = super::require_test_pool().await;
    let service = synapse_services::email_verification_service::EmailVerificationService::new(Arc::new(
        synapse_storage::email_verification::EmailVerificationStorage::new(&pool),
    ));
    let secret = "correct-secret";
    let sid = service
        .create_verification_token(
            "victim@example.com",
            "valid-token-value",
            3600,
            None,
            Some(json!({ "client_secret": secret })),
        )
        .await
        .expect("create token");
    service.validate_and_consume_token(sid, "valid-token-value", secret, false).await.expect("validate token");
    assert!(service.get_verification_token_by_id(sid).await.expect("read").is_some(), "used row must exist");

    let error = service
        .claim_used_token_with_secret(sid, "wrong-secret")
        .await
        .expect_err("wrong client_secret must be rejected");
    assert_eq!(error.http_status(), StatusCode::BAD_REQUEST);
    assert!(
        service.get_verification_token_by_id(sid).await.expect("read").is_some(),
        "a wrong client_secret must not physically delete the used token row"
    );

    let claimed = service
        .claim_used_token_with_secret(sid, secret)
        .await
        .expect("claim with correct secret")
        .expect("row returned");
    assert_eq!(claimed.id, sid);
    assert!(service.get_verification_token_by_id(sid).await.expect("read").is_none());
}
