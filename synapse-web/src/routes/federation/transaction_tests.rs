//! ERR-01 契约守卫：联邦入站 PDU 持久化失败必须让整事务返回 5xx，且**不写**去重键。
//!
//! 守卫拆成两层，各自钉住自己那一层的性质。原因是 ERR-01 的实现已在 2026-12 的重构里
//! 从路由层下沉到 `synapse-services/src/federation_inbound`：旧守卫用
//! `include_str!("transaction.rs")` 只扫路由层，实现一搬家就静默失效（找不到错误文案），
//! 而语义其实完好。守卫必须跟着实现走。
//!
//! * **本文件（路由层）**：`PduOutcome::Fatal` 必须原样向上返回，且这个返回出现在事务
//!   去重写入之前 —— 顺序一反过来，就等于「先标记已处理、再写失败」，远端永远不会重投，
//!   事件在本地静默消失。锚点是 `PduOutcome::Fatal(error) => return Err(error)` 这条
//!   **调用链**，不是错误文案：文案归 service 层，改文案不该让路由层守卫变红。
//! * **`synapse-services/src/federation_inbound/mod.rs` 的 `err01_guard`**：持久化失败
//!   的分支必须产出 `PduOutcome::Fatal(ApiError::internal(..))`，不能降级成 per-PDU 拒绝。
//!
//! 为什么是源码形状断言而不是行为测试：要让 `create_event_with_graph` 真的失败，需要
//! 数据库故障注入，而本仓没有 failpoint 设施（`grep -r failpoint` 为空）。
//! 行为层覆盖（注入失败 → 断言 HTTP 5xx 且去重未写）待故障注入设施就绪后补，见审计 §10.3 第 1 条。

/// 事务处理器的源码，作为形状断言的唯一依据。
const TRANSACTION_SRC: &str = include_str!("transaction.rs");

/// 持久化失败向上冒泡的调用链锚点：整事务错误，而不是 per-PDU 的 `success: false`。
const FATAL_PROPAGATES: &str = "PduOutcome::Fatal(error) => return Err(error)";

/// 事务去重写入点。它必须晚于 [`FATAL_PROPAGATES`]。
const DEDUP_WRITE: &str = "ctx.cache.set(&dedup_key, true, dedup_ttl)";

/// `PduOutcome::Fatal` 必须原样向上返回，不能被降级成 per-PDU 拒绝。
#[test]
fn fatal_outcome_propagates_as_transaction_error() {
    assert!(
        TRANSACTION_SRC.contains(FATAL_PROPAGATES),
        "ERR-01 回归：`PduOutcome::Fatal` 必须原样 `return Err(error)`，\
         不能吞成 per-PDU 拒绝后继续写去重键并返回 200"
    );
}

/// 失败返回必须先于去重写入，否则「标记已处理 + 丢事件」会同时发生。
#[test]
fn persist_failure_is_returned_before_dedup_write() {
    let failure_at =
        TRANSACTION_SRC.find(FATAL_PROPAGATES).expect("ERR-01: 找不到 `PduOutcome::Fatal` 的向上返回点，契约守卫失效");
    let dedup_at = TRANSACTION_SRC.find(DEDUP_WRITE).expect("ERR-01: 找不到去重写入点，契约守卫失效");

    assert!(
        failure_at < dedup_at,
        "ERR-01 回归：持久化失败（字节 {failure_at}）必须发生在去重写入（字节 {dedup_at}）之前"
    );
}

/// 事务去重只在全部 PDU 处理完之后写入：循环体内的提前 return 才能跳过它。
#[test]
fn dedup_write_follows_the_pdu_loop() {
    let loop_at = TRANSACTION_SRC.find("for pdu in pdus_to_process").expect("ERR-01: 找不到 PDU 循环，契约守卫失效");
    let dedup_at = TRANSACTION_SRC.find(DEDUP_WRITE).expect("ERR-01: 找不到去重写入点，契约守卫失效");

    assert!(loop_at < dedup_at, "ERR-01 回归：去重写入必须在 PDU 循环之后（循环 {loop_at} / 去重 {dedup_at}）");
}
