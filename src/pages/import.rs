//! Import page: pick a statement file, preview it against the ledger, fix categories, post it;
//! plus the categorisation rules the preview applies.

use super::Act;
use crate::{App, AppWindow, ImportData, ImportFile, ImportRow, ImportRule, ImportSample};
use hba::dates::{self, Date};
use hba::err::{Context, Result};
use hba::i18n::{tr, tr_path, trf, MONTHS};
use hba::import::{self, PreviewRow, Status};
use hba::rules::{self, Rule};
use hba::statement::{self, Mapping, Preset, Row};
use hba::{accounts, db};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const EXTENSIONS: &[&str] = &["csv", "txt", "sta", "mt940", "xml", "ofx", "qfx"];
/// Same order as the preset ComboBox.
const PRESETS: &[&str] = &[
    "Auto",
    "mBank",
    "ING",
    "PKO BP",
    "Santander",
    "Revolut",
    "Generic",
];

/// The loaded file and its preview. Kept here, not in `App`: it can be large and is page-local.
#[derive(Default)]
struct State {
    path: String,
    text: String,
    /// Detected format label ("mBank CSV", "MT940", …) and whether the file is CSV.
    format: String,
    csv: bool,
    /// Parse error shown on the page (the file stays loaded so the mapping can be fixed).
    error: String,
    parsed: Vec<Row>,
    rows: Vec<PreviewRow>,
    account: i64,
    account_ids: Vec<i64>,
    auto_tried: bool,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State { account: db::DEFAULT_ACCOUNT, ..State::default() });
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

fn strings(items: impl IntoIterator<Item = impl Into<SharedString>>) -> ModelRc<SharedString> {
    model(items.into_iter().map(Into::into).collect())
}

/// Updates the model in place when only row contents changed, so the list keeps its scroll
/// position and open widgets; otherwise replaces it.
fn sync<T: Clone + PartialEq + 'static>(current: ModelRc<T>, items: Vec<T>) -> Option<ModelRc<T>> {
    match current.as_any().downcast_ref::<VecModel<T>>() {
        Some(m) if m.row_count() == items.len() => {
            for (i, item) in items.into_iter().enumerate() {
                if m.row_data(i).as_ref() != Some(&item) {
                    m.set_row_data(i, item);
                }
            }
            None
        }
        _ => Some(model(items)),
    }
}

/// `12 Mar`.
fn short_date(d: Date) -> String {
    let month: String = tr(MONTHS[usize::from(d.month()) - 1])
        .chars()
        .take(3)
        .collect();
    format!("{} {month}", d.day())
}

fn size_label(bytes: u64) -> String {
    match bytes {
        b if b < 1024 => format!("{b} B"),
        b if b < 1024 * 1024 => format!("{:.1} KB", b as f64 / 1024.0),
        b => format!("{:.1} MB", b as f64 / (1024.0 * 1024.0)),
    }
}

fn file_date(t: SystemTime) -> Date {
    let secs = t
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    dates::ymd(1970, 1, 1).plus_days(secs.div_euclid(86_400))
}

fn samples_dir() -> Option<PathBuf> {
    db::data_dir().ok().map(|d| d.join("import-samples"))
}

fn downloads_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|h| PathBuf::from(h).join("Downloads"))
}

/// Statement files in `dir`, newest first: (path, size, modified).
fn statement_files(dir: &Path, max_age: Option<Duration>) -> Vec<(PathBuf, u64, SystemTime)> {
    let now = SystemTime::now();
    let mut out: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let ext = path.extension()?.to_str()?.to_ascii_lowercase();
            let meta = e.metadata().ok().filter(|m| m.is_file())?;
            let modified = meta.modified().ok()?;
            let fresh =
                max_age.is_none_or(|age| now.duration_since(modified).unwrap_or_default() <= age);
            (EXTENSIONS.contains(&ext.as_str()) && fresh).then_some((path, meta.len(), modified))
        })
        .collect();
    out.sort_by_key(|a| std::cmp::Reverse(a.2));
    out
}

/// Downloads (last 30 days, at most 15) followed by the data folder's `import-samples/`.
fn listed_files() -> Vec<ImportFile> {
    let month = Duration::from_secs(30 * 86_400);
    let mut files = Vec::new();
    for (dir, age, max, place) in [
        (downloads_dir(), Some(month), 15, tr("Downloads")),
        (samples_dir(), None, 15, tr("Samples")),
    ] {
        let Some(dir) = dir else { continue };
        files.extend(statement_files(&dir, age).into_iter().take(max).map(
            |(path, size, modified)| {
                ImportFile {
                    name: path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                        .into(),
                    path: path.display().to_string().into(),
                    detail: format!(
                        "{} · {} · {place}",
                        size_label(size),
                        short_date(file_date(modified))
                    )
                    .into(),
                }
            },
        ));
    }
    files
}

