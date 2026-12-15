-- Enriched corporate DWH demo dataset for testing DataBobr Discovery & DQ Agent.
-- Idempotent: safe to run both during container init and against an existing corp_dwh DB.

CREATE SCHEMA IF NOT EXISTS sandbox_analyst;
GRANT ALL ON SCHEMA sandbox_analyst TO postgres;
GRANT USAGE, CREATE ON SCHEMA sandbox_analyst TO analyst_ro;

-- 1. Branch reference table
CREATE TABLE IF NOT EXISTS analytics.dim_branches (
    branch_code VARCHAR(16) PRIMARY KEY,
    branch_name VARCHAR(128) NOT NULL,
    region VARCHAR(64) NOT NULL,
    is_active BOOLEAN NOT NULL DEFAULT true
);
COMMENT ON TABLE analytics.dim_branches IS 'Справочник региональных филиалов банка';

INSERT INTO analytics.dim_branches (branch_code, branch_name, region, is_active) VALUES
('MSK-01', 'Москва Центр', 'Центральный', true),
('MSK-02', 'Москва Сити', 'Центральный', true),
('SPB-01', 'Санкт-Петербург Нева', 'Северо-Западный', true),
('EKB-01', 'Екатеринбург Урал', 'Уральский', true),
('NSK-01', 'Новосибирск Сибирь', 'Сибирский', true),
('KZN-01', 'Казань Волга', 'Приволжский', true),
('KRD-01', 'Краснодар Юг', 'Южный', true),
('VLD-01', 'Владивосток Восток', 'Дальневосточный', true),
('OLD-99', 'Архивный филиал (legacy)', 'Центральный', false)
ON CONFLICT (branch_code) DO NOTHING;

-- 2. Managers dimension with SCD2-style rows (intentional ~8% duplicate manager_id across versions -> JOIN fan-out if is_current is omitted!)
CREATE TABLE IF NOT EXISTS analytics.dim_managers (
    manager_sk BIGSERIAL PRIMARY KEY,
    manager_id BIGINT NOT NULL,
    full_name VARCHAR(128) NOT NULL,
    branch_code VARCHAR(16) REFERENCES analytics.dim_branches(branch_code),
    team_name VARCHAR(64),
    is_current BOOLEAN NOT NULL DEFAULT true,
    valid_from DATE NOT NULL,
    valid_to DATE
);
COMMENT ON TABLE analytics.dim_managers IS 'SCD2-справочник клиентских менеджеров. Внимание: при JOIN без фильтра is_current = true возникает дублирование (fan-out)!';
CREATE INDEX IF NOT EXISTS idx_dim_managers_id ON analytics.dim_managers(manager_id);

INSERT INTO analytics.dim_managers (manager_id, full_name, branch_code, team_name, is_current, valid_from, valid_to)
SELECT
    g AS manager_id,
    'Manager #' || g,
    (ARRAY['MSK-01','MSK-02','SPB-01','EKB-01','NSK-01','KZN-01','KRD-01','VLD-01'])[1 + (g % 8)],
    (ARRAY['Corporate Sales','SME Growth','Retail Direct','Key Accounts'])[1 + (g % 4)],
    true,
    DATE '2025-01-01' + (g % 180),
    NULL
FROM generate_series(1, 500) AS g
WHERE NOT EXISTS (SELECT 1 FROM analytics.dim_managers LIMIT 1);

-- Add historical SCD2 versions for 40 managers (8%) so naive JOIN on manager_id causes fan-out!
INSERT INTO analytics.dim_managers (manager_id, full_name, branch_code, team_name, is_current, valid_from, valid_to)
SELECT
    g AS manager_id,
    'Manager #' || g || ' (prev)',
    'OLD-99',
    'Legacy Team',
    false,
    DATE '2024-01-01',
    DATE '2024-12-31'
FROM generate_series(1, 40) AS g
WHERE (SELECT COUNT(*) FROM analytics.dim_managers) <= 500;

-- 3. Expand risk.loan_portfolio with realistic PII, optional, and broken-completeness columns
ALTER TABLE risk.loan_portfolio ALTER COLUMN segment DROP NOT NULL;
ALTER TABLE risk.loan_portfolio ADD COLUMN IF NOT EXISTS client_email VARCHAR(160);
ALTER TABLE risk.loan_portfolio ADD COLUMN IF NOT EXISTS promo_code VARCHAR(32);
ALTER TABLE risk.loan_portfolio ADD COLUMN IF NOT EXISTS manager_id BIGINT;
ALTER TABLE risk.loan_portfolio ADD COLUMN IF NOT EXISTS status VARCHAR(16) DEFAULT 'ACTIVE';

