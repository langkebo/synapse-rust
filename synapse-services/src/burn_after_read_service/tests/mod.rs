//! Burn-after-read service tests, grouped by concern.

use super::*;
use synapse_storage::burn_after_read::{BurnPendingRow, BurnSettingsRow, BurnStatsRow, BurnUserDefaultsRow};

mod basic;
mod fake;
mod methods;
mod retention;
mod sweep;

use fake::*;
