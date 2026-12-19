//! Taxes page: PIT deductions, IKE/IKZE/PPK limits, treasury bonds and the CPI table.

use super::loans::{date_text, form_date, parse_pct, pct, set_date};
use super::Act;
use crate::{App, AppWindow, BondRow, CpiRow, TaxRow, TaxesData, WrapRow};
use hba::dates::{self, add_months, Date};
use hba::err::{Context, Result};
use hba::i18n::{tr, trf};
use hba::{bonds, money, tax};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::rc::Rc;

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::from(Rc::new(VecModel::from(items)))
}

fn data(ui: &AppWindow) -> TaxesData<'_> {
    ui.global::<TaxesData>()
}

/// "EDO · 10 years · CPI + margin · matures 03.2035" for a valid code bought on y-m-d.
fn series_info(code: &str, y: i32, m: i32, d: i32) -> String {
    if code.trim().is_empty() {
        return String::new();
    }
    let s = match bonds::parse_series(code) {
        Ok(s) => s,
        Err(e) => return e.to_string(),
    };
    let life = if s.months % 12 == 0 {
        trf("{0} years", &[&(s.months / 12)])
    } else {
        trf("{0} months", &[&s.months])
    };
    let mut text = format!(
        "{} · {life} · {} · {}",
        s.product.code(),
        if s.product.indexed() {
            tr("CPI + margin")
        } else {
            tr("fixed rate")
        },
        trf(
            "matures {0}",
            &[&format!("{:02}.{}", s.maturity.month(), s.maturity.year())]
        )
    );
    if let Ok(buy) = form_date(y, m, d) {
        let due = add_months(buy, s.months);
        if (due.year(), due.month()) != (s.maturity.year(), s.maturity.month()) {
            text = trf(
                "Bought on {0}, a {1} matures {2}: check the series code.",
                &[
                    &date_text(buy),
                    &s.product.code(),
                    &format!("{:02}.{}", due.month(), due.year()),
                ],
            );
        }
    }
    text
}

pub fn wire(ui: &AppWindow, act: &Act) {
    let d = data(ui);
    let today = dates::today();
    set_date(
        |y, m, dd| (d.set_bond_y(y), d.set_bond_m(m), d.set_bond_d(dd)),
        today,
    );
    let last = add_months(today, -1);
    d.set_cpi_month(format!("{:04}-{:02}", last.year(), last.month()).into());
    d.on_date_label(|y, m, dd| form_date(y, m, dd).map_or("-".into(), date_text).into());
    d.on_series_info(|code, y, m, dd| series_info(&code, y, m, dd).into());
    d.on_child_relief(|year, children| {
        match children.trim().parse::<u32>() {
            Ok(n) if n <= 20 => money::format(tax::child_relief(year, n)),
            _ => "-".into(),
        }
        .into()
    });
    crate::on!(ui, act, TaxesData, on_year_changed, |_ui, _a| Ok(
        String::new()
    ));
    crate::on!(ui, act, TaxesData, on_add_bond, |ui, a| {
        let d = data(ui);
        let units: i64 = d
            .get_bond_units()
            .trim()
            .parse()
            .ok()
            .context(tr("Number of bonds must be greater than zero."))?;
        let margin = d.get_bond_margin();
        bonds::add(
            &a.conn,
            None,
            &d.get_bond_series(),
            form_date(d.get_bond_y(), d.get_bond_m(), d.get_bond_d())?,
            units,
            parse_pct(&d.get_bond_rate())?,
            if margin.trim().is_empty() {
                0
            } else {
                parse_pct(&margin)?
            },
        )?;
        d.set_bond_series("".into());
        Ok(tr("Bonds added."))
    });
    crate::on!(ui, act, TaxesData, on_delete_bond, |_ui, a, id| {
        bonds::delete(&a.conn, id.into())?;
        Ok(tr("Bonds removed."))
    });
    crate::on!(ui, act, TaxesData, on_add_cpi, |ui, a| {
        let d = data(ui);
        bonds::set_cpi(&a.conn, &d.get_cpi_month(), parse_pct(&d.get_cpi_value())?)?;
        d.set_cpi_value("".into());
        Ok(tr("CPI saved."))
    });
    crate::on!(ui, act, TaxesData, on_delete_cpi, |_ui, a, month| {
        bonds::delete_cpi(&a.conn, &month)?;
        Ok(tr("CPI removed."))
    });
}

