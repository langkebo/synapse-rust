mod capabilities;
mod route_surface;
mod versions;

use super::*;

// -----------------------------------------------------------------------
// Helpers
// -----------------------------------------------------------------------

/// Build a `CapabilityGovernance` with an empty route surface. This is the
/// common case for tests that exercise config-driven behaviour or verify
/// key presence rather than specific boolean values.
fn governance_with_default_config() -> CapabilityGovernance {
    CapabilityGovernance::new(&Config::default(), vec![])
}

/// Build a `CapabilityGovernance` with a specific config and the given
/// route entries.
fn governance_with_routes(config: &Config, routes: Vec<(&str, &'static str)>) -> CapabilityGovernance {
    CapabilityGovernance::new(
        config,
        routes.into_iter().map(|(method, path)| RouteCheck::new(method.to_string(), path)).collect(),
    )
}

/// Build a `CapabilityGovernance` that has all the standard route-surface
/// routes enabled. This is used for tests that need route-surface
/// capabilities to return `true`.
fn governance_with_full_routes(config: &Config) -> CapabilityGovernance {
    let routes = vec![
        ("GET", "/_matrix/client/v1/rooms/{room_id}/summary"),
        ("POST", "/_synapse/room_summary/v1/summaries/batch"),
        ("GET", "/_matrix/client/unstable/org.matrix.msc3814.v1/dehydrated_device"),
        ("GET", "/_matrix/client/unstable/org.matrix.msc4143/rtc/transports"),
        ("GET", "/_matrix/client/v1/rooms/{room_id}/hierarchy"),
        ("GET", "/_matrix/client/v3/voip/turnServer"),
        ("GET", "/_matrix/vendor/v1/threads"),
        ("POST", "/_matrix/client/v1/sync"),
        ("POST", "/_matrix/client/v3/account/password"),
        ("PUT", "/_matrix/client/v3/profile/{user_id}/displayname"),
        ("PUT", "/_matrix/client/v3/profile/{user_id}/avatar_url"),
        ("GET", "/_matrix/client/v3/profile/{user_id}/{key_name}"),
        ("POST", "/_matrix/client/v3/account/3pid"),
        ("GET", "/_matrix/vendor/v1/friends"),
        ("GET", "/_matrix/vendor/v1/external_services/health"),
        ("GET", "/_matrix/vendor/v1/voice/config"),
        ("POST", "/_matrix/vendor/v1/widgets"),
        ("PUT", "/_matrix/vendor/v1/rooms/{room_id}/burn"),
        ("POST", "/_matrix/client/unstable/org.matrix.msc3720/account_status"),
        ("POST", "/_matrix/client/unstable/org.matrix.msc4354/rooms/{room_id}/sticky_events"),
        // login 面：MSC3882（登录令牌）与 MSC4108（QR 登录）现在由路由驱动。
        ("POST", "/_matrix/client/v1/login/get_token"),
        ("POST", "/_matrix/client/v1/login/qr_token"),
        // MSC4140 定时发送：管理端点注册即宣告。
        ("POST", "/_matrix/client/unstable/org.matrix.msc4140/delayed_events"),
        // MSC2666（共同房间）：只认带 `.query_mutual_rooms` 的那个端点。
        ("GET", "/_matrix/client/unstable/uk.half-shot.msc2666/user/mutual_rooms"),
        // MSC4186（简化滑同步）：稳定 v4 sync。
        ("POST", "/_matrix/client/v4/sync"),
        // MSC4267 `m.forget_forced_upon_leave`：forget 是 leave 的 body 参数，以该路由为探针。
        ("POST", "/_matrix/client/v3/rooms/{room_id}/leave"),
    ];
    CapabilityGovernance::new(
        config,
        routes.into_iter().map(|(method, path)| RouteCheck::new(method.to_string(), path)).collect(),
    )
}
