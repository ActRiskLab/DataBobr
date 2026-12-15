-- Enriched corporate DWH demo dataset for MS SQL Server 2022 (`corp_dwh`).
-- Idempotent T-SQL script for DataBobr Agent multi-dialect testing.
USE corp_dwh;
GO

IF NOT EXISTS (SELECT 1 FROM sys.schemas WHERE name = 'sandbox_analyst')
    EXEC('CREATE SCHEMA sandbox_analyst');
GO

-- 1. Branch reference table
IF OBJECT_ID('analytics.dim_branches', 'U') IS NULL
BEGIN
    CREATE TABLE analytics.dim_branches (
        branch_code NVARCHAR(16) PRIMARY KEY,
        branch_name NVARCHAR(128) NOT NULL,
        region NVARCHAR(64) NOT NULL,
        is_active BIT NOT NULL DEFAULT 1
    );
    INSERT INTO analytics.dim_branches (branch_code, branch_name, region, is_active) VALUES
    (N'MSK-01', N'Москва Центр', N'Центральный', 1),
    (N'MSK-02', N'Москва Сити', N'Центральный', 1),
    (N'SPB-01', N'Санкт-Петербург Нева', N'Северо-Западный', 1),
    (N'EKB-01', N'Екатеринбург Урал', N'Уральский', 1),
    (N'NSK-01', N'Новосибирск Сибирь', N'Сибирский', 1),
    (N'KZN-01', N'Казань Волга', N'Приволжский', 1),
    (N'KRD-01', N'Краснодар Юг', N'Южный', 1),
    (N'VLD-01', N'Владивосток Восток', N'Дальневосточный', 1),
    (N'OLD-99', N'Архивный филиал (legacy)', N'Центральный', 0);
END
GO

-- 2. Managers SCD2 dimension (500 current + 40 historical duplicates -> ~8% fan-out if is_current = 1 omitted)
IF OBJECT_ID('analytics.dim_managers', 'U') IS NULL
BEGIN
    CREATE TABLE analytics.dim_managers (
        manager_sk BIGINT IDENTITY(1,1) PRIMARY KEY,
        manager_id BIGINT NOT NULL,
        full_name NVARCHAR(128) NOT NULL,
        branch_code NVARCHAR(16) NULL,
        team_name NVARCHAR(64) NULL,
        is_current BIT NOT NULL DEFAULT 1,
        valid_from DATE NOT NULL,
        valid_to DATE NULL
    );
    CREATE INDEX idx_dim_managers_id ON analytics.dim_managers(manager_id);

    ;WITH nums AS (
        SELECT TOP (500) ROW_NUMBER() OVER (ORDER BY (SELECT NULL)) AS g
        FROM sys.all_objects a CROSS JOIN sys.all_objects b
    )
    INSERT INTO analytics.dim_managers (manager_id, full_name, branch_code, team_name, is_current, valid_from, valid_to)
    SELECT
        g,
        CONCAT(N'Manager #', g),
        CHOOSE(1 + (g % 8), N'MSK-01', N'MSK-02', N'SPB-01', N'EKB-01', N'NSK-01', N'KZN-01', N'KRD-01', N'VLD-01'),
        CHOOSE(1 + (g % 4), N'Corporate Sales', N'SME Growth', N'Retail Direct', N'Key Accounts'),
        1,
        DATEADD(DAY, g % 180, '2025-01-01'),
        NULL
    FROM nums;

    ;WITH hist AS (
        SELECT TOP (40) ROW_NUMBER() OVER (ORDER BY (SELECT NULL)) AS g
        FROM sys.all_objects
    )
    INSERT INTO analytics.dim_managers (manager_id, full_name, branch_code, team_name, is_current, valid_from, valid_to)
    SELECT
        g,
        CONCAT(N'Manager #', g, N' (prev)'),
        N'OLD-99',
        N'Legacy Team',
        0,
        '2024-01-01',
        '2024-12-31'
    FROM hist;
END
GO

