# HbA - Home Budget Assistant

A modular desktop app for your home budget, built like an "SAP for the household". It is written in Rust with a [Slint](https://slint.dev) UI (Material style, light and dark) and runs on Windows, macOS and Linux.

| Module | SAP role | What it does |
|---|---|---|
| Dashboard | Overview | Income, expenses, balance and savings rate for the month; spending by category; bills due soon |
| Ledger | FI | Income and expense postings. Entries are grouped by day with live search and All/Expenses/Income filters. The entry panel has a calendar date picker and Today/Yesterday shortcuts. Each amount shows the running balance after it. Click a row to edit it; deleting can be undone |
| Budget | CO | Monthly plan per category vs actual for any month, with Planned / Spent / Left totals. Plans are set in a side panel that suggests your 3-month average |
| Bills & subscriptions | Contracts | Rent, utilities, phone, streaming… posted to the ledger automatically when due. Shows monthly and yearly fixed costs, in 4 days due labels, and editable schedules |
| Benchmarks | BI | Your spending structure compared with typical households in Poland (GUS 2024), the US (BLS 2025) or the EU (Eurostat 2025) |
| Reports | Reporting | Standard reports plus custom ones (date range, income/expense, categories, grouped by day, week, month or category). Save them, export to CSV |

You can turn modules on and off and reorder them in **Settings → Modules**. A module you turn off keeps its data.

**Languages:** English, Polski, Deutsch, Español, Français, Українська. The app follows the system language on first start; change it under **Settings → Language**. Translations live in `core/assets/i18n/<code>.json` as `"English": "Translation"` pairs. `cargo test -p hba-core` fails if any catalog misses a string used in the UI or code, or still contains one that's no longer used. To add a language, copy `pl.json`, translate it, and register it in `i18n::LANGUAGES` and `CATALOGS`.

## AI assistants (MCP)

`hba mcp` runs a headless [Model Context Protocol](https://modelcontextprotocol.io) server over stdio. Your AI assistant starts it in the background, with no window, and can then read and fill your budget. It writes to the same database as the app, so an open HbA window refreshes by itself within ~2 s.

Add this to the assistant's MCP config (**Settings → AI assistants** shows it with your real path):

```json
{ "mcpServers": { "hba": { "command": "C:\\path\\to\\hba.exe", "args": ["mcp"] } } }
```

| Client | Where |
|---|---|
| Claude Desktop / Claude Code | `claude_desktop_config.json` (`mcpServers`) / `claude mcp add hba -- <path>/hba mcp` |
| VS Code (GitHub Copilot) | `.vscode/mcp.json`: `{ "servers": { "hba": { "type": "stdio", "command": "…", "args": ["mcp"] } } }` |
| Gemini CLI, Cursor | `settings.json` / `mcp.json` (`mcpServers`) |
| OpenAI Codex CLI | `~/.codex/config.toml`: `[mcp_servers.hba]` with `command` and `args = ["mcp"]` |
| ChatGPT (web) | Supports only remote HTTPS MCP servers, so it can't start a local program |

Tools: `get_overview`, `list_categories`, `list_transactions`, `add_transactions` (a batch is saved all-or-nothing, which suits bank statements and receipts), `delete_transaction`, `list_recurring`, `add_recurring`, `delete_recurring`, `get_budget`, `set_budget`, `run_report`, `compare_benchmarks`.

The assistant can add and delete entries, so review what it proposes. Your client's tool-approval prompts apply.

## Your data

Everything is stored in one SQLite file in your user data folder. It is **not** removed when you delete or update the app:

- Windows: `%APPDATA%\HbA\data\hba.sqlite3`
- macOS: `~/Library/Application Support/HbA/hba.sqlite3`
- Linux: `~/.local/share/hba/hba.sqlite3`

CSV exports go to `Documents/HbA`. Set the `HBA_DATA_DIR` environment variable to use a different folder, for a portable install or for testing.

## Install and update

Download the archive for your platform from [Releases](https://github.com/Decu98/HbA/releases), unpack it and run `hba` (or `hba.exe`). The app checks for a newer release at startup. When it finds one, a banner appears; click **Update & restart**. You can also go to **Settings → Check for updates**. The update uses the system's `curl` and `tar`, which are built into Windows 10 1803+, macOS and Linux. Each download is checked against GitHub's SHA-256 digest before the app is replaced.

The builds are not code-signed yet. Windows SmartScreen and macOS Gatekeeper will warn you the first time you run the app (on macOS, right-click → Open).

## Look & feel

The dark and light themes use a custom palette: violet/cyan accents, glass cards, ring gauges, gradient bars and a 6-month cash-flow chart. **Settings → Liquid glass** switches the glass panels on or off, and **Glass strength** sets how clear and blurred they are.

The real backdrop blur needs Slint's Skia renderer (the default cargo feature `glass-blur`). On Windows, Skia's prebuilt binaries need **MSVC 14.43+ (Visual Studio 2022 17.13 or newer)**. With an older toolset, update the VS Build Tools, or build with `cargo build --no-default-features`: the glass is then translucent but not blurred. If Skia can't start on a machine, the app falls back to the default renderer.

## Visual feedback loop (screenshots)

`hba screenshot` renders any page of the real UI to a PNG with Slint's software renderer. It opens no window, so it also works in CI and over MCP:

```sh
hba screenshot --sample --page ledger --open date-picker --theme light --lang pl --out ledger.png
# options: --page dashboard|ledger|budget|recurring|benchmarks|reports|settings  --theme dark|light
#          --lang en|pl|de|es|fr|uk  --glass on|off  --strength 0-100  --size 1320x860  --scale 2
```

- `--sample` renders generated demo data from a throwaway folder, so your real budget is never touched.
- `--scale 2` zooms in, to check text sizes and alignment.
- The software renderer draws no backdrop blur.

AI assistants get the same thing as the MCP tool `screenshot`, which returns the image directly. On every PR, CI renders all pages in both themes and uploads them as the `ui-screenshots` artifact.

## Dependencies

HbA keeps external crates to what can't reasonably be written in-house:

- **Slint**: the UI toolkit.
- **rusqlite**: bundled SQLite.
- **serde / serde_json**: JSON for MCP, settings and catalogs.
- **anyhow**: error handling.
- **png, base64, sys-locale**: Slint already pulls these in, so dropping our own use wouldn't remove them.

The rest is in-house:

- Calendar math and the local date (`dates.rs`).
- The user data folders (`db.rs`).
- CSV export (`reports.rs`).
- The updater: system `curl`/`tar` plus our own SHA-256 (`update.rs`). This avoids a TLS stack and C crypto build.
- Embedded data as JSON instead of TOML.
## Development

```sh
cargo run                   # start the app
cargo test -p hba-core      # core tests in seconds, no GUI build (ledger, budget, goals, reports, migrations...)
cargo test --workspace      # everything
cargo clippy --workspace --all-targets -- -D warnings
```

On Linux, Slint needs: `libfontconfig1-dev libxkbcommon-dev libxcb-shape0-dev libxcb-xfixes0-dev`.

Layout: `core/` (crate `hba-core`, imported as `hba`) holds the core with no UI code (one file per module, plus `db.rs` migrations and `money.rs`, which stores amounts as integer minor units). `src/main.rs` connects the core to the UI. `ui/app.slint` contains every page; it is compiled in its own crate (`ui/`, `hba-ui`), so its large generated code is rebuilt only when the UI changes. For UI work run `cargo run --features live-preview`: the app reloads `ui/*.slint` on save, with no recompile. `core/assets/benchmarks.json` holds the statistics, with their sources.

To add a module:
1. Write `src/<module>.rs`.
2. Add it to `modules::REGISTRY`.
3. Add a page in `ui/app.slint` under `if root.page == "<id>"`.
4. Wire its callbacks in `main.rs`.

Schema changes go at the end of `db::MIGRATIONS`. Never edit a migration that has already shipped.

## Release process

- `main` is protected (see `.github/rulesets/main.json`). Every change goes through a pull request, the `ci-ok` check (fmt, clippy and tests on all three OSes) must pass, history stays linear, and force-pushes and deletion are blocked.
- To ship, bump `version` in `Cargo.toml` in your PR. After the merge, `release.yml` builds Windows x64, Linux x64, macOS x64 and macOS arm64, then publishes the `vX.Y.Z` GitHub Release with `SHA256SUMS`. Installed apps then offer the update.

To apply the ruleset (once, as repo admin):

```sh
gh api -X POST repos/Decu98/HbA/rulesets --input .github/rulesets/main.json
```
