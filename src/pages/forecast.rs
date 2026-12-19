//! Cash-flow forecast page: projected balance chart, low-balance warning, bills calendar.

use super::Act;
use crate::{model, strings, App, AppWindow, ForecastData, ForecastItem, ForecastMark};
use hba::dates::{self, Date};
use hba::err::Result;
use hba::forecast::{self, Day, Kind};
use hba::i18n::{self, tr, trf};
use hba::{accounts, money};
use slint::ComponentHandle;
use std::cell::Cell;

thread_local! {
    /// First day of the month shown in the bills calendar (None = the current month).
    static MONTH: Cell<Option<Date>> = const { Cell::new(None) };
}

/// Forecast lengths of the range selector, in days.
const RANGES: [u32; 3] = [30, 60, 90];

pub fn wire(ui: &AppWindow, act: &Act) {
    ui.global::<ForecastData>()
        .set_cal_day(i32::from(dates::today().day()));
    crate::on!(ui, act, ForecastData, on_changed, |_ui, _a| Ok(
        String::new()
    ));
    crate::on!(ui, act, ForecastData, on_cal_shift, |ui, _a, delta| {
        let this_month = dates::month_bounds(dates::today()).0;
        let month = dates::add_months(MONTH.get().unwrap_or(this_month), delta);
        MONTH.set(Some(month));
        let today = dates::today();
        ui.global::<ForecastData>()
            .set_cal_day(if month == this_month {
                i32::from(today.day())
            } else {
                0
            });
        Ok(String::new())
    });
}

pub fn refresh(ui: &AppWindow, app: &mut App, today: Date) -> Result<()> {
    let g = ui.global::<ForecastData>();
    let open: Vec<_> = accounts::list(&app.conn, today)?
        .into_iter()
        .filter(|a| !a.closed)
        .collect();
    g.set_accounts(strings(
        std::iter::once(tr("All accounts")).chain(open.iter().map(|a| a.name.clone())),
    ));
    // Index 0 is "All accounts"; a closed or deleted account falls back to it.
    let account = usize::try_from(g.get_account() - 1)
        .ok()
        .and_then(|i| open.get(i))
        .map(|a| a.id);
    if account.is_none() {
        g.set_account(0);
    }
    let days = RANGES[g.get_range().clamp(0, 2) as usize];
    let proj = forecast::project(&app.conn, today, days, account)?;
    // A half-typed threshold ("-", "12,") counts as zero until it parses.
    let threshold = money::parse(&g.get_threshold()).unwrap_or(0);

    g.set_currency(app.currency.clone().into());
    g.set_today_balance(app.money(proj[0].balance).into());
    let (low_date, low) = forecast::lowest(&proj).unwrap_or((today, proj[0].balance));
    g.set_low_balance(app.money(low).into());
    g.set_low_date(short_date(low_date).into());
    g.set_low_negative(low < threshold);
    let end = proj[proj.len() - 1].balance;
    g.set_end_balance(app.money(end).into());
    g.set_end_label(trf("Balance in {0} days", &[&days]).into());
    g.set_end_negative(end < threshold);
    g.set_warning(
        forecast::first_below(&proj, threshold)
            .and_then(|d| proj.iter().find(|p| p.date == d))
            .map(|p| {
                trf(
                    "You may run short on {0} ({1})",
                    &[&i18n::day_month(p.date), &app.money(p.balance)],
                )
            })
            .unwrap_or_default()
            .into(),
    );
    chart(ui, app, &proj, threshold);

    // Bills calendar
    let month = MONTH.get().unwrap_or(dates::month_bounds(today).0);
    let (first, last) = dates::month_bounds(month);
    let calendar = forecast::calendar(&app.conn, month)?;
    let mut marks = Vec::new();
    for day in 0..=last.days_since(first) {
        let date = first.plus_days(day);
        let items: Vec<_> = calendar
            .iter()
            .filter(|(d, _)| *d == date)
            .flat_map(|(_, items)| items)
            .filter(|i| account.is_none_or(|id| id == i.account_id))
            .collect();
        let total: i64 = items.iter().map(|i| i.amount).sum();
        marks.push(ForecastMark {
            label: i18n::day_month(date).into(),
            income: items.iter().any(|i| i.amount > 0),
            expense: items.iter().any(|i| i.amount < 0),
            // Whole units with a sign: a calendar cell has no room for decimals and currency.
            total: if items.is_empty() {
                "".into()
            } else {
                format!("{:+}", total / 100).into()
            },
            items: model(
                items
                    .iter()
                    .map(|i| to_item(app, i, i18n::day_month(date), None))
                    .collect(),
            ),
        });
    }
    if g.get_cal_day() > marks.len() as i32 {
        g.set_cal_day(0);
    }
    g.set_cal_y(first.year());
    g.set_cal_m(first.month() as i32);
    g.set_cal_rows((i32::from(first.weekday_from_monday()) + marks.len() as i32 + 6) / 7);
    g.set_marks(model(marks));

    // Next 14 days (today and the 14 after it)
    g.set_upcoming(model(
        proj.iter()
            .take(15)
            .flat_map(|d| {
                d.items
                    .iter()
                    .map(|i| to_item(app, i, crate::due_label(d.date, today), Some(d)))
            })
            .collect(),
    ));
    Ok(())
}

