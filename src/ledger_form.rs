//! Ledger posting form extras: account (with foreign-currency amounts), payee, who paid, shared,
//! tax deduction, attachments, and turning a posting into a transfer.

use crate::{form_date, open_folder, reset_form, set_form_date, strings, App, AppWindow};
use hba::err::{ensure, Context, Result};
use hba::i18n::{tr, trf};
use hba::{accounts, attachments, currency, dates, db, household, ledger, money, tax};
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;

#[derive(Default)]
struct Form {
    /// (id, currency, name) of every account, in picker order ("" currency = the app's).
    accounts: Vec<(i64, String, String)>,
    members: Vec<i64>,
    /// Attachments of the posting being edited.
    stored: Vec<i64>,
    /// Files picked for a new posting, attached when it is added.
    pending: Vec<PathBuf>,
    /// Newest files in Downloads, offered as quick picks.
    quick: Vec<PathBuf>,
    /// (currency, date) without an NBP rate, so the live preview doesn't retry on every keystroke.
    no_rate: HashSet<(String, dates::Date)>,
}

thread_local! {
    static FORM: RefCell<Form> = RefCell::default();
}

/// Where the item that was at `index` of `old` is now in `new` (or `fallback`, if it is gone).
fn remap(old: &[i64], new: &[i64], index: i32, fallback: Option<i64>) -> Option<i32> {
    let id = usize::try_from(index)
        .ok()
        .and_then(|i| old.get(i).copied())
        .or(fallback)?;
    new.iter().position(|n| *n == id).map(|i| i as i32)
}

/// Fills the form's pickers and attachment list; keeps the chosen account and payer when the
/// lists change.
pub fn refresh(ui: &AppWindow, app: &App, today: dates::Date) -> Result<()> {
    let list = accounts::list(&app.conn, today)?;
    let members = household::list(&app.conn)?;
    let editing = i64::from(ui.get_editing_id());
    let stored = if editing >= 0 {
        attachments::list(&app.conn, editing)?
    } else {
        vec![]
    };
    let quick = recent_downloads();
    FORM.with(|f| {
        let mut f = f.borrow_mut();
        let old: Vec<i64> = f.accounts.iter().map(|a| a.0).collect();
        let new: Vec<i64> = list.iter().map(|a| a.id).collect();
        let index = remap(&old, &new, ui.get_form_account(), None)
            .or_else(|| remap(&[], &new, 0, Some(db::DEFAULT_ACCOUNT)))
            .unwrap_or(0);
        ui.set_form_account(index);
        let member_ids: Vec<i64> = members.iter().map(|m| m.id).collect();
        let paid_by = remap(&f.members, &member_ids, ui.get_form_paid_by() - 1, None);
        ui.set_form_paid_by(paid_by.map_or(0, |i| i + 1));

        f.accounts = list
            .iter()
            .map(|a| (a.id, a.currency.clone(), a.name.clone()))
            .collect();
        f.members = member_ids;
        f.stored = stored.iter().map(|a| a.id).collect();
        f.quick = quick;
        ui.set_account_names(strings(list.iter().map(|a| {
            if a.closed {
                trf("{0} (closed)", &[&a.name])
            } else {
                a.name.clone()
            }
        })));
        ui.set_account_currencies(strings(list.iter().map(|a| a.currency.clone())));
        ui.set_attachment_names(if editing >= 0 {
            strings(stored.iter().map(|a| a.file_name.clone()))
        } else {
            strings(f.pending.iter().map(|p| file_name(p)))
        });
        ui.set_quick_files(strings(f.quick.iter().map(|p| file_name(p))));
    });
    ui.set_member_names(strings(
        std::iter::once(tr("Nobody")).chain(members.iter().map(|m| m.name.clone())),
    ));
    ui.set_tax_names(strings(
        std::iter::once(tr("None")).chain(tax::TAGS.iter().map(|t| tr(t.label))),
    ));
    Ok(())
}

fn file_name(p: &std::path::Path) -> String {
    p.file_name().map_or_else(
        || p.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// The 5 newest files in the user's Downloads folder (unfinished downloads left out).
fn recent_downloads() -> Vec<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    let Some(Ok(dir)) = home.map(|h| std::fs::read_dir(PathBuf::from(h).join("Downloads"))) else {
        return vec![];
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = dir
        .flatten()
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            let path = e.path();
            let ext = path.extension().map(|x| x.to_string_lossy().to_lowercase());
            let partial = matches!(ext.as_deref(), Some("crdownload" | "part" | "tmp"));
            (meta.is_file() && !partial).then_some((meta.modified().ok()?, path))
        })
        .collect();
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    files.into_iter().take(5).map(|(_, p)| p).collect()
}