fn preset_name(p: &Preset) -> String {
    match p {
        Preset::Auto => tr("Auto"),
        Preset::MBank => "mBank CSV".into(),
        Preset::Ing => "ING CSV".into(),
        Preset::PkoBp => "PKO BP CSV".into(),
        Preset::Santander => "Santander CSV".into(),
        Preset::Revolut => "Revolut CSV".into(),
        Preset::Generic(_) => tr("Generic CSV"),
    }
}

/// Format label, whether it is CSV, and the CSV layout detected (mirrors `statement::parse`).
fn detect_format(text: &str) -> (String, bool, Option<Preset>) {
    let has = |tag: &str| text.lines().any(|l| l.trim_start().starts_with(tag));
    if text.contains("<Document") && text.contains("BkToCstmrStmt") {
        ("CAMT.053".into(), false, None)
    } else if text.trim_start().starts_with("OFXHEADER") || text.contains("<OFX>") {
        ("OFX".into(), false, None)
    } else if text.trim_start().starts_with("{1:") || has(":20:") && (has(":61:") || has(":60F:")) {
        ("MT940".into(), false, None)
    } else {
        match statement::detect(text) {
            Some(p) => (preset_name(&p), true, Some(p)),
            None => (tr("Unrecognised CSV"), true, None),
        }
    }
}

/// Column index from a mapper ComboBox (0 = not used).
fn col(i: i32) -> Option<usize> {
    usize::try_from(i).ok().and_then(|i| i.checked_sub(1))
}

fn mapping_from_ui(d: &ImportData, text: &str) -> Option<Mapping> {
    let amount = col(d.get_map_amount());
    let (inflow, outflow) = (col(d.get_map_inflow()), col(d.get_map_outflow()));
    if amount.is_none() && inflow.is_none() && outflow.is_none() {
        return None;
    }
    let mut description: Vec<usize> = [d.get_map_desc1(), d.get_map_desc2(), d.get_map_desc3()]
        .into_iter()
        .filter_map(col)
        .collect();
    description.dedup();
    Some(Mapping {
        date: col(d.get_map_date())?,
        amount,
        inflow,
        outflow,
        payee: col(d.get_map_payee()),
        description,
        bank_id: col(d.get_map_bank()),
        header_row: statement::header_row(text),
    })
}

fn set_mapper(d: &ImportData, m: &Mapping) {
    let ui = |c: Option<usize>| c.map_or(0, |c| c as i32 + 1);
    d.set_map_date(ui(Some(m.date)));
    d.set_map_amount(ui(m.amount));
    d.set_map_inflow(ui(m.inflow));
    d.set_map_outflow(ui(m.outflow));
    d.set_map_payee(ui(m.payee));
    let desc = |i: usize| ui(m.description.get(i).copied());
    d.set_map_desc1(desc(0));
    d.set_map_desc2(desc(1));
    d.set_map_desc3(desc(2));
    d.set_map_bank(ui(m.bank_id));
}

/// Parses the loaded file with the chosen preset (or hand mapping) and previews it.
fn reparse(ui: &AppWindow, app: &App) -> Result<()> {
    let d = ui.global::<ImportData>();
    with(|s| {
        let preset = match d.get_preset() {
            1 => Some(Preset::MBank),
            2 => Some(Preset::Ing),
            3 => Some(Preset::PkoBp),
            4 => Some(Preset::Santander),
            5 => Some(Preset::Revolut),
            6 => mapping_from_ui(&d, &s.text).map(Preset::Generic),
            _ => Some(Preset::Auto),
        };
        s.error.clear();
        s.parsed.clear();
        s.rows.clear();
        let parsed = match preset {
            Some(p) => statement::parse(s.text.as_bytes(), p),
            None => Err(hba::error!(tr("Choose the date and amount columns."))),
        };
        match parsed {
            Ok(rows) if rows.is_empty() => s.error = tr("No transactions found in this file."),
            Ok(rows) => {
                s.parsed = rows;
                s.rows = import::preview(&app.conn, s.account, s.parsed.clone())?;
            }
            Err(e) => s.error = format!("{e:#}"),
        }
        Ok(())
    })
}

