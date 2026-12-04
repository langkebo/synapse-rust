//! B18/B20：房间状态中的双向好友证明校验。

use crate::burn_after_read_service::adapters::has_mutual_friendship_proofs;
use crate::friend_room_service::FRIENDSHIP_PROOF_MAX_AGE_MS;
use serde_json::json;

const ALICE: &str = "@alice:server-a.test";
const BOB: &str = "@bob:server-b.test";
const EVE: &str = "@eve:server-a.test";

/// 固定「当前时间」，让有效期用例可复现（不依赖真实时钟）。
const NOW: i64 = 1_700_000_000_000;

fn proof_at(owner: &str, sender: &str, peer: &str, certified_at: i64) -> serde_json::Value {
    json!({
        "type": "com.hula.friendship",
        "sender": sender,
        "state_key": owner,
        "content": { "peer": peer, "source": "friend_dm", "certified_at": certified_at },
    })
}

fn proof(owner: &str, sender: &str, peer: &str) -> serde_json::Value {
    proof_at(owner, sender, peer, NOW)
}

/// 撤销事件：同 `state_key` 写新状态，内容里没有 `peer`。
fn revoked(owner: &str) -> serde_json::Value {
    json!({
        "type": "com.hula.friendship",
        "sender": owner,
        "state_key": owner,
        "content": { "revoked_at": NOW, "source": "friend_dm" },
    })
}

#[test]
fn mutual_proofs_certify_friendship() {
    let events = vec![proof(ALICE, ALICE, BOB), proof(BOB, BOB, ALICE)];
    assert!(has_mutual_friendship_proofs(&events, ALICE, BOB, NOW));
    assert!(has_mutual_friendship_proofs(&events, BOB, ALICE, NOW));
}

#[test]
fn one_sided_proof_is_not_enough() {
    let events = vec![proof(ALICE, ALICE, BOB)];
    assert!(!has_mutual_friendship_proofs(&events, ALICE, BOB, NOW));
}

#[test]
fn third_party_cannot_forge_the_peer_proof() {
    // Eve 写了「BOB 的好友是 ALICE」：state_key 对，但 sender 不是 BOB。
    let events = vec![proof(ALICE, ALICE, BOB), proof(BOB, EVE, ALICE)];
    assert!(!has_mutual_friendship_proofs(&events, ALICE, BOB, NOW));
}

#[test]
fn proof_pointing_at_someone_else_does_not_count() {
    let events = vec![proof(ALICE, ALICE, BOB), proof(BOB, BOB, EVE)];
    assert!(!has_mutual_friendship_proofs(&events, ALICE, BOB, NOW));
}

#[test]
fn self_pair_never_certifies() {
    let events = vec![proof(ALICE, ALICE, ALICE)];
    assert!(!has_mutual_friendship_proofs(&events, ALICE, ALICE, NOW));
}

#[test]
fn expired_proof_does_not_certify() {
    // B20：超过 30 天有效期的证明不再放行，解除好友后残留的旧状态事件因此失效。
    let stale = NOW - FRIENDSHIP_PROOF_MAX_AGE_MS - 1;
    let events = vec![proof_at(ALICE, ALICE, BOB, stale), proof_at(BOB, BOB, ALICE, stale)];
    assert!(!has_mutual_friendship_proofs(&events, ALICE, BOB, NOW));
}

#[test]
fn proof_without_certified_at_does_not_certify() {
    // 老数据没有 `certified_at`：无法证明新鲜度，必须 fail-closed。
    let events = vec![
        json!({"type": "com.hula.friendship", "sender": ALICE, "state_key": ALICE, "content": { "peer": BOB }}),
        json!({"type": "com.hula.friendship", "sender": BOB, "state_key": BOB, "content": { "peer": ALICE }}),
    ];
    assert!(!has_mutual_friendship_proofs(&events, ALICE, BOB, NOW));
}

#[test]
fn revoked_proof_does_not_certify() {
    // 解除好友：同 state_key 的新状态事件取代旧证明（`DISTINCT ON` 只留最新一条）。
    let events = vec![revoked(ALICE), revoked(BOB)];
    assert!(!has_mutual_friendship_proofs(&events, ALICE, BOB, NOW));
}

#[test]
fn proof_just_within_clock_skew_certifies() {
    // 允许 5 分钟时钟偏差：略早于 `now` 的证明仍有效。
    let events = vec![proof_at(ALICE, ALICE, BOB, NOW - 60_000), proof_at(BOB, BOB, ALICE, NOW - 60_000)];
    assert!(has_mutual_friendship_proofs(&events, ALICE, BOB, NOW));
}

#[test]
fn proof_too_far_in_the_future_does_not_certify() {
    let events = vec![proof_at(ALICE, ALICE, BOB, NOW + 10 * 60_000), proof_at(BOB, BOB, ALICE, NOW + 10 * 60_000)];
    assert!(!has_mutual_friendship_proofs(&events, ALICE, BOB, NOW));
}
