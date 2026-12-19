//! Module registry. Each module is a Rust file in this crate plus a page in `ui/app.slint`;
//! adding one means: write the file, add an entry here, add its page. Users enable,
//! disable and reorder modules in Settings; a disabled module keeps its data.

use crate::err::Result;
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
    ModuleInfo {
        id: "goals",
        name: "Goals & investments",
        sap: "PS",
        description: "Saving targets and investments with progress tracking",
    },
    ModuleInfo {
        id: "categories",
        name: "Categories",
        sap: "MD",
        description: "Your own categories and subcategories",
    },
    ModuleInfo {
        id: "accounts",
        name: "Accounts",
        sap: "FI-BL",
        description: "Bank, cash and card accounts, transfers and net worth",
    },
    ModuleInfo {
        id: "import",
        name: "Import",
        sap: "LSMW",
        description: "Import bank statements (CSV, MT940, CAMT.053) with rules",
    },
    ModuleInfo {
        id: "household",
        name: "Household",
        sap: "SHARE",
        description: "Shared budget: who paid, splits and settling up",
    },
    ModuleInfo {
        id: "forecast",
        name: "Cash-flow forecast",
        sap: "CM",
        description: "Projected balance and a bills calendar",
    },
    ModuleInfo {
        id: "loans",
        name: "Loans & mortgages",
        sap: "CML",
        description: "Loan schedules, rate changes and overpayments",
    },
    ModuleInfo {
        id: "taxes",
        name: "Taxes",
        sap: "FI-TX",
        description: "PIT deductions, IKE/IKZE limits and treasury bonds",
    },
];

pub fn info(id: &str) -> Option<&'static ModuleInfo> {
    REGISTRY.iter().find(|m| m.id == id)
}

/// Enabled module ids in the user's order. Unknown ids (from a newer/older build) are dropped.
/// Modules added in an update are switched on once (appended), so users actually see them;
/// `modules_known` remembers which ones the user has already been offered.
pub fn enabled(conn: &Connection) -> Result<Vec<String>> {
    let Some(json) = crate::db::get_setting(conn, "modules")? else {
        return Ok(REGISTRY.iter().map(|m| m.id.to_string()).collect());
    };
    let mut ids: Vec<String> = serde_json::from_str(&json).unwrap_or_default();
    ids.retain(|id| info(id).is_some());
    let known: Vec<String> = match crate::db::get_setting(conn, "modules_known")? {
        Some(k) => serde_json::from_str(&k).unwrap_or_default(),
        // Before `modules_known` existed, the original five modules were the ones on offer.
        None => ["ledger", "budget", "recurring", "benchmarks", "reports"]
            .map(String::from)
            .to_vec(),
    };
    let new: Vec<String> = REGISTRY
        .iter()
        .map(|m| m.id.to_string())
        .filter(|id| !known.contains(id))
        .collect();
    if !new.is_empty() {
        ids.extend(
            new.iter()
                .filter(|id| !ids.contains(id))
                .cloned()
                .collect::<Vec<_>>(),
        );
        set_enabled(conn, &ids)?;
    }
    Ok(ids)
}

/// Saves the user's choice and marks every current module as offered.
pub fn set_enabled(conn: &Connection, ids: &[String]) -> Result<()> {
    let all: Vec<&str> = REGISTRY.iter().map(|m| m.id).collect();
    crate::db::set_setting(conn, "modules_known", &serde_json::to_string(&all)?)?;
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

    #[test]
    fn modules_added_by_an_update_are_switched_on_once() {
        let conn = crate::db::open_in_memory().unwrap();
        // A user from before goals/categories existed, who had turned Benchmarks off.
        crate::db::set_setting(
            &conn,
            "modules",
            r#"["ledger","budget","recurring","reports"]"#,
        )
        .unwrap();
        let ids = enabled(&conn).unwrap();
        assert_eq!(
            ids,
            vec![
                "ledger",
                "budget",
                "recurring",
                "reports",
                "goals",
                "categories",
                "accounts",
                "import",
                "household",
                "forecast",
                "loans",
                "taxes"
            ]
        );
        // Turning a new module off sticks.
        set_enabled(&conn, &["ledger".to_string(), "goals".to_string()]).unwrap();
        assert_eq!(enabled(&conn).unwrap(), vec!["ledger", "goals"]);
    }
}