COMMENT ON COLUMN risk.loan_portfolio.client_inn IS 'ИНН клиента (PII.Sensitive)';
COMMENT ON COLUMN risk.loan_portfolio.client_email IS 'Email заемщика (PII.Sensitive, заполнен частично)';
COMMENT ON COLUMN risk.loan_portfolio.segment IS 'Бизнес-сегмент (SME/CORP/RETAIL) — критический разрез отчётности';
COMMENT ON COLUMN risk.loan_portfolio.promo_code IS 'Опциональный промокод маркетинговой кампании';
COMMENT ON COLUMN risk.loan_portfolio.status IS 'Статус кредита: ACTIVE, CLOSED, DEFAULT, TEST (тестовые заявки нужно исключать)';

-- Populate 25,000 realistic loans if table is still tiny
INSERT INTO risk.loan_portfolio (
    client_inn, segment, principal_amt, pd_12m, lgd, origination_date, extra_meta,
    client_email, promo_code, manager_id, status
)
SELECT
    lpad((7700000000::bigint + g)::text, 10, '0') AS client_inn,
    -- 14% NULL segment (critical reporting dimension gap!)
    CASE
        WHEN g % 100 < 14 THEN NULL
        WHEN g % 3 = 0 THEN 'CORP'
        WHEN g % 3 = 1 THEN 'SME'
        ELSE 'RETAIL'
    END AS segment,
    round((50000 + ((g * 3719) % 25000000))::numeric, 2) AS principal_amt,
    round((0.005 + ((g * 17) % 120)::numeric / 1000.0), 4) AS pd_12m,
    round((0.25 + ((g * 13) % 55)::numeric / 100.0), 4) AS lgd,
    DATE '2026-01-01' + ((g * 7) % 345) AS origination_date,
    jsonb_build_object(
        'rating', (ARRAY['AAA','AA','A','BBB','BB','B'])[1 + (g % 6)],
        'channel', (ARRAY['branch','mobile','partner','web'])[1 + (g % 4)]
    ) AS extra_meta,
    -- 12% NULL PII email
    CASE WHEN g % 100 < 12 THEN NULL ELSE 'client_' || g || '@corp-demo.local' END AS client_email,
    -- 78% NULL optional promo_code
    CASE WHEN g % 100 < 22 THEN 'PROMO2026_' || (1 + (g % 5)) ELSE NULL END AS promo_code,
    -- 6% orphan manager_id (9000+ does not exist in dim_managers)
    CASE WHEN g % 100 < 6 THEN 9000 + (g % 50) ELSE 1 + (g % 500) END AS manager_id,
    -- 3% TEST rows that must be excluded in production marts
    CASE
        WHEN g % 100 < 3 THEN 'TEST'
        WHEN g % 100 < 10 THEN 'DEFAULT'
        WHEN g % 100 < 35 THEN 'CLOSED'
        ELSE 'ACTIVE'
    END AS status
FROM generate_series(1, 25000) AS g
WHERE (SELECT COUNT(*) FROM risk.loan_portfolio) < 1000;

-- 4. Expand core.transactions to 150,000 realistic rows
ALTER TABLE core.transactions ADD COLUMN IF NOT EXISTS merchant_category VARCHAR(64);
ALTER TABLE core.transactions ADD COLUMN IF NOT EXISTS payment_channel VARCHAR(32);

COMMENT ON TABLE core.transactions IS 'Операционные транзакции погашений и выдач по кредитному портфелю';
COMMENT ON COLUMN core.transactions.status IS 'POSTED и SETTLED считаются подтверждёнными; PENDING и REVERSED не включаются в витрину';