-- 3. Expand risk.loan_portfolio with realistic NULL segment, PII email, optional promo_code, orphan manager_id, TEST rows
ALTER TABLE risk.loan_portfolio ALTER COLUMN segment NVARCHAR(32) NULL;
IF COL_LENGTH('risk.loan_portfolio', 'client_email') IS NULL
    ALTER TABLE risk.loan_portfolio ADD client_email NVARCHAR(160) NULL;
IF COL_LENGTH('risk.loan_portfolio', 'promo_code') IS NULL
    ALTER TABLE risk.loan_portfolio ADD promo_code NVARCHAR(32) NULL;
IF COL_LENGTH('risk.loan_portfolio', 'manager_id') IS NULL
    ALTER TABLE risk.loan_portfolio ADD manager_id BIGINT NULL;
IF COL_LENGTH('risk.loan_portfolio', 'status') IS NULL
    ALTER TABLE risk.loan_portfolio ADD status NVARCHAR(16) NULL DEFAULT N'ACTIVE';
GO

IF (SELECT COUNT(*) FROM risk.loan_portfolio) < 1000
BEGIN
    ;WITH nums AS (
        SELECT TOP (10000) ROW_NUMBER() OVER (ORDER BY (SELECT NULL)) AS g
        FROM sys.all_objects a CROSS JOIN sys.all_objects b
    )
    INSERT INTO risk.loan_portfolio (
        client_inn, segment, principal_amt, pd_12m, lgd, origination_date,
        client_email, promo_code, manager_id, status
    )
    SELECT
        RIGHT(CONCAT('0000000000', CAST(7700000000 + g AS VARCHAR(20))), 10),
        CASE
            WHEN g % 100 < 14 THEN NULL
            WHEN g % 3 = 0 THEN N'CORP'
            WHEN g % 3 = 1 THEN N'SME'
            ELSE N'RETAIL'
        END,
        CAST(50000 + ((g * 3719) % 25000000) AS DECIMAL(18, 2)),
        CAST(0.005 + ((g * 17) % 120) / 1000.0 AS DECIMAL(6, 4)),
        CAST(0.25 + ((g * 13) % 55) / 100.0 AS DECIMAL(6, 4)),
        DATEADD(DAY, (g * 7) % 345, '2026-01-01'),
        CASE WHEN g % 100 < 12 THEN NULL ELSE CONCAT(N'client_', g, N'@corp-demo.local') END,
        CASE WHEN g % 100 < 22 THEN CONCAT(N'PROMO2026_', 1 + (g % 5)) ELSE NULL END,
        CASE WHEN g % 100 < 6 THEN 9000 + (g % 50) ELSE 1 + (g % 500) END,
        CASE
            WHEN g % 100 < 3 THEN N'TEST'
            WHEN g % 100 < 10 THEN N'DEFAULT'
            WHEN g % 100 < 35 THEN N'CLOSED'
            ELSE N'ACTIVE'
        END
    FROM nums;
END
GO

-- 4. Expand core.transactions to 50,000 rows
ALTER TABLE core.transactions ALTER COLUMN loan_id BIGINT NULL;
IF COL_LENGTH('core.transactions', 'merchant_category') IS NULL
    ALTER TABLE core.transactions ADD merchant_category NVARCHAR(64) NULL;
IF COL_LENGTH('core.transactions', 'payment_channel') IS NULL
    ALTER TABLE core.transactions ADD payment_channel NVARCHAR(32) NULL;
GO

IF (SELECT COUNT(*) FROM core.transactions) < 5000
BEGIN
    ;WITH nums AS (
        SELECT TOP (50000) ROW_NUMBER() OVER (ORDER BY (SELECT NULL)) AS g
        FROM sys.all_objects a CROSS JOIN sys.all_objects b
    )
    INSERT INTO core.transactions (loan_id, tx_ts, amount, currency, status, merchant_category, payment_channel)
    SELECT
        CASE WHEN g % 100 < 3 THEN NULL ELSE 1 + ((g * 19) % 10000) END,
        DATEADD(SECOND, g % 86400, DATEADD(DAY, g % 345, CAST('2026-01-01' AS DATETIME2))),
        CAST(1500 + ((g * 997) % 1800000) AS DECIMAL(18, 2)),
        CHOOSE(1 + (g % 6), N'RUB', N'RUB', N'RUB', N'RUB', N'CNY', N'USD'),
        CASE
            WHEN g % 100 < 65 THEN N'POSTED'
            WHEN g % 100 < 85 THEN N'SETTLED'
            WHEN g % 100 < 94 THEN N'PENDING'
            ELSE N'REVERSED'
        END,
        CASE
            WHEN g % 100 < 22 THEN NULL
            ELSE CHOOSE(1 + (g % 5), N'REPAYMENT', N'DISBURSEMENT', N'FEE', N'INTEREST', N'PENALTY')
        END,
        CHOOSE(1 + (g % 5), N'SBP', N'SWIFT_ALT', N'INTERNAL', N'CARD', N'CASH')
    FROM nums;
