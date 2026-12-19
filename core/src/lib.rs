//! HbA core: storage and business logic, independent of the UI.
// Amounts are written as `whole_cents` (e.g. 120_00 = 120.00) in tests for readability.
#![allow(clippy::inconsistent_digit_grouping)]

pub mod benchmarks;
pub mod budget;
pub mod categories;
pub mod codec;
pub mod dates;
pub mod db;
pub mod demo;
pub mod err;
pub mod goals;
pub mod i18n;
pub mod ledger;
pub mod mcp;
pub mod modules;
pub mod money;
pub mod recurring;
pub mod reports;
pub mod update;
