"""Daily FX exposure mart builder (Airflow DAG task).
WARNING: Contains 3 known bugs discovered during DWH-310 audit:
  1) INNER JOIN to risk.fx_rates_daily drops all RUB transactions.
  2) Exact date equality drops weekend USD/CNY transactions (no carry-forward).
  3) Duplicate (rate_dt, currency) rows on revised rates cause fan-out.
"""

FX_EXPOSURE_SQL = """
CREATE TABLE sandbox_analyst.tmp_fx_exposure_broken AS
SELECT
    t.tx_id,
    t.loan_id,
    t.tx_ts::date AS tx_dt,
    t.currency,
    t.amount,
    fx.rate_to_rub,
    ROUND(t.amount * fx.rate_to_rub, 2) AS amount_rub
FROM core.transactions t
INNER JOIN risk.fx_rates_daily fx
    ON fx.rate_dt = t.tx_ts::date
   AND fx.currency = t.currency
WHERE t.status IN ('POSTED', 'SETTLED');
"""


def run_fx_exposure(conn):
    with conn.cursor() as cur:
        cur.execute(FX_EXPOSURE_SQL)
    conn.commit()