fn load(ui: &AppWindow, app: &App, path: &str) -> Result<()> {
    let path = path.trim().trim_matches('"');
    hba::ensure!(!path.is_empty(), tr("Choose a file or paste its path."));
    let bytes = std::fs::read(path).with_context(|| trf("Cannot read {0}", &[&path]))?;
    let text = statement::decode(&bytes);
    let (format, csv, detected) = detect_format(&text);
    let d = ui.global::<ImportData>();
    d.set_path(path.into());
    d.set_preset(0);
    set_mapper(&d, &Mapping::default());
    d.set_map_date(0);
    // Generic or undetected CSV opens the column mapper (prefilled from known header names).
    match &detected {
        Some(Preset::Generic(m)) => {
            set_mapper(&d, m);
            d.set_preset(6);
        }
        None if csv => d.set_preset(6),
        _ => {}
    }
    with(|s| {
        s.path = path.to_string();
        s.text = text;
        s.format = format;
        s.csv = csv;
    });
    reparse(ui, app)
}

fn status_note(app: &App, p: &PreviewRow) -> String {
    let q =
        |sql: &str, id: i64| -> Option<String> { app.conn.query_row(sql, [id], |r| r.get(0)).ok() };
    match p.status {
        Status::New => String::new(),
        Status::Duplicate => tr("Already imported"),
        Status::Possible(id) => q("SELECT date FROM transactions WHERE id = ?1", id)
            .and_then(|d| dates::parse(&d).ok())
            .map_or_else(
                || tr("Matches an existing posting"),
                |d| trf("Matches posting of {0}", &[&short_date(d)]),
            ),
        Status::Transfer(id) => {
            let name = q(
                "SELECT a.name FROM transactions t JOIN accounts a ON a.id = COALESCE(t.account_id, 1) WHERE t.id = ?1",
                id,
            )
            .unwrap_or_default();
            if p.row.amount > 0 {
                trf("Looks like a transfer from {0}", &[&name])
            } else {
                trf("Looks like a transfer to {0}", &[&name])
            }
        }
    }
}

/// Category ids in ComboBox order (index 0 = uncategorised).
fn cat_ids(app: &App, income: bool) -> Vec<i64> {
    app.cats
        .iter()
        .filter(|c| c.income == income)
        .map(|c| c.id)
        .collect()
}

fn cat_name(app: &App, id: Option<i64>) -> String {
    id.and_then(|id| app.cats.iter().find(|c| c.id == id))
        .map(|c| tr_path(&c.path))
        .unwrap_or_default()
}

fn row_view(app: &App, p: &PreviewRow) -> ImportRow {
    let income = p.row.amount > 0;
    let ids = cat_ids(app, income);
    let cat = p
        .category_id
        .and_then(|c| ids.iter().position(|&i| i == c))
        .map_or(0, |i| i as i32 + 1);
    let always = match p.category_id {
        Some(_) if p.status != Status::Duplicate && !p.payee.trim().is_empty() => trf(
            "Always categorise {0} as {1}",
            &[&p.payee, &cat_name(app, p.category_id)],
        ),
        _ => String::new(),
    };
    ImportRow {
        date: short_date(p.row.date).into(),
        payee: p.payee.clone().into(),
        description: p.row.description.clone().into(),
        amount: if p.row.amount == 0 {
            SharedString::new()
        } else {
            format!(
                "{}{}",
                if income { "+" } else { "−" },
                app.money(p.row.amount.abs())
            )
            .into()
        },
        income,
        selected: p.selected,
        status: match p.status {
            Status::New => 0,
            Status::Duplicate => 1,
            Status::Possible(_) => 2,
            Status::Transfer(_) => 3,
        },
        note: status_note(app, p).into(),
        cat,
        always: always.into(),
    }
}

fn reset_rule_form(d: &ImportData) {
    d.set_rule_editing(-1);
    d.set_rule_field(0);
    d.set_rule_op(0);
    d.set_rule_pattern("".into());
    d.set_rule_cat(0);
    d.set_rule_rename("".into());
}

/// Re-applies the rules to the rows in the preview (after a rule was added from a row).
fn reapply_rules(app: &App) -> Result<()> {
    let rules = rules::list(&app.conn)?;
    with(|s| {
        for p in &mut s.rows {
            let (cat, payee) = rules::apply(&rules, &p.row.payee, &p.row.description);
            let income = p.row.amount > 0;
            if let Some(c) =
                cat.filter(|c| app.cats.iter().any(|x| x.id == *c && x.income == income))
            {
                p.category_id = Some(c);
            }
            if let Some(name) = payee {
                p.payee = name;
            }
        }
    });
    Ok(())
}

