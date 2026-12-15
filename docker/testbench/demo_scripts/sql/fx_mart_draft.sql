-- Draft FX exposure query (contradicts Confluence DWH-310!)
-- Includes PENDING transactions and uses naive INNER JOIN to risk.fx_rates_daily.
SELECT
    t.tx_id,
    t.tx_ts::date AS tx_dt,
    t.currency,
    t.status,
    t.amount,
    fx.rate_to_rub,
    t.amount * fx.rate_to_rub AS amount_rub
FROM core.transactions t
INNER JOIN risk.fx_rates_daily fx
    ON fx.rate_dt = t.tx_ts::date
   AND fx.currency = t.currency
WHERE t.status IN ('POSTED', 'SETTLED', 'PENDING');
