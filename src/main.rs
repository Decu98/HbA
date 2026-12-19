#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! UI glue: wires Slint callbacks to the core and refreshes the view models after each change.
//! `hba mcp` instead runs the headless MCP server for AI assistants (see `hba::mcp`).

use hba::err::{Context, Result};
use hba::i18n::{self, tr, tr_path, trf};
use hba::{
    accounts, benchmarks, budget, categories, dates, db, goals, ledger, modules, money, recurring,
    reports, update,
};
use rusqlite::Connection;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::{cell::RefCell, rc::Rc};

use hba_ui::*;

mod ledger_form;
mod pages;
mod screenshot;

struct App {
    conn: Connection,
    cats: Vec<db::Category>,
    currency: String,
    ledger_month: dates::Date,
    ledger_entries: Vec<ledger::Entry>,
    last_deleted: Option<ledger::Entry>,
    bill_items: Vec<recurring::Item>,
    goal_list: Vec<goals::Goal>,
    budget_month: dates::Date,
    region_codes: Vec<String>,
    saved: Vec<(String, reports::Spec)>,
    report: Vec<reports::Row>,
}

impl App {
    fn money(&self, minor: i64) -> String {
        format!("{} {}", money::format(minor), self.currency)
    }

    fn region_code(&self) -> Result<String> {
        Ok(db::get_setting(&self.conn, "region")?.unwrap_or_else(|| "PL".into()))
    }
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

fn strings(items: impl IntoIterator<Item = impl Into<SharedString>>) -> ModelRc<SharedString> {
    model(items.into_iter().map(Into::into).collect())
}

/// Lists whose labels depend only on the language: set at startup and on language change.
fn set_translated_lists(ui: &AppWindow, app: &App) {
    ui.global::<Cal>().set_weekdays(strings(
        i18n::WEEKDAYS
            .iter()
            .map(|d| tr(d).chars().take(3).collect::<String>()),
    ));
    ui.set_expense_names(strings(
        app.cats
            .iter()
            .filter(|c| !c.income)
            .map(|c| tr_path(&c.path)),
    ));
    ui.set_income_names(strings(
        app.cats
            .iter()
            .filter(|c| c.income)
            .map(|c| tr_path(&c.path)),
    ));
    ui.set_intervals(strings(
        recurring::INTERVALS.iter().map(|i| capitalize(&tr(i))),
    ));
    ui.set_goal_kind_names(strings(goals::KINDS.iter().map(|k| goal_kind_label(k))));
    ui.set_cat_group_names(strings(
        categories::expense_groups().into_iter().map(group_label),
    ));
    ui.set_report_ranges(strings([
        tr("This month"),
        tr("Last month"),
        tr("Last 3 months"),
        tr("This year"),
        tr("Last 12 months"),
    ]));
    ui.set_builtin_reports(strings(
        reports::builtin(dates::today())
            .into_iter()
            .map(|(n, _)| tr(n)),
    ));
    // Same order as reports::KINDS / reports::GROUP_BY.
    ui.set_report_kinds(strings([tr("All"), tr("Expenses"), tr("Income")]));
    ui.set_report_groups(strings([
        tr("By month"),
        tr("By category"),
        tr("By week"),
        tr("By day"),
    ]));
    // Keep the user's ticks, relabel the categories.
    let checked: Vec<bool> = ui.get_report_cats().iter().map(|c| c.checked).collect();
    ui.set_report_cats(model(
        app.cats
            .iter()
            .enumerate()
            .map(|(i, c)| Check {
                name: tr_path(&c.path).into(),
                checked: checked.get(i).copied().unwrap_or(false),
            })
            .collect(),
    ));
}

/// Recomputes every view model. The data set is small, so a full refresh keeps the UI simple and consistent.
fn refresh(ui: &AppWindow, app: &mut App) -> Result<()> {
    let today = dates::today();
    let (m_from, m_to) = dates::month_bounds(today);

    // Navigation
    let nav: Vec<NavItem> = modules::enabled(&app.conn)?
        .iter()
        .filter_map(|id| modules::info(id))
        .map(|m| NavItem {
            id: m.id.into(),
            title: tr(m.name).into(),
            sap: tr(m.sap).into(),
        })
        .collect();
    let page = ui.get_page();
    if page != "dashboard" && page != "settings" && !nav.iter().any(|n| n.id == page) {
        ui.set_page("dashboard".into());
    }
    ui.set_nav(model(nav));
    ui.set_module_rows(model(
        modules::ordered_with_state(&app.conn)?
            .into_iter()
            .map(|(m, enabled)| ModuleRow {
                name: tr(m.name).into(),
                sap: tr(m.sap).into(),
                description: tr(m.description).into(),
                enabled,
            })
            .collect(),
    ));

    // Dashboard
    let (income, expense) = ledger::totals(&app.conn, m_from, m_to)?;
    ui.set_month_label(i18n::month_year(today).into());
    ui.set_kpi_income(app.money(income).into());
    ui.set_kpi_expense(app.money(expense).into());
    ui.set_kpi_balance(app.money(income - expense).into());
    ui.set_savings_ratio(if income > 0 {
        ((income - expense) as f32 / income as f32).max(0.0)
    } else {
        -1.0 // hides the ring
    });
    ui.set_cashflow(model(cashflow(app, m_from, m_to)?));
    ui.set_kpi_savings(
        if income > 0 {
            format!("{:.0}%", (income - expense) as f64 * 100.0 / income as f64)
        } else {
            "-".into()
        }
        .into(),
    );
    let by_cat = reports::run(
        &app.conn,
        &reports::Spec {
            from: dates::fmt(m_from),
            to: dates::fmt(m_to),
            kind: reports::Kind::Expense,
            category_ids: vec![],
            group_by: reports::GroupBy::Category,
        },
    )?;
    let max = by_cat.iter().map(|r| r.expense).max().unwrap_or(1).max(1) as f32;
    ui.set_dash_bars(model(
        by_cat
            .iter()
            .map(|r| Bar {
                label: tr_path(&r.key).into(),
                value: r.expense as f32 / max,
                text: app.money(r.expense).into(),
                mark: -1.0,
                ..Default::default()
            })
            .collect(),
    ));

    // Bills
    app.bill_items = recurring::list_all(&app.conn, ui.get_bill_show_finished())?;
    ui.set_bill_accounts(strings(
        bill_accounts(&app.conn)?.into_iter().map(|a| a.name),
    ));
    let to_bill = |b: &recurring::Item| {
        let days = b.next_due.days_since(today);
        let monthly = recurring::monthly_equivalent(b.amount, &b.interval);
        let finished = b.finished();
        Bill {
            installment: b.end_count.is_some(),
            finished,
            progress: match (b.remaining, b.end_count) {
                (Some(left), Some(total)) if !finished => {
                    trf("{0} of {1} left", &[&left, &total]).into()
                }
                _ => "".into(),
            },
            id: b.id as i32,
            name: b.name.clone().into(),
            amount: app.money(b.amount).into(),
            monthly: if b.interval == "monthly" {
                "".into()
            } else {
                trf("{0} / month", &[&app.money(monthly)]).into()
            },
            category: tr_path(&b.category).into(),
            group: b.group.clone().into(),
            interval: capitalize(&tr(&b.interval)).into(),
            next_due: if finished {
                tr("Finished").into()
            } else {
                due_label(b.next_due, today).into()
            },
            soon: days <= 3 && !finished,
            income: b.income,
        }
    };
    let active: Vec<&recurring::Item> = app.bill_items.iter().filter(|b| !b.finished()).collect();
    ui.set_upcoming(model(
        active
            .iter()
            .copied()
            .filter(|b| b.next_due <= today.plus_days(30))
            .take(8)
            .map(to_bill)
            .collect(),
    ));
    ui.set_bills(model(app.bill_items.iter().map(to_bill).collect()));
    let fixed: i64 = active
        .iter()
        .filter(|b| !b.income)
        .map(|b| recurring::monthly_equivalent(b.amount, &b.interval))
        .sum();
    ui.set_bills_monthly(app.money(fixed).into());
    ui.set_bills_yearly(app.money(fixed * 12).into());
    ui.set_bills_next(match active.first() {
        Some(b) => format!("{} · {}", b.name, due_label(b.next_due, today)).into(),
        None => "-".into(),
    });

    // Dashboard budget health (always the current month)
    let lines = budget::plan_vs_actual(&app.conn, today)?;
    let planned: i64 = lines.iter().map(|l| l.planned).sum();
    let spent_on_plan: i64 = lines
        .iter()
        .filter(|l| l.planned > 0)
        .map(|l| l.actual)
        .sum();
    ui.set_budget_ratio(if planned > 0 {
        spent_on_plan as f32 / planned as f32
    } else {
        0.0
    });
    ui.set_budget_summary(if planned > 0 {
        format!("{} / {}", money::format(spent_on_plan), app.money(planned)).into()
    } else {
        "".into()
    });
    ui.set_over_budget(
        lines
            .iter()
            .filter(|l| l.planned > 0 && l.actual > l.planned)
            .count() as i32,
    );

    // Budget page (selected month)
    let lines = budget::plan_vs_actual(&app.conn, app.budget_month)?;
    let planned: i64 = lines.iter().map(|l| l.planned).sum();
    let spent_on_plan: i64 = lines
        .iter()
        .filter(|l| l.planned > 0)
        .map(|l| l.actual)
        .sum();
    ui.set_budget_month_label(i18n::month_year(app.budget_month).into());
    ui.set_budget_planned(app.money(planned).into());
    ui.set_budget_spent(app.money(spent_on_plan).into());
    ui.set_budget_left(app.money((planned - spent_on_plan).abs()).into());
    ui.set_budget_over_total(planned > 0 && spent_on_plan > planned);
    ui.set_budget_used(if planned > 0 {
        (spent_on_plan as f32 / planned as f32).min(1.0)
    } else {
        -1.0
    });
    // Per-person view: the member's share of the plan and their spending (shared share + private).
    let members = hba::household::list(&app.conn)?;
    ui.set_budget_members(if members.is_empty() {
        strings(Vec::<String>::new())
    } else {
        strings(std::iter::once(tr("Everyone")).chain(members.iter().map(|m| m.name.clone())))
    });
    let member = usize::try_from(ui.get_budget_member() - 1)
        .ok()
        .and_then(|i| members.get(i));
    if member.is_none() {
        ui.set_budget_member(0);
    }
    ui.set_budget_member_note("".into());
    if let Some(m) = member {
        let plan = hba::household::budget_by_member(&app.conn)?
            .into_iter()
            .find(|p| p.0 == m.id)
            .map_or(0, |p| p.1);
        let spend = hba::household::spending_by_member(&app.conn, app.budget_month)?
            .into_iter()
            .find(|s| s.member_id == m.id);
        let (shared, private) = spend.map_or((0, 0), |s| (s.shared_share, s.private));
        let spent = shared + private;
        ui.set_budget_planned(app.money(plan).into());
        ui.set_budget_spent(app.money(spent).into());
        ui.set_budget_left(app.money((plan - spent).abs()).into());
        ui.set_budget_over_total(plan > 0 && spent > plan);
        ui.set_budget_used(if plan > 0 {
            (spent as f32 / plan as f32).min(1.0)
        } else {
            -1.0
        });
        ui.set_budget_member_note(
            trf(
                "{0}: shared expenses {1} + private {2}. Categories below are the whole household.",
                &[&m.name, &app.money(shared), &app.money(private)],
            )
            .into(),
        );
    }
    let expense_ids: Vec<i64> = app
        .cats
        .iter()
        .filter(|c| !c.income)
        .map(|c| c.id)
        .collect();
    let filter = ui.get_budget_filter(); // 0 all, 1 with plan, 2 over plan
    ui.set_budget_lines(model(
        lines
            .iter()
            .filter(|l| match filter {
                1 => l.planned > 0,
                2 => l.planned > 0 && l.actual > l.planned,
                _ => true,
            })
            .map(|l| {
                let over = l.planned > 0 && l.actual > l.planned;
                BudgetLine {
                    cat_index: expense_ids
                        .iter()
                        .position(|id| *id == l.category_id)
                        .unwrap_or(0) as i32,
                    name: tr_path(&l.category).into(),
                    group: l.group.clone().into(),
                    actual: if l.planned > 0 {
                        format!("{} / {}", money::format(l.actual), app.money(l.planned))
                    } else {
                        app.money(l.actual)
                    }
                    .into(),
                    note: if l.planned == 0 {
                        tr("No plan")
                    } else if over {
                        trf("{0} over plan", &[&app.money(l.actual - l.planned)])
                    } else {
                        trf("{0} left", &[&app.money(l.planned - l.actual)])
                    }
                    .into(),
                    ratio: if l.planned > 0 {
                        l.actual as f32 / l.planned as f32
                    } else {
                        0.0
                    },
                    over,
                    has_plan: l.planned > 0,
                }
            })
            .collect(),
    ));
    // Ledger
    let (l_from, l_to) = dates::month_bounds(app.ledger_month);
    app.ledger_entries = ledger::list(&app.conn, l_from, l_to)?;
    ui.set_ledger_month(i18n::month_year(app.ledger_month).into());
    let (l_income, l_expense) = ledger::totals(&app.conn, l_from, l_to)?;
    ui.set_ledger_income(app.money(l_income).into());
    ui.set_ledger_expense(app.money(l_expense).into());
    ui.set_ledger_net(app.money(l_income - l_expense).into());
    ledger_form::refresh(ui, app, today)?;
    ui.set_ledger_days(model(ledger_days(ui, app, today)));

    // Benchmarks (last 12 full months up to today)
    let regions = benchmarks::regions();
    let code = app.region_code()?;
    if let Some(region) = regions.get(&code) {
        let (from, to) = benchmarks::window(today);
        let rows = benchmarks::compare(&app.conn, region, from, to)?;
        let max = rows
            .iter()
            .map(|r| r.user_pct.max(r.bench_pct.unwrap_or(0.0)))
            .fold(1.0, f64::max);
        let delta = |r: &benchmarks::Row| r.bench_pct.map(|b| r.user_pct - b);
        ui.set_bench_rows(model(
            rows.iter()
                .map(|r| {
                    let you = format!("{:.1}", r.user_pct);
                    let d = delta(r);
                    BenchRow {
                        label: tr(r.label).into(),
                        group: r.group.into(),
                        you: (r.user_pct / max) as f32,
                        typical: r.bench_pct.map_or(-1.0, |b| (b / max) as f32),
                        detail: match r.bench_pct {
                            Some(b) => trf("you {0}% · typical {1}%", &[&you, &format!("{b:.1}")]),
                            None => trf("you {0}% · n/a", &[&you]),
                        }
                        .into(),
                        delta: d.map_or("–".to_string(), |d| format!("{d:+.1} pp")).into(),
                        trend: match d {
                            Some(d) if d > 2.0 => 1,
                            Some(d) if d < -2.0 => -1,
                            _ => 0,
                        },
                    }
                })
                .collect(),
        ));
        ui.set_bench_average(match benchmarks::monthly_average(&app.conn, from, to)? {
            Some(avg) => app.money(avg).into(),
            None => "-".into(),
        });
        let compared: Vec<_> = rows
            .iter()
            .filter_map(|r| delta(r).map(|d| (r, d)))
            .collect();
        ui.set_bench_above(
            format!(
                "{} / {}",
                compared.iter().filter(|(_, d)| *d > 2.0).count(),
                compared.len()
            )
            .into(),
        );
        ui.set_bench_biggest(
            match compared
                .iter()
                .filter(|(r, _)| r.user_pct > 0.0)
                .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
            {
                Some((r, d)) => format!("{} {d:+.1} pp", tr(r.label)).into(),
                None => "-".into(),
            },
        );
        ui.set_bench_source(format!("{} ({}) - {}", region.source, region.year, region.url).into());
        ui.set_bench_note(
            format!(
                "{} {}",
                tr(&region.note),
                trf("Figures in {0}.", &[&region.currency])
            )
            .into(),
        );
    }
    app.region_codes = regions.keys().cloned().collect();
    ui.set_region_names(strings(regions.values().map(|r| tr(&r.name))));
    ui.set_region_index(
        app.region_codes
            .iter()
            .position(|c| *c == code)
            .unwrap_or(0) as i32,
    );

    refresh_goals(ui, app, today)?;
    refresh_categories(ui, app)?;
    pages::refresh(ui, app)?;

    // Reports
    app.saved = reports::saved(&app.conn)?;
    ui.set_saved_reports(strings(app.saved.iter().map(|(n, _)| n.clone())));
    Ok(())
}

/// Income (value2) and expenses (value) per month for the 6 months ending with the current one,
/// scaled to the largest value; months without postings show as empty columns.
fn cashflow(app: &App, month_from: dates::Date, month_to: dates::Date) -> Result<Vec<Bar>> {
    let first = dates::add_months(month_from, -5);
    let rows = reports::run(
        &app.conn,
        &reports::Spec {
            from: dates::fmt(first),
            to: dates::fmt(month_to),
            kind: reports::Kind::All,
            category_ids: vec![],
            group_by: reports::GroupBy::Month,
        },
    )?;
    let max = rows
        .iter()
        .map(|r| r.income.max(r.expense))
        .max()
        .unwrap_or(0)
        .max(1) as f32;
    Ok((0..6)
        .map(|i| {
            let month = dates::add_months(first, i);
            let key = &dates::fmt(month)[..7];
            let row = rows.iter().find(|r| r.key == key);
            let name = tr(i18n::MONTHS[month.month() as usize - 1]);
            Bar {
                label: name.chars().take(3).collect::<String>().into(),
                value: row.map_or(0, |r| r.expense) as f32 / max,
                value2: row.map_or(0, |r| r.income) as f32 / max,
                ..Default::default()
            }
        })
        .collect())
}

/// The month's postings, filtered by the search box and kind filter, grouped by day (newest first).
fn ledger_days(ui: &AppWindow, app: &App, today: dates::Date) -> Vec<LedgerDay> {
    let accounts = ledger_form::account_names();
    let with_files = hba::attachments::counts(&app.conn).unwrap_or_default();
    let query = ui.get_ledger_query().trim().to_lowercase();
    let filter = ui.get_ledger_filter(); // 0 all, 1 expenses, 2 income
    let signed = |e: &ledger::Entry| if e.income { e.amount } else { -e.amount };
    let fmt_signed = |v: i64| format!("{}{}", if v >= 0 { "+" } else { "" }, app.money(v));
    let mut days: Vec<(String, Vec<&ledger::Entry>)> = Vec::new();
    for e in &app.ledger_entries {
        let kind_ok = filter == 0 || (filter == 2) == e.income;
        let text_ok = query.is_empty()
            || tr_path(&e.category).to_lowercase().contains(&query)
            || e.note.to_lowercase().contains(&query)
            || e.payee.to_lowercase().contains(&query)
            || money::format(e.amount).replace(' ', "").contains(&query);
        if !(kind_ok && text_ok) {
            continue;
        }
        match days.last_mut() {
            Some((date, rows)) if *date == e.date => rows.push(e),
            _ => days.push((e.date.clone(), vec![e])),
        }
    }
    days.into_iter()
        .map(|(date, rows)| {
            let d = dates::parse(&date).unwrap_or(today);
            let label = if d == today {
                tr("Today")
            } else if d == today.plus_days(-(1)) {
                tr("Yesterday")
            } else {
                i18n::day_month(d)
            };
            LedgerDay {
                label: label.to_uppercase().into(),
                total: fmt_signed(rows.iter().map(|e| signed(e)).sum()).into(),
                rows: model(
                    rows.iter()
                        .map(|e| LedgerRow {
                            id: e.id as i32,
                            category: tr_path(&e.category).into(),
                            group: e.group.clone().into(),
                            note: e.note.clone().into(),
                            amount: fmt_signed(signed(e)).into(),
                            income: e.income,
                            balance: trf("Balance: {0}", &[&app.money(e.balance)])
                                .to_uppercase()
                                .into(),
                            balance_negative: e.balance < 0,
                            payee: e.payee.clone().into(),
                            account: accounts
                                .get(&e.account_id)
                                .cloned()
                                .unwrap_or_default()
                                .into(),
                            orig: e
                                .orig
                                .as_ref()
                                .map(|(v, c)| format!("{} {c}", money::format(*v)))
                                .unwrap_or_default()
                                .into(),
                            attachments: with_files.contains_key(&e.id),
                        })
                        .collect(),
                ),
            }
        })
        .collect()
}

fn set_form_date(ui: &AppWindow, d: dates::Date) {
    ui.set_form_y(d.year());
    ui.set_form_m(d.month() as i32);
    ui.set_form_d(d.day() as i32);
}

fn form_date(y: i32, m: i32, d: i32) -> Option<dates::Date> {
    dates::Date::from_ymd(y, u8::try_from(m).ok()?, u8::try_from(d).ok()?)
}

/// Clears amount/note and leaves edit mode; keeps date and kind so several postings can be entered quickly.
fn reset_form(ui: &AppWindow) {
    ui.set_form_amount("".into());
    ui.set_form_note("".into());
    ui.set_form_payee("".into());
    ui.set_form_tax(0);
    ui.set_form_shared(false);
    ui.set_attach_path("".into());
    ledger_form::clear_pending();
    ui.set_editing_id(-1);
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    chars
        .next()
        .map_or_else(String::new, |f| f.to_uppercase().chain(chars).collect())
}

/// "Today", "Tomorrow", "in 5 days" for the next two weeks, otherwise the date.
fn due_label(d: dates::Date, today: dates::Date) -> String {
    match d.days_since(today) {
        0 => tr("Today"),
        1 => tr("Tomorrow"),
        n @ 2..=14 => trf("in {0} days", &[&n]),
        _ if d.year() != today.year() => format!("{} {}", i18n::day_month(d), d.year()),
        _ => i18n::day_month(d),
    }
}

fn set_report_dates(ui: &AppWindow, from: dates::Date, to: dates::Date) {
    ui.set_rep_from_y(from.year());
    ui.set_rep_from_m(from.month() as i32);
    ui.set_rep_from_d(i32::from(from.day()));
    ui.set_rep_to_y(to.year());
    ui.set_rep_to_m(to.month() as i32);
    ui.set_rep_to_d(i32::from(to.day()));
}

/// Quick periods for the report builder, in the order of the `report-ranges` buttons.
fn report_range(index: i32, today: dates::Date) -> Option<(dates::Date, dates::Date)> {
    let (month_start, month_end) = dates::month_bounds(today);
    Some(match index {
        0 => (month_start, month_end),
        1 => dates::month_bounds(dates::add_months(month_start, -1)),
        2 => (dates::add_months(month_start, -2), month_end),
        3 => (dates::year_start(today), today),
        4 => (dates::add_months(month_start, -11), month_end),
        _ => return None,
    })
}

/// Open accounts a bill can be paid from, in the order of the bill form's account picker.
fn bill_accounts(conn: &Connection) -> Result<Vec<accounts::Account>> {
    Ok(accounts::list(conn, dates::today())?
        .into_iter()
        .filter(|a| !a.closed)
        .collect())
}

/// Fills the bill form from a schedule (or clears it for a new one).
fn set_bill_form(ui: &AppWindow, app: &App, item: Option<&recurring::Item>) -> Result<()> {
    let accounts = bill_accounts(&app.conn)?;
    let account_index = |id: i64| accounts.iter().position(|a| a.id == id).unwrap_or(0) as i32;
    match item {
        Some(b) => {
            ui.set_bill_account(account_index(b.account_id));
            // update_full counts payments from the new first due date: show what is left.
            ui.set_bill_count(
                b.remaining
                    .map(|n| n.to_string())
                    .unwrap_or_default()
                    .into(),
            );
            let same_kind = app.cats.iter().filter(|c| c.income == b.income);
            ui.set_bill_kind(i32::from(b.income));
            ui.set_bill_cat(
                same_kind
                    .clone()
                    .position(|c| c.id == b.category_id)
                    .unwrap_or(0) as i32,
            );
            ui.set_bill_interval(
                recurring::INTERVALS
                    .iter()
                    .position(|i| *i == b.interval)
                    .unwrap_or(0) as i32,
            );
            ui.set_bill_name(b.name.clone().into());
            ui.set_bill_amount(money::format(b.amount).replace(' ', "").into());
            ui.set_bill_y(b.next_due.year());
            ui.set_bill_m(b.next_due.month() as i32);
            ui.set_bill_d(i32::from(b.next_due.day()));
            ui.set_bill_editing(b.id as i32);
        }
        None => {
            let today = dates::today();
            ui.set_bill_name("".into());
            ui.set_bill_amount("".into());
            ui.set_bill_y(today.year());
            ui.set_bill_m(today.month() as i32);
            ui.set_bill_d(i32::from(today.day()));
            ui.set_bill_editing(-1);
            ui.set_bill_count("".into());
            ui.set_bill_account(account_index(db::DEFAULT_ACCOUNT));
        }
    }
    Ok(())
}

/// Loads the selected expense category's plan and a 3-month-average suggestion into the plan form.
fn load_plan_form(ui: &AppWindow, app: &App) -> Result<()> {
    let Some(cat) = app
        .cats
        .iter()
        .filter(|c| !c.income)
        .nth(ui.get_plan_cat().max(0) as usize)
    else {
        return Ok(());
    };
    let planned = budget::plan_vs_actual(&app.conn, app.budget_month)?
        .into_iter()
        .find(|l| l.category_id == cat.id)
        .map_or(0, |l| l.planned);
    ui.set_plan_amount(if planned > 0 {
        money::format(planned).replace(' ', "").into()
    } else {
        "".into()
    });
    let avg = budget::average_spend(&app.conn, cat.id, app.budget_month, 3)?;
    ui.set_plan_suggestion(if avg > 0 {
        trf(
            "Your average over the last 3 months: {0}",
            &[&app.money(avg)],
        )
        .into()
    } else {
        "".into()
    });
    Ok(())
}
fn goal_kind_label(kind: &str) -> String {
    match kind {
        "savings" => tr("Savings account"),
        "investment" => tr("Stocks & funds"),
        "purchase" => tr("Purchase"),
        "event" => tr("Event"),
        "travel" => tr("Travel"),
        "home" => tr("Home"),
        _ => tr("Other"),
    }
}

fn group_label(group: &str) -> String {
    match benchmarks::GROUPS.iter().find(|(key, _)| *key == group) {
        Some((_, label)) => tr(label),
        None if group == "savings" => tr("Savings & investments"),
        None => group.to_string(),
    }
}

/// Top-level categories of one kind that `exclude` could be moved under (the parent combo box,
/// after its first "Top level" entry).
fn parent_options(app: &App, income: bool, exclude: Option<i64>) -> Vec<&db::Category> {
    app.cats
        .iter()
        .filter(|c| c.income == income && c.parent_id.is_none() && Some(c.id) != exclude)
        .collect()
}

fn reset_category_form(ui: &AppWindow) {
    ui.set_cat_editing(-1);
    ui.set_cat_form_name("".into());
    ui.set_cat_form_parent(0);
    let other = categories::expense_groups()
        .iter()
        .position(|g| *g == "other")
        .unwrap_or(0);
    ui.set_cat_form_group(other as i32);
}

/// Reloads categories after a change, everywhere they are listed.
fn reload_categories(ui: &AppWindow, app: &mut App) -> Result<()> {
    app.cats = db::categories(&app.conn)?;
    set_translated_lists(ui, app);
    Ok(())
}

/// Fills the goal form from a goal (or clears it for a new one) and resets the money form.
fn set_goal_form(ui: &AppWindow, goal: Option<&goals::Goal>) {
    let today = dates::today();
    let date = goal
        .and_then(|g| g.target_date)
        .unwrap_or_else(|| dates::add_months(today, 12));
    ui.set_goal_selected(goal.map_or(-1, |g| g.id as i32));
    ui.set_goal_form_name(goal.map_or_else(String::new, |g| g.name.clone()).into());
    ui.set_goal_form_kind(
        goal.and_then(|g| goals::KINDS.iter().position(|k| *k == g.kind))
            .unwrap_or(0) as i32,
    );
    ui.set_goal_form_target(
        goal.map_or_else(String::new, |g| money::format(g.target).replace(' ', ""))
            .into(),
    );
    ui.set_goal_form_has_date(goal.is_none_or(|g| g.target_date.is_some()));
    ui.set_goal_form_y(date.year());
    ui.set_goal_form_m(i32::from(date.month()));
    ui.set_goal_form_d(i32::from(date.day()));
    ui.set_goal_form_value(
        goal.and_then(|g| g.current_value)
            .map_or_else(String::new, |v| money::format(v).replace(' ', ""))
            .into(),
    );
    ui.set_goal_form_wrapper(
        goal.and_then(|g| g.wrapper.as_deref())
            .and_then(|w| hba::tax::WRAPPERS.iter().position(|x| *x == w))
            .map_or(0, |i| i as i32 + 1),
    );
    ui.set_contrib_amount("".into());
    ui.set_contrib_note("".into());
    ui.set_contrib_y(today.year());
    ui.set_contrib_m(i32::from(today.month()));
    ui.set_contrib_d(i32::from(today.day()));
}

fn refresh_goals(ui: &AppWindow, app: &mut App, today: dates::Date) -> Result<()> {
    app.goal_list = goals::list(&app.conn)?;
    let saved: i64 = app.goal_list.iter().map(|g| g.value()).sum();
    let target: i64 = app.goal_list.iter().map(|g| g.target).sum();
    let monthly: i64 = app
        .goal_list
        .iter()
        .filter_map(|g| g.monthly_needed(today))
        .sum();
    ui.set_goals_saved(app.money(saved).into());
    ui.set_goals_target(app.money(target).into());
    ui.set_goals_monthly(
        if monthly > 0 {
            app.money(monthly)
        } else {
            "-".into()
        }
        .into(),
    );
    ui.set_goals_progress(if target > 0 {
        (saved as f32 / target as f32).min(1.0)
    } else {
        -1.0
    });
    ui.set_goal_cards(model(
        app.goal_list
            .iter()
            .map(|g| {
                let done = g.remaining() == 0;
                let passed = g.target_date.is_some_and(|d| d < today);
                GoalCard {
                    id: g.id as i32,
                    name: g.name.clone().into(),
                    kind: g.kind.clone().into(),
                    kind_label: goal_kind_label(&g.kind).into(),
                    progress: g.progress() as f32,
                    value: app.money(g.value()).into(),
                    target: app.money(g.target).into(),
                    due: if done {
                        tr("Goal reached!")
                    } else if passed {
                        tr("Target date has passed")
                    } else {
                        match (g.target_date, g.monthly_needed(today)) {
                            (Some(d), Some(m)) => trf(
                                "By {0} · {1} / month",
                                &[&i18n::month_year_in_date(d), &app.money(m)],
                            ),
                            _ => trf("{0} to go", &[&app.money(g.remaining())]),
                        }
                    }
                    .into(),
                    done,
                    behind: passed && !done,
                    wrapper: g.wrapper.as_deref().unwrap_or("").to_uppercase().into(),
                }
            })
            .collect(),
    ));
    let selected = i64::from(ui.get_goal_selected());
    let items = if app.goal_list.iter().any(|g| g.id == selected) {
        goals::contributions(&app.conn, selected)?
    } else {
        if selected >= 0 {
            set_goal_form(ui, None);
        }
        vec![]
    };
    ui.set_contribs(model(
        items
            .iter()
            .map(|c| Contrib {
                id: c.id as i32,
                date: format!("{} {}", i18n::day_month(c.date), c.date.year()).into(),
                amount: format!(
                    "{}{}",
                    if c.amount > 0 { "+" } else { "" },
                    app.money(c.amount)
                )
                .into(),
                note: c.note.clone().into(),
                deposit: c.amount > 0,
                posted: c.transaction_id.is_some(),
            })
            .collect(),
    ));
    Ok(())
}

fn refresh_categories(ui: &AppWindow, app: &App) -> Result<()> {
    let income = ui.get_cat_filter() == 1;
    let usage = categories::usage(&app.conn)?;
    ui.set_cat_rows(model(
        app.cats
            .iter()
            .filter(|c| c.income == income)
            .map(|c| {
                let posts = trf("{0} posting(s)", &[&usage.get(&c.id).copied().unwrap_or(0)]);
                CatRow {
                    id: c.id as i32,
                    name: tr(&c.name).into(),
                    group: c.group.clone().into(),
                    sub: c.parent_id.is_some(),
                    detail: if c.parent_id.is_none() && !income {
                        format!("{} · {posts}", group_label(&c.group))
                    } else {
                        posts
                    }
                    .into(),
                }
            })
            .collect(),
    ));
    let editing = Some(i64::from(ui.get_cat_editing())).filter(|id| *id >= 0);
    // A category that has subcategories can't itself be moved under another one.
    let has_children = editing.is_some_and(|id| app.cats.iter().any(|c| c.parent_id == Some(id)));
    let mut names = vec![tr("Top level")];
    if !has_children {
        names.extend(
            parent_options(app, income, editing)
                .iter()
                .map(|c| tr(&c.name)),
        );
    }
    ui.set_cat_parent_names(strings(names));
    Ok(())
}

fn show_report(ui: &AppWindow, app: &mut App, title: &str, spec: &reports::Spec) -> Result<()> {
    let mut rows = reports::run(&app.conn, spec)?;
    if spec.group_by == reports::GroupBy::Category {
        rows.iter_mut().for_each(|r| r.key = tr_path(&r.key));
    }
    let dual = spec.kind == reports::Kind::All;
    let max = rows
        .iter()
        .map(|r| r.income.max(r.expense))
        .max()
        .unwrap_or(1)
        .max(1) as f32;
    ui.set_report_bars(model(
        rows.iter()
            .map(|r| Bar {
                label: r.key.clone().into(),
                value: r.expense.max(if dual { 0 } else { r.income }) as f32 / max,
                value2: r.income as f32 / max,
                dual,
                mark: -1.0,
                text: match spec.kind {
                    reports::Kind::All => trf("net {0}", &[&app.money(r.income - r.expense)]),
                    reports::Kind::Income => app.money(r.income),
                    reports::Kind::Expense => app.money(r.expense),
                }
                .into(),
                warn: false,
            })
            .collect(),
    ));
    ui.set_report_rows(model(
        rows.iter()
            .map(|r| ReportRow {
                key: r.key.clone().into(),
                income: app.money(r.income).into(),
                expense: app.money(r.expense).into(),
                net: app.money(r.income - r.expense).into(),
                negative: r.income < r.expense,
            })
            .collect(),
    ));
    let (income, expense) = rows
        .iter()
        .fold((0, 0), |(i, e), r| (i + r.income, e + r.expense));
    ui.set_report_income(app.money(income).into());
    ui.set_report_expense(app.money(expense).into());
    ui.set_report_net(app.money(income - expense).into());
    ui.set_report_net_negative(income < expense);
    ui.set_report_title(title.into());
    let (from, to) = (dates::parse(&spec.from)?, dates::parse(&spec.to)?);
    ui.set_report_period(
        format!(
            "{} {} – {} {}",
            i18n::day_month(from),
            from.year(),
            i18n::day_month(to),
            to.year()
        )
        .into(),
    );
    // Mirror the spec into the custom form so it can be tweaked and saved.
    set_report_dates(ui, from, to);
    ui.set_rep_kind(
        reports::KINDS
            .iter()
            .position(|k| *k == spec.kind)
            .unwrap_or(0) as i32,
    );
    ui.set_rep_group(
        reports::GROUP_BY
            .iter()
            .position(|g| *g == spec.group_by)
            .unwrap_or(0) as i32,
    );
    ui.set_report_cats(model(
        app.cats
            .iter()
            .map(|c| Check {
                name: tr_path(&c.path).into(),
                checked: spec.category_ids.contains(&c.id),
            })
            .collect(),
    ));
    app.report = rows;
    Ok(())
}

fn custom_spec(ui: &AppWindow, app: &App) -> Result<reports::Spec> {
    let from = form_date(
        ui.get_rep_from_y(),
        ui.get_rep_from_m(),
        ui.get_rep_from_d(),
    )
    .context(tr("Choose a date."))?;
    let to = form_date(ui.get_rep_to_y(), ui.get_rep_to_m(), ui.get_rep_to_d())
        .context(tr("Choose a date."))?;
    hba::ensure!(from <= to, tr("'From' must not be after 'To'."));
    Ok(reports::Spec {
        from: dates::fmt(from),
        to: dates::fmt(to),
        kind: *reports::KINDS
            .get(ui.get_rep_kind() as usize)
            .context(tr("Choose a report type."))?,
        group_by: *reports::GROUP_BY
            .get(ui.get_rep_group() as usize)
            .context(tr("Choose a grouping."))?,
        category_ids: ui
            .get_report_cats()
            .iter()
            .zip(&app.cats)
            .filter(|(check, _)| check.checked)
            .map(|(_, c)| c.id)
            .collect(),
    })
}

fn set_status(ui: &AppWindow, result: Result<String>) {
    match result {
        Ok(msg) => {
            ui.set_status(msg.into());
            ui.set_status_error(false);
        }
        Err(e) => {
            ui.set_status(format!("{e:#}").into());
            ui.set_status_error(true);
        }
    }
}

fn open_folder(path: &std::path::Path) -> Result<()> {
    let opener = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    std::process::Command::new(opener).arg(path).spawn()?;
    Ok(())
}

/// The command line and a ready-to-paste MCP client config pointing at this binary.
fn mcp_snippets() -> Result<(String, String)> {
    let exe = std::env::current_exe()?.display().to_string();
    let config =
        serde_json::json!({ "mcpServers": { "hba": { "command": exe, "args": ["mcp"] } } });
    Ok((format!("{exe} mcp"), serde_json::to_string_pretty(&config)?))
}

fn check_updates_in_background(ui: &AppWindow, report_up_to_date: bool) {
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let result = update::check();
        let _ = weak.upgrade_in_event_loop(move |ui| match result {
            Ok(Some(v)) => {
                ui.set_update_version(v.clone().into());
                set_status(&ui, Ok(trf("Version {0} is available.", &[&v])));
            }
            Ok(None) if report_up_to_date => set_status(&ui, Ok(tr("HbA is up to date."))),
            Ok(None) => {}
            Err(e) if report_up_to_date => {
                set_status(&ui, Err(e.context(tr("Update check failed."))))
            }
            Err(_) => {} // offline at startup is normal; stay quiet
        });
    });
}

