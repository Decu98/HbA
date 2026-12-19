//! Translations. English text is the key (gettext style), so a missing entry falls back to English.
//! Catalogs are `assets/i18n/<code>.json` files: flat objects of `"English": "Translation"` pairs
//! (placeholders `{0}`, `{1}`…), embedded in the binary. The tests check that every catalog covers every string the app uses.

use std::collections::HashMap;
use std::sync::{LazyLock, RwLock};

/// (code, native name). English first: it is the fallback.
pub const LANGUAGES: &[(&str, &str)] = &[
    ("en", "English"),
    ("pl", "Polski"),
    ("de", "Deutsch"),
    ("es", "Español"),
    ("fr", "Français"),
    ("uk", "Українська"),
];

const CATALOGS: &[(&str, &str)] = &[
    ("pl", include_str!("../assets/i18n/pl.json")),
    ("de", include_str!("../assets/i18n/de.json")),
    ("es", include_str!("../assets/i18n/es.json")),
    ("fr", include_str!("../assets/i18n/fr.json")),
    ("uk", include_str!("../assets/i18n/uk.json")),
];

static ACTIVE: LazyLock<RwLock<(&'static str, HashMap<String, String>)>> =
    LazyLock::new(|| RwLock::new(("en", HashMap::new())));

fn catalog(code: &str) -> HashMap<String, String> {
    CATALOGS
        .iter()
        .find(|(c, _)| *c == code)
        .map(|(_, text)| {
            serde_json::from_str(text).expect("embedded catalog is valid (checked by tests)")
        })
        .unwrap_or_default()
}

/// Switches the language; unknown codes fall back to English. Returns the code in use.
pub fn set_language(code: &str) -> &'static str {
    let code = LANGUAGES
        .iter()
        .map(|(c, _)| *c)
        .find(|c| *c == code)
        .unwrap_or("en");
    *ACTIVE.write().expect("i18n lock") = (code, catalog(code));
    code
}

pub fn language() -> &'static str {
    ACTIVE.read().expect("i18n lock").0
}

/// The system UI language if we have a catalog for it, else English.
pub fn system_language() -> &'static str {
    language_for(&system_locale().unwrap_or_default())
}

/// Catalog code for a locale tag such as "pl-PL", "pl_PL.UTF-8" or "de_DE@euro".
/// Prefix matching on the lowercased tag is enough: "_", "." and "@" only follow the language.
fn language_for(locale: &str) -> &'static str {
    let locale = locale.to_lowercase();
    LANGUAGES
        .iter()
        .map(|(c, _)| *c)
        .find(|c| locale.starts_with(c))
        .unwrap_or("en")
}

#[cfg(windows)]
fn system_locale() -> Option<String> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetUserDefaultLocaleName(name: *mut u16, len: i32) -> i32;
    }
    let mut buf = [0u16; 85]; // LOCALE_NAME_MAX_LENGTH
                              // SAFETY: `buf` is valid for writes of the 85 u16 we pass as its length.
    let n = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    (n > 1).then(|| String::from_utf16_lossy(&buf[..n as usize - 1]))
}

#[cfg(not(windows))]
fn system_locale() -> Option<String> {
    let env = ["LC_ALL", "LC_MESSAGES", "LANGUAGE", "LANG"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|v| !matches!(v.as_str(), "" | "C" | "POSIX"));
    #[cfg(target_os = "macos")]
    // GUI apps usually get no LANG, so ask the system.
    let env = env.or_else(|| {
        let out = std::process::Command::new("defaults")
            .args(["read", "-g", "AppleLocale"])
            .output()
            .ok()?;
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string()).filter(|s| !s.is_empty())
    });
    env
}

pub fn tr(key: &str) -> String {
    ACTIVE
        .read()
        .expect("i18n lock")
        .1
        .get(key)
        .cloned()
        .unwrap_or_else(|| key.to_string())
}

/// Translates `key` and fills `{0}`, `{1}`… with `args`.
pub fn trf(key: &str, args: &[&dyn std::fmt::Display]) -> String {
    args.iter().enumerate().fold(tr(key), |s, (i, a)| {
        s.replace(&format!("{{{i}}}"), &a.to_string())
    })
}

