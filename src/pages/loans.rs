//! Loans & mortgages page.

use super::Act;
use crate::{App, AppWindow, LoanBar, LoanEvent, LoanItem, LoanLine, LoansData};
use hba::dates::{self, Date};
use hba::err::{Context, Result};
use hba::i18n::{self, tr, trf};
use hba::loans::{self, Effect, Kind, Loan, Overpayment, RateChange};
use hba::{money, recurring};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::rc::Rc;

/// The selected loan with its changes and the currency, for the calculator preview.
type Selected = (Loan, Vec<RateChange>, Vec<Overpayment>, String);

thread_local! {
    static SELECTED: RefCell<Option<Selected>> =
        const { RefCell::new(None) };
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::from(Rc::new(VecModel::from(items)))
}

/// Basis points as "7.25 %".
pub fn pct(bp: i64) -> String {
    format!("{} %", money::format(bp))
}

/// "7,25" or "7.25" (optionally negative) to basis points.
pub fn parse_pct(text: &str) -> Result<i64> {
    let t = text.trim().trim_end_matches('%').trim();
    match t.strip_prefix('-') {
        Some(rest) => Ok(-money::parse(rest)?),
        None => money::parse(t),
    }
}

pub fn form_date(y: i32, m: i32, d: i32) -> Result<Date> {
    u8::try_from(m)
        .ok()
        .zip(u8::try_from(d).ok())
        .and_then(|(m, d)| Date::from_ymd(y, m, d))
        .context(tr("Choose a date."))
}

pub fn date_text(d: Date) -> String {
    format!("{:02}.{:02}.{}", d.day(), d.month(), d.year())
}

pub fn set_date<R>(set: impl Fn(i32, i32, i32) -> R, d: Date) {
    set(d.year(), i32::from(d.month()), i32::from(d.day()));
}

fn data(ui: &AppWindow) -> LoansData<'_> {
    ui.global::<LoansData>()
}

fn set_form(ui: &AppWindow, loan: Option<&Loan>) {
    let d = data(ui);
    let start = loan.map_or_else(dates::today, |l| l.start_date);
    d.set_form_id(loan.map_or(-1, |l| l.id as i32));
    d.set_form_name(loan.map_or_else(String::new, |l| l.name.clone()).into());
    d.set_form_amount(
        loan.map_or_else(String::new, |l| money::format(l.principal).replace(' ', ""))
            .into(),
    );
    d.set_form_rate(
        loan.map_or_else(String::new, |l| money::format(l.rate_bp))
            .into(),
    );
    d.set_form_months(
        loan.map_or_else(String::new, |l| l.months.to_string())
            .into(),
    );
    d.set_form_kind(i32::from(loan.is_some_and(|l| l.kind == Kind::Decreasing)));
    set_date(
        |y, m, dd| (d.set_form_y(y), d.set_form_m(m), d.set_form_d(dd)),
        start,
    );
}

fn selected(ui: &AppWindow) -> Result<i64> {
    let id = data(ui).get_selected();
    hba::ensure!(id >= 0, tr("This loan no longer exists."));
    Ok(id.into())
}