fn data_version(conn: &Connection) -> i64 {
    conn.query_row("PRAGMA data_version", [], |r| r.get(0))
        .unwrap_or(0)
}

/// Preferences that shape the UI. `hba screenshot` overrides them without saving anything.
struct Prefs {
    language: String,
    theme: i32,
    glass: bool,
    strength: f32,
}

impl Prefs {
    fn load(conn: &Connection) -> Result<Self> {
        Ok(Self {
            language: db::get_setting(conn, "language")?
                .unwrap_or_else(|| i18n::system_language().to_string()),
            theme: db::get_setting(conn, "theme")?
                .and_then(|t| t.parse().ok())
                .unwrap_or(0),
            glass: db::get_setting(conn, "glass")?.as_deref() != Some("0"),
            strength: db::get_setting(conn, "glass_strength")?
                .and_then(|s| s.parse::<f32>().ok())
                .unwrap_or(0.6)
                .clamp(0.0, 1.0),
        })
    }
}

fn main() -> Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("mcp") => {
            return hba::mcp::serve_stdio_with(std::env::args().skip(2).any(|a| a == "--read-only"))
        }
        Some("screenshot") => return screenshot::run(std::env::args().skip(2).collect()),
        _ => {}
    }

    update::cleanup_old();
    let conn = db::open_default()?;
    let posted = recurring::post_due(&conn, dates::today())?;
    // Skia draws the liquid-glass backdrop blur. If it can't start (old GPU/driver), Slint's default
    // renderer is used and the glass is just translucent.
    #[cfg(feature = "glass-blur")]
    let _ = slint::BackendSelector::new()
        .renderer_name("skia".into())
        .select();
    let prefs = Prefs::load(&conn)?;
    let (ui, _app, _watcher) = build_ui(conn, &prefs)?;
    set_status(
        &ui,
        Ok(if posted > 0 {
            trf("Posted {0} due bill(s) to the ledger.", &[&posted])
        } else {
            tr("Ready.")
        }),
    );
    check_updates_in_background(&ui, false);
    ui.run()?;
    Ok(())
}

