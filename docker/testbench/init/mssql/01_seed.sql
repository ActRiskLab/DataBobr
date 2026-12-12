IF DB_ID('corp_dwh') IS NULL
BEGIN
    CREATE DATABASE corp_dwh;
END
GO
USE corp_dwh;
GO
IF NOT EXISTS (SELECT * FROM sys.schemas WHERE name = 'risk') EXEC('CREATE SCHEMA risk');
IF NOT EXISTS (SELECT * FROM sys.schemas WHERE name = 'analytics') EXEC('CREATE SCHEMA analytics');
IF NOT EXISTS (SELECT * FROM sys.schemas WHERE name = 'core') EXEC('CREATE SCHEMA core');
GO
IF OBJECT_ID('risk.loan_portfolio', 'U') IS NULL
BEGIN
    CREATE TABLE risk.loan_portfolio (
        loan_id BIGINT IDENTITY(1,1) PRIMARY KEY,
        client_inn NVARCHAR(12) NOT NULL,
        segment NVARCHAR(32) NOT NULL,
        principal_amt DECIMAL(18,2) NOT NULL,
        pd_12m DECIMAL(6,4) NOT NULL,
        lgd DECIMAL(6,4) NOT NULL,
        origination_date DATE NOT NULL,
        row_guid UNIQUEIDENTIFIER NOT NULL DEFAULT NEWID(),
        updated_at DATETIME2 NOT NULL DEFAULT SYSUTCDATETIME()
    );
    INSERT INTO risk.loan_portfolio (client_inn, segment, principal_amt, pd_12m, lgd, origination_date) VALUES
    (N'7701234567', N'SME', 15000000.00, 0.0250, 0.4500, '2026-01-15'),
    (N'7702345678', N'CORP', 120000000.00, 0.0110, 0.3500, '2026-02-01'),
    (N'770345678901', N'RETAIL', 850000.00, 0.0520, 0.6000, '2026-03-10');
END
GO
IF OBJECT_ID('risk.pd_lgd_metrics', 'U') IS NULL
BEGIN
    CREATE TABLE risk.pd_lgd_metrics (
        calc_date DATE NOT NULL,
        segment NVARCHAR(32) NOT NULL,
        avg_pd DECIMAL(6,4) NOT NULL,
        avg_lgd DECIMAL(6,4) NOT NULL,
        expected_loss DECIMAL(18,2) NOT NULL,
        PRIMARY KEY (calc_date, segment)
    );
    INSERT INTO risk.pd_lgd_metrics VALUES ('2026-12-01', N'SME', 0.0250, 0.4500, 168750.00);
END
GO
IF OBJECT_ID('analytics.customer_churn', 'U') IS NULL
BEGIN
    CREATE TABLE analytics.customer_churn (
        customer_id BIGINT PRIMARY KEY,
        segment NVARCHAR(32) NOT NULL,
        churn_score DECIMAL(5,4) NOT NULL,
        last_tx_date DATE NULL,
        is_churned BIT NOT NULL DEFAULT 0
    );
    INSERT INTO analytics.customer_churn VALUES (1001, N'SME', 0.1420, '2026-12-05', 0);
END
GO
IF OBJECT_ID('core.transactions', 'U') IS NULL
BEGIN
    CREATE TABLE core.transactions (
        tx_id BIGINT IDENTITY(1,1) PRIMARY KEY,
        loan_id BIGINT NOT NULL,
        tx_ts DATETIME2 NOT NULL DEFAULT SYSUTCDATETIME(),
        amount DECIMAL(18,2) NOT NULL,
        currency NCHAR(3) NOT NULL DEFAULT N'RUB',
        status NVARCHAR(16) NOT NULL
    );
    INSERT INTO core.transactions (loan_id, amount, currency, status) VALUES (1, 250000.00, N'RUB', N'POSTED');
END
GO
CREATE OR ALTER VIEW risk.v_expected_loss_summary AS
SELECT segment,
       COUNT(*) AS loan_count,
       SUM(principal_amt) AS total_ead,
       ROUND(SUM(principal_amt * pd_12m * lgd), 2) AS total_el
FROM risk.loan_portfolio
GROUP BY segment;
GO
IF NOT EXISTS (SELECT 1 FROM sys.server_principals WHERE name = 'analyst_ro')
BEGIN
    CREATE LOGIN analyst_ro WITH PASSWORD = N'RoPassword123!', CHECK_POLICY = OFF;
END
GO
IF NOT EXISTS (SELECT 1 FROM sys.database_principals WHERE name = 'analyst_ro')
BEGIN
    CREATE USER analyst_ro FOR LOGIN analyst_ro;
    ALTER ROLE db_datareader ADD MEMBER analyst_ro;
END
GO
