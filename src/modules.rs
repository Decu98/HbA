//! Module registry. Each module is a Rust file in this crate plus a page in `ui/app.slint`;
//! adding one means: write the file, add an entry here, add its page. Users enable,
//! disable and reorder modules in Settings; a disabled module keeps its data.

use anyhow::Result;
use rusqlite::Connection;

pub struct ModuleInfo {
    pub id: &'static str,
    pub name: &'static str,
    /// The SAP area this module plays the role of, shown in the UI.
    pub sap: &'static str,
    pub description: &'static str,
}

pub const REGISTRY: &[ModuleInfo] = &[
    ModuleInfo {
        id: "ledger",
        name: "Ledger",
        sap: "FI",
        description: "Income and expense postings",
    },
    ModuleInfo {
        id: "budget",
        name: "Budget",
        sap: "CO",
        description: "Monthly cost plan per category vs actual",
    },
    ModuleInfo {
        id: "recurring",
        name: "Bills & subscriptions",
        sap: "Contracts",
        description: "Rent, utilities, subscriptions posted automatically when due",
    },
    ModuleInfo {
        id: "benchmarks",
        name: "Benchmarks",
        sap: "BI",
        description: "Your spending structure vs typical households",
    },
    ModuleInfo {
        id: "reports",
        name: "Reports",
        sap: "Reporting",
        description: "Built-in and custom reports, CSV export",
    },
];

pub fn info(id: &str) -> Option<&'static ModuleInfo> {
    REGISTRY.iter().find(|m| m.id == id)
}

/// Enabled module ids in the user's order. Unknown ids (from a newer/older build) are dropped.
pub fn enabled(conn: &Connection) -> Result<Vec<String>> {
    let ids: Vec<String> = match crate::db::get_setting(conn, "modules")? {
        Some(json) => serde_json::from_str(&json).unwrap_or_default(),
        None => REGISTRY.iter().map(|m| m.id.to_string()).collect(),
    };
    Ok(ids.into_iter().filter(|id| info(id).is_some()).collect())
}

pub fn set_enabled(conn: &Connection, ids: &[String]) -> Result<()> {
    crate::db::set_setting(conn, "modules", &serde_json::to_string(ids)?)
}

/// Full list for Settings: enabled modules first (in order), then disabled ones.
pub fn ordered_with_state(conn: &Connection) -> Result<Vec<(&'static ModuleInfo, bool)>> {
    let on = enabled(conn)?;
    let mut out: Vec<_> = on
        .iter()
        .filter_map(|id| info(id))
        .map(|m| (m, true))
        .collect();
    out.extend(
        REGISTRY
            .iter()
            .filter(|m| !on.iter().any(|id| id == m.id))
            .map(|m| (m, false)),
    );
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enable_disable_reorder() {
        let conn = crate::db::open_in_memory().unwrap();
        assert_eq!(enabled(&conn).unwrap().len(), REGISTRY.len());
        set_enabled(&conn, &["reports".into(), "ledger".into(), "bogus".into()]).unwrap();
        assert_eq!(enabled(&conn).unwrap(), vec!["reports", "ledger"]);
        let all = ordered_with_state(&conn).unwrap();
        assert_eq!(all.len(), REGISTRY.len());
        assert_eq!((all[0].0.id, all[0].1), ("reports", true));
        assert!(!all[2].1);
    }
}
