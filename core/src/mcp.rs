//! Built-in MCP (Model Context Protocol) server: `hba mcp` speaks JSON-RPC 2.0 over stdio, so any
//! MCP client (Claude Desktop/Code, VS Code Copilot, Gemini CLI, Codex, Cursor…) can run it in the
//! background and read or fill the budget. It uses the same database as the GUI; the GUI notices
//! changes and refreshes itself.
//!
//! Hand-rolled instead of an SDK: the stdio transport is newline-delimited JSON and this server only
//! needs `initialize`, `ping`, `tools/list` and `tools/call`, so serde_json is enough.

use crate::err::{bail, error, Context, Result};
use crate::i18n::tr;
use crate::{
    accounts, benchmarks, bonds, budget, currency, dates, db, forecast, goals, household, import,
    ledger, loans, money, recurring, reports, rules, statement, tax,
};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::io::{BufRead, Write};

const PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

const INSTRUCTIONS: &str = "HbA is the user's home budget. Amounts are decimal strings in the user's \
currency (see get_overview), always positive: the category decides whether it is income or expense. \
Dates are YYYY-MM-DD. Call list_categories (and list_accounts) before adding data and use those names. \
For a bank statement file use import_statement (preview first, then dry_run=false); for rows you read \
yourself send them all in one add_transactions call with an import_id each. Deletes need confirm=true.";

/// Serves MCP over stdin/stdout until stdin closes. Nothing but protocol messages goes to stdout.
pub fn serve_stdio() -> Result<()> {
    serve_stdio_with(false)
}

/// Like [`serve_stdio`]; with `read_only` (`hba mcp --read-only`) write tools are hidden and refused.
pub fn serve_stdio_with(read_only: bool) -> Result<()> {
    let conn = db::open_default()?;
    if !read_only {
        recurring::post_due(&conn, dates::today())?;
    }
    serve(
        &conn,
        std::io::stdin().lock(),
        std::io::stdout().lock(),
        read_only,
    )
}

pub fn serve(
    conn: &Connection,
    input: impl BufRead,
    mut output: impl Write,
    read_only: bool,
) -> Result<()> {
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => handle(conn, &msg, read_only),
            Err(e) => Some(error(Value::Null, -32700, &format!("parse error: {e}"))),
        };
        if let Some(response) = response {
            writeln!(output, "{response}")?;
            output.flush()?;
        }
    }
    Ok(())
}

fn error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// A tool that changes data. `import_statement` is a write only with `dry_run: false`, so it stays
/// listed in read-only mode for previews.
fn is_write(tool: &Value) -> bool {
    tool["annotations"]["readOnlyHint"] == false && tool["name"] != "import_statement"
}

fn text_result(text: String, is_error: bool) -> Value {
    json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
}

/// Returns the response, or None for notifications (messages without an id).
fn handle(conn: &Connection, msg: &Value, read_only: bool) -> Option<Value> {
    let id = msg.get("id")?.clone();
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    let result = match msg.get("method").and_then(Value::as_str).unwrap_or("") {
        "initialize" => {
            let asked = params["protocolVersion"].as_str().unwrap_or("");
            let version = PROTOCOL_VERSIONS
                .iter()
                .find(|v| **v == asked)
                .unwrap_or(&PROTOCOL_VERSIONS[0]);
            json!({
                "protocolVersion": version,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "hba", "title": "HbA - Home Budget Assistant", "version": crate::update::VERSION },
                "instructions": INSTRUCTIONS,
            })
        }
        "ping" => json!({}),
        "tools/list" => {
            let list: Vec<Value> = tools()
                .into_iter()
                .filter(|t| !read_only || !is_write(t))
                .collect();
            json!({ "tools": list })
        }
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or("");
            let Some(tool) = tools().into_iter().find(|t| t["name"] == name) else {
                return Some(error(id, -32602, &format!("unknown tool '{name}'")));
            };
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let commits = name == "import_statement" && args["dry_run"] == false;
            if read_only && (is_write(&tool) || commits) {
                return Some(json!({ "jsonrpc": "2.0", "id": id,
                    "result": text_result(tr("HbA is in read-only mode for AI assistants."), true) }));
            }
            if name == "screenshot" {
                return Some(json!({ "jsonrpc": "2.0", "id": id, "result": screenshot(&args) }));
            }
            // Tool failures are results the model can read and correct, not protocol errors.
            match call(conn, name, &args) {
                Ok(v) => {
                    json!({ "content": [{ "type": "text", "text": v.to_string() }], "structuredContent": v, "isError": false })
                }
                Err(e) => text_result(format!("{e:#}"), true),
            }
        }
        other => return Some(error(id, -32601, &format!("method not found: {other}"))),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

fn tool(
    name: &str,
    description: &str,
    properties: Value,
    required: &[&str],
    read_only: bool,
) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": { "type": "object", "properties": properties, "required": required },
        "annotations": { "readOnlyHint": read_only, "destructiveHint": name.starts_with("delete_") },
    })
}

/// Pages `hba screenshot --page` accepts (mirrors `screenshot::PAGES` in the app crate).
const PAGES: &[&str] = &[
    "dashboard",
    "ledger",
    "budget",
    "recurring",
    "benchmarks",
    "reports",
    "goals",
    "categories",
    "accounts",
    "import",
    "household",
    "forecast",
    "loans",
    "taxes",
    "settings",
];

