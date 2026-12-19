//! Built-in MCP (Model Context Protocol) server: `hba mcp` speaks JSON-RPC 2.0 over stdio, so any
//! MCP client (Claude Desktop/Code, VS Code Copilot, Gemini CLI, Codex, Cursor…) can run it in the
//! background and read or fill the budget. It uses the same database as the GUI; the GUI notices
//! changes and refreshes itself.
//!
//! Hand-rolled instead of an SDK: the stdio transport is newline-delimited JSON and this server only
//! needs `initialize`, `ping`, `tools/list` and `tools/call`, so serde_json is enough.

use crate::err::{bail, error, Context, Result};
use crate::{benchmarks, budget, dates, db, ledger, money, recurring, reports};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::io::{BufRead, Write};

const PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

const INSTRUCTIONS: &str = "HbA is the user's home budget. Amounts are decimal strings in the user's \
currency (see get_overview), always positive: the category decides whether it is income or expense. \
Dates are YYYY-MM-DD. Call list_categories before adding data and use those category names. \
When importing statements, send all rows in one add_transactions call.";

/// Serves MCP over stdin/stdout until stdin closes. Nothing but protocol messages goes to stdout.
pub fn serve_stdio() -> Result<()> {
    let conn = db::open_default()?;
    recurring::post_due(&conn, dates::today())?;
    serve(&conn, std::io::stdin().lock(), std::io::stdout().lock())
}

pub fn serve(conn: &Connection, input: impl BufRead, mut output: impl Write) -> Result<()> {
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => handle(conn, &msg),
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

/// Returns the response, or None for notifications (messages without an id).
fn handle(conn: &Connection, msg: &Value) -> Option<Value> {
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
        "tools/list" => json!({ "tools": tools() }),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or("");
            if !tools().iter().any(|t| t["name"] == name) {
                return Some(error(id, -32602, &format!("unknown tool '{name}'")));
            }
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if name == "screenshot" {
                return Some(json!({ "jsonrpc": "2.0", "id": id, "result": screenshot(&args) }));
            }
            // Tool failures are results the model can read and correct, not protocol errors.
            match call(conn, name, &args) {
                Ok(v) => {
                    json!({ "content": [{ "type": "text", "text": v.to_string() }], "structuredContent": v, "isError": false })
                }
                Err(e) => {
                    json!({ "content": [{ "type": "text", "text": format!("{e:#}") }], "isError": true })
                }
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

fn tools() -> Vec<Value> {
    let amount =
        json!({ "type": ["string", "number"], "description": "Positive amount, e.g. \"1234.56\"" });
    let category = json!({ "type": ["string", "integer"], "description": "Category name (from list_categories) or id" });
    let date = |d: &str| json!({ "type": "string", "description": d });
    vec![
        tool("get_overview", "Income, expenses, balance and over-budget categories for a month, plus the currency.",
            json!({ "month": date("YYYY-MM, default: current month") }), &[], true),
        tool("list_categories", "All income and expense categories.", json!({}), &[], true),
        tool("list_transactions", "Ledger entries between two dates, newest first.",
            json!({ "from": date("YYYY-MM-DD"), "to": date("YYYY-MM-DD") }), &["from", "to"], true),
        tool("add_transactions", "Add one or more ledger entries (all or nothing). Use for receipts, bank statements, salaries.",
            json!({ "items": { "type": "array", "items": { "type": "object", "properties": {
                "date": date("YYYY-MM-DD, default today"), "amount": amount, "category": category,
                "note": { "type": "string" } }, "required": ["amount", "category"] } } }),
            &["items"], false),
        tool("delete_transaction", "Delete one ledger entry by id.", json!({ "id": { "type": "integer" } }), &["id"], false),
        tool("list_recurring", "Recurring bills and subscriptions with their next due date.", json!({}), &[], true),
        tool("add_recurring", "Add a recurring bill/subscription (rent, utilities, streaming…). Due occurrences up to today are posted to the ledger immediately.",
            json!({ "name": { "type": "string" }, "amount": amount, "category": category,
                "interval": { "type": "string", "enum": recurring::INTERVALS },
                "start_date": date("First due date YYYY-MM-DD") }),
            &["name", "amount", "category", "interval", "start_date"], false),
        tool("delete_recurring", "Stop a recurring payment by id (past ledger entries stay).",
            json!({ "id": { "type": "integer" } }), &["id"], false),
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
                "page": { "type": "string", "enum": ["dashboard", "ledger", "budget", "recurring", "benchmarks", "reports", "goals", "categories", "settings"] },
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
            let tx = conn.unchecked_transaction()?;
            let mut ids = Vec::new();
            for (i, item) in items.iter().enumerate() {
                let added = (|| {
                    let date = match item.get("date").and_then(Value::as_str) {
                        Some(d) => dates::parse(d)?,
                        None => dates::today(),
                    };
                    let amount = amount_arg(item.get("amount").context("'amount' is required")?)?;
                    let cat = category_id(&cats, item.get("category").context("'category' is required")?)?;
                    ledger::add(&tx, date, amount, cat, item.get("note").and_then(Value::as_str).unwrap_or(""))
                })();
                ids.push(added.with_context(|| format!("item {i}: nothing was saved"))?);
            }
            tx.commit()?;
            json!({ "added": ids.len(), "ids": ids })
        }
        "delete_transaction" => {
            let id = args.get("id").and_then(Value::as_i64).context("'id' is required")?;
            ledger::delete(conn, id)?;
            json!({ "deleted": id })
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
        let input: String = requests.iter().map(|r| format!("{r}\n")).collect();
        let mut out = Vec::new();
        serve(conn, input.as_bytes(), &mut out).unwrap();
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
}
