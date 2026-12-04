use super::*;
#[cfg(feature = "burn-after-read")]
use crate::burn_after_read::BurnAfterReadStoreApi;
use crate::oidc_user_mapping::OidcUserMappingStoreApi;
use crate::room_summary::RoomSummaryStoreApi;
use crate::sliding_sync::SlidingSyncStoreApi;
use crate::user::UserStore;
use std::sync::Arc;
#[cfg(feature = "burn-after-read")]
use synapse_common::current_timestamp_millis;

mod account_and_room_stores;
mod burn_after_read;
#[cfg(feature = "burn-after-read")]
mod burn_after_read_checks;
#[cfg(feature = "burn-after-read")]
mod burn_after_read_helpers;
mod event_stores;
mod summary_and_sliding_sync;

#[tokio::test]
async fn shared_fake_user_store_is_usable_via_trait_object() {
    let store: SharedFakeUserStore = shared_fake_user_store();
    let _trait_ref: Arc<dyn UserStore> = store.clone();
    assert!(store.get_user_by_id("@nobody:example.com").await.unwrap().is_none());
}
