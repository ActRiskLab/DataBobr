-- Seed script for PostgreSQL 16 & PostgreSQL 12 (GP 7 catalog baseline)
CREATE SCHEMA IF NOT EXISTS risk;
CREATE SCHEMA IF NOT EXISTS analytics;
CREATE SCHEMA IF NOT EXISTS core;

CREATE SEQUENCE IF NOT EXISTS risk.audit_seq START 100;

CREATE TABLE risk.loan_portfolio (
    loan_id BIGSERIAL PRIMARY KEY,
    client_inn VARCHAR(12) NOT NULL,
    segment VARCHAR(32) NOT NULL,
    principal_amt NUMERIC(18,2) NOT NULL,
    pd_12m NUMERIC(6,4) NOT NULL,
    lgd NUMERIC(6,4) NOT NULL,
    origination_date DATE NOT NULL,
    extra_meta JSONB DEFAULT '{}'::jsonb
);
COMMENT ON TABLE risk.loan_portfolio IS 'Кредитный портфель корпоративных и розничных заемщиков';
COMMENT ON COLUMN risk.loan_portfolio.pd_12m IS 'Probability of Default на горизонте 12 месяцев';
COMMENT ON COLUMN risk.loan_portfolio.lgd IS 'Loss Given Default (доля потерь при дефолте)';

CREATE TABLE risk.pd_lgd_metrics (
    calc_date DATE NOT NULL,
    segment VARCHAR(32) NOT NULL,
    avg_pd NUMERIC(6,4) NOT NULL,
    avg_lgd NUMERIC(6,4) NOT NULL,
    expected_loss NUMERIC(18,2) NOT NULL,
    PRIMARY KEY (calc_date, segment)
);
COMMENT ON TABLE risk.pd_lgd_metrics IS 'Агрегированные риск-метрики ожидаемых потерь (EL = EAD * PD * LGD)';

CREATE TABLE analytics.customer_churn (
    customer_id BIGINT PRIMARY KEY,
    segment VARCHAR(32) NOT NULL,
    churn_score NUMERIC(5,4) NOT NULL,
    last_tx_date DATE,
    is_churned BOOLEAN NOT NULL DEFAULT false
);

CREATE TABLE core.transactions (
    tx_id BIGSERIAL PRIMARY KEY,
    loan_id BIGINT REFERENCES risk.loan_portfolio(loan_id),
    tx_ts TIMESTAMPTZ NOT NULL DEFAULT now(),
    amount NUMERIC(18,2) NOT NULL,
    currency CHAR(3) NOT NULL DEFAULT 'RUB',
    status VARCHAR(16) NOT NULL
);

CREATE INDEX idx_loan_segment ON risk.loan_portfolio(segment);
CREATE INDEX idx_tx_status_ts ON core.transactions(status, tx_ts);

INSERT INTO risk.loan_portfolio (client_inn, segment, principal_amt, pd_12m, lgd, origination_date, extra_meta) VALUES
('7701234567', 'SME', 15000000.00, 0.0250, 0.4500, '2026-01-15', '{"rating":"BB","branch":"MSK"}'),
('7702345678', 'CORP', 120000000.00, 0.0110, 0.3500, '2026-02-01', '{"rating":"A-","branch":"SPB"}'),
('770345678901', 'RETAIL', 850000.00, 0.0520, 0.6000, '2026-03-10', '{"channel":"mobile"}');

INSERT INTO risk.pd_lgd_metrics (calc_date, segment, avg_pd, avg_lgd, expected_loss) VALUES
('2026-12-01', 'SME', 0.0250, 0.4500, 168750.00),
('2026-12-01', 'CORP', 0.0110, 0.3500, 462000.00),
('2026-12-01', 'RETAIL', 0.0520, 0.6000, 26520.00);

INSERT INTO analytics.customer_churn (customer_id, segment, churn_score, last_tx_date, is_churned) VALUES
(1001, 'SME', 0.1420, '2026-12-05', false),
(1002, 'RETAIL', 0.8730, '2026-09-18', true),
(1003, 'CORP', 0.0410, '2026-12-10', false);

INSERT INTO core.transactions (loan_id, amount, currency, status) VALUES
(1, 250000.00, 'RUB', 'POSTED'),
(2, 1500000.00, 'RUB', 'POSTED'),
(3, 18500.00, 'RUB', 'PENDING');

CREATE OR REPLACE VIEW risk.v_expected_loss_summary AS
SELECT segment,
       COUNT(*) AS loan_count,
       SUM(principal_amt) AS total_ead,
       ROUND(SUM(principal_amt * pd_12m * lgd), 2) AS total_el
FROM risk.loan_portfolio
GROUP BY segment;

CREATE OR REPLACE FUNCTION risk.calc_expected_loss(p_ead NUMERIC, p_pd NUMERIC, p_lgd NUMERIC)
RETURNS NUMERIC AS $$
BEGIN
    RETURN ROUND(p_ead * p_pd * p_lgd, 2);
END;
$$ LANGUAGE plpgsql IMMUTABLE;

CREATE OR REPLACE PROCEDURE risk.refresh_metrics_stub()
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM 1;
END;
$$;

-- Strict Read-Only role
DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'analyst_ro') THEN
        CREATE ROLE analyst_ro LOGIN PASSWORD 'RoPassword123!';
    END IF;
END $$;

GRANT USAGE ON SCHEMA risk, analytics, core TO analyst_ro;
GRANT SELECT ON ALL TABLES IN SCHEMA risk, analytics, core TO analyst_ro;
ALTER DEFAULT PRIVILEGES IN SCHEMA risk GRANT SELECT ON TABLES TO analyst_ro;
ALTER DEFAULT PRIVILEGES IN SCHEMA analytics GRANT SELECT ON TABLES TO analyst_ro;
ALTER DEFAULT PRIVILEGES IN SCHEMA core GRANT SELECT ON TABLES TO analyst_ro;
