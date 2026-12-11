//! ERR-01 契约守卫：联邦入站 PDU 持久化失败必须让整事务返回 5xx，且**不写**去重键。
//!
//! 为什么这里是源码形状断言而不是行为测试：要让 `create_event_with_graph` 真的失败，
//! 需要数据库故障注入，而本仓没有 failpoint 设施（`grep -r failpoint` 为空）。
//! 因此在源码层冻结两条不可退化的性质，防止修复被悄悄改回：
//!
//! 1. 持久化失败分支直接 `return Err(ApiError::internal(…))` —— 不降级成 per-PDU 拒绝；
//! 2. 这个 `return` 出现在事务去重写入（`cache.set(&dedup_key, …)`）**之前** —— 顺序一反过来，
//!    就等于「先标记已处理、再写失败」，远端永远不会重投，事件在本地静默消失。
//!
//! 行为层覆盖（注入失败 → 断言 HTTP 5xx 且去重未写）待故障注入设施就绪后补，见审计 §10.3 第 1 条。

/// 事务处理器的源码，作为形状断言的唯一依据。
const TRANSACTION_SRC: &str = include_str!("transaction.rs");

/// 持久化失败的返回语句：整事务错误，而不是 per-PDU 的 `success: false`。
#[test]
fn pdu_persist_failure_returns_whole_transaction_error() {
    assert!(
        TRANSACTION_SRC.contains(r#"return Err(ApiError::internal("Failed to persist inbound event".to_string()));"#),
        "ERR-01 回归：持久化失败必须 `return Err(ApiError::internal(..))`，\
         不能吞成 per-PDU 拒绝后继续写去重键并返回 200"
    );
}

/// 失败返回必须先于去重写入，否则「标记已处理 + 丢事件」会同时发生。
#[test]
fn persist_failure_is_returned_before_dedup_write() {
    let failure_at = TRANSACTION_SRC
        .find("Failed to persist inbound event")
        .expect("ERR-01: 找不到持久化失败的返回点，契约守卫失效");
    let dedup_at = TRANSACTION_SRC
        .find("ctx.cache.set(&dedup_key, true, dedup_ttl)")
        .expect("ERR-01: 找不到去重写入点，契约守卫失效");

    assert!(
        failure_at < dedup_at,
        "ERR-01 回归：持久化失败（字节 {failure_at}）必须发生在去重写入（字节 {dedup_at}）之前"
    );
}

/// 事务去重只在全部 PDU 处理完之后写入：循环体内的提前 return 才能跳过它。
#[test]
fn dedup_write_follows_the_pdu_loop() {
    let loop_at = TRANSACTION_SRC.find("for pdu in pdus_to_process").expect("ERR-01: 找不到 PDU 循环，契约守卫失效");
    let dedup_at = TRANSACTION_SRC
        .find("ctx.cache.set(&dedup_key, true, dedup_ttl)")
        .expect("ERR-01: 找不到去重写入点，契约守卫失效");

    assert!(loop_at < dedup_at, "ERR-01 回归：去重写入必须在 PDU 循环之后（循环 {loop_at} / 去重 {dedup_at}）");
}