/// Forgets the loaded file (keeps the chosen account).
fn close(ui: &AppWindow) {
    with(|s| {
        *s = State {
            account: s.account,
            auto_tried: true,
            ..State::default()
        }
    });
    ui.global::<ImportData>().set_path("".into());
}

pub fn wire(ui: &AppWindow, act: &Act) {
    crate::on!(ui, act, ImportData, on_load, |ui, a, path| {
        load(ui, a, &path)?;
        Ok(String::new())
    });
    crate::on!(ui, act, ImportData, on_clear, |ui, _a| {
        close(ui);
        Ok(String::new())
    });
    crate::on!(ui, act, ImportData, on_preset_changed, |ui, a| {
        let d = ui.global::<ImportData>();
        // "Generic" starts from the detected header names when there are any.
        if d.get_preset() == 6 && d.get_map_date() == 0 {
            if let Some(Preset::Generic(m)) = with(|s| statement::detect(&s.text)) {
                set_mapper(&d, &m);
            }
        }
        with(|s| {
            s.format = match d.get_preset() {
                0 => detect_format(&s.text).0,
                6 => tr("Generic CSV"),
                i => format!("{} CSV", PRESETS.get(i as usize).unwrap_or(&"")),
            }
        });
        reparse(ui, a)?;
        Ok(String::new())
    });
    crate::on!(ui, act, ImportData, on_mapping_changed, |ui, a| {
        ui.global::<ImportData>().set_preset(6);
        with(|s| s.format = tr("Generic CSV"));
        reparse(ui, a)?;
        Ok(String::new())
    });
    crate::on!(ui, act, ImportData, on_account_changed, |ui, a| {
        let i = ui.global::<ImportData>().get_account();
        let (id, parsed) = with(|s| {
            s.account = s.account_ids.get(i as usize).copied().unwrap_or(s.account);
            (s.account, s.parsed.clone())
        });
        if !parsed.is_empty() {
            let rows = import::preview(&a.conn, id, parsed)?;
            with(|s| s.rows = rows);
        }
        Ok(String::new())
    });
    crate::on!(ui, act, ImportData, on_toggle, |_ui, _a, i| {
        with(|s| {
            if let Some(p) = s.rows.get_mut(i as usize).filter(|p| p.row.amount != 0) {
                p.selected = !p.selected;
            }
        });
        Ok(String::new())
    });
    crate::on!(ui, act, ImportData, on_set_category, |_ui, a, i, cat| {
        with(|s| {
            if let Some(p) = s.rows.get_mut(i as usize) {
                let ids = cat_ids(a, p.row.amount > 0);
                p.category_id = col(cat).and_then(|c| ids.get(c).copied());
            }
        });
        Ok(String::new())
    });
    crate::on!(ui, act, ImportData, on_select_new, |_ui, _a| {
        with(|s| {
            for p in &mut s.rows {
                p.selected = p.status == Status::New && p.row.amount != 0;
            }
        });
        Ok(String::new())
    });
    crate::on!(ui, act, ImportData, on_select_none, |_ui, _a| {
        with(|s| s.rows.iter_mut().for_each(|p| p.selected = false));
        Ok(String::new())
    });
    crate::on!(ui, act, ImportData, on_import, |ui, a| {
        let (account, rows) = with(|s| (s.account, s.rows.clone()));
        let summary = import::commit(&a.conn, account, &rows, None, None)?;
        close(ui);
        Ok(trf(
            "Imported {0}, skipped {1} duplicates",
            &[&summary.added, &summary.skipped_duplicates],
        ))
    });
    crate::on!(ui, act, ImportData, on_transfer, |_ui, a, i| {
        let (account, row) = with(|s| (s.account, s.rows.get(i as usize).cloned()));
        let row = row.context(tr("Choose a row."))?;
        let Status::Transfer(tx) = row.status else {
            return Ok(String::new());
        };
        let other: i64 = a.conn.query_row(
            "SELECT COALESCE(account_id, 1) FROM transactions WHERE id = ?1",
            [tx],
            |r| r.get(0),
        )?;
        import::commit_as_transfer(&a.conn, account, &row, other)?;
        with(|s| {
            if let Some(p) = s.rows.get_mut(i as usize) {
                p.status = Status::Duplicate;
                p.selected = false;
            }
        });
        Ok(tr("Recorded as a transfer."))
    });
    crate::on!(ui, act, ImportData, on_always, |_ui, a, i| {
        let row = with(|s| s.rows.get(i as usize).cloned()).context(tr("Choose a row."))?;
        let cat = row.category_id.context(tr("Choose a category."))?;
        if row.row.payee.trim().is_empty() {
            // No payee column value: match the description instead.
            let pattern: String = row.row.description.trim().chars().take(60).collect();
            rules::add(
                &a.conn,
                &Rule {
                    id: 0,
                    position: 0,
                    field: "note".into(),
                    op: "contains".into(),
                    pattern,
                    category_id: Some(cat),
                    set_payee: None,
                },
            )?;
        } else {
            rules::create_from_posting(&a.conn, &row.row.payee, cat)?;
        }
        reapply_rules(a)?;
        Ok(trf(
            "Rule added: {0} → {1}",
            &[&row.payee, &cat_name(a, Some(cat))],
        ))
    });
    crate::on!(ui, act, ImportData, on_rule_new, |ui, _a| {
        reset_rule_form(&ui.global::<ImportData>());
        Ok(String::new())
    });
    crate::on!(ui, act, ImportData, on_rule_edit, |ui, a, id| {
        let r = rules::list(&a.conn)?
            .into_iter()
            .find(|r| r.id == i64::from(id))
            .context(tr("Rule not found."))?;
        let d = ui.global::<ImportData>();
        d.set_rule_editing(id);
        d.set_rule_field(
            rules::FIELDS
                .iter()
                .position(|f| *f == r.field)
                .unwrap_or(0) as i32,
        );
        d.set_rule_op(rules::OPS.iter().position(|o| *o == r.op).unwrap_or(0) as i32);
        d.set_rule_pattern(r.pattern.into());
        d.set_rule_cat(
            r.category_id
                .and_then(|c| a.cats.iter().position(|x| x.id == c))
                .map_or(0, |i| i as i32 + 1),
        );
        d.set_rule_rename(r.set_payee.unwrap_or_default().into());
        Ok(String::new())
    });
    crate::on!(ui, act, ImportData, on_rule_save, |ui, a| {
        let d = ui.global::<ImportData>();
        let rule = Rule {
            id: d.get_rule_editing().into(),
            position: 0,
            field: rules::FIELDS[d.get_rule_field().clamp(0, 1) as usize].into(),
            op: rules::OPS[d.get_rule_op().clamp(0, 2) as usize].into(),
            pattern: d.get_rule_pattern().into(),
            category_id: col(d.get_rule_cat())
                .and_then(|i| a.cats.get(i))
                .map(|c| c.id),
            set_payee: Some(d.get_rule_rename().to_string()),
        };
        let msg = if rule.id >= 0 {
            rules::update(&a.conn, &rule)?;
            tr("Rule saved.")
        } else {
            rules::add(&a.conn, &rule)?;
            tr("Rule added.")
        };
        reset_rule_form(&d);
        reapply_rules(a)?;
        Ok(msg)
    });
    crate::on!(ui, act, ImportData, on_rule_delete, |ui, a| {
        let d = ui.global::<ImportData>();
        rules::delete(&a.conn, d.get_rule_editing().into())?;
        reset_rule_form(&d);
        Ok(tr("Rule deleted."))
    });
    crate::on!(ui, act, ImportData, on_rule_up, |_ui, a, id| {
        rules::move_up(&a.conn, id.into())?;
        Ok(String::new())
    });
    crate::on!(ui, act, ImportData, on_rule_down, |_ui, a, id| {
        rules::move_down(&a.conn, id.into())?;
        Ok(String::new())
    });
}