pub fn refresh(ui: &AppWindow, app: &mut App, today: Date) -> Result<()> {
    let d = data(ui);
    if d.get_year() == 0 {
        d.set_year(today.year()); // the first refresh runs before `wire`
    }
    let year = d.get_year();
    d.set_currency(app.currency.clone().into());
    // An unparsable income is ignored (no donation limit) rather than blocking the page.
    let income = money::parse(&d.get_income()).ok();
    let summary = tax::summary(&app.conn, year, income)?;
    d.set_deductible_total(app.money(summary.iter().map(|s| s.deductible).sum()).into());
    d.set_deductions(model(
        summary
            .iter()
            .map(|s| {
                let label = tax::TAGS
                    .iter()
                    .find(|t| t.key == s.tag)
                    .map_or(s.tag.to_string(), |t| tr(t.label));
                let approx = if s.estimated { "≈ " } else { "" };
                TaxRow {
                    label: label.into(),
                    spent: trf("{0} spent", &[&app.money(s.spent)]).into(),
                    limit: match s.limit {
                        Some(l) => trf("limit {0}{1}", &[&approx, &app.money(l)]),
                        None if s.tag == "donation" => tr("limit: enter your income"),
                        None => tr("no general limit"),
                    }
                    .into(),
                    deductible: app.money(s.deductible).into(),
                    ratio: match s.limit {
                        Some(l) if l > 0 => s.spent as f32 / l as f32,
                        Some(_) => 1.0,
                        None => i32::from(s.spent > 0) as f32,
                    },
                    estimated: s.estimated && s.limit.is_some(),
                    note: if s.estimated && s.limit.is_some() {
                        tr("estimated limit, check the current figure")
                    } else if s.postings > 0 {
                        trf("{0} postings", &[&s.postings])
                    } else {
                        String::new()
                    }
                    .into(),
                }
            })
            .collect(),
    ));
    d.set_keep_note(
        trf(
            "Keep the documents for {0} until {1}.",
            &[&year, &date_text(tax::keep_until(year))],
        )
        .into(),
    );
    d.set_wrappers(model(
        tax::wrapper_progress(&app.conn, year)?
            .into_iter()
            .map(|w| WrapRow {
                name: w.name.into(),
                wrapper: w.wrapper.to_uppercase().into(),
                contributed: app.money(w.contributed).into(),
                limit: match w.limit {
                    Some(l) if w.estimated => format!("≈ {}", app.money(l)),
                    Some(l) => app.money(l),
                    None => tr("no limit"),
                }
                .into(),
                ratio: w
                    .limit
                    .map_or(0.0, |l| w.contributed as f32 / l.max(1) as f32),
                over: w.left.is_some_and(|l| l < 0),
                estimated: w.estimated,
            })
            .collect(),
    ));
    let mut rows = Vec::new();
    for b in bonds::list(&app.conn)? {
        let v = bonds::value(&app.conn, &b, today)?;
        rows.push(BondRow {
            id: b.id as i32,
            series: b.series.clone().into(),
            info: series_info(&b.series, 0, 0, 0).into(),
            value: app.money(v.gross_value).into(),
            detail: trf(
                "{0} bonds · bought {1} · accrued {2} · paid out {3}",
                &[
                    &b.units,
                    &date_text(b.buy_date),
                    &app.money(v.accrued),
                    &app.money(v.interest_paid_out),
                ],
            )
            .into(),
            net: trf(
                "Net if redeemed now: {0} (fee {1}, tax {2})",
                &[
                    &app.money(v.net_value_if_redeemed_now),
                    &app.money(v.early_redemption_fee),
                    &app.money(v.tax_belka),
                ],
            )
            .into(),
            estimated: v.estimated,
        });
    }
    d.set_bonds(model(rows));
    let total = bonds::total(&app.conn, today)?;
    d.set_bonds_value(app.money(total.gross_value).into());
    d.set_bonds_net(app.money(total.net_value_if_redeemed_now).into());
    d.set_cpi(model(
        bonds::cpi_list(&app.conn)?
            .into_iter()
            .rev()
            .map(|(month, bp)| CpiRow {
                month: month.into(),
                value: pct(bp).into(),
            })
            .collect(),
    ));
    Ok(())
}
