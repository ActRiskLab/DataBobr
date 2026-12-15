-- Cross-schema reference query: customer churn vs active portfolio segments
SELECT
    COALESCE(l.segment, 'UNKNOWN') AS segment,
    COUNT(DISTINCT l.loan_id) AS loans,
    AVG(c.churn_score) AS avg_churn_score
FROM risk.loan_portfolio l
LEFT JOIN analytics.customer_churn c
    ON c.segment = l.segment
WHERE l.status = 'ACTIVE'
GROUP BY COALESCE(l.segment, 'UNKNOWN')
ORDER BY loans DESC;