/// Translates each part of a `Parent › Child` category path (built-in names are translation keys,
/// custom names pass through unchanged).
pub fn tr_path(path: &str) -> String {
    path.split(crate::db::PATH_SEPARATOR)
        .map(tr)
        .collect::<Vec<_>>()
        .join(crate::db::PATH_SEPARATOR)
}

pub const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

pub const WEEKDAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

/// Month names as used inside a date ("16 grudnia", "16 de diciembre"), which differ from the
/// standalone names in many languages. Without a translation the standalone name is used.
pub const MONTHS_IN_DATE: [&str; 12] = [
    "date:January",
    "date:February",
    "date:March",
    "date:April",
    "date:May",
    "date:June",
    "date:July",
    "date:August",
    "date:September",
    "date:October",
    "date:November",
    "date:December",
];

/// `Friday, 18 December` in the active language's word order and grammar.
pub fn day_month(d: crate::dates::Date) -> String {
    let i = d.month() as usize - 1;
    let month = ACTIVE
        .read()
        .expect("i18n lock")
        .1
        .get(MONTHS_IN_DATE[i])
        .cloned()
        .unwrap_or_else(|| tr(MONTHS[i]));
    let weekday = tr(WEEKDAYS[d.weekday_from_monday() as usize]);
    trf("{0}, {1} {2}", &[&weekday, &d.day(), &month])
}

/// `April 2027` with the month in its in-date form (Polish `kwietnia 2027`), for phrases like "by …".
pub fn month_year_in_date(d: crate::dates::Date) -> String {
    let i = usize::from(d.month()) - 1;
    let month = ACTIVE
        .read()
        .expect("i18n lock")
        .1
        .get(MONTHS_IN_DATE[i])
        .cloned()
        .unwrap_or_else(|| tr(MONTHS[i]));
    format!("{month} {}", d.year())
}

