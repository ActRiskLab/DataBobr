<p align="center">
  <a name="readme-top"></a>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset=".github/assets/banner-dark.png" />
    <source media="(prefers-color-scheme: light)" srcset=".github/assets/banner-light.png" />
    <img alt="DataBobr — SQL Workspace & Data Discovery Agent" src=".github/assets/banner-light.png" width="100%" />
  </picture>
</p>

<p align="center">
  <a href="https://github.com/ActRiskLab/DataBobr/actions/workflows/ci.yml">
    <img src="https://img.shields.io/github/actions/workflow/status/ActRiskLab/DataBobr/ci.yml?branch=main&style=flat-square&label=CI&color=21BA72" alt="CI Status" />
  </a>
  <a href="./LICENSE">
    <img src="https://img.shields.io/github/license/ActRiskLab/DataBobr?style=flat-square&color=21A038" alt="Apache-2.0 License" />
  </a>
  <img src="https://img.shields.io/badge/Stack-Rust%20%2B%20Tauri%20%2B%20React-333F48?style=flat-square" alt="Rust + Tauri + React" />
  <img src="https://img.shields.io/badge/Engines-PostgreSQL%20%7C%20Greenplum%206%2F7%20%7C%20MS%20SQL%20%7C%20DuckDB-21BA72?style=flat-square" alt="Supported Database Engines" />
  <img src="https://img.shields.io/badge/Protocol-MCP%20Ready-42C8B4?style=flat-square" alt="MCP Ready" />
</p>

<p align="center">
  <b><a href="#three-ways-to-use-databobr">Overview</a></b> &nbsp;·&nbsp;
  <b><a href="#architecture">Architecture</a></b> &nbsp;·&nbsp;
  <b><a href="#4-tier-sql-access-modes">Access Modes</a></b> &nbsp;·&nbsp;
  <b><a href="#quick-start">Quick Start</a></b> &nbsp;·&nbsp;
  <b><a href="./ARCHITECTURE.md">Design Doc</a></b> &nbsp;·&nbsp;
  <b><a href="./ROADMAP.md">Roadmap</a></b>
</p>

---

**SQL workspace and autonomous Data Discovery Agent for enterprise data warehouses — built for Air-Gap, Greenplum 6/7, MS SQL Server, and DuckDB.**

DataBobr combines a fast native/web SQL client, strict SQL AST safety guardrails, an embedded catalog-aware discovery agent, and a local Model Context Protocol (MCP) host. It is engineered for air-gapped networks and multi-user Windows RDP servers without cloud telemetry or external dependencies.

## Three Ways to Use DataBobr

- **Desktop & Web SQL Workspace.** Run as a portable Tauri desktop application or a desktop-free web server (`databobr web`) with per-user, per-session Windows RDP isolation and out-of-process database driver plugins.
- **Embedded Data Discovery & Analytics Agent.** Explore unfamiliar enterprise schemas using a local OpenMetadata & Confluence SQLite cache plus linked `.sql`/`.py`/`.yml` code repositories. Every query passes through a zero-scan preflight sizing gate (`pg_class`, `sys.dm_db_partition_stats`, `EXPLAIN` / Greenplum motion checks), sends `Aggregates Only` to the LLM by default (with an explicit `Raw Sample` toggle + `[MASKED_PII]` masking), asks structured `ask_user` clarifications, proposes multi-step SQL/diffs, and runs automated Data Quality & `JOIN` fan-out audits.
- **External Agent MCP Host (`databobr --mcp`).** Connect external coding agents over stdio while synchronizing editor context and human-in-the-loop write approvals to the active GUI over per-session Windows Named Pipes (`\\.\pipe\databobr-<user-sid>-<session-id>-canvas`).

---

## Architecture

```mermaid
flowchart LR
  UI["Desktop / Web GUI (React + Monaco + AgentPanel)"] --> Core["Rust Core (SQL AST + 4-Tier Policy Gate)"]
  MCP["External CLI Agent (--mcp stdio)"] -->|Named Pipe Shared Canvas| Core
  Core --> Agent["Embedded Data Discovery Agent"]
  Agent --> Cache["Local SQLite Catalog Cache (OpenMetadata + Confluence)"]
  Agent --> Code["Linked Script Folders (.sql / .py / .yml, .env blocked)"]
  Core -->|JSON-RPC stdio| GP["postgresql-plugin (PostgreSQL & Greenplum 6/7)"]
  Core -->|JSON-RPC stdio| MSSQL["sqlserver-plugin (MS SQL Server, SQL Auth + TLS)"]
  Core -->|JSON-RPC stdio| DUCK["duckdb-plugin (Air-Gapped Local Cache)"]
```

