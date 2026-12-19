//! Household page: members and shares, balances, settle-up, shared expenses of the month.

use super::Act;
use crate::{model, App, AppWindow};
use hba::dates::{self, Date};
use hba::err::{Context, Result};
use hba::household::{self, Member};
use hba::i18n::{self, tr, trf};
use hba::{accounts, ledger, money};
use hba_ui::{Bar, HhBalance, HhExpense, HhMember, HhSettlement, HouseholdData};
use slint::ComponentHandle;

fn name_of(members: &[Member], id: i64) -> String {
    members
        .iter()
        .find(|m| m.id == id)
        .map_or_else(|| "?".into(), |m| m.name.clone())
}

fn clear_form(ui: &AppWindow) {
    let d = ui.global::<HouseholdData>();
    d.set_selected(-1);
    d.set_form_name("".into());
    d.set_form_share("1".into());
}

/// The form's share weight: a whole number, not negative.
fn form_share(ui: &AppWindow) -> Result<i64> {
    ui.global::<HouseholdData>()
        .get_form_share()
        .trim()
        .parse::<i64>()
        .ok()
        .filter(|s| *s >= 0)
        .context(tr("The share must be a whole number, such as 1 or 60."))
}

pub fn wire(ui: &AppWindow, act: &Act) {
    crate::on!(ui, act, HouseholdData, on_select, |ui, a, id| {
        let m = household::list(&a.conn)?
            .into_iter()
            .find(|m| m.id == i64::from(id))
            .context(tr("This member no longer exists."))?;
        let d = ui.global::<HouseholdData>();
        d.set_selected(id);
        d.set_form_name(m.name.into());
        d.set_form_share(m.share.to_string().into());
        Ok(String::new())
    });
    crate::on!(ui, act, HouseholdData, on_new_member, |ui, _a| {
        clear_form(ui);
        Ok(String::new())
    });
    crate::on!(ui, act, HouseholdData, on_save, |ui, a| {
        let d = ui.global::<HouseholdData>();
        let (name, share) = (d.get_form_name(), form_share(ui)?);
        let msg = if d.get_selected() >= 0 {
            household::update(&a.conn, i64::from(d.get_selected()), &name, share)?;
            tr("Person updated.")
        } else {
            household::add(&a.conn, &name, share)?;
            tr("Person added.")
        };
        clear_form(ui);
        Ok(msg)
    });
    crate::on!(ui, act, HouseholdData, on_delete, |ui, a| {
        let id = i64::from(ui.global::<HouseholdData>().get_selected());
        let refs = household::delete(&a.conn, id)?;
        clear_form(ui);
        Ok(if refs > 0 {
            trf(
                "Person deleted. {0} linked records changed, so balances may differ.",
                &[&refs],
            )
        } else {
            tr("Person deleted.")
        })
    });
    crate::on!(ui, act, HouseholdData, on_record_payment, |_ui, a, i| {
        let plan = household::settle_up_plan(&household::balances(&a.conn)?);
        let (from, to, amount) = *plan
            .get(usize::try_from(i)?)
            .context(tr("Nothing to settle."))?;
        household::add_settlement(&a.conn, dates::today(), from, to, amount, "")?;
        Ok(tr("Payment recorded."))
    });
    crate::on!(
        ui,
        act,
        HouseholdData,
        on_delete_settlement,
        |_ui, a, id| {
            household::delete_settlement(&a.conn, i64::from(id))?;
            Ok(tr("Payment deleted."))
        }
    );
}