/// "10.00 EUR ≈ 42.51 PLN" while typing an amount on a foreign-currency account; "" otherwise.
pub fn fx_preview(app: &App, amount: &str, code: &str, y: i32, m: i32, d: i32) -> String {
    let Ok(minor) = money::parse(amount) else {
        return String::new();
    };
    if code.is_empty() || minor <= 0 {
        return String::new();
    }
    let date = form_date(y, m, d).unwrap_or_else(dates::today);
    let key = (code.to_string(), date);
    let known_missing = FORM.with(|f| f.borrow().no_rate.contains(&key));
    match (!known_missing)
        .then(|| currency::to_base(&app.conn, minor, code, date))
        .and_then(|r| r.ok())
    {
        Some(base) => format!("{} {code} ≈ {}", money::format(minor), app.money(base)),
        None => {
            FORM.with(|f| f.borrow_mut().no_rate.insert(key));
            tr("No exchange rate for this date yet: connect to the internet to save.")
        }
    }
}

/// Adds or updates the posting in the form.
pub fn save(ui: &AppWindow, a: &mut App) -> Result<String> {
    let date = form_date(ui.get_form_y(), ui.get_form_m(), ui.get_form_d())
        .context(tr("Choose a date."))?;
    let income = ui.get_form_kind() == 1;
    let category = a
        .cats
        .iter()
        .filter(|c| c.income == income)
        .nth(ui.get_form_cat() as usize)
        .context(tr("Choose a category."))?
        .id;
    let typed = money::parse(&ui.get_form_amount())?;
    let editing = i64::from(ui.get_editing_id());
    let old = a.ledger_entries.iter().find(|e| e.id == editing);
    let pick = |i: i32| usize::try_from(i).ok();
    let (account, code, paid_by, pending) = FORM.with(|f| {
        let f = f.borrow();
        let (id, code, _) = pick(ui.get_form_account())
            .and_then(|i| f.accounts.get(i))
            .cloned()
            .unwrap_or((db::DEFAULT_ACCOUNT, String::new(), String::new()));
        let paid_by = pick(ui.get_form_paid_by() - 1).and_then(|i| f.members.get(i).copied());
        (id, code, paid_by, f.pending.clone())
    });
    let (amount, orig) = if code.is_empty() {
        // Keep the original amount of a foreign posting (e.g. imported) whose amount wasn't changed.
        let orig = old
            .filter(|e| e.account_id == account && e.amount == typed)
            .and_then(|e| e.orig.clone());
        (typed, orig)
    } else {
        let base = currency::to_base(&a.conn, typed, &code, date)?;
        (base, Some((typed, code)))
    };
    let tax_tag = pick(ui.get_form_tax() - 1)
        .filter(|_| !income)
        .and_then(|i| tax::TAGS.get(i))
        .map(|t| t.key.to_string());
    let p = ledger::Posting {
        date,
        amount,
        category_id: category,
        note: ui.get_form_note().into(),
        account_id: account,
        payee: ui.get_form_payee().into(),
        import_id: None,
        paid_by,
        shared: ui.get_form_shared() && paid_by.is_some(),
        tax_tag,
        orig,
    };
    let msg = if editing >= 0 {
        ledger::update_posting(&a.conn, editing, &p)?;
        tr("Posting updated.")
    } else {
        let tx = a.conn.unchecked_transaction()?;
        let id = ledger::add_posting(&tx, &p)?.context("duplicate posting")?;
        if !pending.is_empty() {
            let dir = attachments::default_dir()?;
            for path in &pending {
                attachments::add(&tx, &dir, id, path)?;
            }
        }
        tx.commit()?;
        tr("Posting added.")
    };
    reset_form(ui);
    a.ledger_month = date;
    Ok(msg)
}

/// Loads posting `id` into the form for editing.
pub fn load(ui: &AppWindow, a: &App, id: i32) -> Result<String> {
    let e = a
        .ledger_entries
        .iter()
        .find(|e| e.id == i64::from(id))
        .context(tr("This posting no longer exists."))?;
    let cat_index = a
        .cats
        .iter()
        .filter(|c| c.income == e.income)
        .position(|c| c.id == e.category_id)
        .unwrap_or(0);
    ui.set_form_kind(i32::from(e.income));
    ui.set_form_cat(cat_index as i32);
    set_form_date(ui, dates::parse(&e.date)?);
    FORM.with(|f| {
        let mut f = f.borrow_mut();
        f.pending.clear();
        let index = f.accounts.iter().position(|x| x.0 == e.account_id);
        let code = index.map_or("", |i| f.accounts[i].1.as_str());
        let amount = match &e.orig {
            Some((v, c)) if c.eq_ignore_ascii_case(code) => *v,
            _ => e.amount,
        };
        ui.set_form_amount(money::format(amount).replace(' ', "").into());
        ui.set_form_account(index.unwrap_or(0) as i32);
        let other = f.accounts.iter().position(|x| x.0 != e.account_id);
        ui.set_convert_account(other.unwrap_or(0) as i32);
        let paid_by = e
            .paid_by
            .and_then(|p| f.members.iter().position(|m| *m == p));
        ui.set_form_paid_by(paid_by.map_or(0, |i| i as i32 + 1));
    });
    ui.set_form_payee(e.payee.clone().into());
    ui.set_form_note(e.note.clone().into());
    ui.set_form_shared(e.shared);
    let tag = e
        .tax_tag
        .as_deref()
        .and_then(|t| tax::TAGS.iter().position(|x| x.key == t));
    ui.set_form_tax(tag.map_or(0, |i| i as i32 + 1));
    ui.set_editing_id(id);
    Ok(String::new())
}