fn tools() -> Vec<Value> {
    let amount =
        json!({ "type": ["string", "number"], "description": "Positive amount, e.g. \"1234.56\"" });
    let category = json!({ "type": ["string", "integer"], "description": "Category name (from list_categories) or id" });
    let account = json!({ "type": ["string", "integer"], "description": "Account name (from list_accounts) or id; default: the main account" });
    let member = json!({ "type": ["string", "integer"], "description": "Household member name (from household_balances) or id" });
    let confirm = json!({ "type": "boolean", "description": "Must be true to delete; without it you get a preview of what would be deleted" });
    let id = json!({ "type": "integer" });
    let date = |d: &str| json!({ "type": "string", "description": d });
    let tax_tags: Vec<&str> = tax::TAGS.iter().map(|t| t.key).collect();
    vec![
        tool("get_overview", "Income, expenses, balance and over-budget categories for a month, plus the currency.",
            json!({ "month": date("YYYY-MM, default: current month") }), &[], true),
        tool("list_categories", "All income and expense categories.", json!({}), &[], true),
        tool("list_transactions", "Ledger entries between two dates, newest first.",
            json!({ "from": date("YYYY-MM-DD"), "to": date("YYYY-MM-DD") }), &["from", "to"], true),
        tool("add_transactions", "Add one or more ledger entries (all or nothing; rows whose import_id is already on the account are skipped as duplicates). Use for receipts, salaries, bank statements typed in by hand.",
            json!({ "items": { "type": "array", "items": { "type": "object", "properties": {
                "date": date("YYYY-MM-DD, default today"), "amount": amount, "category": category,
                "note": { "type": "string" },
                "account": account,
                "payee": { "type": "string", "description": "Shop or counterparty" },
                "import_id": { "type": "string", "description": "Unique id of the source row (e.g. the bank's transaction id); a repeat on the same account is skipped" },
                "paid_by": member,
                "shared": { "type": "boolean", "description": "Shared household expense, split between members" },
                "tax_tag": { "type": "string", "enum": tax_tags, "description": "Tax deduction kind (see tax_summary)" },
                "currency": { "type": "string", "description": "ISO code when paid in a foreign currency, e.g. EUR; converted at the NBP rate of the date" },
                "original_amount": { "type": ["string", "number"], "description": "Amount in `currency` (default: `amount`)" } },
                "required": ["category"] } } }),
            &["items"], false),
        tool("delete_transaction", "Delete one ledger entry by id. Without confirm=true it only shows what would be deleted.",
            json!({ "id": id, "confirm": confirm }), &["id"], false),
        tool("list_accounts", "Accounts with balance (in the account's currency), balance in the app's currency, kind and owner.",
            json!({}), &[], true),
        tool("net_worth", "Net worth today: assets, liabilities, total, by account kind and by owner.", json!({}), &[], true),
        tool("add_transfer", "Move money between two of the user's accounts (not income or expense).",
            json!({ "from": account, "to": account, "amount": amount, "date": date("YYYY-MM-DD, default today"), "note": { "type": "string" } }),
            &["from", "to", "amount"], false),
        tool("import_statement", "Import a bank statement file (CSV, MT940, CAMT.053, OFX). dry_run=true (default) returns a preview: each row with status new/duplicate/possible (a hand-entered posting looks the same)/transfer and the suggested category. dry_run=false posts the new rows and returns a summary.",
            json!({ "path": { "type": "string", "description": "Absolute path to the statement file" }, "account": account,
                "dry_run": { "type": "boolean", "description": "Default true" } }),
            &["path"], false),
        tool("list_rules", "Auto-categorisation rules applied to imported rows, in order (first match wins).", json!({}), &[], true),
        tool("add_rule", "Add an auto-categorisation rule: when the payee or note matches, set the category and/or rename the payee.",
            json!({ "field": { "type": "string", "enum": rules::FIELDS, "description": "Default payee" },
                "op": { "type": "string", "enum": rules::OPS, "description": "Default contains" },
                "pattern": { "type": "string" }, "category": category,
                "set_payee": { "type": "string", "description": "Clean payee name to use" } }),
            &["pattern"], false),
        tool("household_balances", "Household members, who owes whom for shared expenses (positive = others owe them) and the fewest payments to settle up.",
            json!({}), &[], true),
        tool("add_member", "Add a household member who can pay for shared expenses.",
            json!({ "name": { "type": "string" }, "share": { "type": "integer", "minimum": 0, "description": "Weight when splitting shared costs (1 and 1 = 50/50, 6 and 4 = 60/40); default 1" } }),
            &["name"], false),
        tool("forecast", "Cash-flow forecast from recurring bills, installments and income: weekly balances, the lowest point and upcoming items.",
            json!({ "days": { "type": "integer", "minimum": 1, "maximum": 365, "description": "Default 30" }, "account": account }),
            &[], true),
        tool("list_loans", "Loans and mortgages: next installment, remaining principal, interest paid and left, end date.", json!({}), &[], true),
        tool("loan_schedule", "Full repayment schedule of one loan, including rate changes and overpayments.",
            json!({ "loan": { "type": ["string", "integer"], "description": "Loan name or id" } }), &["loan"], true),
        tool("tax_summary", "Polish tax reliefs for a year: spent, limit and deductible amount per deduction kind (tax_tag).",
            json!({ "year": { "type": "integer", "description": "Default: current year" } }), &[], true),
        tool("list_bonds", "Polish treasury bonds held: value, accrued interest, tax and net value if redeemed today.", json!({}), &[], true),
        tool("list_goals", "Savings goals and investments with target, saved amount and current value.", json!({}), &[], true),
        tool("add_goal", "Add a savings goal or investment.",
            json!({ "name": { "type": "string" }, "kind": { "type": "string", "enum": goals::KINDS, "description": "Default savings" },
                "target": amount, "target_date": date("YYYY-MM-DD, optional") }),
            &["name", "target"], false),
        tool("contribute_to_goal", "Put money towards a goal; post_to_ledger=true also records it as a savings expense.",
            json!({ "goal": { "type": ["string", "integer"], "description": "Goal name or id" }, "amount": amount,
                "date": date("YYYY-MM-DD, default today"), "note": { "type": "string" },
                "post_to_ledger": { "type": "boolean", "description": "Default false" } }),
            &["goal", "amount"], false),
        tool("list_recurring", "Recurring bills and subscriptions with their next due date.", json!({}), &[], true),
        tool("add_recurring", "Add a recurring bill/subscription (rent, utilities, streaming…). Due occurrences up to today are posted to the ledger immediately.",
            json!({ "name": { "type": "string" }, "amount": amount, "category": category,
                "interval": { "type": "string", "enum": recurring::INTERVALS },
                "start_date": date("First due date YYYY-MM-DD") }),
            &["name", "amount", "category", "interval", "start_date"], false),
        tool("delete_recurring", "Stop a recurring payment by id (past ledger entries stay). Without confirm=true it only shows what would be deleted.",
            json!({ "id": id, "confirm": confirm }), &["id"], false),
        tool("get_budget", "Monthly plan vs actual spending per expense category.",
            json!({ "month": date("YYYY-MM, default: current month") }), &[], true),
        tool("set_budget", "Set the monthly plan for an expense category (0 removes the plan).",
            json!({ "category": category, "amount": amount }), &["category", "amount"], false),
        tool("run_report", "Aggregate income and expenses over a period.",
            json!({ "from": date("YYYY-MM-DD"), "to": date("YYYY-MM-DD"),
                "kind": { "type": "string", "enum": ["all", "income", "expense"] },
                "group_by": { "type": "string", "enum": ["month", "category", "week", "day"] },
                "categories": { "type": "array", "items": category, "description": "Empty = all" } }),
            &["from", "to"], true),
        tool("compare_benchmarks", "User's spending structure over the last 12 months vs typical households (PL, US or EU statistics).",
            json!({ "region": { "type": "string", "enum": ["PL", "US", "EU"], "description": "Default: the region chosen in the app" } }),
            &[], true),
        tool("screenshot", "Render a page of the HbA app to a PNG and return it, to check the visual design: layout, alignment, text sizes, colours. Renders headless with the software renderer (no backdrop blur). sample=true uses generated demo data instead of the user's budget.",
            json!({
                "page": { "type": "string", "enum": PAGES },
                "theme": { "type": "string", "enum": ["dark", "light"] },
                "language": { "type": "string", "enum": ["en", "pl", "de", "es", "fr", "uk"] },
                "glass": { "type": "boolean" },
                "glass_strength": { "type": "integer", "minimum": 0, "maximum": 100 },
                "width": { "type": "integer", "minimum": 320, "maximum": 4000, "description": "Default 1320" },
                "height": { "type": "integer", "minimum": 240, "maximum": 4000, "description": "Default 860" },
                "scale": { "type": "number", "minimum": 0.5, "maximum": 4, "description": "Zoom (e.g. 2 to inspect text and alignment)" },
                "open": { "type": "string", "enum": ["date-picker"], "description": "Popup to show open" },
                "sample": { "type": "boolean", "description": "Use demo data (default true)" },
            }),
            &[], true),
    ]
}