pub fn wire(ui: &AppWindow, act: &Act) {
    let today = dates::today();
    let d = data(ui);
    set_date(
        |y, m, dd| (d.set_rc_y(y), d.set_rc_m(m), d.set_rc_d(dd)),
        today,
    );
    set_date(
        |y, m, dd| (d.set_op_y(y), d.set_op_m(m), d.set_op_d(dd)),
        today,
    );
    if d.get_form_id() < 0 {
        set_form(ui, None);
    }
    d.on_date_label(|y, m, dd| form_date(y, m, dd).map_or("-".into(), date_text).into());
    d.on_preview(|amount, effect, _revision| preview(&amount, effect).into());

    crate::on!(ui, act, LoansData, on_select, |ui, a, id| {
        let loan = loans::get(&a.conn, id.into())?;
        data(ui).set_selected(id);
        set_form(ui, Some(&loan));
        Ok(String::new())
    });
    crate::on!(ui, act, LoansData, on_new_loan, |ui, _a| {
        set_form(ui, None);
        Ok(String::new())
    });
    crate::on!(ui, act, LoansData, on_save, |ui, a| {
        let d = data(ui);
        let months: i64 = d
            .get_form_months()
            .trim()
            .parse()
            .ok()
            .filter(|m| *m > 0)
            .context(tr("Enter the number of months."))?;
        let loan = Loan {
            id: d.get_form_id().into(),
            name: d.get_form_name().trim().to_string(),
            principal: money::parse(&d.get_form_amount())?,
            rate_bp: parse_pct(&d.get_form_rate())?,
            start_date: form_date(d.get_form_y(), d.get_form_m(), d.get_form_d())?,
            months,
            kind: if d.get_form_kind() == 1 {
                Kind::Decreasing
            } else {
                Kind::Annuity
            },
        };
        let msg = if loan.id >= 0 {
            loans::update(&a.conn, &loan)?;
            tr("Loan saved.")
        } else {
            let id = loans::add(
                &a.conn,
                &loan.name,
                loan.principal,
                loan.rate_bp,
                loan.start_date,
                loan.months,
                loan.kind,
            )?;
            d.set_selected(id as i32);
            d.set_form_id(id as i32);
            tr("Loan added.")
        };
        Ok(msg)
    });
    crate::on!(ui, act, LoansData, on_delete_loan, |ui, a| {
        loans::delete(&a.conn, data(ui).get_form_id().into())?;
        data(ui).set_selected(-1);
        set_form(ui, None);
        Ok(tr("Loan deleted."))
    });
    crate::on!(ui, act, LoansData, on_add_rate, |ui, a| {
        let d = data(ui);
        let date = form_date(d.get_rc_y(), d.get_rc_m(), d.get_rc_d())?;
        loans::add_rate_change(&a.conn, selected(ui)?, date, parse_pct(&d.get_rc_rate())?)?;
        d.set_rc_rate("".into());
        Ok(tr("Rate change added."))
    });
    crate::on!(ui, act, LoansData, on_delete_rate, |ui, a, key| {
        loans::delete_rate_change(&a.conn, selected(ui)?, dates::parse(&key)?)?;
        Ok(tr("Rate change removed."))
    });
    crate::on!(ui, act, LoansData, on_add_overpayment, |ui, a| {
        let d = data(ui);
        let date = form_date(d.get_op_y(), d.get_op_m(), d.get_op_d())?;
        let amount = money::parse(&d.get_op_amount())?;
        let effect = effect_of(d.get_op_effect());
        loans::add_overpayment(&a.conn, selected(ui)?, date, amount, effect)?;
        d.set_op_amount("".into());
        Ok(tr("Overpayment added."))
    });
    crate::on!(ui, act, LoansData, on_delete_overpayment, |_ui, a, key| {
        loans::delete_overpayment(&a.conn, key.parse()?)?;
        Ok(tr("Overpayment removed."))
    });
    crate::on!(ui, act, LoansData, on_to_bills, |ui, a| {
        let id = selected(ui)?;
        let loan = loans::get(&a.conn, id)?;
        let s = loans::summary(&a.conn, id, dates::today())?;
        let start = s.next_date.context(tr("This loan is paid off."))?;
        let (name, first) = loans::as_recurring_hint(&loan);
        let amount = if s.next_installment > 0 {
            s.next_installment
        } else {
            first
        };
        let category = a
            .cats
            .iter()
            .find(|c| c.name == "Rent / mortgage")
            .or_else(|| a.cats.iter().find(|c| !c.income))
            .context(tr("Choose a category."))?
            .id;
        recurring::add_full(
            &a.conn,
            &name,
            amount,
            category,
            "monthly",
            start,
            Some(s.months_left),
            hba::db::DEFAULT_ACCOUNT,
        )?;
        Ok(trf(
            "{0} added to Bills: {1} a month, {2} payments.",
            &[&name, &a.money(amount), &s.months_left],
        ))
    });
}

fn effect_of(i: i32) -> Effect {
    if i == 1 {
        Effect::Lower
    } else {
        Effect::Shorten
    }
}

fn preview(amount: &str, effect: i32) -> String {
    if amount.trim().is_empty() {
        return tr("Enter an amount to see the effect.");
    }
    let Ok(extra) = money::parse(amount) else {
        return tr("Enter an amount to see the effect.");
    };
    SELECTED.with_borrow(|sel| {
        let Some((loan, rates, ops, currency)) = sel else {
            return String::new();
        };
        let m = |x: i64| format!("{} {currency}", money::format(x));
        let effect = effect_of(effect);
        let (saved, months, installment) =
            loans::overpayment_effect(loan, rates, ops, extra, dates::today(), effect);
        if installment == 0 {
            trf("Pays off the loan and saves {0} interest.", &[&m(saved)])
        } else if effect == Effect::Shorten {
            trf("Saves {0} interest and {1} months.", &[&m(saved), &months])
        } else {
            trf(
                "Saves {0} interest; new installment {1}.",
                &[&m(saved), &m(installment)],
            )
        }
    })
}

