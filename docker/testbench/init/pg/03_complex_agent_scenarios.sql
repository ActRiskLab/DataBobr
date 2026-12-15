-- Complex enterprise DWH traps for autonomous DataBobr Agent stress-testing.
-- Idempotent: safe to run repeatedly against an existing corp_dwh database.

-- 1. Daily FX rates with intentional weekend gaps, missing RUB, and 1 duplicate (rate_dt, currency) row!
CREATE TABLE IF NOT EXISTS risk.fx_rates_daily (
    rate_dt DATE NOT NULL,
    currency VARCHAR(8) NOT NULL,
    rate_to_rub NUMERIC(12, 4) NOT NULL,
    source VARCHAR(32) NOT NULL DEFAULT 'CBR'
);
COMMENT ON TABLE risk.fx_rates_daily IS 'Курсы валют к RUB (только рабочие дни; для выходных брать последний предыдущий курс, для RUB курс = 1.0).';
CREATE INDEX IF NOT EXISTS idx_fx_rates_dt_ccy ON risk.fx_rates_daily(currency, rate_dt);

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

-- Intentional duplicate key trap on 2026-11-16 USD (revised intraday rate) -> causes fan-out if not deduplicated!
INSERT INTO risk.fx_rates_daily (rate_dt, currency, rate_to_rub, source)
SELECT DATE '2026-11-16', 'USD', 93.1500, 'CBR_REVISED'
WHERE NOT EXISTS (
    SELECT 1 FROM risk.fx_rates_daily
    WHERE rate_dt = DATE '2026-11-16' AND currency = 'USD' AND source = 'CBR_REVISED'
);

-- 2. Clean uppercase regional reference dimension
CREATE TABLE IF NOT EXISTS analytics.dim_regions (
    region_code VARCHAR(16) PRIMARY KEY,
    region_name VARCHAR(64) NOT NULL,
    macro_zone VARCHAR(32) NOT NULL
);
COMMENT ON TABLE analytics.dim_regions IS 'Эталонный справочник регионов (коды в UPPERCASE без пробелов).';

INSERT INTO analytics.dim_regions (region_code, region_name, macro_zone) VALUES
('MSK', 'Москва', 'Центр'),
('SPB', 'Санкт-Петербург', 'Северо-Запад'),
('EKB', 'Екатеринбург', 'Урал'),
('NSK', 'Новосибирск', 'Сибирь'),
('KZN', 'Казань', 'Поволжье'),
('KRD', 'Краснодар', 'Юг'),
('VLD', 'Владивосток', 'Дальний Восток'),
('SOC', 'Сочи', 'Юг')
ON CONFLICT (region_code) DO NOTHING;

-- 3. Customer accounts with dirty join keys, multiple PII fields, and PostgreSQL JSON (non-JSONB!) column
CREATE TABLE IF NOT EXISTS core.customer_accounts (
    account_id BIGSERIAL PRIMARY KEY,
    client_inn VARCHAR(12) NOT NULL,
    phone_number VARCHAR(32),
    passport_series VARCHAR(16),
    region_code VARCHAR(16),
    raw_payload JSON,
    is_vip BOOLEAN NOT NULL DEFAULT false,
    opened_at DATE NOT NULL
);
COMMENT ON TABLE core.customer_accounts IS 'Счета клиентов (содержит PII: client_inn, phone_number, passport_series; грязный region_code и JSON raw_payload).';

INSERT INTO core.customer_accounts (
    client_inn, phone_number, passport_series, region_code, raw_payload, is_vip, opened_at
)
SELECT
    lpad((7700500000::bigint + g)::text, 10, '0') AS client_inn,
    '+7999' || lpad((1000000 + g)::text, 7, '0') AS phone_number,
    '4501 ' || lpad((100000 + (g % 899999))::text, 6, '0') AS passport_series,
    -- Dirty region_code: 70% clean uppercase, 10% lowercase, 8% trailing space, 6% empty string, 6% NULL
    CASE
        WHEN g % 100 < 6 THEN NULL
        WHEN g % 100 < 12 THEN ''
        WHEN g % 100 < 20 THEN (ARRAY['MSK','SPB','EKB','NSK','KZN','KRD','VLD','SOC'])[1 + (g % 8)] || ' '
        WHEN g % 100 < 30 THEN lower((ARRAY['MSK','SPB','EKB','NSK','KZN','KRD','VLD','SOC'])[1 + (g % 8)])
        ELSE (ARRAY['MSK','SPB','EKB','NSK','KZN','KRD','VLD','SOC'])[1 + (g % 8)]
    END AS region_code,
    json_build_object(
        'kyc_tier', CASE WHEN g % 5 = 0 THEN 'GOLD' ELSE 'STD' END,
        'source_app', (ARRAY['ios','android','web','branch'])[1 + (g % 4)],
        'legacy_flag', (g % 7 = 0)
    ) AS raw_payload,
    (g % 10 = 0) AS is_vip,
    DATE '2024-01-01' + (g % 900) AS opened_at
FROM generate_series(1, 10000) AS g
WHERE (SELECT COUNT(*) FROM core.customer_accounts) < 1000;

ANALYZE risk.fx_rates_daily;
ANALYZE analytics.dim_regions;
ANALYZE core.customer_accounts;
