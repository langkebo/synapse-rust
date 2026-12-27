use super::*;

/// `erase: true` 的拒绝语义（ARCH-03 语义表：**端点可用、请求字段被拒** ⇒ 501 + `M_UNKNOWN`）。
///
/// 为什么是 501 而不是 404：`/account/deactivate` 这个端点是提供了的，只有 `erase` 这个
/// 字段/操作没实现；404 `M_UNRECOGNIZED` 表示"端点不存在"，会误导客户端去换端点。
/// 为什么必须在任何副作用之前返回：接受 `erase: true` 却只做"不擦除的停用"，等于对一条
/// 从未执行的指令回了 success。
///
/// 这条 message 刻意带上文档路径：客户端作者拿到 501 时要知道"能做什么、不能做什么"，
/// 而不是去猜是不是服务端坏了（`.trae/rules/project_rules.md` 里 MSC3245 那类
/// "能力台账与实现不符"的坑，就是靠 message 指路才不再复发）。
pub(super) fn reject_unsupported_account_erasure() -> ApiError {
    ApiError::not_supported(
        "erase=true is not supported by this server (account deactivation without erasure is; \
         see docs/synapse-rust/API_COVERAGE_REPORT.md §6.5); the account was not deactivated"
            .to_string(),
    )
}