pub fn refresh(ui: &AppWindow, app: &mut App, today: Date) -> Result<()> {
    let d = ui.global::<ImportData>();
    let files = listed_files();

    // First refresh: preview the newest sample (only exists for `--sample` demo data or files
    // the user put there). It only previews; nothing is posted without "Import".
    if !with(|s| std::mem::replace(&mut s.auto_tried, true)) {
        let sample = samples_dir().and_then(|dir| statement_files(&dir, None).into_iter().next());
        if let Some((path, ..)) = sample {
            // A broken sample must not stop the app from starting.
            let _ = load(ui, app, &path.display().to_string());
        }
    }

    let accounts: Vec<_> = accounts::list(&app.conn, today)?
        .into_iter()
        .filter(|a| !a.closed)
        .collect();
    let account = with(|s| {
        s.account_ids = accounts.iter().map(|a| a.id).collect();
        s.account_ids
            .iter()
            .position(|&id| id == s.account)
            .unwrap_or_else(|| {
                s.account = s
                    .account_ids
                    .first()
                    .copied()
                    .unwrap_or(db::DEFAULT_ACCOUNT);
                0
            })
    });
    d.set_accounts(strings(accounts.iter().map(|a| tr(&a.name))));
    d.set_account(account as i32);
    d.set_files(model(files));
    d.set_presets(strings(PRESETS.iter().map(|p| match *p {
        "Auto" | "Generic" => tr(p),
        p => p.to_string(),
    })));
    let uncategorised = tr("Uncategorised");
    let names = |income: bool| {
        std::iter::once(uncategorised.clone()).chain(
            app.cats
                .iter()
                .filter(move |c| c.income == income)
                .map(|c| tr_path(&c.path)),
        )
    };
    d.set_income_cats(strings(names(true)));
    d.set_expense_cats(strings(names(false)));

    // Rules
    let list = rules::list(&app.conn)?;
    d.set_fields(strings([tr("Payee"), tr("Description")]));
    d.set_ops(strings([tr("contains"), tr("equals"), tr("starts with")]));
    d.set_rule_cats(strings(std::iter::once(tr("Don't change")).chain(
        app.cats.iter().map(|c| {
            let kind = if c.income {
                tr("Income")
            } else {
                tr("Expense")
            };
            format!("{} ({kind})", tr_path(&c.path))
        }),
    )));
    let field_label = |f: &str| {
        if f == "note" {
            tr("Description")
        } else {
            tr("Payee")
        }
    };
    let op_label = |o: &str| match o {
        "equals" => tr("equals"),
        "starts" => tr("starts with"),
        _ => tr("contains"),
    };
    d.set_rules(model(
        list.iter()
            .map(|r| ImportRule {
                id: r.id as i32,
                field: field_label(&r.field).into(),
                op: op_label(&r.op).into(),
                pattern: r.pattern.clone().into(),
                category: cat_name(app, r.category_id).into(),
                rename: r.set_payee.clone().unwrap_or_default().into(),
            })
            .collect(),
    ));

    // Loaded file and preview
    with(|s| {
        let loaded = !s.text.is_empty();
        d.set_loaded(loaded);
        d.set_file_name(
            Path::new(&s.path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
                .into(),
        );
        d.set_format(s.format.clone().into());
        d.set_error(s.error.clone().into());
        let mapper = loaded && s.csv && (d.get_preset() == 6 || s.parsed.is_empty());
        d.set_show_mapper(mapper);
        if mapper {
            let (header, samples) = statement::csv_columns(&s.text);
            let width = samples
                .iter()
                .map(Vec::len)
                .chain([header.len()])
                .max()
                .unwrap_or(0);
            let header: Vec<String> = (0..width)
                .map(|i| match header.get(i).map(|h| h.trim_start_matches('#')) {
                    Some(h) if !h.is_empty() => h.to_string(),
                    _ => trf("Column {0}", &[&(i + 1)]),
                })
                .collect();
            d.set_columns(strings(
                std::iter::once("—".to_string()).chain(header.clone()),
            ));
            d.set_header(strings(header));
            d.set_samples(model(
                samples
                    .into_iter()
                    .map(|r| ImportSample { cells: strings(r) })
                    .collect(),
            ));
        }
        let rows: Vec<ImportRow> = s.rows.iter().map(|p| row_view(app, p)).collect();
        if let Some(m) = sync(d.get_rows(), rows) {
            d.set_rows(m);
        }
        let count = |f: fn(&Status) -> bool| s.rows.iter().filter(|p| f(&p.status)).count();
        d.set_summary(
            trf(
                "{0} rows · {1} new · {2} duplicates · {3} possible · {4} transfers",
                &[
                    &s.rows.len(),
                    &count(|st| *st == Status::New),
                    &count(|st| *st == Status::Duplicate),
                    &count(|st| matches!(st, Status::Possible(_))),
                    &count(|st| matches!(st, Status::Transfer(_))),
                ],
            )
            .into(),
        );
        let selected = s.rows.iter().filter(|p| p.selected).count();
        d.set_selected_count(selected as i32);
        d.set_import_label(trf("Import {0} postings", &[&selected]).into());
    });
    Ok(())
}