END
GO

-- 5. Daily FX rates with weekend gaps & duplicate CBR_REVISED
IF OBJECT_ID('risk.fx_rates_daily', 'U') IS NULL
BEGIN
    CREATE TABLE risk.fx_rates_daily (
        rate_dt DATE NOT NULL,
        currency NVARCHAR(8) NOT NULL,
        rate_to_rub DECIMAL(12, 4) NOT NULL,
        source NVARCHAR(32) NOT NULL DEFAULT N'CBR'
    );
    ;WITH days AS (
        SELECT TOP (349) DATEADD(DAY, ROW_NUMBER() OVER (ORDER BY (SELECT NULL)) - 1, CAST('2026-01-01' AS DATE)) AS d
        FROM sys.all_objects
    )
    INSERT INTO risk.fx_rates_daily (rate_dt, currency, rate_to_rub, source)
    SELECT
        d,
        c.currency,
        CASE WHEN c.currency = N'USD'
             THEN CAST(90.50 + ((DATEPART(DAYOFYEAR, d) * 13) % 550) / 100.0 AS DECIMAL(12, 4))
             ELSE CAST(12.40 + ((DATEPART(DAYOFYEAR, d) * 7) % 90) / 100.0 AS DECIMAL(12, 4))
        END,
        N'CBR'
    FROM days
    CROSS JOIN (VALUES (N'USD'), (N'CNY')) AS c(currency)
    WHERE ((DATEPART(WEEKDAY, d) + @@DATEFIRST - 2) % 7) + 1 <= 5;

    INSERT INTO risk.fx_rates_daily (rate_dt, currency, rate_to_rub, source)
    VALUES ('2026-11-16', N'USD', 93.1500, N'CBR_REVISED');
END
GO

-- 6. Heavy events log (50,000 rows)
IF OBJECT_ID('core.events_daily', 'U') IS NULL
BEGIN
    CREATE TABLE core.events_daily (
        event_id BIGINT NOT NULL,
        event_dt DATE NOT NULL,
        loan_id BIGINT NULL,
        event_type NVARCHAR(32) NOT NULL,
        source_system NVARCHAR(32) NOT NULL,
        payload_bytes INT NOT NULL,
        PRIMARY KEY (event_dt, event_id)
    );
    ;WITH nums AS (
        SELECT TOP (50000) ROW_NUMBER() OVER (ORDER BY (SELECT NULL)) AS g
        FROM sys.all_objects a CROSS JOIN sys.all_objects b
    )
    INSERT INTO core.events_daily (event_id, event_dt, loan_id, event_type, source_system, payload_bytes)
    SELECT
        g,
        DATEADD(DAY, g % 75, CAST('2026-10-01' AS DATE)),
        1 + ((g * 7) % 10000),
        CHOOSE(1 + (g % 5), N'SCORE_REQ', N'LIMIT_CHECK', N'BILLING_SYNC', N'ALERT_RISK', N'REPAYMENT_HOOK'),
        CHOOSE(1 + (g % 4), N'SCORING', N'ABS', N'CRM', N'ANTIFRAUD'),
        128 + (g % 4096)
    FROM nums;
END
GO

UPDATE STATISTICS analytics.dim_branches;
UPDATE STATISTICS analytics.dim_managers;
UPDATE STATISTICS risk.loan_portfolio;
UPDATE STATISTICS core.transactions;
UPDATE STATISTICS risk.fx_rates_daily;
UPDATE STATISTICS core.events_daily;
GO
