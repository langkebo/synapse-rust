//! 「提权端点」判定：普通 admin 不得调用的写操作。
//!
//! 从 `admin_auth.rs` 拆出——该文件已压在 625 行的棘轮基线上，规则每加一条就越线。
//! 判定语义不变：仍是 `is_role_allowed` 在 `match role` **之前**调用的黑名单，
//! 命中即「仅 super_admin」。
//!
//! WEB-26：此前是一串 `path.contains(...)` / `path.ends_with(...)` 的隐式
//! 「前缀/后缀」判断，路由一改名就静默失配（P1-1 的 `/delete_devices` 即如此）。
//! 现在改为**显式的匹配方式 + 路由规则表**：每条规则声明它是否仅写方法，
//! 以及用哪种匹配（精确、后缀、片段、带例外的前缀、或具名路由形状）。
//!
//! 两批来源：
//! + 2026-10-05 P1-1：路由与匹配串错位导致的漏网（devices 批量删除）；
//! + 2026-10-21 RBAC 审计：原来落在宽前缀 allowlist 里、被普通 admin 顺带获得的
//!   21 条写操作，逐组理由见 `docs/audit/ADMIN_RBAC_SURFACE_2026-10-21.md` §3。

use axum::http::Method;

/// 一条提权端点规则的路径匹配方式。
///
/// 每个变体都对应旧实现里的一种判断，语义逐条对齐；把它显式化是为了让
/// “这条规则到底匹配什么”在代码里可读、可审，而不是散落在长 `if` 条件中。
#[derive(Clone, Copy)]
enum RouteMatch {
    /// 路径完全相等。
    Exact(&'static str),
    /// 路径以该后缀结尾（前缀随路由的变量段变化）。
    Suffix(&'static str),
    /// 路径包含该片段。
    Contains(&'static str),
    /// 以 `prefix` 开头，但**不**以 `except` 结尾（用于保留只读探测端点）。
    PrefixExceptSuffix(&'static str, &'static str),
    /// 以 `prefix` 开头，但**不**以 `excepts` 中任一后缀结尾。
    /// `excepts` 为空即普通的“以 prefix 开头”。
    PrefixExceptSuffixes(&'static str, &'static [&'static str]),
    /// 批量删除设备：`…/devices/delete` 或 `…/devices/{device_id}/delete`。
    ///
    /// 注意 `DELETE …/devices/{device_id}`（单设备）**不**在此列，仍允许普通 admin。
    DeviceBatchDelete,
    /// `/_synapse/admin/v1/rooms/{room_id}`（恰好 5 个 `/`），但排除只读检索
    /// `…/rooms/search`（同为 5 个 `/`）。
    AdminRoomRoot,
}

impl RouteMatch {
    fn matches(self, path: &str) -> bool {
        match self {
            RouteMatch::Exact(expected) => path == expected,
            RouteMatch::Suffix(suffix) => path.ends_with(suffix),
            RouteMatch::Contains(fragment) => path.contains(fragment),
            RouteMatch::PrefixExceptSuffix(prefix, except) => path.starts_with(prefix) && !path.ends_with(except),
            RouteMatch::PrefixExceptSuffixes(prefix, excepts) => {
                path.starts_with(prefix) && !excepts.iter().any(|suffix| path.ends_with(suffix))
            }
            RouteMatch::DeviceBatchDelete => {
                path.ends_with("/devices/delete") || (path.contains("/devices/") && path.ends_with("/delete"))
            }
            RouteMatch::AdminRoomRoot => {
                path.starts_with("/_synapse/admin/v1/rooms/")
                    && path.matches('/').count() == 5
                    && !path.ends_with("/search")
            }
        }
    }
}

/// 提权端点规则：`write_only == false` 表示任意方法都命中。
struct Rule {
    write_only: bool,
    matcher: RouteMatch,
}

const RULES: &[Rule] = &[
    // 设置其他用户的 admin 状态。
    Rule { write_only: true, matcher: RouteMatch::Suffix("/admin") },
    Rule { write_only: false, matcher: RouteMatch::Contains("/make_admin") },
    // 批量建用户。`batch_deactivate` 对普通 admin 保留，因此只匹配精确的 `/batch`。
    Rule { write_only: false, matcher: RouteMatch::Exact("/_synapse/admin/v1/users/batch") },
    // 批量删设备。P1-1（2026-10-05）：真实路由是 `…/devices/delete` 与
    // `…/devices/{device_id}/delete`；旧判定的 `/delete_devices` 从未命中。
    Rule { write_only: false, matcher: RouteMatch::DeviceBatchDelete },
    Rule { write_only: false, matcher: RouteMatch::Contains("/purge") },
    Rule { write_only: false, matcher: RouteMatch::Contains("/retention") },
    // ARCH-04 归档手动触发：与 retention 同属高危删除面，仅 super_admin。
    Rule { write_only: true, matcher: RouteMatch::Exact("/_synapse/admin/v1/archive/run") },
    Rule { write_only: false, matcher: RouteMatch::Exact("/_synapse/admin/info") },
    Rule { write_only: false, matcher: RouteMatch::Contains("/send_server_notice") },
    Rule { write_only: true, matcher: RouteMatch::Contains("/registration_tokens") },
    // 联邦密钥 / 黑名单管理。
    Rule { write_only: false, matcher: RouteMatch::Exact("/_synapse/admin/v1/federation/resolve") },
    Rule { write_only: false, matcher: RouteMatch::Contains("/federation/blacklist") },
    Rule { write_only: false, matcher: RouteMatch::Exact("/_synapse/admin/v1/federation/cache/clear") },
    // 应用服务：`as_token` 能以任意用户身份发事件 ⇒ 增删改与代发等同后门。
    // `/ping` 是健康检查（POST 但只读），保留给普通 admin。
    Rule { write_only: true, matcher: RouteMatch::PrefixExceptSuffix("/_synapse/admin/v1/appservices", "/ping") },
    // 模块：可加载代码并介入消息流；`/check_*` 是只读探测，保留。
    Rule {
        write_only: true,
        matcher: RouteMatch::PrefixExceptSuffixes(
            "/_synapse/admin/v1/modules",
            &["/check_spam", "/check_third_party_rule"],
        ),
    },
    // 功能开关：能关掉安全相关特性。
    Rule { write_only: true, matcher: RouteMatch::PrefixExceptSuffixes("/_synapse/admin/v1/feature-flags", &[]) },
    // SSO 配置：改错可致全站登不上，改对可放行未授权身份。
    Rule { write_only: true, matcher: RouteMatch::Exact("/_synapse/admin/v1/saml/config") },
    // 全站账号有效期：到期停用全部账号（单人 `…/{user_id}/renew` 保留）。
    Rule { write_only: true, matcher: RouteMatch::Exact("/_synapse/admin/v1/account_validity") },
    // 不可逆的全局清理 / 批量删除。
    Rule { write_only: false, matcher: RouteMatch::Exact("/_synapse/admin/v1/cleanup/all") },
    Rule { write_only: false, matcher: RouteMatch::Exact("/_synapse/admin/v1/media/delete") },
    Rule { write_only: false, matcher: RouteMatch::Exact("/_synapse/admin/v1/rooms/cleanup") },
    // CAS 服务是 SSO 集成配置：改错可致全站登不上，改对可放行未授权身份
    // ——与 `saml/config` 同一类。用户属性（`cas/users/{id}/attributes`）可逆，保留。
    Rule { write_only: true, matcher: RouteMatch::PrefixExceptSuffixes("/_synapse/admin/v1/cas/services", &[]) },
    // 外部服务带 `webhook_url` + `api_key`：可把事件外发到任意地址、也可伪造回调
    // ——与 `appservices` 同一类后门。`/{as_id}/health/check` 只是探测，保留。
    Rule {
        write_only: true,
        matcher: RouteMatch::PrefixExceptSuffix("/_synapse/admin/v1/external_services", "/health/check"),
    },
    // SAML 身份映射：决定 IdP 的 name_id 落到哪个本地账号，改对即可放行他人身份。
    Rule { write_only: true, matcher: RouteMatch::PrefixExceptSuffixes("/_synapse/admin/v1/saml/mapping/", &[]) },
    // `cleanup/all` 收紧后仍留着它的破坏性主体 `cleanup/rooms`（删异常房间数据）。
    // `cleanup/tokens` 只清过期令牌，保留。
    Rule { write_only: false, matcher: RouteMatch::Exact("/_synapse/admin/v1/cleanup/rooms") },
    // 媒体回调：把媒体事件外发到注册的 URL，与外部服务同类。
    Rule { write_only: true, matcher: RouteMatch::Exact("/_synapse/admin/v1/media_callbacks") },
    // 级联撤回、关闭房间、删房间：不可逆且影响全体成员。
    Rule { write_only: false, matcher: RouteMatch::Suffix("/cascade_redact") },
    Rule { write_only: false, matcher: RouteMatch::Exact("/_synapse/admin/v1/shutdown_room") },
    // `rooms/{room_id}` 根路径；带子路径的（`/ban`、`/media/…`、`/members/…`）不在此列。
    Rule { write_only: true, matcher: RouteMatch::AdminRoomRoot },
];

/// See [`is_role_allowed`](super::is_role_allowed).
pub(super) fn is_super_admin_only_endpoint(method: &Method, path: &str) -> bool {
    let is_write = matches!(*method, Method::POST | Method::PUT | Method::PATCH | Method::DELETE);
    RULES.iter().any(|rule| (!rule.write_only || is_write) && rule.matcher.matches(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_only_rules_ignore_reads() {
        // `/admin` 与 `/registration_tokens` 只在写方法下命中。
        assert!(!is_super_admin_only_endpoint(&Method::GET, "/_synapse/admin/v1/users/@u:localhost/admin"));
        assert!(is_super_admin_only_endpoint(&Method::PUT, "/_synapse/admin/v1/users/@u:localhost/admin"));
        assert!(!is_super_admin_only_endpoint(&Method::GET, "/_synapse/admin/v1/registration_tokens"));
        assert!(is_super_admin_only_endpoint(&Method::POST, "/_synapse/admin/v1/registration_tokens"));
    }

    #[test]
    fn device_batch_delete_does_not_block_single_delete() {
        assert!(is_super_admin_only_endpoint(&Method::POST, "/_synapse/admin/v1/users/@u:localhost/devices/delete"));
        assert!(is_super_admin_only_endpoint(
            &Method::POST,
            "/_synapse/admin/v1/users/@u:localhost/devices/DEVICE/delete"
        ));
        assert!(!is_super_admin_only_endpoint(&Method::DELETE, "/_synapse/admin/v1/users/@u:localhost/devices/DEVICE"));
    }

    #[test]
    fn rooms_root_denies_but_search_is_allowed() {
        assert!(is_super_admin_only_endpoint(&Method::DELETE, "/_synapse/admin/v1/rooms/!room:localhost"));
        assert!(!is_super_admin_only_endpoint(&Method::POST, "/_synapse/admin/v1/rooms/search"));
        assert!(!is_super_admin_only_endpoint(&Method::POST, "/_synapse/admin/v1/rooms/!room:localhost/block"));
    }

    #[test]
    fn probes_and_health_checks_stay_available() {
        assert!(!is_super_admin_only_endpoint(&Method::POST, "/_synapse/admin/v1/appservices/@as/ping"));
        assert!(!is_super_admin_only_endpoint(&Method::POST, "/_synapse/admin/v1/modules/check_spam"));
        assert!(!is_super_admin_only_endpoint(&Method::POST, "/_synapse/admin/v1/external_services/@as/health/check"));
    }
}