pub fn refresh(ui: &AppWindow, app: &mut App, today: Date) -> Result<()> {
    let d = data(ui);
    let all = loans::list(&app.conn)?;
    let mut items = Vec::new();
    for l in &all {
        let s = loans::summary(&app.conn, l.id, today)?;
        items.push(LoanItem {
            id: l.id as i32,
            name: l.name.clone().into(),
            remaining: app.money(s.remaining_principal).into(),
            next: match s.next_date {
                Some(date) => trf(
                    "Next: {0} on {1}",
                    &[&app.money(s.next_installment), &date_text(date)],
                ),
                None => tr("Paid off"),
            }
            .into(),
            end: trf("Ends {0}", &[&i18n::month_year(s.end_date)]).into(),
            progress: 1.0 - s.remaining_principal as f32 / l.principal.max(1) as f32,
        });
    }
    d.set_loans(model(items));
    d.set_currency(app.currency.clone().into());
    // Keep the selection valid; pick the first loan when nothing is selected.
    let mut sel = i64::from(d.get_selected());
    if !all.iter().any(|l| l.id == sel) {
        sel = all.first().map_or(-1, |l| l.id);
        d.set_selected(sel as i32);
        if d.get_form_id() >= 0 || sel >= 0 {
            set_form(ui, all.first());
        }
    }
    let Some(loan) = all.into_iter().find(|l| l.id == sel) else {
        SELECTED.set(None);
        return Ok(());
    };
    let rates = loans::rate_changes(&app.conn, loan.id)?;
    let ops = loans::overpayments(&app.conn, loan.id)?;
    let lines = loans::schedule(&loan, &rates, &ops);
    let s = loans::summary(&app.conn, loan.id, today)?;
    d.set_title(loan.name.clone().into());
    d.set_subtitle(
        trf(
            "{0} at {1} from {2} · {3} months · ends {4}",
            &[
                &app.money(loan.principal),
                &pct(loan.rate_bp),
                &date_text(loan.start_date),
                &loan.months,
                &i18n::month_year(s.end_date),
            ],
        )
        .into(),
    );
    d.set_remaining(app.money(s.remaining_principal).into());
    d.set_interest_paid(app.money(s.interest_total - s.interest_remaining).into());
    d.set_interest_left(app.money(s.interest_remaining).into());
    d.set_months_left(s.months_left.to_string().into());
    // One bar per year: the principal left after its last installment.
    let mut bars = vec![];
    for (i, l) in lines.iter().enumerate() {
        if lines
            .get(i + 1)
            .is_none_or(|n| n.date.year() != l.date.year())
        {
            bars.push(LoanBar {
                value: l.remaining as f32 / loan.principal.max(1) as f32,
                label: if l.date.year() % 5 == 0 {
                    l.date.year().to_string().into()
                } else {
                    "".into()
                },
                past: l.date <= today,
            });
        }
    }
    d.set_chart(model(bars));
    let opt = |x: i64| {
        if x == 0 {
            String::new()
        } else {
            money::format(x)
        }
    };
    d.set_lines(model(
        lines
            .iter()
            .map(|l| LoanLine {
                n: l.n.to_string().into(),
                date: format!("{:02}.{}", l.date.month(), l.date.year()).into(),
                installment: money::format(l.installment).into(),
                interest: money::format(l.interest).into(),
                capital: money::format(l.capital).into(),
                overpayment: opt(l.overpayment).into(),
                remaining: money::format(l.remaining).into(),
                past: l.date <= today,
            })
            .collect(),
    ));
    d.set_rates(model(
        rates
            .iter()
            .map(|r| LoanEvent {
                key: dates::fmt(r.from_date).into(),
                date: trf("from {0}", &[&date_text(r.from_date)]).into(),
                text: pct(r.rate_bp).into(),
                detail: "".into(),
            })
            .collect(),
    ));
    d.set_overpayments(model(
        ops.iter()
            .map(|o| LoanEvent {
                key: o.id.to_string().into(),
                date: date_text(o.date).into(),
                text: app.money(o.amount).into(),
                detail: match o.effect {
                    Effect::Shorten => tr("shorter term"),
                    Effect::Lower => tr("lower installment"),
                }
                .into(),
            })
            .collect(),
    ));
    SELECTED.set(Some((loan, rates, ops, app.currency.clone())));
    d.set_revision(d.get_revision() + 1);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_round_trip() {
        assert_eq!(parse_pct("7,25").unwrap(), 725);
        assert_eq!(parse_pct(" 6.85 % ").unwrap(), 685);
        assert_eq!(parse_pct("-0.5").unwrap(), -50);
        assert!(parse_pct("abc").is_err());
        assert_eq!(pct(725), "7.25 %");
    }
}
