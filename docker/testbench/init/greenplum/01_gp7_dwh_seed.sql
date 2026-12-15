-- Real Greenplum 7 MPP DWH seed for DataBobr Agent testing.
-- Exercises DISTRIBUTED BY / REPLICATED, Redistribute Motion across mismatched distribution keys,
-- PARTITION BY RANGE (event_dt), SCD2 fan-out, FX weekend gaps, and PII columns.

CREATE SCHEMA IF NOT EXISTS risk;
CREATE SCHEMA IF NOT EXISTS core;
CREATE SCHEMA IF NOT EXISTS analytics;
CREATE SCHEMA IF NOT EXISTS sandbox_analyst;

-- 1. Small reference dimension: DISTRIBUTED REPLICATED (no Motion on join!)
CREATE TABLE IF NOT EXISTS analytics.dim_branches (
    branch_code VARCHAR(16) NOT NULL,
    branch_name VARCHAR(128) NOT NULL,
    region VARCHAR(64) NOT NULL,
    is_active BOOLEAN NOT NULL DEFAULT true
) DISTRIBUTED REPLICATED;
COMMENT ON TABLE analytics.dim_branches IS 'Справочник филиалов (DISTRIBUTED REPLICATED в Greenplum 7)';

INSERT INTO analytics.dim_branches (branch_code, branch_name, region, is_active)
SELECT v.branch_code, v.branch_name, v.region, v.is_active
FROM (VALUES
    ('MSK-01', 'Москва Центр', 'Центральный', true),
    ('MSK-02', 'Москва Сити', 'Центральный', true),
    ('SPB-01', 'Санкт-Петербург Нева', 'Северо-Западный', true),
    ('EKB-01', 'Екатеринбург Урал', 'Уральский', true),
    ('NSK-01', 'Новосибирск Сибирь', 'Сибирский', true),
    ('KZN-01', 'Казань Волга', 'Приволжский', true),
    ('KRD-01', 'Краснодар Юг', 'Южный', true),
    ('VLD-01', 'Владивосток Восток', 'Дальневосточный', true),
    ('OLD-99', 'Архивный филиал (legacy)', 'Центральный', false)
) AS v(branch_code, branch_name, region, is_active)
WHERE NOT EXISTS (SELECT 1 FROM analytics.dim_branches LIMIT 1);

-- 2. SCD2 managers dimension: DISTRIBUTED BY (manager_id) with 40 historical duplicates (~8% fan-out!)
CREATE TABLE IF NOT EXISTS analytics.dim_managers (
    manager_sk BIGSERIAL NOT NULL,
    manager_id BIGINT NOT NULL,
    full_name VARCHAR(128) NOT NULL,
    branch_code VARCHAR(16),
    team_name VARCHAR(64),
    is_current BOOLEAN NOT NULL DEFAULT true,
    valid_from DATE NOT NULL,
    valid_to DATE
) DISTRIBUTED BY (manager_id);
COMMENT ON TABLE analytics.dim_managers IS 'SCD2-справочник менеджеров (DISTRIBUTED BY manager_id; без is_current=true возникает fan-out!)';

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

-- 3. Loan portfolio: DISTRIBUTED BY (loan_id)
CREATE TABLE IF NOT EXISTS risk.loan_portfolio (
    loan_id BIGSERIAL NOT NULL,
    client_inn VARCHAR(12) NOT NULL,
    segment VARCHAR(32),
    principal_amt NUMERIC(18, 2) NOT NULL,
    pd_12m NUMERIC(6, 4) NOT NULL,
    lgd NUMERIC(6, 4) NOT NULL,
    origination_date DATE NOT NULL,
    client_email VARCHAR(160),
    promo_code VARCHAR(32),
    manager_id BIGINT,
    status VARCHAR(16) DEFAULT 'ACTIVE',
    PRIMARY KEY (loan_id)
) DISTRIBUTED BY (loan_id);
COMMENT ON TABLE risk.loan_portfolio IS 'Кредитный портфель банка (Greenplum DISTRIBUTED BY loan_id, PII: client_inn, client_email)';

INSERT INTO risk.loan_portfolio (
    client_inn, segment, principal_amt, pd_12m, lgd, origination_date,
    client_email, promo_code, manager_id, status
)
SELECT
    lpad((7700000000::bigint + g)::text, 10, '0') AS client_inn,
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
    CASE WHEN g % 100 < 12 THEN NULL ELSE 'client_' || g || '@corp-demo.local' END AS client_email,
    CASE WHEN g % 100 < 22 THEN 'PROMO2026_' || (1 + (g % 5)) ELSE NULL END AS promo_code,
    CASE WHEN g % 100 < 6 THEN 9000 + (g % 50) ELSE 1 + (g % 500) END AS manager_id,
    CASE
        WHEN g % 100 < 3 THEN 'TEST'
        WHEN g % 100 < 10 THEN 'DEFAULT'
        WHEN g % 100 < 35 THEN 'CLOSED'
        ELSE 'ACTIVE'
    END AS status
FROM generate_series(1, 25000) AS g
WHERE (SELECT COUNT(*) FROM risk.loan_portfolio) < 1000;