/// Runs `hba screenshot` in a child process (a process can host only one Slint platform) and
/// returns the PNG as MCP image content. Only whitelisted, typed arguments are forwarded.
fn screenshot(args: &Value) -> Value {
    let run = || -> Result<Vec<u8>> {
        let out = std::env::temp_dir().join(format!(
            "hba-shot-{}-{}.png",
            std::process::id(),
            crate::dates::today()
        ));
        let mut cmd = std::process::Command::new(std::env::current_exe()?);
        cmd.arg("screenshot").arg("--out").arg(&out);
        for key in ["page", "theme", "open"] {
            if let Some(v) = args.get(key).and_then(Value::as_str) {
                cmd.arg(format!("--{key}")).arg(v);
            }
        }
        if let Some(v) = args.get("language").and_then(Value::as_str) {
            cmd.arg("--lang").arg(v);
        }
        if let Some(v) = args.get("glass").and_then(Value::as_bool) {
            cmd.arg("--glass").arg(if v { "on" } else { "off" });
        }
        if let Some(v) = args.get("glass_strength").and_then(Value::as_u64) {
            cmd.arg("--strength").arg(v.to_string());
        }
        let w = args.get("width").and_then(Value::as_u64).unwrap_or(1320);
        let h = args.get("height").and_then(Value::as_u64).unwrap_or(860);
        cmd.arg("--size").arg(format!("{w}x{h}"));
        if let Some(v) = args.get("scale").and_then(Value::as_f64) {
            cmd.arg("--scale").arg(v.to_string());
        }
        if args.get("sample").and_then(Value::as_bool).unwrap_or(true) {
            cmd.arg("--sample");
        }
        let output = cmd.output()?;
        if !output.status.success() {
            bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
        }
        let png = std::fs::read(&out)?;
        let _ = std::fs::remove_file(&out);
        Ok(png)
    };
    match run() {
        Ok(png) => {
            json!({ "content": [
                { "type": "image", "mimeType": "image/png", "data": crate::codec::base64(&png) },
                { "type": "text", "text": "Rendered with the software renderer: glass is translucent but not blurred (the app uses Skia blur when available)." },
            ], "isError": false })
        }
        Err(e) => {
            json!({ "content": [{ "type": "text", "text": format!("{e:#}") }], "isError": true })
        }
    }
}

fn amount_arg(v: &Value) -> Result<i64> {
    match v {
        Value::String(s) => money::parse(s),
        Value::Number(n) => money::parse(&n.to_string()),
        _ => bail!("amount must be a string or number"),
    }
}

fn str_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .with_context(|| format!("'{key}' is required"))
}

fn month_arg(args: &Value) -> Result<crate::dates::Date> {
    match args.get("month").and_then(Value::as_str) {
        Some(m) => dates::parse(&format!("{m}-01")),
        None => Ok(dates::today()),
    }
}

fn category_id(cats: &[db::Category], v: &Value) -> Result<i64> {
    let found = match v {
        Value::Number(n) => cats.iter().find(|c| Some(c.id) == n.as_i64()),
        Value::String(s) => cats
            .iter()
            .find(|c| c.path.eq_ignore_ascii_case(s.trim()))
            .or_else(|| cats.iter().find(|c| c.name.eq_ignore_ascii_case(s.trim()))),
        _ => None,
    };
    found.map(|c| c.id).ok_or_else(|| {
        let names: Vec<_> = cats.iter().map(|c| c.path.as_str()).collect();
        error!("unknown category {v}; valid: {}", names.join(", "))
    })
}

fn fmt(minor: i64) -> String {
    money::format(minor).replace(' ', "")
}

/// Basis points as a percentage, e.g. 725 -> "7.25".
fn pct(bp: i64) -> String {
    format!("{}.{:02}", bp / 100, (bp % 100).abs())
}

fn date_or_today(v: Option<&Value>) -> Result<dates::Date> {
    match v.and_then(Value::as_str) {
        Some(d) => dates::parse(d),
        None => Ok(dates::today()),
    }
}

/// Finds `v` (an id or a case-insensitive name) among `(id, name)` pairs.
fn pick_id(what: &str, items: &[(i64, String)], v: &Value) -> Result<i64> {
    let found = match v {
        Value::Number(n) => items.iter().find(|i| Some(i.0) == n.as_i64()),
        Value::String(s) => items.iter().find(|i| i.1.eq_ignore_ascii_case(s.trim())),
        _ => None,
    };
    found.map(|i| i.0).ok_or_else(|| {
        let names: Vec<_> = items.iter().map(|i| i.1.as_str()).collect();
        error!("unknown {what} {v}; valid: {}", names.join(", "))
    })
}

fn account_arg(conn: &Connection, v: Option<&Value>) -> Result<i64> {
    let Some(v) = v else {
        return Ok(db::DEFAULT_ACCOUNT);
    };
    let list: Vec<_> = accounts::list(conn, dates::today())?
        .into_iter()
        .map(|a| (a.id, a.name))
        .collect();
    pick_id("account", &list, v)
}

fn member_names(conn: &Connection) -> Result<Vec<(i64, String)>> {
    Ok(household::list(conn)?
        .into_iter()
        .map(|m| (m.id, m.name))
        .collect())
}

fn name_of(names: &[(i64, String)], id: Option<i64>) -> Value {
    json!(id.and_then(|id| names.iter().find(|n| n.0 == id).map(|n| n.1.clone())))
}

