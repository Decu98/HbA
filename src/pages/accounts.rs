//! Accounts & net worth page.

use super::Act;
use crate::{model, strings, App, AppWindow};
use hba::accounts::{self, Account};
use hba::dates::{self, Date};
use hba::err::{Context, Result};
use hba::i18n::{self, tr, trf};
use hba::{currency, db, household, money};
use hba_ui::{AccountRow, AccountsData, NetWorthBar, TransferRow};
use slint::ComponentHandle;
use std::cell::RefCell;

thread_local! {
    /// Ids behind the page's pickers, as last shown: (open accounts, household members).
    static IDS: RefCell<(Vec<i64>, Vec<i64>)> = RefCell::default();
}

/// Translated label of an account kind (literal `tr` calls, so the catalog test sees them).
pub fn kind_label(kind: &str) -> String {
    match kind {
        "checking" => tr("Checking account"),
        "savings" => tr("Savings account"),
        "cash" => tr("Cash"),
        "credit" => tr("Credit card"),
        "investment" => tr("Investment account"),
        _ => tr("Other"),
    }
}

/// "1 234.56 EUR" for a foreign account, else the app's currency.
fn in_currency(app: &App, a: &Account, minor: i64) -> String {
    if a.currency.is_empty() {
        app.money(minor)
    } else {
        format!("{} {}", money::format(minor), a.currency)
    }
}

fn data(ui: &AppWindow) -> AccountsData<'_> {
    ui.global::<AccountsData>()
}

fn clear_form(ui: &AppWindow) {
    let d = data(ui);
    d.set_selected(-1);
    d.set_form_name("".into());
    d.set_form_kind(0);
    d.set_form_opening("".into());
    d.set_form_currency(0);
    d.set_form_owner(0);
    d.set_form_closed(false);
}

fn selected(ui: &AppWindow, app: &App) -> Result<Account> {
    let id = i64::from(data(ui).get_selected());
    accounts::list(&app.conn, dates::today())?
        .into_iter()
        .find(|a| a.id == id)
        .context(tr("This account no longer exists."))
}

pub fn wire(ui: &AppWindow, act: &Act) {
    data(ui).on_date_label(|y, m, d, _revision| match crate::form_date(y, m, d) {
        Some(date) => format!("{} {}", i18n::day_month(date), date.year()).into(),
        None => "-".into(),
    });
    let today = dates::today();
    data(ui).set_tr_y(today.year());
    data(ui).set_tr_m(i32::from(today.month()));
    data(ui).set_tr_d(i32::from(today.day()));

    crate::on!(ui, act, AccountsData, on_new, |ui, _a| {
        clear_form(ui);
        Ok(String::new())
    });
    crate::on!(ui, act, AccountsData, on_select, |ui, a, id| {
        data(ui).set_selected(id);
        let acc = selected(ui, a)?;
        let d = data(ui);
        d.set_form_name(acc.name.clone().into());
        d.set_form_kind(
            accounts::KINDS
                .iter()
                .position(|k| *k == acc.kind)
                .unwrap_or(0) as i32,
        );
        d.set_form_opening(money::format(acc.opening_balance).replace(' ', "").into());
        d.set_form_currency(
            currency::COMMON
                .iter()
                .position(|c| *c == acc.currency)
                .map_or(0, |i| i as i32 + 1),
        );
        let owner = IDS.with(|ids| {
            let members = &ids.borrow().1;
            acc.owner_id
                .and_then(|o| members.iter().position(|m| *m == o))
                .map_or(0, |i| i as i32 + 1)
        });
        d.set_form_owner(owner);
        d.set_form_closed(acc.closed);
        Ok(String::new())
    });
    crate::on!(ui, act, AccountsData, on_save, |ui, a| {
        let d = data(ui);
        let kind = accounts::KINDS
            .get(d.get_form_kind().max(0) as usize)
            .context(tr("Unknown account type."))?;
        let opening = match d.get_form_opening().trim() {
            "" => 0,
            s => money::parse(s)?,
        };
        // Index 0 is "Shared" / the app's currency, so the lists are offset by one.
        let pick = |i: i32| usize::try_from(i - 1).ok();
        let owner =
            IDS.with(|ids| pick(d.get_form_owner()).and_then(|i| ids.borrow().1.get(i).copied()));
        let code = pick(d.get_form_currency())
            .and_then(|i| currency::COMMON.get(i))
            .copied()
            .unwrap_or("");
        let name = d.get_form_name();
        let id = i64::from(d.get_selected());
        let tx = a.conn.unchecked_transaction()?;
        let (id, msg) = if id >= 0 {
            accounts::update(&tx, id, &name, kind, opening, owner)?;
            (id, tr("Account saved."))
        } else {
            let id = accounts::add(&tx, &name, kind, opening, owner)?;
            (id, tr("Account added."))
        };
        accounts::set_currency(&tx, id, code)?;
        tx.commit()?;
        d.set_selected(id as i32);
        Ok(msg)
    });
    crate::on!(ui, act, AccountsData, on_toggle_closed, |ui, a| {
        let acc = selected(ui, a)?;
        accounts::set_closed(&a.conn, acc.id, !acc.closed)?;
        data(ui).set_form_closed(!acc.closed);
        Ok(if acc.closed {
            tr("Account reopened.")
        } else {
            tr("Account closed.")
        })
    });
    crate::on!(ui, act, AccountsData, on_delete, |ui, a| {
        let acc = selected(ui, a)?;
        accounts::delete(&a.conn, acc.id)?;
        clear_form(ui);
        Ok(tr("Account deleted."))
    });
    crate::on!(ui, act, AccountsData, on_transfer, |ui, a| {
        let d = data(ui);
        let (from, to) = IDS.with(|ids| {
            let open = &ids.borrow().0;
            let at = |i: i32| open.get(i.max(0) as usize).copied();
            (at(d.get_tr_from()), at(d.get_tr_to()))
        });
        let (from, to) = from.zip(to).context(tr("Choose both accounts."))?;
        let date = crate::form_date(d.get_tr_y(), d.get_tr_m(), d.get_tr_d())
            .context(tr("Choose a date."))?;
        let amount = money::parse(&d.get_tr_amount())?;
        accounts::add_transfer(&a.conn, date, from, to, amount, &d.get_tr_note())?;
        d.set_tr_amount("".into());
        d.set_tr_note("".into());
        Ok(tr("Transfer added."))
    });
    crate::on!(ui, act, AccountsData, on_delete_transfer, |_ui, a, id| {
        accounts::delete_transfer(&a.conn, id.into())?;
        Ok(tr("Transfer deleted."))
    });
}