INSERT INTO core.transactions (loan_id, tx_ts, amount, currency, status, merchant_category, payment_channel)
SELECT
    -- 3% NULL loan_id (unlinked payments!)
    CASE WHEN g % 100 < 3 THEN NULL ELSE 1 + ((g * 19) % 25000) END AS loan_id,
    TIMESTAMP '2026-01-01 00:00:00+00' + ((g % 345) * INTERVAL '1 day') + ((g % 86400) * INTERVAL '1 second') AS tx_ts,
    round((1500 + ((g * 997) % 1800000))::numeric, 2) AS amount,
    (ARRAY['RUB','RUB','RUB','RUB','CNY','USD'])[1 + (g % 6)] AS currency,
    CASE
        WHEN g % 100 < 65 THEN 'POSTED'
        WHEN g % 100 < 85 THEN 'SETTLED'
        WHEN g % 100 < 94 THEN 'PENDING'
        ELSE 'REVERSED'
    END AS status,
    -- 22% NULL merchant_category
    CASE
        WHEN g % 100 < 22 THEN NULL
        ELSE (ARRAY['REPAYMENT','DISBURSEMENT','FEE','INTEREST','PENALTY'])[1 + (g % 5)]
    END AS merchant_category,
    (ARRAY['SBP','SWIFT_ALT','INTERNAL','CARD','CASH'])[1 + (g % 5)] AS payment_channel
FROM generate_series(1, 150000) AS g
WHERE (SELECT COUNT(*) FROM core.transactions) < 5000;

-- 5. Partitioned heavy event log (250,000 rows across 3 monthly partitions) to exercise Preflight Sizing Gate
CREATE TABLE IF NOT EXISTS core.events_daily (
    event_id BIGINT NOT NULL,
    event_dt DATE NOT NULL,
    loan_id BIGINT,
    event_type VARCHAR(32) NOT NULL,
    source_system VARCHAR(32) NOT NULL,
    payload_bytes INT NOT NULL,
    PRIMARY KEY (event_dt, event_id)
) PARTITION BY RANGE (event_dt);
COMMENT ON TABLE core.events_daily IS 'Партиционированный журнал событий скоринга и биллинга (тяжёлая таблица, всегда фильтруйте по event_dt!)';

CREATE TABLE IF NOT EXISTS core.events_daily_2026_10 PARTITION OF core.events_daily
    FOR VALUES FROM ('2026-10-01') TO ('2026-11-01');
CREATE TABLE IF NOT EXISTS core.events_daily_2026_11 PARTITION OF core.events_daily
    FOR VALUES FROM ('2026-11-01') TO ('2026-12-01');
CREATE TABLE IF NOT EXISTS core.events_daily_2026_12 PARTITION OF core.events_daily
    FOR VALUES FROM ('2026-12-01') TO ('2027-01-01');

INSERT INTO core.events_daily (event_id, event_dt, loan_id, event_type, source_system, payload_bytes)
SELECT
    g AS event_id,
    DATE '2026-10-01' + (g % 75) AS event_dt,
    1 + ((g * 29) % 25000) AS loan_id,
    (ARRAY['SCORE_CALC','LIMIT_CHECK','SMS_SENT','PAYMENT_HOOK','DELINQUENCY_FLAG'])[1 + (g % 5)] AS event_type,
    (ARRAY['CRM','CORE_ABS','SCORING_ML','MOBILE_APP'])[1 + (g % 4)] AS source_system,
    120 + (g % 4096) AS payload_bytes
FROM generate_series(1, 250000) AS g
WHERE NOT EXISTS (SELECT 1 FROM core.events_daily LIMIT 1);

-- 6. Target mart table (with initial sample rows)
CREATE TABLE IF NOT EXISTS analytics.mart_loan_performance (
    report_dt DATE NOT NULL,
    loan_id BIGINT NOT NULL,
    segment VARCHAR(32),
    branch_code VARCHAR(16),
    manager_name VARCHAR(128),
    principal_amt NUMERIC(18,2),
    posted_tx_amount NUMERIC(18,2),
    tx_count INT,
    expected_loss NUMERIC(18,2)
);
COMMENT ON TABLE analytics.mart_loan_performance IS 'Витрина эффективности кредитного портфеля (обновляется DAG load_loan_mart.py)';

-- 7. Grants & fresh planner statistics (for accurate get_approximate_row_count & EXPLAIN)
GRANT SELECT ON ALL TABLES IN SCHEMA risk, analytics, core TO analyst_ro;
ANALYZE analytics.dim_branches;
ANALYZE analytics.dim_managers;
ANALYZE risk.loan_portfolio;
ANALYZE risk.pd_lgd_metrics;
ANALYZE analytics.customer_churn;
ANALYZE core.transactions;
ANALYZE core.events_daily;
ANALYZE analytics.mart_loan_performance;