pub fn month_year(d: crate::dates::Date) -> String {
    format!("{} {}", tr(MONTHS[d.month() as usize - 1]), d.year())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn language_for_matches_locale_tags() {
        for (tag, want) in [
            ("pl-PL", "pl"),
            ("pl_PL.UTF-8", "pl"),
            ("de_DE@euro", "de"),
            ("uk-UA", "uk"),
            ("UK", "uk"),
            ("en-US", "en"),
            ("C", "en"),
            ("", "en"),
            ("zh-CN", "en"),
        ] {
            assert_eq!(language_for(tag), want, "{tag}");
        }
        let _ = system_locale(); // must not panic; value depends on the machine
    }

    /// Literal keys passed to `marker` in `source`, e.g. `tr("…")` or `I18n.t("…")`.
    fn literal_keys(source: &str, marker: &str, out: &mut BTreeSet<String>) {
        for (at, _) in source.match_indices(marker) {
            // Whole calls only: `push_str("…")` must not count as `tr("…")`.
            let before = source[..at].chars().next_back();
            if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                continue;
            }
            let part = &source[at + marker.len()..];
            // rustfmt may put the literal on the next line: `tr(\n    "…")`.
            if let Some(rest) = part.trim_start().strip_prefix('"') {
                // Skip escaped quotes: the runtime key is the unescaped string.
                let mut end = None;
                let mut esc = false;
                for (i, c) in rest.char_indices() {
                    match c {
                        _ if esc => esc = false,
                        '\\' => esc = true,
                        '"' => {
                            end = Some(i);
                            break;
                        }
                        _ => {}
                    }
                }
                if let Some(end) = end {
                    out.insert(rest[..end].replace("\\\"", "\""));
                }
            }
        }
    }

    /// Every string the app translates: literals in the UI and Rust code plus data-driven labels.
    fn used_keys() -> BTreeSet<String> {
        let mut keys = BTreeSet::new();
        for ui in [
            include_str!("../../ui/app.slint"),
            include_str!("../../ui/common.slint"),
            include_str!("../../ui/pages/accounts.slint"),
            include_str!("../../ui/pages/import.slint"),
            include_str!("../../ui/pages/household.slint"),
            include_str!("../../ui/pages/forecast.slint"),
            include_str!("../../ui/pages/loans.slint"),
            include_str!("../../ui/pages/taxes.slint"),
        ] {
            literal_keys(ui, "I18n.t(", &mut keys);
        }
        for src in [
            include_str!("../../src/main.rs"),
            include_str!("money.rs"),
            include_str!("dates.rs"),
            include_str!("ledger.rs"),
            include_str!("budget.rs"),
            include_str!("recurring.rs"),
            include_str!("reports.rs"),
            include_str!("goals.rs"),
            include_str!("categories.rs"),
            include_str!("../../src/ledger_form.rs"),
            include_str!("../../src/pages/accounts.rs"),
            include_str!("../../src/pages/import.rs"),
            include_str!("../../src/pages/household.rs"),
            include_str!("../../src/pages/forecast.rs"),
            include_str!("../../src/pages/loans.rs"),
            include_str!("../../src/pages/taxes.rs"),
            include_str!("accounts.rs"),
            include_str!("attachments.rs"),
            include_str!("bonds.rs"),
            include_str!("currency.rs"),
            include_str!("forecast.rs"),
            include_str!("household.rs"),
            include_str!("import.rs"),
            include_str!("loans.rs"),
            include_str!("mcp.rs"),
            include_str!("rules.rs"),
            include_str!("statement.rs"),
            include_str!("statement/csv.rs"),
            include_str!("statement/mt940.rs"),
            include_str!("statement/text.rs"),
            include_str!("statement/xml.rs"),
            include_str!("tax.rs"),
        ] {
            literal_keys(src, "tr(", &mut keys);
            literal_keys(src, "trf(", &mut keys);
        }
        keys.extend(MONTHS.iter().map(|s| s.to_string()));
        keys.extend(WEEKDAYS.iter().map(|s| s.to_string()));
        keys.extend(MONTHS_IN_DATE.iter().map(|s| s.to_string()));
        keys.insert("{0}, {1} {2}".to_string());
        keys.extend(crate::recurring::INTERVALS.iter().map(|s| s.to_string()));
        for m in crate::modules::REGISTRY {
            keys.extend([m.name, m.sap, m.description].map(String::from));
        }
        keys.extend(crate::tax::TAGS.iter().map(|t| t.label.to_string()));
        keys.extend(crate::benchmarks::GROUPS.iter().map(|(_, l)| l.to_string()));
        for r in crate::benchmarks::regions().values() {
            keys.extend([r.name.clone(), r.note.clone()]);
        }
        keys.extend(
            crate::reports::builtin(crate::dates::ymd(2026, 1, 15))
                .iter()
                .map(|(n, _)| n.to_string()),
        );
        let conn = crate::db::open_in_memory().unwrap();
        keys.extend(
            crate::db::categories(&conn)
                .unwrap()
                .into_iter()
                .map(|c| c.name),
        );
        keys
    }

    #[test]
    fn every_catalog_is_complete_and_has_no_stale_keys() {
        let used = used_keys();
        for (code, _) in CATALOGS {
            let cat = catalog(code);
            let have: BTreeSet<String> = cat.keys().cloned().collect();
            let missing: Vec<_> = used.difference(&have).collect();
            let stale: Vec<_> = have.difference(&used).collect();
            assert!(
                missing.is_empty() && stale.is_empty(),
                "{code}: missing {missing:#?}\nstale {stale:#?}"
            );
            for (k, v) in &cat {
                for i in 0..4 {
                    let p = format!("{{{i}}}");
                    assert_eq!(
                        k.contains(&p),
                        v.contains(&p),
                        "{code}: placeholder {p} in '{k}'"
                    );
                }
            }
        }
    }

    #[test]
    fn switching_and_fallback() {
        assert_eq!(set_language("pl"), "pl");
        assert_ne!(tr("Dashboard"), "Dashboard");
        assert_eq!(
            day_month(crate::dates::ymd(2026, 12, 16)),
            "Środa, 16 grudnia"
        );
        assert_eq!(tr("no such key"), "no such key");
        assert_eq!(set_language("xx"), "en");
        assert_eq!(trf("Exported to {0}", &[&"a.csv"]), "Exported to a.csv");
    }
}
