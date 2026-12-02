//! Burn-after-read service tests, grouped by concern.

use super::*;
use synapse_storage::burn_after_read::{
    BurnEventRegistryRow, BurnMediaRow, BurnPendingRow, BurnSettingsRow, BurnStatsRow, BurnUserDefaultsRow,
};

mod basic;
mod eligibility;
mod fake;
mod methods;
mod recording;
mod retention;
mod sweep;

use fake::*;
use recording::*;