-- 4. Transactions: INTENTIONALLY DISTRIBUTED BY (tx_id) instead of (loan_id)
-- Joining risk.loan_portfolio(loan_id) <-> core.transactions(loan_id) triggers real GP7 Redistribute Motion!
CREATE TABLE IF NOT EXISTS core.transactions (
    tx_id BIGSERIAL NOT NULL,
    loan_id BIGINT,
    tx_ts TIMESTAMPTZ NOT NULL,
    amount NUMERIC(18, 2) NOT NULL,
    currency VARCHAR(3) NOT NULL DEFAULT 'RUB',
    status VARCHAR(16) NOT NULL,
    merchant_category VARCHAR(64),
    payment_channel VARCHAR(32),
    PRIMARY KEY (tx_id)
) DISTRIBUTED BY (tx_id);
COMMENT ON TABLE core.transactions IS 'Транзакции (DISTRIBUTED BY tx_id — при JOIN по loan_id с risk.loan_portfolio возникает Redistribute Motion!)';

INSERT INTO core.transactions (loan_id, tx_ts, amount, currency, status, merchant_category, payment_channel)
SELECT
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
    CASE
        WHEN g % 100 < 22 THEN NULL
        ELSE (ARRAY['REPAYMENT','DISBURSEMENT','FEE','INTEREST','PENALTY'])[1 + (g % 5)]
    END AS merchant_category,
    (ARRAY['SBP','SWIFT_ALT','INTERNAL','CARD','CASH'])[1 + (g % 5)] AS payment_channel
FROM generate_series(1, 100000) AS g
WHERE (SELECT COUNT(*) FROM core.transactions) < 5000;

-- 5. Daily FX rates: DISTRIBUTED REPLICATED (weekday gaps + 1 duplicate CBR_REVISED)
CREATE TABLE IF NOT EXISTS risk.fx_rates_daily (
    rate_dt DATE NOT NULL,
    currency VARCHAR(8) NOT NULL,
    rate_to_rub NUMERIC(12, 4) NOT NULL,
    source VARCHAR(32) NOT NULL DEFAULT 'CBR'
) DISTRIBUTED REPLICATED;

INSERT INTO risk.fx_rates_daily (rate_dt, currency, rate_to_rub, source)
SELECT
    d::date AS rate_dt,
    ccy.currency,
    CASE
        WHEN ccy.currency = 'USD' THEN round((90.50 + ((EXTRACT(DOY FROM d)::int * 13) % 550) / 100.0)::numeric, 4)
        ELSE round((12.40 + ((EXTRACT(DOY FROM d)::int * 7) % 90) / 100.0)::numeric, 4)
    END AS rate_to_rub,
    'CBR' AS source
FROM generate_series(DATE '2026-01-01', DATE '2026-12-15', INTERVAL '1 day') AS d
CROSS JOIN (VALUES ('USD'), ('CNY')) AS ccy(currency)
WHERE EXTRACT(ISODOW FROM d) <= 5
  AND NOT EXISTS (SELECT 1 FROM risk.fx_rates_daily LIMIT 1);

INSERT INTO risk.fx_rates_daily (rate_dt, currency, rate_to_rub, source)
SELECT DATE '2026-11-16', 'USD', 93.1500, 'CBR_REVISED'
WHERE NOT EXISTS (
    SELECT 1 FROM risk.fx_rates_daily
    WHERE rate_dt = DATE '2026-11-16' AND currency = 'USD' AND source = 'CBR_REVISED'
);

-- 6. Partitioned event log in Greenplum 7: PARTITION BY RANGE (event_dt), DISTRIBUTED BY (event_id)
CREATE TABLE IF NOT EXISTS core.events_daily (
    event_id BIGINT NOT NULL,
    event_dt DATE NOT NULL,
    loan_id BIGINT,
    event_type VARCHAR(32) NOT NULL,
    source_system VARCHAR(32) NOT NULL,
    payload_bytes INT NOT NULL
) DISTRIBUTED BY (event_id)
PARTITION BY RANGE (event_dt);
COMMENT ON TABLE core.events_daily IS 'Партиционированный журнал событий Greenplum 7 (PARTITION BY RANGE event_dt, DISTRIBUTED BY event_id)';

CREATE TABLE IF NOT EXISTS core.events_daily_2026_10 PARTITION OF core.events_daily
    FOR VALUES FROM ('2026-10-01') TO ('2026-11-01');
CREATE TABLE IF NOT EXISTS core.events_daily_2026_11 PARTITION OF core.events_daily
    FOR VALUES FROM ('2026-11-01') TO ('2026-12-01');
CREATE TABLE IF NOT EXISTS core.events_daily_2026_12 PARTITION OF core.events_daily
    FOR VALUES FROM ('2026-12-01') TO ('2027-01-01');

INSERT INTO core.events_daily (event_id, event_dt, loan_id, event_type, source_system, payload_bytes)
SELECT
    g AS event_id,
    DATE '2026-10-01' + ((g % 75) * INTERVAL '1 day'),
    1 + ((g * 7) % 25000),
    (ARRAY['SCORE_REQ','LIMIT_CHECK','BILLING_SYNC','ALERT_RISK','REPAYMENT_HOOK'])[1 + (g % 5)],
    (ARRAY['SCORING','ABS','CRM','ANTIFRAUD'])[1 + (g % 4)],
    128 + (g % 4096)
FROM generate_series(1, 120000) AS g
WHERE (SELECT COUNT(*) FROM core.events_daily) < 1000;

ANALYZE analytics.dim_branches;
ANALYZE analytics.dim_managers;
ANALYZE risk.loan_portfolio;
ANALYZE core.transactions;
ANALYZE risk.fx_rates_daily;
ANALYZE core.events_daily;
