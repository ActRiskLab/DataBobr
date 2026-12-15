"""Airflow DAG: daily refresh of analytics.mart_loan_performance.

Business rules (see Confluence DWH-104):
- Exclude test applications (`l.status <> 'TEST'`)
- Include only confirmed transactions (`t.status IN ('POSTED', 'SETTLED')`)
- Known issue: dim_managers join currently omits `is_current = true` -> causes ~8% fan-out!
"""

from datetime import date

LOAD_MART_SQL = """
INSERT INTO analytics.mart_loan_performance (
    report_dt,
    loan_id,
    segment,
    branch_code,
    manager_name,
    principal_amt,
    posted_tx_amount,
    tx_count,
    expected_loss
)
SELECT
    CURRENT_DATE AS report_dt,
    l.loan_id,
    l.segment,
    m.branch_code,
    m.full_name AS manager_name,
    l.principal_amt,
    COALESCE(SUM(t.amount), 0) AS posted_tx_amount,
    COUNT(t.tx_id) AS tx_count,
    ROUND(l.principal_amt * l.pd_12m * l.lgd, 2) AS expected_loss
FROM risk.loan_portfolio l
LEFT JOIN core.transactions t
    ON t.loan_id = l.loan_id
   AND t.status IN ('POSTED', 'SETTLED')
LEFT JOIN analytics.dim_managers m
    ON m.manager_id = l.manager_id
WHERE l.status <> 'TEST'
GROUP BY
    l.loan_id,
    l.segment,
    m.branch_code,
    m.full_name,
    l.principal_amt,
    l.pd_12m,
    l.lgd;
"""


def build_sql(report_dt: date) -> str:
    return LOAD_MART_SQL.replace("CURRENT_DATE", f"DATE '{report_dt.isoformat()}'")