pub fn refresh(ui: &AppWindow, app: &mut App, today: Date) -> Result<()> {
    let d = data(ui);
    let list = accounts::list(&app.conn, today)?;
    let members = household::list(&app.conn)?;
    let member_name = |id: Option<i64>| match id.and_then(|o| members.iter().find(|m| m.id == o)) {
        Some(m) => m.name.clone(),
        None => tr("Shared"),
    };

    let nw = accounts::net_worth(&app.conn, today)?;
    d.set_net_worth(app.money(nw.total).into());
    d.set_assets(app.money(nw.assets).into());
    d.set_liabilities(app.money(nw.liabilities).into());
    d.set_unconverted(if nw.unconverted.is_empty() {
        "".into()
    } else {
        trf(
            "No exchange rate for {0}: left out of the totals until the app can reach NBP.",
            &[&nw.unconverted.join(", ")],
        )
        .into()
    });
    let history = accounts::net_worth_history(&app.conn, 12, today)?;
    let max = history
        .iter()
        .map(|(_, v)| v.abs())
        .max()
        .unwrap_or(0)
        .max(1) as f32;
    d.set_history(model(
        history
            .iter()
            .map(|(date, v)| NetWorthBar {
                label: tr(i18n::MONTHS[date.month() as usize - 1])
                    .chars()
                    .take(3)
                    .collect::<String>()
                    .into(),
                value: v.abs() as f32 / max,
                negative: *v < 0,
            })
            .collect(),
    ));

    d.set_rows(model(
        list.iter()
            .map(|a| {
                let mut detail = format!("{} · {}", kind_label(&a.kind), member_name(a.owner_id));
                if !a.currency.is_empty() {
                    detail = format!("{detail} · {}", a.currency);
                }
                AccountRow {
                    id: a.id as i32,
                    name: a.name.clone().into(),
                    kind: a.kind.clone().into(),
                    detail: detail.into(),
                    balance: in_currency(app, a, a.balance).into(),
                    converted: match (a.currency.is_empty(), a.base_balance) {
                        (true, _) => "".into(),
                        (false, Some(b)) => format!("≈ {}", app.money(b)).into(),
                        (false, None) => tr("No exchange rate").into(),
                    },
                    negative: a.balance < 0,
                    closed: a.closed,
                }
            })
            .collect(),
    ));
    d.set_kind_names(strings(accounts::KINDS.iter().map(|k| kind_label(k))));
    d.set_currency_names(strings(
        std::iter::once(currency::base(&app.conn)?)
            .chain(currency::COMMON.iter().map(|c| c.to_string())),
    ));
    d.set_owner_names(strings(
        std::iter::once(tr("Shared")).chain(members.iter().map(|m| m.name.clone())),
    ));
    let open: Vec<&Account> = list.iter().filter(|a| !a.closed).collect();
    d.set_open_names(strings(open.iter().map(|a| a.name.clone())));
    // Keep the transfer pickers on the same accounts when the list changes.
    let open_ids: Vec<i64> = open.iter().map(|a| a.id).collect();
    IDS.with(|ids| {
        let mut ids = ids.borrow_mut();
        let remap = |i: i32, fallback: i64| {
            let id = ids.0.get(i.max(0) as usize).copied().unwrap_or(fallback);
            open_ids.iter().position(|o| *o == id).unwrap_or(0) as i32
        };
        if ids.0.is_empty() {
            // First fill: from the main account to the next one.
            let main = remap(0, db::DEFAULT_ACCOUNT);
            d.set_tr_from(main);
            d.set_tr_to(if main == 0 { 1 } else { 0 });
        } else {
            d.set_tr_from(remap(d.get_tr_from(), db::DEFAULT_ACCOUNT));
            d.set_tr_to(remap(d.get_tr_to(), db::DEFAULT_ACCOUNT));
        }
        *ids = (open_ids.clone(), members.iter().map(|m| m.id).collect());
    });

    let transfers =
        accounts::list_transfers(&app.conn, today.plus_days(-366), today.plus_days(366))?;
    d.set_transfers(model(
        transfers
            .iter()
            .take(8)
            .map(|t| TransferRow {
                id: t.id as i32,
                date: i18n::day_month(t.date).into(),
                route: format!("{} → {}", t.from_name, t.to_name).into(),
                amount: match list.iter().find(|a| a.id == t.from_account) {
                    Some(a) => in_currency(app, a, t.amount),
                    None => app.money(t.amount),
                }
                .into(),
                note: t.note.clone().into(),
            })
            .collect(),
    ));
    Ok(())
}
