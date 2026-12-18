//! Translations. English text is the key (gettext style), so a missing entry falls back to English.
//! Catalogs are `assets/i18n/<code>.toml` files of `"English" = "Translation"` pairs, embedded in
//! the binary. The tests check that every catalog covers every string the app uses.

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
    ("pl", include_str!("../assets/i18n/pl.toml")),
    ("de", include_str!("../assets/i18n/de.toml")),
    ("es", include_str!("../assets/i18n/es.toml")),
    ("fr", include_str!("../assets/i18n/fr.toml")),
    ("uk", include_str!("../assets/i18n/uk.toml")),
];

static ACTIVE: LazyLock<RwLock<(&'static str, HashMap<String, String>)>> =
    LazyLock::new(|| RwLock::new(("en", HashMap::new())));

fn catalog(code: &str) -> HashMap<String, String> {
    CATALOGS
        .iter()
        .find(|(c, _)| *c == code)
        .map(|(_, text)| {
            toml::from_str(text).expect("embedded catalog is valid (checked by tests)")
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
    let locale = sys_locale::get_locale().unwrap_or_default().to_lowercase();
    LANGUAGES
        .iter()
        .map(|(c, _)| *c)
        .find(|c| locale.starts_with(c))
        .unwrap_or("en")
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
pub fn day_month(d: time::Date) -> String {
    let i = d.month() as usize - 1;
    let month = ACTIVE
        .read()
        .expect("i18n lock")
        .1
        .get(MONTHS_IN_DATE[i])
        .cloned()
        .unwrap_or_else(|| tr(MONTHS[i]));
    let weekday = tr(WEEKDAYS[d.weekday().number_days_from_monday() as usize]);
    trf("{0}, {1} {2}", &[&weekday, &d.day(), &month])
}

pub fn month_year(d: time::Date) -> String {
    format!("{} {}", tr(MONTHS[d.month() as usize - 1]), d.year())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// Literal keys passed to `marker` in `source`, e.g. `tr("…")` or `I18n.t("…")`.
    fn literal_keys(source: &str, marker: &str, out: &mut BTreeSet<String>) {
        for part in source.split(marker).skip(1) {
            // rustfmt may put the literal on the next line: `tr(\n    "…")`.
            if let Some(rest) = part.trim_start().strip_prefix('"') {
                if let Some(end) = rest.find('"') {
                    out.insert(rest[..end].to_string());
                }
            }
        }
    }

    /// Every string the app translates: literals in the UI and Rust code plus data-driven labels.
    fn used_keys() -> BTreeSet<String> {
        let mut keys = BTreeSet::new();
        literal_keys(include_str!("../ui/app.slint"), "I18n.t(", &mut keys);
        for src in [
            include_str!("main.rs"),
            include_str!("money.rs"),
            include_str!("dates.rs"),
            include_str!("ledger.rs"),
            include_str!("budget.rs"),
            include_str!("recurring.rs"),
            include_str!("reports.rs"),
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
        keys.extend(crate::benchmarks::GROUPS.iter().map(|(_, l)| l.to_string()));
        for r in crate::benchmarks::regions().values() {
            keys.extend([r.name.clone(), r.note.clone()]);
        }
        keys.extend(
            crate::reports::builtin(time::macros::date!(2026 - 01 - 15))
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
            day_month(time::macros::date!(2026 - 12 - 16)),
            "Środa, 16 grudnia"
        );
        assert_eq!(tr("no such key"), "no such key");
        assert_eq!(set_language("xx"), "en");
        assert_eq!(trf("Exported to {0}", &[&"a.csv"]), "Exported to a.csv");
    }
}