---

## 4-Tier SQL Access Modes

Every access mode operates strictly within database-side RBAC — DataBobr never elevates privileges beyond the database account.

| Mode | Reads | Writes / DDL | Enforcement | Target Use |
| :--- | :--- | :--- | :--- | :--- |
| `read_only` | Allowed | Blocked (including `TEMP` & `sandbox_*`) | Static SQL AST + `BEGIN TRANSACTION READ ONLY` | Safe production inspection & default production MCP |
| `sandbox_write` | Allowed | `TEMP` / `#temp` & whitelisted `sandbox_*` only | AST target validation + schema whitelist | Exploratory analytics & intermediate sandbox marts |
| `approve_for_me` | Autonomous | Human approval required outside `sandbox_*` | AST classification + **GUI Approval Modal** (incl. MCP) | Interactive engineering with Human-in-the-Loop |
| `full_access` | Allowed | Within DB RBAC | Guarded by `allow_mcp_full_access: false` prod policy | Admin tasks & trusted non-production environments |

---

## Quick Start

### Prerequisites

- Node.js 22+ and `pnpm` (`pnpm@10.30.3`)
- Rust toolchain (`1.77.2+`)
- Optional: Docker Desktop (for the local PostgreSQL 16 / Greenplum 7 / MS SQL Server 2022 testbench)

### Build and Run Web Mode

```bash
pnpm install
pnpm run build
cargo run --manifest-path src-tauri/Cargo.toml --no-default-features --bin databobr -- web
```

<details>
<summary><b>Local 3-Engine Docker Testbench (PG16, Greenplum 7 MPP, MS SQL 2022)</b></summary>

Spin up PostgreSQL 16 (`:15432`), Greenplum 7.1.0 MPP (`:15435`), and MS SQL Server 2022 (`:11433`) with pre-seeded DWH fixtures and demo scripts:

```bash
docker compose -f docker/testbench/docker-compose.dbs.yml up -d
```

Demo linked scripts live under `docker/testbench/demo_scripts/` (including a dummy `.env` fixture to verify secret-blocking during agent code discovery).

</details>

<details>
<summary><b>Connect an External MCP Client (<code>databobr --mcp</code>)</b></summary>

Register DataBobr as a stdio MCP server in your external coding agent configuration:

```json
{
  "mcpServers": {
    "databobr": {
      "command": "databobr",
      "args": ["--mcp"]
    }
  }
}
```

When a GUI session is open, MCP calls share canvas state and route `approve_for_me` write prompts to the GUI Approval Modal over the per-session Named Pipe.

</details>

<details>
<summary><b>Repository Layout &amp; Verification Commands</b></summary>

```text
DataBobr/
├── src-tauri/                  # Rust core: application logic, SQL AST & 4 access modes,
│                               # embedded agent, catalog SQLite cache, --mcp, desktop & web transports
├── packages/
│   ├── web-ui/                 # React/TypeScript frontend (SQL editor, Agent panel, Approval modal)
│   ├── plugin-api/             # Driver & plugin API contracts
│   ├── plugin-guest/           # Sandboxed plugin guest runtime
│   ├── explain/                # Query plan visualization
│   └── create-plugin/          # Plugin scaffolding CLI
├── plugins/
│   ├── ai-assistants/          # Local AI assistant definitions
│   └── drivers/                # Native out-of-process driver plugins (greenplum, sqlserver, duckdb)
├── docker/testbench/           # Local 3-engine Docker Compose testbench & demo scripts
└── tests/integration/          # Integration test suites & RDP network audit scripts
```

Run local checks:

```bash
node scripts/check-theme-tokens.mjs
pnpm run typecheck
pnpm --filter @tabularis/web-ui exec vitest run tests/components/agent/AgentPanel.test.tsx
cargo check --manifest-path src-tauri/Cargo.toml --no-default-features --bin databobr
cargo test --manifest-path src-tauri/Cargo.toml --lib --no-default-features agent
cargo test --manifest-path src-tauri/Cargo.toml --lib --no-default-features catalog_cache
```

</details>

---

## Documentation

- [ARCHITECTURE.md](./ARCHITECTURE.md) — Target environment, 4 access modes, runtime dataflow, and monorepo structure
- [ROADMAP.md](./ROADMAP.md) — Staged delivery plan (Stages 0–3)
- [SECURITY.md](./.github/SECURITY.md) — Vulnerability disclosure and security scope

## License & Attribution

DataBobr is licensed under the [Apache License 2.0](./LICENSE).

DataBobr is based on [Tabularis](https://github.com/TabularisDB/tabularis), licensed under the Apache License 2.0.
