//! Burn-after-read service tests, grouped by concern.

use super::*;
use synapse_storage::burn_after_read::{
    BurnEventRegistryRow, BurnMediaRow, BurnPendingRow, BurnSettingsRow, BurnStatsRow, BurnUserDefaultsRow,
};

mod basic;
mod consume;
mod eligibility;
mod fake;
mod fake_store;
#[cfg(feature = "friends")]
mod friendship_proof;
mod media_purge;
mod methods;
mod recording;
mod retention;
mod sweep;

use fake::*;
use fake_store::*;
use recording::*;
