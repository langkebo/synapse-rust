//! B18：房间状态中的双向好友证明校验。

use crate::burn_after_read_service::adapters::has_mutual_friendship_proofs;
use serde_json::json;

const ALICE: &str = "@alice:server-a.test";
const BOB: &str = "@bob:server-b.test";
const EVE: &str = "@eve:server-a.test";

fn proof(owner: &str, sender: &str, peer: &str) -> serde_json::Value {
    json!({
        "type": "com.hula.friendship",
        "sender": sender,
        "state_key": owner,
        "content": { "peer": peer, "source": "friend_dm" },
    })
}

#[test]
fn mutual_proofs_certify_friendship() {
    let events = vec![proof(ALICE, ALICE, BOB), proof(BOB, BOB, ALICE)];
    assert!(has_mutual_friendship_proofs(&events, ALICE, BOB));
    assert!(has_mutual_friendship_proofs(&events, BOB, ALICE));
}

#[test]
fn one_sided_proof_is_not_enough() {
    let events = vec![proof(ALICE, ALICE, BOB)];
    assert!(!has_mutual_friendship_proofs(&events, ALICE, BOB));
}

#[test]
fn third_party_cannot_forge_the_peer_proof() {
    // Eve 写了「BOB 的好友是 ALICE」：state_key 对，但 sender 不是 BOB。
    let events = vec![proof(ALICE, ALICE, BOB), proof(BOB, EVE, ALICE)];
    assert!(!has_mutual_friendship_proofs(&events, ALICE, BOB));
}

#[test]
fn proof_pointing_at_someone_else_does_not_count() {
    let events = vec![proof(ALICE, ALICE, BOB), proof(BOB, BOB, EVE)];
    assert!(!has_mutual_friendship_proofs(&events, ALICE, BOB));
}

#[test]
fn self_pair_never_certifies() {
    let events = vec![proof(ALICE, ALICE, ALICE)];
    assert!(!has_mutual_friendship_proofs(&events, ALICE, ALICE));
}
