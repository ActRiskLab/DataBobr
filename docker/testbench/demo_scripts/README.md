# Corporate DWH Risk & Loan Mart Runbook

- **Target mart:** `analytics.mart_loan_performance`
- **ETL owner:** Risk Data Engineering (`dags/load_loan_mart.py`)
- **SLA:** 07:00 MSK daily

## Business Rules
1. Exclude test loan records (`risk.loan_portfolio.status <> 'TEST'`).
2. Only `POSTED` and `SETTLED` rows from `core.transactions` count toward `posted_tx_amount`.
3. `analytics.dim_managers` is an SCD2 table — always filter `is_current = true` to avoid duplicate rows (fan-out).
4. `core.events_daily` is partitioned by `event_dt` — never run full-table scans without an `event_dt` filter.
5. `risk.loan_portfolio.segment` is a critical reporting dimension; NULL rates above 2% must be escalated or mapped per analyst decision. `promo_code` is optional.
