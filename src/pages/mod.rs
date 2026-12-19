//! Pages added after the core five, one module each: `wire` connects the page's Slint global
//! callbacks once at startup, `refresh` fills its data after every action.

use crate::{App, AppWindow};
use hba::err::Result;

pub mod accounts;
pub mod forecast;
pub mod household;
pub mod import;
pub mod loans;
pub mod taxes;

/// Runs a page action with the app state, refreshes every view and shows the outcome in the status
/// bar (an empty message shows nothing). Returns whether it succeeded.
pub type Act = std::rc::Rc<dyn Fn(&dyn Fn(&AppWindow, &mut App) -> Result<String>) -> bool>;

/// `on!(ui, act, AccountsData, on_save, |ui, a, arg1, arg2| { ...; Ok(tr("Saved.")) })`
#[macro_export]
macro_rules! on {
    ($ui:expr, $act:expr, $global:ty, $setter:ident, |$u:ident, $a:ident $(, $arg:ident)*| $body:expr) => {{
        let act = $act.clone();
        slint::ComponentHandle::global::<$global>($ui).$setter(move |$($arg),*| {
            act(&|$u: &$crate::AppWindow, $a: &mut $crate::App| $body);
        });
    }};
}

pub fn wire(ui: &AppWindow, act: &Act) {
    accounts::wire(ui, act);
    import::wire(ui, act);
    household::wire(ui, act);
    forecast::wire(ui, act);
    loans::wire(ui, act);
    taxes::wire(ui, act);
}

pub fn refresh(ui: &AppWindow, app: &mut App) -> Result<()> {
    let today = hba::dates::today();
    accounts::refresh(ui, app, today)?;
    import::refresh(ui, app, today)?;
    household::refresh(ui, app, today)?;
    forecast::refresh(ui, app, today)?;
    loans::refresh(ui, app, today)?;
    taxes::refresh(ui, app, today)?;
    Ok(())
}
