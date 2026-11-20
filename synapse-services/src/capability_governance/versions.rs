use serde_json::{json, Value};

use super::*;

impl CapabilityGovernance {
    // -----------------------------------------------------------------------
    // Client API version helpers
    // -----------------------------------------------------------------------

    /// Returns the ordered list of client API versions declared by this server.
    pub fn declared_client_api_versions() -> Vec<&'static str> {
        CLIENT_API_VERSION_SUPPORT.iter().map(|support| support.version()).collect()
    }

    /// Build the `GET /_matrix/client/versions` response body (public surface).
    pub fn build_client_versions(&self) -> Value {
        let mut unstable_features = serde_json::Map::new();

        for (feature, enabled) in BASE_UNSTABLE_FEATURES {
            unstable_features.insert((*feature).to_string(), json!(enabled));
        }

        // Route-surface driven unstable feature declarations. These are kept
        // consistent with the `/capabilities.unstable_features` surface so that
        // clients observe the same availability on both endpoints.
        unstable_features
            .insert("org.matrix.msc3886.sliding_sync".to_string(), json!(self.sliding_sync_capability().enabled()));
        // Element Web checks `org.matrix.simplified_msc3575` to detect native
        // sliding sync support (see SlidingSyncManager.nativeSlidingSyncSupport).
        unstable_features
            .insert("org.matrix.simplified_msc3575".to_string(), json!(self.sliding_sync_capability().enabled()));
        unstable_features.insert("org.matrix.msc3266".to_string(), json!(self.msc3266_capability().enabled()));
        unstable_features.insert("org.matrix.msc3245".to_string(), json!(self.msc3245_capability().enabled()));
        unstable_features.insert("org.matrix.msc3983".to_string(), json!(self.msc3983_capability().enabled()));
        unstable_features.insert("org.matrix.msc3814".to_string(), json!(self.msc3814_capability().enabled()));
        unstable_features.insert("org.matrix.msc4143".to_string(), json!(self.msc4143_capability().enabled()));
        unstable_features.insert("org.matrix.msc4186".to_string(), json!(self.msc4186_capability().enabled()));
        // MSC4354: Sticky events — 上游 v1.163.0 仍在宣告这个不稳定名（其值为
        // `experimental.msc4354_enabled`）。本仓 sticky 路由无条件注册、无配置开关，
        // 故取值由路由面推导（见 `msc4354_capability` 的注释）。此前**只实现不宣告**，
        // 客户端因此发现不了该功能。
        unstable_features.insert("org.matrix.msc4354".to_string(), json!(self.msc4354_capability().enabled()));
        // MSC2666: mutual rooms — 此前**只实现不宣告**，客户端因此永远发现不了该功能
        // （matrix-js-sdk 的 `_unstable_getSharedRooms` 先查不稳定特性再选路径）。
        // 键名必须带 `.query_mutual_rooms`：只宣告短名会让 SDK 退回本仓不服务的
        // `/user/shared_rooms/{userId}`（见 `msc2666_capability` 的注释）。
        unstable_features
            .insert("uk.half-shot.msc2666.query_mutual_rooms".to_string(), json!(self.msc2666_capability().enabled()));
        // MSC4155: Invite permission config — account-level invite policy
        unstable_features.insert("org.matrix.msc4155".to_string(), json!(true));
        // MSC3873: Ignore user for invites — block invites from ignored users
        unstable_features.insert("org.matrix.msc3873".to_string(), json!(true));
        // MSC4108: Sign in with QR code — rendezvous endpoints are always available
        unstable_features.insert("org.matrix.msc4108".to_string(), json!(true));
        // BE-11: private `io.hula.*` extensions are declared on `/versions` too,
        // so a client can discover friend / burn-after-read support before it has
        // a token. Values are gated by `experimental.declare_private_extensions`
        // and the served route surface (same as the authenticated
        // `/capabilities` surface), so a suppressed build reports `false` instead
        // of advertising an unavailable feature. Unknown keys are ignored by
        // stock Matrix clients, so exposing the namespace here is safe.
        unstable_features.insert("io.hula.friends".to_string(), json!(self.friends_capability().enabled()));
        unstable_features
            .insert("io.hula.burn_after_read".to_string(), json!(self.burn_after_read_capability().enabled()));

        json!({
            "versions": Self::declared_client_api_versions(),
            "unstable_features": unstable_features
        })
    }
}