/// Creates the window and wires every callback; shared by the app and `hba screenshot`.
/// The returned timer must be kept alive (it watches for changes made by AI assistants).
fn build_ui(
    conn: Connection,
    prefs: &Prefs,
) -> Result<(AppWindow, Rc<RefCell<App>>, slint::Timer)> {
    i18n::set_language(&prefs.language);
    let ui = AppWindow::new()?;
    let theme_global = ui.global::<Theme>();
    theme_global.set_glass(prefs.glass);
    theme_global.set_strength(prefs.strength);
    ui.global::<I18n>().on_lookup(|key| tr(&key).into());
    let today = dates::today();
    let cal = ui.global::<Cal>();
    cal.set_today_y(today.year());
    cal.set_today_m(today.month() as i32);
    cal.set_today_d(i32::from(today.day()));
    cal.on_days(|y, m| model(dates::month_grid(y, u8::try_from(m).unwrap_or(0))));
    cal.on_title(|y, m, _revision| match form_date(y, m, 1) {
        Some(d) => i18n::month_year(d).into(),
        None => "".into(),
    });

    let cats = db::categories(&conn)?;
    let currency = db::get_setting(&conn, "currency")?.unwrap_or_else(|| "PLN".into());
    ui.set_theme(prefs.theme);
    ui.set_version(update::VERSION.into());
    ui.set_today(dates::fmt(today).into());
    ui.set_currency(currency.clone().into());
    ui.set_data_dir(db::data_dir()?.display().to_string().into());
    let (mcp_command, mcp_config) = mcp_snippets()?;
    ui.set_mcp_command(mcp_command.into());
    ui.set_mcp_config(mcp_config.into());
    ui.set_language_names(strings(i18n::LANGUAGES.iter().map(|(_, n)| *n)));
    ui.set_language_index(
        i18n::LANGUAGES
            .iter()
            .position(|(c, _)| *c == i18n::language())
            .unwrap_or(0) as i32,
    );

    let app = Rc::new(RefCell::new(App {
        conn,
        cats,
        currency,
        ledger_month: today,
        ledger_entries: vec![],
        last_deleted: None,
        bill_items: vec![],
        goal_list: vec![],
        budget_month: today,
        region_codes: vec![],
        saved: vec![],
        report: vec![],
    }));
    {
        let mut a = app.borrow_mut();
        set_translated_lists(&ui, &a);
        let first = reports::builtin(today).remove(0);
        show_report(&ui, &mut a, &tr(first.0), &first.1)?;
        ui.set_report_active("b0".into());
        set_form_date(&ui, today);
        set_bill_form(&ui, &a, None)?;
        load_plan_form(&ui, &a)?;
        set_goal_form(&ui, None);
        reset_category_form(&ui);
        refresh(&ui, &mut a)?;
    }

    // Runs `f` with the app state, refreshes all views, and shows the outcome in the status bar.
    let act = {
        let (weak, app) = (ui.as_weak(), app.clone());
        move |f: &dyn Fn(&AppWindow, &mut App) -> Result<String>| -> bool {
            let ui = weak.unwrap();
            let mut a = app.borrow_mut();
            let result = f(&ui, &mut a).and_then(|msg| refresh(&ui, &mut a).map(|_| msg));
            let ok = result.is_ok();
            set_status(&ui, result);
            ok
        }
    };
    let act: pages::Act = Rc::new(act);
    pages::wire(&ui, &act);

    macro_rules! on {
        ($setter:ident, |$ui:ident, $app:ident $(, $arg:ident)*| $body:expr) => {{
            let act = act.clone();
            ui.$setter(move |$($arg),*| {
                act(&|$ui: &AppWindow, $app: &mut App| $body);
            });
        }};
    }

    on!(on_save_entry, |ui, a| ledger_form::save(ui, a));
    on!(on_edit_entry, |ui, a, id| ledger_form::load(ui, a, id));
    on!(on_attach_file, |ui, a, path| ledger_form::attach(
        ui, a, &path
    ));
    on!(on_attach_quick, |ui, a, i| ledger_form::attach_quick(
        ui, a, i
    ));
    on!(on_open_attachment, |ui, a, i| ledger_form::open(ui, a, i));
    on!(on_remove_attachment, |ui, a, i| ledger_form::remove(
        ui, a, i
    ));
    on!(on_convert_to_transfer, |ui, a| ledger_form::convert(ui, a));
    {
        let app = app.clone();
        ui.on_posting_fx(move |amount, code, y, m, d| match app.try_borrow() {
            Ok(a) => ledger_form::fx_preview(&a, &amount, &code, y, m, d).into(),
            Err(_) => "".into(),
        });
    }
    on!(on_cancel_edit, |ui, _a| {
        reset_form(ui);
        Ok(String::new())
    });
    on!(on_set_form_date_offset, |ui, _a, days| {
        set_form_date(ui, dates::today().plus_days(-i64::from(days)));
        Ok(String::new())
    });
    on!(on_ledger_refresh, |_ui, _a| Ok(String::new()));
    on!(on_undo_delete, |ui, a| {
        let e = a.last_deleted.take().context("nothing to undo")?;
        ledger::add_posting(&a.conn, &ledger_form::posting_of(&e)?)?;
        ui.set_can_undo(false);
        Ok(tr("Posting restored."))
    });
    ui.on_date_label(|y, m, d, _revision| match form_date(y, m, d) {
        Some(date) if date == dates::today() => {
            format!("{} · {}", tr("Today"), i18n::day_month(date)).into()
        }
        Some(date) => format!("{} {}", i18n::day_month(date), date.year()).into(),
        None => "-".into(),
    });
    on!(on_goal_new, |ui, _a| {
        set_goal_form(ui, None);
        Ok(String::new())
    });
    on!(on_goal_select, |ui, a, id| {
        let goal = a
            .goal_list
            .iter()
            .find(|g| g.id == i64::from(id))
            .context(tr("This goal no longer exists."))?;
        set_goal_form(ui, Some(goal));
        Ok(String::new())
    });
    on!(on_goal_save, |ui, a| {
        let kind = goals::KINDS
            .get(ui.get_goal_form_kind().max(0) as usize)
            .context("unknown goal type")?;
        let target = money::parse(&ui.get_goal_form_target())?;
        let date = if ui.get_goal_form_has_date() {
            Some(
                form_date(
                    ui.get_goal_form_y(),
                    ui.get_goal_form_m(),
                    ui.get_goal_form_d(),
                )
                .context(tr("Choose a date."))?,
            )
        } else {
            None
        };
        let value_text = ui.get_goal_form_value();
        let value = if value_text.trim().is_empty() {
            None
        } else {
            Some(money::parse(&value_text)?)
        };
        let name = ui.get_goal_form_name();
        let selected = ui.get_goal_selected();
        let id = if selected >= 0 {
            goals::update(&a.conn, selected.into(), &name, kind, target, date, value)?;
            i64::from(selected)
        } else {
            let id = goals::add(&a.conn, &name, kind, target, date)?;
            if value.is_some() {
                goals::update(&a.conn, id, &name, kind, target, date, value)?;
            }
            id
        };
        let wrapper = usize::try_from(ui.get_goal_form_wrapper() - 1)
            .ok()
            .and_then(|i| hba::tax::WRAPPERS.get(i).copied());
        goals::set_wrapper(&a.conn, id, wrapper)?;
        ui.set_goal_selected(id as i32);
        Ok(trf("Goal {0} saved.", &[&name.trim()]))
    });
    on!(on_goal_delete, |ui, a| {
        let selected = ui.get_goal_selected();
        hba::ensure!(selected >= 0, tr("This goal no longer exists."));
        goals::delete(&a.conn, selected.into())?;
        set_goal_form(ui, None);
        Ok(tr("Goal deleted; its ledger postings stay."))
    });
    on!(on_contrib_add, |ui, a| {
        let goal = i64::from(ui.get_goal_selected());
        let amount = money::parse(&ui.get_contrib_amount())?;
        let signed = if ui.get_contrib_dir() == 1 {
            -amount
        } else {
            amount
        };
        let date = form_date(ui.get_contrib_y(), ui.get_contrib_m(), ui.get_contrib_d())
            .context(tr("Choose a date."))?;
        goals::contribute(
            &a.conn,
            goal,
            date,
            signed,
            &ui.get_contrib_note(),
            ui.get_contrib_post(),
        )?;
        ui.set_contrib_amount("".into());
        ui.set_contrib_note("".into());
        Ok(if signed > 0 {
            trf("{0} added to the goal.", &[&a.money(amount)])
        } else {
            trf("{0} withdrawn from the goal.", &[&a.money(amount)])
        })
    });
    ui.on_contrib_warning({
        let app = app.clone();
        move |goal, amount, dir, year| {
            // try_borrow: a binding may be evaluated while an action holds the state.
            let (Ok(a), Ok(extra)) = (app.try_borrow(), money::parse(&amount)) else {
                return "".into();
            };
            if dir != 0 || goal < 0 {
                return "".into();
            }
            goals::limit_warning(&a.conn, goal.into(), year, extra)
                .ok()
                .flatten()
                .unwrap_or_default()
                .into()
        }
    });
    on!(on_contrib_delete, |_ui, a, id| {
        goals::delete_contribution(&a.conn, id.into())?;
        Ok(tr("Entry removed."))
    });
    on!(on_cat_new, |ui, _a| {
        reset_category_form(ui);
        Ok(String::new())
    });
    on!(on_cat_edit, |ui, a, id| {
        let cat = a
            .cats
            .iter()
            .find(|c| c.id == i64::from(id))
            .cloned()
            .context(tr("This category no longer exists."))?;
        ui.set_cat_filter(i32::from(cat.income));
        ui.set_cat_editing(id);
        ui.set_cat_form_name(tr(&cat.name).into());
        let parent_index = cat
            .parent_id
            .and_then(|p| {
                parent_options(a, cat.income, Some(cat.id))
                    .iter()
                    .position(|c| c.id == p)
            })
            .map_or(0, |i| i + 1);
        ui.set_cat_form_parent(parent_index as i32);
        let group = categories::expense_groups()
            .iter()
            .position(|g| *g == cat.group)
            .unwrap_or(0);
        ui.set_cat_form_group(group as i32);
        Ok(String::new())
    });
    on!(on_cat_save, |ui, a| {
        let income = ui.get_cat_filter() == 1;
        let name = ui.get_cat_form_name().trim().to_string();
        let editing = Some(i64::from(ui.get_cat_editing())).filter(|id| *id >= 0);
        let parent = match ui.get_cat_form_parent() {
            i if i > 0 => Some(
                parent_options(a, income, editing)
                    .get(i as usize - 1)
                    .context(tr("Choose a category."))?
                    .id,
            ),
            _ => None,
        };
        let groups = categories::expense_groups();
        let group = groups
            .get(ui.get_cat_form_group().max(0) as usize)
            .copied()
            .unwrap_or("other");
        let msg = match editing.and_then(|id| a.cats.iter().find(|c| c.id == id).cloned()) {
            Some(cat) => {
                if name != tr(&cat.name) {
                    categories::rename(&a.conn, cat.id, &name)?;
                }
                if parent != cat.parent_id {
                    categories::set_parent(&a.conn, cat.id, parent)?;
                }
                if parent.is_none() && !income && group != cat.group {
                    categories::set_group(&a.conn, cat.id, group)?;
                }
                trf("Category {0} saved.", &[&name])
            }
            None => {
                categories::add(&a.conn, &name, income, parent, group)?;
                trf("Category {0} added.", &[&name])
            }
        };
        reload_categories(ui, a)?;
        reset_category_form(ui);
        Ok(msg)
    });
    on!(on_cat_delete, |ui, a| {
        let id = i64::from(ui.get_cat_editing());
        let moved = categories::delete(&a.conn, id)?;
        reload_categories(ui, a)?;
        reset_category_form(ui);
        Ok(if moved > 0 {
            trf(
                "Category deleted; {0} posting(s) moved to its parent.",
                &[&moved],
            )
        } else {
            tr("Category deleted.")
        })
    });
    on!(on_ledger_shift, |_ui, a, delta| {
        a.ledger_month = dates::add_months(a.ledger_month, delta);
        Ok(String::new())
    });
    on!(on_delete_entry, |ui, a, id| {
        let e = a
            .ledger_entries
            .iter()
            .find(|e| e.id == i64::from(id))
            .cloned()
            .context(tr("This posting no longer exists."))?;
        ledger::delete(&a.conn, e.id)?;
        if ui.get_editing_id() == id {
            reset_form(ui);
        }
        a.last_deleted = Some(e);
        ui.set_can_undo(true);
        Ok(tr("Posting deleted."))
    });
    on!(on_budget_shift, |ui, a, delta| {
        a.budget_month = dates::add_months(a.budget_month, delta);
        load_plan_form(ui, a)?;
        Ok(String::new())
    });
    on!(on_budget_refresh, |_ui, _a| Ok(String::new()));
    on!(on_plan_select, |ui, a| {
        load_plan_form(ui, a)?;
        Ok(String::new())
    });
    on!(on_plan_use_suggestion, |ui, a| {
        let cat = a
            .cats
            .iter()
            .filter(|c| !c.income)
            .nth(ui.get_plan_cat().max(0) as usize)
            .context(tr("Choose a category."))?;
        let avg = budget::average_spend(&a.conn, cat.id, a.budget_month, 3)?;
        ui.set_plan_amount(money::format(avg).replace(' ', "").into());
        Ok(String::new())
    });
    on!(on_plan_save, |ui, a| {
        let cat = a
            .cats
            .iter()
            .filter(|c| !c.income)
            .nth(ui.get_plan_cat().max(0) as usize)
            .context(tr("Choose a category."))?;
        let text = ui.get_plan_amount();
        let amount = if text.trim().is_empty() {
            0
        } else {
            money::parse(&text)?
        };
        budget::set_plan(&a.conn, cat.id, amount)?;
        Ok(trf("Plan for {0} saved.", &[&tr_path(&cat.path)]))
    });
    on!(on_plan_clear, |ui, a| {
        let cat = a
            .cats
            .iter()
            .filter(|c| !c.income)
            .nth(ui.get_plan_cat().max(0) as usize)
            .context(tr("Choose a category."))?;
        budget::set_plan(&a.conn, cat.id, 0)?;
        ui.set_plan_amount("".into());
        Ok(trf("Plan for {0} removed.", &[&tr_path(&cat.path)]))
    });
    on!(on_bill_save, |ui, a| {
        let income = ui.get_bill_kind() == 1;
        let category = a
            .cats
            .iter()
            .filter(|c| c.income == income)
            .nth(ui.get_bill_cat().max(0) as usize)
            .context(tr("Choose a category."))?
            .id;
        let interval = recurring::INTERVALS
            .get(ui.get_bill_interval().max(0) as usize)
            .context(tr("Choose an interval."))?;
        let due = form_date(ui.get_bill_y(), ui.get_bill_m(), ui.get_bill_d())
            .context(tr("Choose a date."))?;
        let amount = money::parse(&ui.get_bill_amount())?;
        let name = ui.get_bill_name();
        let count = ui.get_bill_count();
        let end_count = match count.trim() {
            "" => None,
            n => Some(
                n.parse::<i64>()
                    .ok()
                    .context(tr("Enter the number of payments as a whole number."))?,
            ),
        };
        let account = bill_accounts(&a.conn)?
            .get(ui.get_bill_account().max(0) as usize)
            .map_or(db::DEFAULT_ACCOUNT, |acc| acc.id);
        let editing = ui.get_bill_editing();
        if editing >= 0 {
            recurring::update_full(
                &a.conn,
                editing.into(),
                &name,
                amount,
                category,
                interval,
                due,
                end_count,
                account,
            )?;
        } else {
            recurring::add_full(
                &a.conn, &name, amount, category, interval, due, end_count, account,
            )?;
        }
        let n = recurring::post_due(&a.conn, dates::today())?;
        set_bill_form(ui, a, None)?;
        Ok(if editing >= 0 {
            tr("Recurring payment updated.")
        } else {
            trf(
                "Recurring payment added; {0} due occurrence(s) posted.",
                &[&n],
            )
        })
    });
    on!(on_bill_edit, |ui, a, id| {
        let item = a
            .bill_items
            .iter()
            .find(|b| b.id == i64::from(id))
            .context(tr("This payment no longer exists."))?;
        set_bill_form(ui, a, Some(item))?;
        Ok(String::new())
    });
    on!(on_bill_cancel, |ui, a| {
        set_bill_form(ui, a, None)?;
        Ok(String::new())
    });
    on!(on_bill_refresh, |_ui, _a| Ok(String::new()));
    on!(on_bill_delete, |ui, a, id| {
        recurring::delete(&a.conn, id.into())?;
        if ui.get_bill_editing() == id {
            set_bill_form(ui, a, None)?;
        }
        Ok(tr(
            "Recurring payment removed; past postings stay in the ledger.",
        ))
    });
    on!(on_set_region, |_ui, a, index| {
        let code = a
            .region_codes
            .get(index as usize)
            .context("unknown region")?;
        db::set_setting(&a.conn, "region", code)?;
        Ok(String::new())
    });
    on!(on_run_builtin, |ui, a, index| {
        let (title, spec) = reports::builtin(dates::today())
            .into_iter()
            .nth(index as usize)
            .context("unknown report")?;
        show_report(ui, a, &tr(title), &spec)?;
        ui.set_report_active(format!("b{index}").into());
        Ok(String::new())
    });
    on!(on_run_saved, |ui, a, index| {
        let (name, spec) = a
            .saved
            .get(index as usize)
            .cloned()
            .context("unknown report")?;
        show_report(ui, a, &name, &spec)?;
        ui.set_report_active(format!("s{index}").into());
        Ok(String::new())
    });
    on!(on_delete_saved, |ui, a, index| {
        let (name, _) = a
            .saved
            .get(index as usize)
            .cloned()
            .context("unknown report")?;
        reports::delete(&a.conn, &name)?;
        ui.set_report_active("custom".into());
        Ok(trf("Report '{0}' deleted.", &[&name]))
    });
    on!(on_report_range, |ui, _a, index| {
        let (from, to) = report_range(index, dates::today()).context("unknown range")?;
        set_report_dates(ui, from, to);
        Ok(String::new())
    });
    on!(on_run_custom, |ui, a| {
        let spec = custom_spec(ui, a)?;
        show_report(ui, a, &tr("Custom report"), &spec)?;
        Ok(String::new())
    });
    on!(on_save_report, |ui, a, name| {
        let spec = custom_spec(ui, a)?;
        reports::save(&a.conn, &name, &spec)?;
        show_report(ui, a, &name, &spec)?;
        Ok(trf("Report '{0}' saved.", &[&name.trim()]))
    });
    on!(on_export_csv, |ui, a| {
        hba::ensure!(ui.get_report_title() != "", tr("Run a report first."));
        let dir = db::exports_dir()?;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let path = dir.join(format!(
            "hba-report-{}-{stamp}.csv",
            dates::fmt(dates::today())
        ));
        reports::export_csv(&a.report, &path)?;
        Ok(trf("Exported to {0}", &[&path.display()]))
    });
    on!(on_toggle_module, |_ui, a, index, on| {
        let all = modules::ordered_with_state(&a.conn)?;
        let (m, _) = all.get(index as usize).context("unknown module")?;
        let mut ids = modules::enabled(&a.conn)?;
        ids.retain(|id| id != m.id);
        if on {
            ids.push(m.id.to_string());
        }
        modules::set_enabled(&a.conn, &ids)?;
        let name = tr(m.name);
        Ok(if on {
            trf("{0} enabled.", &[&name])
        } else {
            trf("{0} disabled.", &[&name])
        })
    });
    on!(on_move_module, |_ui, a, index, delta| {
        let mut ids = modules::enabled(&a.conn)?;
        let (i, j) = (index as usize, (index + delta) as usize);
        hba::ensure!(i < ids.len() && j < ids.len(), "cannot move further");
        ids.swap(i, j);
        modules::set_enabled(&a.conn, &ids)?;
        Ok(String::new())
    });
    on!(on_set_glass, |_ui, a, on| {
        db::set_setting(&a.conn, "glass", if on { "1" } else { "0" })?;
        Ok(String::new())
    });
    on!(on_set_glass_strength, |_ui, a, strength| {
        db::set_setting(
            &a.conn,
            "glass_strength",
            &strength.clamp(0.0, 1.0).to_string(),
        )?;
        Ok(String::new())
    });
    on!(on_set_theme, |_ui, a, theme| {
        db::set_setting(&a.conn, "theme", &theme.to_string())?;
        Ok(String::new())
    });
    on!(on_set_currency, |ui, a, text| {
        let code = text.trim().to_uppercase();
        hba::ensure!(
            (1..=5).contains(&code.chars().count()),
            tr("Currency must be 1-5 characters, e.g. PLN.")
        );
        db::set_setting(&a.conn, "currency", &code)?;
        ui.set_currency(code.clone().into());
        a.currency = code;
        Ok(tr("Currency saved."))
    });
    on!(on_set_language, |ui, a, index| {
        let (code, _) = i18n::LANGUAGES
            .get(index as usize)
            .context("unknown language")?;
        i18n::set_language(code);
        db::set_setting(&a.conn, "language", code)?;
        let i18n_global = ui.global::<I18n>();
        i18n_global.set_revision(i18n_global.get_revision() + 1);
        set_translated_lists(ui, a);
        let first = reports::builtin(dates::today()).remove(0);
        show_report(ui, a, &tr(first.0), &first.1)?;
        ui.set_report_active("b0".into());
        load_plan_form(ui, a)?;
        Ok(tr("Language changed."))
    });
    on!(on_open_data_dir, |_ui, _a| {
        open_folder(&db::data_dir()?)?;
        Ok(String::new())
    });
    {
        let weak = ui.as_weak();
        ui.on_check_updates(move || {
            let ui = weak.unwrap();
            set_status(&ui, Ok(tr("Checking for updates…")));
            check_updates_in_background(&ui, true);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_apply_update(move || {
            let ui = weak.unwrap();
            ui.set_updating(true);
            let weak = ui.as_weak();
            std::thread::spawn(move || {
                let result = update::apply();
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    ui.set_updating(false);
                    match result.and_then(|v| update::restart().map(|_| v)) {
                        Ok(_) => {
                            let _ = slint::quit_event_loop();
                        }
                        Err(e) => set_status(&ui, Err(e.context(tr("Update failed.")))),
                    }
                });
            });
        });
    }

    // An AI assistant may write through `hba mcp` while the window is open. SQLite bumps
    // `data_version` when another connection commits, so poll it and refresh when it moves.
    let watcher = slint::Timer::default();
    {
        let (weak, app) = (ui.as_weak(), app.clone());
        let last = std::cell::Cell::new(data_version(&app.borrow().conn));
        watcher.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_secs(2),
            move || {
                let (Some(ui), Ok(mut a)) = (weak.upgrade(), app.try_borrow_mut()) else {
                    return;
                };
                let now = data_version(&a.conn);
                if now != last.replace(now) {
                    let result = refresh(&ui, &mut a)
                        .map(|_| tr("Data changed by an AI assistant was loaded."));
                    set_status(&ui, result);
                }
            },
        );
    }

    Ok((ui, app, watcher))
}
