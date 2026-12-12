-- Seed script for PostgreSQL 9.6 (Greenplum 6 catalog proxy - no CREATE PROCEDURE!)
CREATE SCHEMA IF NOT EXISTS risk;
CREATE SCHEMA IF NOT EXISTS analytics;
CREATE SCHEMA IF NOT EXISTS core;

CREATE SEQUENCE risk.audit_seq START 100;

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
COMMENT ON TABLE risk.loan_portfolio IS 'Кредитный портфель (GP6 / PG9.6 proxy)';

CREATE TABLE risk.pd_lgd_metrics (
    calc_date DATE NOT NULL,
    segment VARCHAR(32) NOT NULL,
    avg_pd NUMERIC(6,4) NOT NULL,
    avg_lgd NUMERIC(6,4) NOT NULL,
    expected_loss NUMERIC(18,2) NOT NULL,
    PRIMARY KEY (calc_date, segment)
);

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

INSERT INTO risk.loan_portfolio (client_inn, segment, principal_amt, pd_12m, lgd, origination_date, extra_meta) VALUES
('7701234567', 'SME', 15000000.00, 0.0250, 0.4500, '2026-01-15', '{"rating":"BB"}'),
('7702345678', 'CORP', 120000000.00, 0.0110, 0.3500, '2026-02-01', '{"rating":"A-"}');

INSERT INTO risk.pd_lgd_metrics VALUES ('2026-12-01', 'SME', 0.0250, 0.4500, 168750.00);
INSERT INTO analytics.customer_churn VALUES (1001, 'SME', 0.1420, '2026-12-05', false);
INSERT INTO core.transactions (loan_id, amount, currency, status) VALUES (1, 250000.00, 'RUB', 'POSTED');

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

CREATE ROLE analyst_ro LOGIN PASSWORD 'RoPassword123!';
GRANT USAGE ON SCHEMA risk, analytics, core TO analyst_ro;
GRANT SELECT ON ALL TABLES IN SCHEMA risk, analytics, core TO analyst_ro;