/// "19 Dec": compact enough for chart axes and KPI labels.
fn short_date(d: Date) -> String {
    let month: String = tr(i18n::MONTHS[usize::from(d.month()) - 1])
        .chars()
        .take(3)
        .collect();
    format!("{} {month}", d.day())
}

fn to_item(app: &App, i: &forecast::Item, date: String, day: Option<&Day>) -> ForecastItem {
    ForecastItem {
        date: date.into(),
        name: i.name.clone().into(),
        amount: app.money(i.amount).into(),
        income: i.amount > 0,
        installment: i.kind == Kind::Installment,
        balance: day.map(|d| app.money(d.balance)).unwrap_or_default().into(),
        negative: day.is_some_and(|d| d.balance < 0),
    }
}

/// Step line of the day balances in a 1000 x 100 viewbox, the area under it, the warning level
/// line and the axis labels.
fn chart(ui: &AppWindow, app: &App, proj: &[Day], threshold: i64) {
    let g = ui.global::<ForecastData>();
    let min = proj.iter().map(|d| d.balance).min().unwrap_or(0);
    let max = proj.iter().map(|d| d.balance).max().unwrap_or(0);
    // Show the warning level when the balance drops below it; pad by 10%, round to whole units.
    let below = min < threshold;
    let (lo, hi) = (min, if below { max.max(threshold) } else { max });
    let pad = ((hi - lo) / 10).max(100);
    let (lo, hi) = (
        (lo - pad).div_euclid(100) * 100,
        (hi + pad + 99).div_euclid(100) * 100,
    );
    let span = (hi - lo) as f64;
    let y = |b: i64| (hi - b) as f64 / span * 100.0;
    let x = |i: usize| i as f64 * 1000.0 / (proj.len().max(2) - 1) as f64;
    let mut line = format!("M 0 {:.2}", y(proj[0].balance));
    for (i, pair) in proj.windows(2).enumerate() {
        let xi = x(i + 1);
        line += &format!(
            " L {xi:.2} {:.2} L {xi:.2} {:.2}",
            y(pair[0].balance),
            y(pair[1].balance)
        );
    }
    g.set_area(format!("{line} L 1000 100 L 0 100 Z").into());
    g.set_line(line.into());
    g.set_zero_y(if below {
        (y(threshold) / 100.0) as f32
    } else {
        -1.0
    });
    let low = proj
        .iter()
        .position(|d| d.balance == min)
        .unwrap_or_default();
    g.set_low_x((x(low) / 1000.0) as f32);
    g.set_low_y((y(min) / 100.0) as f32);
    g.set_top_label(app.money(hi).into());
    g.set_bottom_label(app.money(lo).into());
    let last = proj.len() - 1;
    g.set_x_labels(strings(
        [0, last / 2, last].map(|i| short_date(proj[i].date)),
    ));
}
