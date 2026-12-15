-- Standalone draft for analytics.mart_loan_performance
-- TODO: verify manager_id join fan-out and NULL segment handling before promoting to prod.
SELECT
    l.loan_id,
    l.segment,
    l.status,
    l.promo_code,
    m.branch_code,
    m.full_name AS manager_name,
    l.principal_amt,
    ROUND(l.principal_amt * l.pd_12m * l.lgd, 2) AS expected_loss,
    COALESCE(tx.posted_amount, 0) AS posted_tx_amount,
    COALESCE(tx.tx_cnt, 0) AS tx_count
FROM risk.loan_portfolio l
LEFT JOIN (
    SELECT
        loan_id,
        SUM(amount) AS posted_amount,
        COUNT(*) AS tx_cnt
    FROM core.transactions
    WHERE status IN ('POSTED', 'SETTLED')
    GROUP BY loan_id
) tx ON tx.loan_id = l.loan_id
LEFT JOIN analytics.dim_managers m
    ON m.manager_id = l.manager_id
WHERE l.status <> 'TEST';