pub fn refresh(ui: &AppWindow, app: &mut App, today: Date) -> Result<()> {
    let d = ui.global::<HouseholdData>();
    let members = household::list(&app.conn)?;
    let money = |x: i64| app.money(x);
    d.set_month_label(i18n::month_year(today).into());
    let total_share: i64 = members.iter().map(|m| m.share).sum();
    d.set_members(model(
        members
            .iter()
            .map(|m| HhMember {
                id: m.id as i32,
                name: m.name.clone().into(),
                share: m.share.to_string().into(),
                pct: format!(
                    "{}%",
                    if total_share > 0 {
                        m.share * 100 / total_share
                    } else {
                        0
                    }
                )
                .into(),
            })
            .collect(),
    ));

    let balances = household::balances(&app.conn)?;
    d.set_balances(model(
        balances
            .iter()
            .map(|&(id, net)| {
                let name = name_of(&members, id);
                HhBalance {
                    text: match net {
                        0 => trf("{0} is settled up", &[&name]),
                        n if n > 0 => trf("{0} is owed {1}", &[&name, &money(n)]),
                        n => trf("{0} owes {1}", &[&name, &money(-n)]),
                    }
                    .into(),
                    name: name.into(),
                    owed: net > 0,
                    settled: net == 0,
                }
            })
            .collect(),
    ));
    let plan = household::settle_up_plan(&balances);
    d.set_plan(model(
        plan.iter()
            .map(|&(from, to, amount)| {
                trf(
                    "{0} pays {1}: {2}",
                    &[
                        &name_of(&members, from),
                        &name_of(&members, to),
                        &money(amount),
                    ],
                )
                .into()
            })
            .collect(),
    ));
    d.set_open_total(money(plan.iter().map(|p| p.2).sum()).into());

    let (from, to) = dates::month_bounds(today);
    let (from_s, to_s) = (dates::fmt(from), dates::fmt(to));
    let owners: Vec<(i64, Option<i64>)> = accounts::list(&app.conn, today)?
        .into_iter()
        .map(|a| (a.id, a.owner_id))
        .collect();
    let mut shared_total = 0;
    let mut expenses = Vec::new();
    for e in ledger::list(&app.conn, from, to)?
        .into_iter()
        .filter(|e| e.shared)
    {
        if !e.income {
            shared_total += e.amount;
        }
        // Same fallback as household::balances: paid_by, else the account owner, else the first member.
        let payer = e
            .paid_by
            .or_else(|| {
                owners
                    .iter()
                    .find(|a| a.0 == e.account_id)
                    .and_then(|a| a.1)
            })
            .or(members.first().map(|m| m.id))
            .map_or_else(String::new, |p| {
                trf("Paid by {0}", &[&name_of(&members, p)])
            });
        let parts = household::split_of(&app.conn, e.id)?
            .iter()
            .map(|&(m, x)| format!("{} {}", name_of(&members, m), money::format(x)))
            .collect::<Vec<_>>()
            .join(" · ");
        let title = [&e.payee, &e.note]
            .into_iter()
            .find(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| hba::i18n::tr_path(&e.category));
        expenses.push(HhExpense {
            date: e.date.clone().into(),
            title: title.into(),
            amount: money(if e.income { -e.amount } else { e.amount }).into(),
            payer: payer.into(),
            parts: parts.into(),
        });
    }
    d.set_shared_total(money(shared_total).into());
    d.set_expenses(model(expenses));

    let settlements = household::list_settlements(&app.conn)?;
    d.set_settled_total(
        money(
            settlements
                .iter()
                .filter(|s| s.date >= from_s && s.date <= to_s)
                .map(|s| s.amount)
                .sum(),
        )
        .into(),
    );
    d.set_settlements(model(
        settlements
            .iter()
            .map(|s| HhSettlement {
                id: s.id as i32,
                date: s.date.clone().into(),
                text: trf(
                    "{0} paid {1}",
                    &[&name_of(&members, s.from), &name_of(&members, s.to)],
                )
                .into(),
                amount: money(s.amount).into(),
            })
            .collect(),
    ));

    let spend = household::spending_by_member(&app.conn, today)?;
    let max = spend.iter().map(|s| s.total).max().unwrap_or(0).max(1) as f32;
    d.set_by_person(model(
        spend
            .iter()
            .map(|s| Bar {
                label: trf(
                    "{0} · shared {1} · private {2}",
                    &[
                        &name_of(&members, s.member_id),
                        &money::format(s.shared_share),
                        &money::format(s.private),
                    ],
                )
                .into(),
                value: s.shared_share as f32 / max,
                value2: s.private as f32 / max,
                dual: true,
                mark: -1.0,
                text: money(s.total).into(),
                warn: false,
            })
            .collect(),
    ));
    // Keep the form valid if the edited member was deleted elsewhere.
    if d.get_selected() >= 0 && !members.iter().any(|m| i64::from(d.get_selected()) == m.id) {
        clear_form(ui);
    }
    Ok(())
}