/// Parses a statement file into rows.
/// shortcut: minimal generic CSV (header with Date and Amount, optional Payee/Description/Id; comma
/// or semicolon, no quoting) until the parsers land: then call
/// `statement::parse(bytes, statement::Preset::Auto)` here instead.
fn parse_statement(bytes: &[u8]) -> Result<Vec<statement::Row>> {
    let text = String::from_utf8_lossy(bytes);
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let header = lines.next().context("the file is empty")?;
    let sep = if header.contains(';') { ';' } else { ',' };
    let cols: Vec<String> = header
        .split(sep)
        .map(|c| c.trim().to_ascii_lowercase())
        .collect();
    let col = |names: &[&str]| cols.iter().position(|c| names.contains(&c.as_str()));
    let date = col(&["date"]).context("unrecognised file format: no Date column")?;
    let amount = col(&["amount"]).context("unrecognised file format: no Amount column")?;
    let (payee, description, bank_id) = (
        col(&["payee"]),
        col(&["description", "title"]),
        col(&["id"]),
    );
    lines
        .map(|line| {
            let f: Vec<&str> = line.split(sep).map(str::trim).collect();
            let get = |i: Option<usize>| i.and_then(|i| f.get(i)).copied().unwrap_or("");
            let raw = get(Some(amount));
            let minor = money::parse(raw.trim_start_matches('-'))?;
            Ok(statement::Row {
                date: dates::parse(get(Some(date)))?,
                amount: if raw.starts_with('-') { -minor } else { minor },
                payee: get(payee).into(),
                description: get(description).into(),
                bank_id: Some(get(bank_id)).filter(|s| !s.is_empty()).map(Into::into),
                balance: None,
                currency: None,
            })
        })
        .collect()
}

/// The answer to a delete without `"confirm": true`: what would go, and nothing deleted.
fn delete_preview(what: Value) -> Value {
    json!({ "deleted": false, "would_delete": what,
        "message": tr("Nothing was deleted. Call again with \"confirm\": true to delete.") })
}

