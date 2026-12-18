# DataBobr

DataBobr is an enterprise desktop and web SQL workspace, Model Context Protocol (MCP) host, and embedded Data Discovery & Analytics Agent built with Tauri (Rust + React/TypeScript). It targets PostgreSQL, Greenplum 6/7, MS SQL Server, and DuckDB in air-gapped and Windows Multi-User RDP environments.

## Key Features

- **4-Tier SQL Access Modes & AST Guardrails**
  - `read_only`: static SQL AST validation plus read-only transaction enforcement (`BEGIN TRANSACTION READ ONLY`), blocking `TEMP` and `sandbox_*` writes.
  - `sandbox_write`: read access across permitted schemas with autonomous writes restricted to `TEMP`/`#temp` and whitelisted `sandbox_*` schemas.
  - `approve_for_me`: autonomous reads and sandbox writes with a **GUI Approval Modal** for writes/DDL outside permitted sandbox targets.
  - `full_access`: subject to database RBAC and guarded by the `allow_mcp_full_access: false` corporate policy flag on production connections.
- **Embedded Data Discovery & Analytics Agent**
  - **Catalog + Code Discovery**: queries a local per-session SQLite cache of OpenMetadata and Atlassian Confluence metadata alongside linked local `.sql`, `.py`, `.yml`, `.md`, and `.ipynb` folders and saved queries, with automatic blocking of `.env` and secret files.
  - **Preflight Sizing Gate**: checks catalog row estimates (`pg_class`/`pg_inherits` for PostgreSQL/Greenplum, `sys.dm_db_partition_stats` for MS SQL Server) and `EXPLAIN` plans (including Greenplum `Broadcast`/`Redistribute Motion` and MS SQL subtree costs) before scanning large tables.
  - **Privacy-First Exploration**: sends only aggregates to the LLM by default (`Aggregates Only`), with an explicit `Raw Sample` toggle backed by PII masking (`[MASKED_PII]`).
  - **Interactive Workflow & Data Quality Audit**: supports structured `ask_user` clarifications, multi-proposal SQL and diff outputs, and automated Data Quality / `JOIN` fan-out & unmatched-key audits.
- **External Agent MCP Host (`--mcp`) & Multi-User RDP Isolation**
  - Exposes a stdio MCP server (`databobr --mcp`) for external coding agents while syncing canvas state and write-approval prompts to the active GUI session over per-user, per-session Windows Named Pipes (`\\.\pipe\databobr-<user-sid>-<session-id>-canvas`).
- **Out-of-Process Driver Plugins**
  - `plugins/drivers/greenplum`: PostgreSQL and Greenplum 6/7 support (`gp_segment_configuration`, `DISTRIBUTED BY`, partitions, AO/CO tables).
  - `plugins/drivers/sqlserver`: MS SQL Server with strict SQL Authentication + TLS (Windows Integrated Auth / Kerberos / NTLM / SSPI disabled).
  - `plugins/drivers/duckdb`: air-gapped local analytical engine and result cache (cloud extensions removed).

## Repository Layout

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
├── docker/
│   └── testbench/              # Local 3-engine Docker Compose testbench (PG16, Greenplum 7, MS SQL 2022)
├── tests/
│   └── integration/            # Integration test suites and RDP network audit scripts
├── ARCHITECTURE.md             # System architecture and security invariants
└── ROADMAP.md                  # Implementation roadmap (Stages 0–3)
```

## Development Quick Start

### Prerequisites

- Node.js 22+ and `pnpm` (`pnpm@10.30.3`)
- Rust toolchain (`1.77.2+`)
- Optional: Docker Desktop (for the local PostgreSQL 16 / Greenplum 7 / MS SQL Server 2022 testbench)

### Build and Run (Web Mode)

```bash
pnpm install
pnpm run build
cargo run --manifest-path src-tauri/Cargo.toml --no-default-features --bin databobr -- web
```

### Local 3-Engine Testbench

Start PostgreSQL 16, Greenplum 7.1.0 MPP, and MS SQL Server 2022 locally:

```bash
docker compose -f docker/testbench/docker-compose.dbs.yml up -d
```

### Verification Commands

```bash
node scripts/check-theme-tokens.mjs
pnpm run typecheck
pnpm --filter @tabularis/web-ui exec vitest run tests/components/agent/AgentPanel.test.tsx
cargo check --manifest-path src-tauri/Cargo.toml --no-default-features --bin databobr
cargo test --manifest-path src-tauri/Cargo.toml --lib --no-default-features agent
cargo test --manifest-path src-tauri/Cargo.toml --lib --no-default-features catalog_cache
```

## Documentation

- [ARCHITECTURE.md](./ARCHITECTURE.md) — Target environment, 4 access modes, runtime dataflow, and monorepo structure
- [ROADMAP.md](./ROADMAP.md) — Staged delivery plan (Stages 0–3)
- [SECURITY.md](./.github/SECURITY.md) — Vulnerability disclosure and security scope

## License & Attribution

DataBobr is licensed under the [Apache License 2.0](./LICENSE).

DataBobr is based on [Tabularis](https://github.com/TabularisDB/tabularis), licensed under the Apache License 2.0.
