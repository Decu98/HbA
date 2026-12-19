//! Accounts & net worth page.

use super::Act;
use crate::{App, AppWindow};
use hba::dates::Date;
use hba::err::Result;

pub fn wire(_ui: &AppWindow, _act: &Act) {}

pub fn refresh(_ui: &AppWindow, _app: &mut App, _today: Date) -> Result<()> {
    Ok(())
}