fn call(conn: &Connection, name: &str, args: &Value) -> Result<Value> {
    let cats = db::categories(conn)?;
    Ok(match name {
        "get_overview" => {
            let (from, to) = dates::month_bounds(month_arg(args)?);
            let (income, expense) = ledger::totals(conn, from, to)?;
            let over: Vec<_> = budget::plan_vs_actual(conn, from)?
                .into_iter()
                .filter(|l| l.planned > 0 && l.actual > l.planned)
                .map(|l| json!({ "category": l.category, "planned": fmt(l.planned), "actual": fmt(l.actual) }))
                .collect();
            json!({
                "from": dates::fmt(from), "to": dates::fmt(to),
                "currency": db::get_setting(conn, "currency")?.unwrap_or_else(|| "PLN".into()),
                "income": fmt(income), "expense": fmt(expense), "balance": fmt(income - expense),
                "over_budget": over,
            })
        }
        "list_categories" => json!(cats
            .iter()
            .map(|c| json!({ "id": c.id, "name": c.name, "path": c.path, "parent_id": c.parent_id, "kind": if c.income { "income" } else { "expense" }, "group": c.group }))
            .collect::<Vec<_>>()),
        "list_transactions" => {
            let entries = ledger::list(conn, dates::parse(str_arg(args, "from")?)?, dates::parse(str_arg(args, "to")?)?)?;
            json!(entries
                .iter()
                .map(|e| json!({ "id": e.id, "date": e.date, "amount": fmt(e.amount), "category": e.category,
                    "kind": if e.income { "income" } else { "expense" }, "note": e.note, "balance_after": fmt(e.balance) }))
                .collect::<Vec<_>>())
        }
        "add_transactions" => {
            let items = args.get("items").and_then(Value::as_array).context("'items' must be an array")?;
            let members = member_names(conn)?;
            let tx = conn.unchecked_transaction()?;
            let (mut ids, mut skipped) = (Vec::new(), Vec::new());
            for (i, item) in items.iter().enumerate() {
                let added = (|| {
                    let date = date_or_today(item.get("date"))?;
                    let text = |k: &str| item.get(k).and_then(Value::as_str).unwrap_or("");
                    let (amount, orig) = match item.get("currency").and_then(Value::as_str) {
                        Some(code) if !currency::is_base(&tx, code)? => {
                            let native = amount_arg(item.get("original_amount").or(item.get("amount"))
                                .context("'original_amount' is required with 'currency'")?)?;
                            (currency::to_base(&tx, native, code, date)?, Some((native, code.trim().to_ascii_uppercase())))
                        }
                        _ => (amount_arg(item.get("amount").context("'amount' is required")?)?, None),
                    };
                    let tax_tag = item.get("tax_tag").and_then(Value::as_str).map(String::from);
                    crate::ensure!(tax_tag.as_deref().is_none_or(|k| tax::TAGS.iter().any(|t| t.key == k)),
                        "unknown tax_tag; valid: {:?}", tax::TAGS.iter().map(|t| t.key).collect::<Vec<_>>());
                    let posting = ledger::Posting {
                        account_id: account_arg(&tx, item.get("account"))?,
                        payee: text("payee").into(),
                        import_id: item.get("import_id").and_then(Value::as_str).map(String::from),
                        paid_by: item.get("paid_by").map(|v| pick_id("member", &members, v)).transpose()?,
                        shared: item.get("shared").and_then(Value::as_bool).unwrap_or(false),
                        tax_tag,
                        orig,
                        ..ledger::Posting::new(date, amount, category_id(&cats, item.get("category").context("'category' is required")?)?, text("note"))
                    };
                    ledger::add_posting(&tx, &posting)
                })();
                match added.with_context(|| format!("item {i}: nothing was saved"))? {
                    Some(id) => ids.push(id),
                    None => skipped.push(i),
                }
            }
            tx.commit()?;
            json!({ "added": ids.len(), "ids": ids, "skipped_duplicates": skipped })
        }
        "delete_transaction" => {
            let id = args.get("id").and_then(Value::as_i64).context("'id' is required")?;
            if args["confirm"] != true {
                let what = conn.query_row(
                    &format!("SELECT t.date, t.amount, t.note, t.payee, {} FROM transactions t
                         JOIN categories c ON c.id = t.category_id LEFT JOIN categories p ON p.id = c.parent_id
                         WHERE t.id = ?1", db::PATH_SQL),
                    [id],
                    |r| Ok(json!({ "id": id, "date": r.get::<_, String>(0)?, "amount": fmt(r.get(1)?),
                        "note": r.get::<_, String>(2)?, "payee": r.get::<_, String>(3)?, "category": r.get::<_, String>(4)? })),
                ).with_context(|| format!("no transaction with id {id}"))?;
                return Ok(delete_preview(what));
            }
            ledger::delete(conn, id)?;
            json!({ "deleted": id })
        }
        "list_accounts" => {
            let members = member_names(conn)?;
            let base = currency::base(conn)?;
            json!(accounts::list(conn, dates::today())?
                .iter()
                .map(|a| json!({ "id": a.id, "name": a.name, "kind": a.kind,
                    "currency": if a.currency.is_empty() { &base } else { &a.currency },
                    "balance": fmt(a.balance), "base_balance": a.base_balance.map(fmt),
                    "owner": name_of(&members, a.owner_id), "closed": a.closed }))
                .collect::<Vec<_>>())
        }
        "net_worth" => {
            let members = member_names(conn)?;
            let nw = accounts::net_worth(conn, dates::today())?;
            json!({
                "currency": currency::base(conn)?,
                "assets": fmt(nw.assets), "liabilities": fmt(nw.liabilities), "total": fmt(nw.total),
                "by_kind": nw.by_kind.iter().map(|(k, v)| json!({ "kind": k, "balance": fmt(*v) })).collect::<Vec<_>>(),
                "by_owner": nw.by_owner.iter().map(|(o, v)| json!({ "owner": name_of(&members, *o), "balance": fmt(*v) })).collect::<Vec<_>>(),
                "unconverted_accounts": nw.unconverted,
            })
        }
        "add_transfer" => {
            let from = account_arg(conn, Some(args.get("from").context("'from' is required")?))?;
            let to = account_arg(conn, Some(args.get("to").context("'to' is required")?))?;
            let amount = amount_arg(args.get("amount").context("'amount' is required")?)?;
            let note = args.get("note").and_then(Value::as_str).unwrap_or("");
            json!({ "id": accounts::add_transfer(conn, date_or_today(args.get("date"))?, from, to, amount, note)? })
        }
        "import_statement" => {
            let path = str_arg(args, "path")?;
            let account = account_arg(conn, args.get("account"))?;
            let bytes = std::fs::read(path).with_context(|| format!("cannot read {path}"))?;
            let rows = import::preview(conn, account, parse_statement(&bytes)?)?;
            if args["dry_run"] == false {
                let s = import::commit(conn, account, &rows, None, None)?;
                json!({ "added": s.added, "skipped_duplicates": s.skipped_duplicates,
                    "not_imported": rows.iter().filter(|r| !r.selected).count() })
            } else {
                let path_of = |id: Option<i64>| id.and_then(|id| cats.iter().find(|c| c.id == id)).map(|c| c.path.clone());
                json!({ "dry_run": true, "rows": rows.iter().map(|r| {
                    let (status, matches) = match r.status {
                        import::Status::New => ("new", None),
                        import::Status::Duplicate => ("duplicate", None),
                        import::Status::Possible(id) => ("possible", Some(id)),
                        import::Status::Transfer(id) => ("transfer", Some(id)),
                    };
                    json!({ "date": dates::fmt(r.row.date), "amount": fmt(r.row.amount), "payee": r.payee,
                        "description": r.row.description, "status": status, "matches_transaction": matches,
                        "category": path_of(r.category_id), "will_import": r.selected })
                }).collect::<Vec<_>>() })
            }
        }
        "list_rules" => json!(rules::list(conn)?
            .iter()
            .map(|r| json!({ "id": r.id, "field": r.field, "op": r.op, "pattern": r.pattern,
                "category": r.category_id.and_then(|id| cats.iter().find(|c| c.id == id)).map(|c| &c.path),
                "set_payee": r.set_payee }))
            .collect::<Vec<_>>()),
        "add_rule" => {
            let rule = rules::Rule {
                id: 0,
                position: 0,
                field: args.get("field").and_then(Value::as_str).unwrap_or("payee").into(),
                op: args.get("op").and_then(Value::as_str).unwrap_or("contains").into(),
                pattern: str_arg(args, "pattern")?.into(),
                category_id: args.get("category").map(|v| category_id(&cats, v)).transpose()?,
                set_payee: args.get("set_payee").and_then(Value::as_str).map(String::from),
            };
            json!({ "id": rules::add(conn, &rule)? })
        }
        "household_balances" => {
            let members = household::list(conn)?;
            let names = member_names(conn)?;
            let balances = household::balances(conn)?;
            json!({
                "members": members.iter().map(|m| json!({ "id": m.id, "name": m.name, "share": m.share,
                    "balance": fmt(balances.iter().find(|b| b.0 == m.id).map_or(0, |b| b.1)) })).collect::<Vec<_>>(),
                "settle_up": household::settle_up_plan(&balances).iter().map(|(from, to, amount)|
                    json!({ "from": name_of(&names, Some(*from)), "to": name_of(&names, Some(*to)), "amount": fmt(*amount) })).collect::<Vec<_>>(),
            })
        }
        "add_member" => {
            let share = args.get("share").and_then(Value::as_i64).unwrap_or(1);
            json!({ "id": household::add(conn, str_arg(args, "name")?, share)? })
        }
        "forecast" => {
            let days = args.get("days").and_then(Value::as_u64).unwrap_or(30).clamp(1, 365) as u32;
            let account = args.get("account").map(|v| account_arg(conn, Some(v))).transpose()?;
            let projected = forecast::project(conn, dates::today(), days, account)?;
            json!({
                "start_balance": projected.first().map(|d| fmt(d.balance)),
                "end_balance": projected.last().map(|d| fmt(d.balance)),
                "lowest": forecast::lowest(&projected).map(|(d, b)| json!({ "date": dates::fmt(d), "balance": fmt(b) })),
                "weeks": projected.chunks(7).map(|w| json!({ "from": dates::fmt(w[0].date),
                    "end_balance": fmt(w[w.len() - 1].balance),
                    "min_balance": fmt(w.iter().map(|d| d.balance).min().unwrap_or(0)) })).collect::<Vec<_>>(),
                "upcoming": projected.iter().flat_map(|d| d.items.iter().map(move |i| json!({ "date": dates::fmt(d.date),
                    "name": i.name, "amount": fmt(i.amount), "kind": format!("{:?}", i.kind).to_lowercase() }))).collect::<Vec<_>>(),
            })
        }
        "list_loans" => {
            let today = dates::today();
            let mut out = Vec::new();
            for l in loans::list(conn)? {
                let s = loans::summary(conn, l.id, today)?;
                out.push(json!({ "id": l.id, "name": l.name, "kind": l.kind.as_str(), "principal": fmt(l.principal),
                    "rate_pct": pct(l.rate_bp), "start_date": dates::fmt(l.start_date), "months": l.months,
                    "next_date": s.next_date.map(dates::fmt), "next_installment": fmt(s.next_installment),
                    "remaining_principal": fmt(s.remaining_principal), "paid_so_far": fmt(s.paid_so_far),
                    "interest_total": fmt(s.interest_total), "interest_remaining": fmt(s.interest_remaining),
                    "end_date": dates::fmt(s.end_date), "months_left": s.months_left }));
            }
            json!(out)
        }
        "loan_schedule" => {
            let list: Vec<_> = loans::list(conn)?.into_iter().map(|l| (l.id, l.name)).collect();
            let loan = loans::get(conn, pick_id("loan", &list, args.get("loan").context("'loan' is required")?)?)?;
            let lines = loans::schedule(&loan, &loans::rate_changes(conn, loan.id)?, &loans::overpayments(conn, loan.id)?);
            json!(lines.iter().map(|l| json!({ "n": l.n, "date": dates::fmt(l.date), "installment": fmt(l.installment),
                "interest": fmt(l.interest), "capital": fmt(l.capital), "overpayment": fmt(l.overpayment),
                "remaining": fmt(l.remaining), "rate_pct": pct(l.rate_bp) })).collect::<Vec<_>>())
        }
        "tax_summary" => {
            let year = match args.get("year").and_then(Value::as_i64) {
                Some(y) => i32::try_from(y)?,
                None => dates::today().year(),
            };
            json!({ "year": year, "reliefs": tax::summary(conn, year, None)?.iter().map(|t| json!({
                "tax_tag": t.tag, "label": tax::TAGS.iter().find(|x| x.key == t.tag).map(|x| x.label),
                "spent": fmt(t.spent), "limit": t.limit.map(fmt), "deductible": fmt(t.deductible),
                "limit_estimated": t.estimated, "postings": t.postings })).collect::<Vec<_>>() })
        }
        "list_bonds" => {
            let today = dates::today();
            let valuation = |v: &bonds::Valuation| json!({ "gross_value": fmt(v.gross_value), "interest_paid_out": fmt(v.interest_paid_out),
                "accrued": fmt(v.accrued), "tax": fmt(v.tax_belka), "net_value_if_redeemed_now": fmt(v.net_value_if_redeemed_now),
                "early_redemption_fee": fmt(v.early_redemption_fee), "estimated": v.estimated });
            let mut lots = Vec::new();
            for b in bonds::list(conn)? {
                lots.push(json!({ "id": b.id, "series": b.series, "buy_date": dates::fmt(b.buy_date), "units": b.units,
                    "value": valuation(&bonds::value(conn, &b, today)?) }));
            }
            json!({ "bonds": lots, "total": valuation(&bonds::total(conn, today)?) })
        }
        "list_goals" => json!(goals::list(conn)?
            .iter()
            .map(|g| json!({ "id": g.id, "name": g.name, "kind": g.kind, "target": fmt(g.target),
                "target_date": g.target_date.map(dates::fmt), "saved": fmt(g.saved), "value": fmt(g.value()),
                "wrapper": g.wrapper }))
            .collect::<Vec<_>>()),
        "add_goal" => {
            let target = amount_arg(args.get("target").context("'target' is required")?)?;
            let target_date = args.get("target_date").and_then(Value::as_str).map(dates::parse).transpose()?;
            let kind = args.get("kind").and_then(Value::as_str).unwrap_or("savings");
            json!({ "id": goals::add(conn, str_arg(args, "name")?, kind, target, target_date)? })
        }
        "contribute_to_goal" => {
            let list: Vec<_> = goals::list(conn)?.into_iter().map(|g| (g.id, g.name)).collect();
            let goal = pick_id("goal", &list, args.get("goal").context("'goal' is required")?)?;
            let amount = amount_arg(args.get("amount").context("'amount' is required")?)?;
            let date = date_or_today(args.get("date"))?;
            let warning = goals::limit_warning(conn, goal, date.year(), amount)?;
            let note = args.get("note").and_then(Value::as_str).unwrap_or("");
            let post = args.get("post_to_ledger").and_then(Value::as_bool).unwrap_or(false);
            json!({ "id": goals::contribute(conn, goal, date, amount, note, post)?, "warning": warning })
        }
        "list_recurring" => json!(recurring::list(conn)?
            .iter()
            .map(|r| json!({ "id": r.id, "name": r.name, "amount": fmt(r.amount), "category": r.category,
                "interval": r.interval, "next_due": dates::fmt(r.next_due) }))
            .collect::<Vec<_>>()),
        "add_recurring" => {
            let cat = category_id(&cats, args.get("category").context("'category' is required")?)?;
            let amount = amount_arg(args.get("amount").context("'amount' is required")?)?;
            let start = dates::parse(str_arg(args, "start_date")?)?;
            let interval = str_arg(args, "interval")?;
            crate::ensure!(recurring::INTERVALS.contains(&interval), "interval must be one of {:?}", recurring::INTERVALS);
            recurring::add(conn, str_arg(args, "name")?, amount, cat, interval, start)?;
            let posted = recurring::post_due(conn, dates::today())?;
            json!({ "added": true, "posted_now": posted })
        }
        "delete_recurring" => {
            let id = args.get("id").and_then(Value::as_i64).context("'id' is required")?;
            if args["confirm"] != true {
                let r = recurring::list_all(conn, true)?.into_iter().find(|r| r.id == id)
                    .with_context(|| format!("no recurring payment with id {id}"))?;
                return Ok(delete_preview(json!({ "id": id, "name": r.name, "amount": fmt(r.amount), "category": r.category, "interval": r.interval })));
            }
            recurring::delete(conn, id)?;
            json!({ "deleted": id })
        }
        "get_budget" => json!(budget::plan_vs_actual(conn, month_arg(args)?)?
            .iter()
            .map(|l| json!({ "category": l.category, "planned": fmt(l.planned), "actual": fmt(l.actual) }))
            .collect::<Vec<_>>()),
        "set_budget" => {
            let cat = category_id(&cats, args.get("category").context("'category' is required")?)?;
            crate::ensure!(cats.iter().any(|c| c.id == cat && !c.income), "budgets are for expense categories");
            let amount = amount_arg(args.get("amount").context("'amount' is required")?)?;
            budget::set_plan(conn, cat, amount)?;
            json!({ "saved": true })
        }
        "run_report" => {
            let kind = match args.get("kind").and_then(Value::as_str).unwrap_or("all") {
                "all" => reports::Kind::All,
                "income" => reports::Kind::Income,
                "expense" => reports::Kind::Expense,
                other => bail!("unknown kind '{other}'"),
            };
            let group_by = match args.get("group_by").and_then(Value::as_str).unwrap_or("month") {
                "month" => reports::GroupBy::Month,
                "category" => reports::GroupBy::Category,
                "week" => reports::GroupBy::Week,
                "day" => reports::GroupBy::Day,
                other => bail!("unknown group_by '{other}'"),
            };
            let category_ids = match args.get("categories").and_then(Value::as_array) {
                Some(list) => list.iter().map(|v| category_id(&cats, v)).collect::<Result<_>>()?,
                None => vec![],
            };
            let spec = reports::Spec { from: str_arg(args, "from")?.into(), to: str_arg(args, "to")?.into(), kind, category_ids, group_by };
            json!(reports::run(conn, &spec)?
                .iter()
                .map(|r| json!({ "group": r.key, "income": fmt(r.income), "expense": fmt(r.expense), "net": fmt(r.income - r.expense) }))
                .collect::<Vec<_>>())
        }
        "compare_benchmarks" => {
            let code = match args.get("region").and_then(Value::as_str) {
                Some(c) => c.to_string(),
                None => db::get_setting(conn, "region")?.unwrap_or_else(|| "PL".into()),
            };
            let regions = benchmarks::regions();
            let region = regions.get(&code).with_context(|| format!("unknown region '{code}'"))?;
            let (from, to) = benchmarks::window(dates::today());
            let rows = benchmarks::compare(conn, region, from, to)?;
            json!({
                "region": region.name, "source": region.source, "year": region.year, "note": region.note,
                "groups": rows.iter().map(|r| json!({ "group": r.label, "user_pct": (r.user_pct * 10.0).round() / 10.0, "typical_pct": r.bench_pct })).collect::<Vec<_>>(),
            })
        }
        _ => unreachable!("checked against tools()"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(conn: &Connection, requests: &[Value]) -> Vec<Value> {
        session_with(conn, requests, false)
    }

    fn session_with(conn: &Connection, requests: &[Value], read_only: bool) -> Vec<Value> {
        let input: String = requests.iter().map(|r| format!("{r}\n")).collect();
        let mut out = Vec::new();
        serve(conn, input.as_bytes(), &mut out, read_only).unwrap();
        String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn call_req(id: i64, name: &str, args: Value) -> Value {
        json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": name, "arguments": args } })
    }

    #[test]
    fn handshake_and_tools() {
        let conn = db::open_in_memory().unwrap();
        let out = session(
            &conn,
            &[
                json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } } }),
                json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
                json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
                json!({ "jsonrpc": "2.0", "id": 3, "method": "nope" }),
            ],
        );
        assert_eq!(out.len(), 3, "notifications get no response");
        assert_eq!(out[0]["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(
            out[1]["result"]["tools"].as_array().unwrap().len(),
            tools().len()
        );
        assert_eq!(out[2]["error"]["code"], -32601);
    }

    #[test]
    fn add_is_atomic_and_visible() {
        let conn = db::open_in_memory().unwrap();
        let out = session(
            &conn,
            &[
                call_req(
                    1,
                    "add_transactions",
                    json!({ "items": [
                { "date": "2026-05-01", "amount": "5000", "category": "salary" },
                { "date": "2026-05-02", "amount": 120.5, "category": "Food & groceries", "note": "Lidl" } ] }),
                ),
                call_req(
                    2,
                    "add_transactions",
                    json!({ "items": [
                { "date": "2026-05-03", "amount": "10", "category": "Food & groceries" },
                { "date": "2026-05-03", "amount": "10", "category": "No such" } ] }),
                ),
                call_req(3, "get_overview", json!({ "month": "2026-05" })),
                call_req(
                    4,
                    "run_report",
                    json!({ "from": "2026-05-01", "to": "2026-05-31", "group_by": "category", "kind": "expense" }),
                ),
            ],
        );
        assert_eq!(out[0]["result"]["structuredContent"]["added"], 2);
        assert_eq!(out[1]["result"]["isError"], true);
        let overview = &out[2]["result"]["structuredContent"];
        assert_eq!(
            (overview["income"].as_str(), overview["expense"].as_str()),
            (Some("5000.00"), Some("120.50"))
        );
        assert_eq!(
            out[3]["result"]["structuredContent"][0]["expense"],
            "120.50"
        );
    }

    #[test]
    fn recurring_and_budget() {
        let conn = db::open_in_memory().unwrap();
        let out = session(
            &conn,
            &[
                call_req(
                    1,
                    "add_recurring",
                    json!({ "name": "Rent", "amount": "2000", "category": "Rent / mortgage", "interval": "monthly", "start_date": "2026-01-10" }),
                ),
                call_req(
                    2,
                    "set_budget",
                    json!({ "category": "Food & groceries", "amount": "1500" }),
                ),
                call_req(
                    3,
                    "set_budget",
                    json!({ "category": "Salary", "amount": "1" }),
                ),
                call_req(4, "list_recurring", json!({})),
            ],
        );
        assert!(
            out[0]["result"]["structuredContent"]["posted_now"]
                .as_u64()
                .unwrap()
                >= 1
        );
        assert_eq!(out[1]["result"]["isError"], false);
        assert_eq!(out[2]["result"]["isError"], true);
        assert_eq!(out[3]["result"]["structuredContent"][0]["name"], "Rent");
    }

    fn ok(resp: &Value) -> &Value {
        assert_eq!(resp["result"]["isError"], false, "{resp}");
        &resp["result"]["structuredContent"]
    }

    #[test]
    fn accounts_transfers_and_extended_postings() {
        let conn = db::open_in_memory().unwrap();
        let savings = accounts::add(&conn, "Savings", "savings", 0, None).unwrap();
        currency::store(&conn, "EUR", &[(dates::ymd(2026, 5, 1), 4_250_000)]).unwrap();
        let out = session(
            &conn,
            &[
                call_req(1, "add_member", json!({ "name": "Ala" })),
                call_req(2, "add_member", json!({ "name": "Bob", "share": 1 })),
                call_req(
                    3,
                    "add_transactions",
                    json!({ "items": [
                    { "date": "2026-05-01", "amount": "100", "category": "Food & groceries", "payee": "Lidl",
                      "import_id": "b1", "paid_by": "ala", "shared": true },
                    { "date": "2026-05-01", "original_amount": "10", "currency": "eur", "category": "Food & groceries",
                      "account": "Savings", "tax_tag": "internet" } ] }),
                ),
                call_req(
                    4,
                    "add_transactions",
                    json!({ "items": [
                    { "date": "2026-05-01", "amount": "100", "category": "Food & groceries", "import_id": "b1" } ] }),
                ),
                call_req(
                    5,
                    "add_transactions",
                    json!({ "items": [
                    { "amount": "1", "category": "Food & groceries", "tax_tag": "nope" } ] }),
                ),
                call_req(
                    6,
                    "add_transfer",
                    json!({ "from": "Main account", "to": savings, "amount": "50", "date": "2026-05-02" }),
                ),
                call_req(7, "list_accounts", json!({})),
                call_req(8, "net_worth", json!({})),
                call_req(9, "household_balances", json!({})),
                call_req(10, "tax_summary", json!({ "year": 2026 })),
            ],
        );
        assert_eq!(ok(&out[2])["added"], 2);
        let dup = ok(&out[3]);
        assert_eq!(
            (dup["added"].as_i64(), dup["skipped_duplicates"][0].as_i64()),
            (Some(0), Some(0))
        );
        assert_eq!(out[4]["result"]["isError"], true);
        let accts = ok(&out[6]);
        // Main: -100 - 50. Savings: +50 - 10; balances count a foreign posting in its original
        // amount (meant for accounts held in that currency).
        assert_eq!(accts[0]["balance"], "-150.00");
        assert_eq!(accts[1]["balance"], "40.00");
        assert_eq!(ok(&out[7])["total"], "-110.00");
        let hh = ok(&out[8]);
        assert_eq!(hh["members"][0]["balance"], "50.00");
        assert_eq!(
            hh["settle_up"][0],
            json!({ "from": "Bob", "to": "Ala", "amount": "50.00" })
        );
        let internet = ok(&out[9])["reliefs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["tax_tag"] == "internet")
            .unwrap()
            .clone();
        assert_eq!(internet["spent"], "42.50");
    }

    #[test]
    fn rules_goals_loans_forecast_bonds() {
        let conn = db::open_in_memory().unwrap();
        loans::add(
            &conn,
            "Car",
            12_000_00,
            0,
            dates::ymd(2026, 1, 1),
            12,
            loans::Kind::Annuity,
        )
        .unwrap();
        let out = session(
            &conn,
            &[
                call_req(
                    1,
                    "add_rule",
                    json!({ "pattern": "lidl", "category": "Food & groceries", "set_payee": "Lidl" }),
                ),
                call_req(2, "list_rules", json!({})),
                call_req(
                    3,
                    "add_goal",
                    json!({ "name": "GPU", "target": "3000", "kind": "purchase" }),
                ),
                call_req(
                    4,
                    "contribute_to_goal",
                    json!({ "goal": "gpu", "amount": "500", "date": "2026-05-01" }),
                ),
                call_req(5, "list_goals", json!({})),
                call_req(6, "list_loans", json!({})),
                call_req(7, "loan_schedule", json!({ "loan": "Car" })),
                call_req(8, "forecast", json!({ "days": 14 })),
                call_req(9, "list_bonds", json!({})),
            ],
        );
        ok(&out[0]);
        assert_eq!(ok(&out[1])[0]["category"], "Food & groceries");
        ok(&out[2]);
        ok(&out[3]);
        assert_eq!(ok(&out[4])[0]["saved"], "500.00");
        assert_eq!(ok(&out[5])[0]["rate_pct"], "0.00");
        let schedule = ok(&out[6]).as_array().unwrap();
        assert_eq!(
            (schedule.len(), &schedule[0]["installment"]),
            (12, &json!("1000.00"))
        );
        assert_eq!(
            ok(&out[7])["weeks"].as_array().unwrap().len(),
            3,
            "15 days in 7-day chunks"
        );
        assert_eq!(ok(&out[8])["bonds"], json!([]));
    }

    #[test]
    fn read_only_hides_and_refuses_writes() {
        let conn = db::open_in_memory().unwrap();
        let out = session_with(
            &conn,
            &[
                json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
                call_req(2, "add_member", json!({ "name": "Ala" })),
                call_req(
                    3,
                    "import_statement",
                    json!({ "path": "x.csv", "dry_run": false }),
                ),
                call_req(4, "list_accounts", json!({})),
            ],
            true,
        );
        let names: Vec<_> = out[0]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"list_accounts") && names.contains(&"import_statement"));
        assert!(!names
            .iter()
            .any(|n| n.starts_with("add_") || n.starts_with("delete_") || *n == "set_budget"));
        for r in &out[1..3] {
            assert_eq!(r["result"]["isError"], true);
            assert_eq!(
                r["result"]["content"][0]["text"],
                "HbA is in read-only mode for AI assistants."
            );
        }
        ok(&out[3]);
        assert!(household::list(&conn).unwrap().is_empty());
    }

    #[test]
    fn delete_needs_confirm() {
        let conn = db::open_in_memory().unwrap();
        let food = db::categories(&conn)
            .unwrap()
            .into_iter()
            .find(|c| c.name == "Food & groceries")
            .unwrap()
            .id;
        let id = ledger::add(&conn, dates::ymd(2026, 5, 1), 1234, food, "Lidl").unwrap();
        let out = session(
            &conn,
            &[
                call_req(1, "delete_transaction", json!({ "id": id })),
                call_req(
                    2,
                    "list_transactions",
                    json!({ "from": "2026-05-01", "to": "2026-05-01" }),
                ),
                call_req(
                    3,
                    "delete_transaction",
                    json!({ "id": id, "confirm": true }),
                ),
                call_req(
                    4,
                    "list_transactions",
                    json!({ "from": "2026-05-01", "to": "2026-05-01" }),
                ),
            ],
        );
        let preview = ok(&out[0]);
        assert_eq!(
            (
                preview["deleted"].as_bool(),
                preview["would_delete"]["amount"].as_str()
            ),
            (Some(false), Some("12.34"))
        );
        assert_eq!(ok(&out[1]).as_array().unwrap().len(), 1);
        assert_eq!(ok(&out[2])["deleted"], id);
        assert_eq!(ok(&out[3]), &json!([]));
    }

    #[test]
    fn import_dry_run_then_commit() {
        let conn = db::open_in_memory().unwrap();
        let file = std::env::temp_dir().join(format!("hba-mcp-import-{}.csv", std::process::id()));
        std::fs::write(
            &file,
            "Date,Description,Amount\n2026-03-01,Coffee,-4.50\n2026-03-02,Salary,5000\n",
        )
        .unwrap();
        let path = file.to_str().unwrap();
        let out = session(
            &conn,
            &[
                call_req(1, "import_statement", json!({ "path": path })),
                call_req(
                    2,
                    "list_transactions",
                    json!({ "from": "2026-03-01", "to": "2026-03-31" }),
                ),
                call_req(
                    3,
                    "import_statement",
                    json!({ "path": path, "dry_run": false }),
                ),
                call_req(4, "import_statement", json!({ "path": path })),
            ],
        );
        std::fs::remove_file(&file).unwrap();
        let rows = ok(&out[0])["rows"].as_array().unwrap().clone();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r["status"] == "new"));
        assert_eq!(rows[0]["amount"], "-4.50");
        assert_eq!(ok(&out[1]), &json!([]), "a dry run saves nothing");
        assert_eq!(ok(&out[2])["added"], 2);
        assert!(ok(&out[3])["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["status"] == "duplicate"));
    }
}