/// Forgets files picked for a posting that was never added.
pub fn clear_pending() {
    FORM.with(|f| f.borrow_mut().pending.clear());
}

/// Every field of an entry as a posting, e.g. to restore a deleted one.
pub fn posting_of(e: &ledger::Entry) -> Result<ledger::Posting> {
    Ok(ledger::Posting {
        date: dates::parse(&e.date)?,
        amount: e.amount,
        category_id: e.category_id,
        note: e.note.clone(),
        account_id: e.account_id,
        payee: e.payee.clone(),
        import_id: None,
        paid_by: e.paid_by,
        shared: e.shared,
        tax_tag: e.tax_tag.clone(),
        orig: e.orig.clone(),
    })
}

/// Attaches `path` to the posting being edited, or keeps it for the new posting.
pub fn attach(ui: &AppWindow, a: &App, path: &str) -> Result<String> {
    let path = PathBuf::from(path.trim().trim_matches('"'));
    ensure!(
        !path.as_os_str().is_empty(),
        tr("Paste the path of a file first.")
    );
    ensure!(path.is_file(), tr("File not found."));
    let editing = ui.get_editing_id();
    if editing >= 0 {
        attachments::add(&a.conn, &attachments::default_dir()?, editing.into(), &path)?;
    } else {
        FORM.with(|f| f.borrow_mut().pending.push(path));
    }
    ui.set_attach_path("".into());
    Ok(tr("File attached."))
}

pub fn attach_quick(ui: &AppWindow, a: &App, index: i32) -> Result<String> {
    let path = FORM.with(|f| f.borrow().quick.get(index as usize).cloned());
    let path = path.context(tr("File not found."))?;
    attach(ui, a, &path.to_string_lossy())
}

/// The file behind row `index` of the attachment list.
fn attachment_at(ui: &AppWindow, a: &App, index: i32) -> Result<(Option<i64>, PathBuf)> {
    let i = usize::try_from(index).ok();
    let (stored, pending) = FORM.with(|f| {
        let f = f.borrow();
        (
            i.and_then(|i| f.stored.get(i).copied()),
            i.and_then(|i| f.pending.get(i).cloned()),
        )
    });
    if ui.get_editing_id() >= 0 {
        let id = stored.context(tr("This attachment no longer exists."))?;
        Ok((
            Some(id),
            attachments::path_of(&a.conn, &attachments::default_dir()?, id)?,
        ))
    } else {
        Ok((
            None,
            pending.context(tr("This attachment no longer exists."))?,
        ))
    }
}

pub fn open(ui: &AppWindow, a: &App, index: i32) -> Result<String> {
    let (_, path) = attachment_at(ui, a, index)?;
    ensure!(path.is_file(), tr("File not found."));
    open_folder(&path)?;
    Ok(String::new())
}

pub fn remove(ui: &AppWindow, a: &App, index: i32) -> Result<String> {
    match attachment_at(ui, a, index)? {
        (Some(id), _) => attachments::delete(&a.conn, &attachments::default_dir()?, id)?,
        (None, _) => FORM.with(|f| {
            f.borrow_mut().pending.remove(index as usize);
        }),
    }
    Ok(tr("Attachment removed."))
}

/// Turns the posting being edited into a transfer with the account picked in the form.
pub fn convert(ui: &AppWindow, a: &App) -> Result<String> {
    let editing = ui.get_editing_id();
    ensure!(editing >= 0, tr("This posting no longer exists."));
    let other = FORM.with(|f| {
        usize::try_from(ui.get_convert_account())
            .ok()
            .and_then(|i| f.borrow().accounts.get(i).map(|x| x.0))
    });
    let other = other.context(tr("Choose an account."))?;
    accounts::posting_to_transfer(&a.conn, editing.into(), other)?;
    reset_form(ui);
    Ok(tr("Posting turned into a transfer."))
}

/// Account name per id, for the ledger rows (empty map with a single account: no need to show it).
pub fn account_names() -> std::collections::HashMap<i64, String> {
    FORM.with(|f| {
        let f = f.borrow();
        if f.accounts.len() < 2 {
            return Default::default();
        }
        f.accounts
            .iter()
            .map(|(id, _, name)| (*id, name.clone()))
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::remap;

    #[test]
    fn remap_follows_the_id() {
        assert_eq!(remap(&[1, 2, 3], &[1, 4, 2, 3], 1, None), Some(2));
        assert_eq!(
            remap(&[1, 2], &[1], 1, Some(1)),
            None,
            "gone, no fallback used"
        );
        assert_eq!(remap(&[], &[5, 1], 0, Some(1)), Some(1), "first fill");
        assert_eq!(remap(&[1, 2], &[1, 2], -1, None), None, "nothing picked");
    }
}
