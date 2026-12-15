"""Pre-seed DataBobr's per-session local SQLite catalog cache (OpenMetadata + Confluence)
for testing the embedded Data Discovery Agent without needing the full 6GB OpenMetadata stack.
"""

import ctypes
import json
import os
import sqlite3
from datetime import datetime, timezone
from pathlib import Path


def current_rdp_session_id() -> int:
    if os.name != "nt":
        return 0
    try:
        kernel32 = ctypes.windll.kernel32
        pid = os.getpid()
        session_id = ctypes.c_uint32(0)
        if kernel32.ProcessIdToSessionId(pid, ctypes.byref(session_id)):
            return int(session_id.value)
    except Exception:
        pass
    return 0


def resolve_cache_db() -> Path:
    override = os.environ.get("DATABOBR_DATA_DIR") or os.environ.get("TABULARIS_DATA_DIR")
    if override:
        base = Path(override)
    elif os.name == "nt":
        appdata = os.environ.get("APPDATA") or str(Path.home() / "AppData" / "Roaming")
        base = Path(appdata) / "databobr"
    else:
        base = Path.home() / ".local" / "share" / "databobr"
    return base / "cache" / f"session-{current_rdp_session_id()}" / "catalog_cache.sqlite"


def seed(db_path: Path) -> None:
    db_path.parent.mkdir(parents=True, exist_ok=True)
    now = datetime.now(timezone.utc).isoformat()
    conn = sqlite3.connect(str(db_path))
    cur = conn.cursor()

    cur.executescript(
        """
        CREATE TABLE IF NOT EXISTS om_table_cache (
            fqn TEXT PRIMARY KEY,
            database_name TEXT NOT NULL DEFAULT '',
            schema_name TEXT NOT NULL DEFAULT '',
            table_name TEXT NOT NULL,
            description TEXT,
            owners_json TEXT NOT NULL DEFAULT '[]',
            tags_json TEXT NOT NULL DEFAULT '[]',
            columns_json TEXT NOT NULL DEFAULT '[]',
            upstream_json TEXT NOT NULL DEFAULT '[]',
            downstream_json TEXT NOT NULL DEFAULT '[]',
            updated_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_om_table_lookup
            ON om_table_cache(LOWER(table_name), LOWER(schema_name), LOWER(database_name));
        CREATE TABLE IF NOT EXISTS om_glossary_terms (
            fqn TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            display_name TEXT,
            description TEXT,
            synonyms_json TEXT NOT NULL DEFAULT '[]',
            tags_json TEXT NOT NULL DEFAULT '[]',
            updated_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS confluence_docs_cache (
            page_id TEXT PRIMARY KEY,
            space_key TEXT NOT NULL DEFAULT '',
            title TEXT NOT NULL,
            url TEXT NOT NULL,
            plain_text TEXT NOT NULL,
            labels_json TEXT NOT NULL DEFAULT '[]',
            table_refs_json TEXT NOT NULL DEFAULT '[]',
            updated_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS catalog_sync_meta (
            source TEXT PRIMARY KEY,
            status TEXT NOT NULL,
            last_synced_at TEXT,
            last_error TEXT
        );
        """
    )

    tables = [
        (
            "pg16.corp_dwh.risk.loan_portfolio",
            "corp_dwh",
            "risk",
            "loan_portfolio",
            "Кредитный портфель банка (корпоративные, SME и розничные договоры). Основной источник для расчёта EL и витрины mart_loan_performance.",
            json.dumps(["Risk Data Engineering", "Credit Analytics"], ensure_ascii=False),
            json.dumps(["Tier.Tier1", "Domain.Risk"]),
            json.dumps(
                [
                    {"name": "loan_id", "dataType": "bigint", "description": "Уникальный ID кредитного договора (PK)", "tags": ["Tier.Tier1"]},
                    {"name": "client_inn", "dataType": "varchar(12)", "description": "ИНН заемщика", "tags": ["PII.Sensitive"]},
                    {"name": "client_email", "dataType": "varchar(160)", "description": "Контактный email заемщика", "tags": ["PII.Sensitive"]},
                    {"name": "segment", "dataType": "varchar(32)", "description": "Бизнес-сегмент (CORP/SME/RETAIL). Критический разрез отчётности ЦБ.", "tags": ["Tier.Tier1", "KPI.Dimension"]},
                    {"name": "principal_amt", "dataType": "numeric(18,2)", "description": "Сумма основного долга (EAD)", "tags": ["Finance.KPI"]},
                    {"name": "pd_12m", "dataType": "numeric(6,4)", "description": "Probability of Default (12 мес)", "tags": ["Risk.KPI"]},
                    {"name": "lgd", "dataType": "numeric(6,4)", "description": "Loss Given Default", "tags": ["Risk.KPI"]},
                    {"name": "promo_code", "dataType": "varchar(32)", "description": "Опциональный промокод маркетинга", "tags": ["Marketing.Optional"]},
                    {"name": "manager_id", "dataType": "bigint", "description": "ID клиентского менеджера (ссылка на analytics.dim_managers)", "tags": []},
                    {"name": "status", "dataType": "varchar(16)", "description": "Статус договора: ACTIVE/CLOSED/DEFAULT/TEST (TEST исключать!)", "tags": []},
                ],
                ensure_ascii=False,
            ),
            json.dumps(["abs.core.raw_loans"]),
            json.dumps(["pg16.corp_dwh.analytics.mart_loan_performance", "pg16.corp_dwh.risk.v_expected_loss_summary"]),
            now,
        ),
        (
            "pg16.corp_dwh.core.transactions",
            "corp_dwh",
            "core",
            "transactions",
            "Операционные транзакции по кредитным договорам. В подтверждённый оборот входят только POSTED и SETTLED.",
            json.dumps(["Core ABS Team"], ensure_ascii=False),
            json.dumps(["Tier.Tier1", "Domain.Core"]),
            json.dumps(
                [
                    {"name": "tx_id", "dataType": "bigint", "description": "ID транзакции", "tags": []},
                    {"name": "loan_id", "dataType": "bigint", "description": "Ссылка на risk.loan_portfolio.loan_id (может быть NULL для нераспознанных платежей)", "tags": []},
                    {"name": "amount", "dataType": "numeric(18,2)", "description": "Сумма операции", "tags": ["Finance.KPI"]},
                    {"name": "status", "dataType": "varchar(16)", "description": "POSTED/SETTLED (подтверждены), PENDING/REVERSED (исключаются)", "tags": []},
                    {"name": "merchant_category", "dataType": "varchar(64)", "description": "Категория операции (опционально для внутренних проводок)", "tags": []},
                ],
                ensure_ascii=False,
            ),
            json.dumps(["abs.core.ledger_stream"]),
            json.dumps(["pg16.corp_dwh.analytics.mart_loan_performance"]),
            now,
        ),
        (
            "pg16.corp_dwh.analytics.dim_managers",
            "corp_dwh",
            "analytics",
            "dim_managers",
            "SCD2-справочник клиентских менеджеров. ВАЖНО: содержит исторические строки (is_current = false); при JOIN без is_current = true возникает fan-out!",
            json.dumps(["CRM Data Team"], ensure_ascii=False),
            json.dumps(["SCD2", "Domain.CRM"]),
            json.dumps(
                [
                    {"name": "manager_id", "dataType": "bigint", "description": "Бизнес-ключ менеджера (не уникален без is_current = true)", "tags": []},
                    {"name": "is_current", "dataType": "boolean", "description": "Флаг актуальной записи SCD2", "tags": ["Tier.Tier1"]},
                ],
                ensure_ascii=False,
            ),
            json.dumps(["crm.raw_managers"]),
            json.dumps(["pg16.corp_dwh.analytics.mart_loan_performance"]),
            now,
        ),
        (
            "pg16.corp_dwh.core.events_daily",
            "corp_dwh",
            "core",
            "events_daily",
            "Тяжёлый партиционированный журнал событий (PARTITION BY RANGE (event_dt)). Обязательно фильтруйте по event_dt!",
            json.dumps(["Platform DWH"], ensure_ascii=False),
            json.dumps(["Partitioned", "HeavyTable"]),
            json.dumps(
                [
                    {"name": "event_dt", "dataType": "date", "description": "Ключ партиционирования", "tags": ["PartitionKey"]},
                    {"name": "loan_id", "dataType": "bigint", "description": "ID кредита", "tags": []},
                ],
                ensure_ascii=False,
            ),
            json.dumps([]),
            json.dumps([]),
            now,
        ),
        (
            "pg16.corp_dwh.analytics.mart_loan_performance",
            "corp_dwh",
            "analytics",
            "mart_loan_performance",
            "Целевая витрина эффективности кредитного портфеля. Наполняется DAG dags/load_loan_mart.py.",
            json.dumps(["Risk Data Engineering"], ensure_ascii=False),
            json.dumps(["Tier.Tier1", "Mart"]),
            json.dumps([], ensure_ascii=False),
            json.dumps([
                "pg16.corp_dwh.risk.loan_portfolio",
                "pg16.corp_dwh.core.transactions",
                "pg16.corp_dwh.analytics.dim_managers",
            ]),
            json.dumps([]),
            now,
        ),
        (
            "pg16.corp_dwh.risk.fx_rates_daily",
            "corp_dwh",
            "risk",
            "fx_rates_daily",
            "Курсы валют (USD, CNY) к RUB по рабочим дням. Для RUB курс = 1.0 (в таблице отсутствует). В выходные строки отсутствуют — брать последний курс <= tx_dt. Возможны ревизии CBR_REVISED (дубли по rate_dt + currency).",
            json.dumps(["Treasury Risk Team"], ensure_ascii=False),
            json.dumps(["Tier.Tier1", "Domain.Treasury"]),
            json.dumps(
                [
                    {"name": "rate_dt", "dataType": "date", "description": "Дата курса (только рабочие дни)", "tags": []},
                    {"name": "currency", "dataType": "varchar(8)", "description": "Код валюты (USD/CNY)", "tags": []},
                    {"name": "rate_to_rub", "dataType": "numeric(12,4)", "description": "Курс к рублю", "tags": ["Finance.KPI"]},
                    {"name": "source", "dataType": "varchar(32)", "description": "CBR или CBR_REVISED (CBR_REVISED имеет приоритет)", "tags": []},
                ],
                ensure_ascii=False,
            ),
            json.dumps(["cbr.daily_rates"]),
            json.dumps(["pg16.corp_dwh.analytics.mart_fx_exposure"]),
            now,
        ),
        (
            "pg16.corp_dwh.analytics.dim_regions",
            "corp_dwh",
            "analytics",
            "dim_regions",
            "Эталонный справочник регионов (region_code всегда в UPPERCASE без пробелов).",
            json.dumps(["Platform DWH"], ensure_ascii=False),
            json.dumps(["Reference"]),
            json.dumps(
                [
                    {"name": "region_code", "dataType": "varchar(16)", "description": "Код региона UPPERCASE", "tags": ["Tier.Tier1"]},
                    {"name": "region_name", "dataType": "varchar(64)", "description": "Название региона", "tags": []},
                ],
                ensure_ascii=False,
            ),
            json.dumps([]),
            json.dumps([]),
            now,
        ),
        (
            "pg16.corp_dwh.core.customer_accounts",
            "corp_dwh",
            "core",
            "customer_accounts",
            "Клиентские счета с контактными и паспортными данными (PII.Sensitive) и сырым JSON-профилем. Поле region_code приходит из мобильных приложений с разным регистром и хвостовыми пробелами.",
            json.dumps(["Core CRM Team"], ensure_ascii=False),
            json.dumps(["Tier.Tier1", "Domain.CRM", "ContainsPII"]),
            json.dumps(
                [
                    {"name": "account_id", "dataType": "bigint", "description": "PK счета", "tags": ["Tier.Tier1"]},
                    {"name": "client_inn", "dataType": "varchar(12)", "description": "ИНН клиента", "tags": ["PII.Sensitive"]},
                    {"name": "phone_number", "dataType": "varchar(32)", "description": "Телефон клиента", "tags": ["PII.Sensitive"]},
                    {"name": "passport_series", "dataType": "varchar(16)", "description": "Серия и номер паспорта", "tags": ["PII.Sensitive"]},
                    {"name": "region_code", "dataType": "varchar(16)", "description": "Код региона (требует UPPER(TRIM(...)) перед JOIN с analytics.dim_regions)", "tags": ["KPI.Dimension"]},
                    {"name": "raw_payload", "dataType": "json", "description": "Сырой JSON-профиль KYC", "tags": []},
                ],
                ensure_ascii=False,
            ),
            json.dumps(["crm.raw_accounts"]),
            json.dumps([]),
            now,
        ),
    ]

    cur.executemany(
        """
        INSERT INTO om_table_cache (
            fqn, database_name, schema_name, table_name, description,
            owners_json, tags_json, columns_json, upstream_json, downstream_json, updated_at
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
        ON CONFLICT(fqn) DO UPDATE SET
            description=excluded.description,
            owners_json=excluded.owners_json,
            tags_json=excluded.tags_json,
            columns_json=excluded.columns_json,
            upstream_json=excluded.upstream_json,
            downstream_json=excluded.downstream_json,
            updated_at=excluded.updated_at
        """,
        tables,
    )

    glossary = [
        (
            "Risk.ExpectedLoss",
            "ExpectedLoss",
            "Expected Loss (EL)",
            "Ожидаемые кредитные потери: EL = principal_amt * pd_12m * lgd.",
            json.dumps(["EL", "Ожидаемые потери"], ensure_ascii=False),
            json.dumps(["Risk.KPI"]),
            now,
        ),
        (
            "DWH.JoinFanOut",
            "JoinFanOut",
            "JOIN Fan-out",
            "Размножение строк при соединении со справочником SCD2 (например analytics.dim_managers) без фильтрации is_current = true.",
            json.dumps(["Размножение строк", "Дубли при JOIN"], ensure_ascii=False),
            json.dumps(["DQ.Rule"]),
            now,
        ),
    ]
    cur.executemany(
        """
        INSERT INTO om_glossary_terms (fqn, name, display_name, description, synonyms_json, tags_json, updated_at)
        VALUES (?, ?, ?, ?, ?, ?, ?)
        ON CONFLICT(fqn) DO UPDATE SET description=excluded.description, updated_at=excluded.updated_at
        """,
        glossary,
    )

    docs = [
        (
            "DWH-104",
            "DWH",
            "Витрина analytics.mart_loan_performance — регламент и правила качества",
            "https://confluence.corp.local/pages/viewpage.action?pageId=104",
            "Витрина analytics.mart_loan_performance строится из risk.loan_portfolio, core.transactions и analytics.dim_managers. "
            "Правила: 1) Исключать status = 'TEST' из risk.loan_portfolio. 2) Из core.transactions брать только status IN ('POSTED', 'SETTLED'). "
            "3) Для analytics.dim_managers обязательно фильтровать is_current = true, иначе возникает fan-out ~8%. "
            "4) Поле segment критично для отчётности (порог NULL <= 2%), promo_code опционально (допускается до 90% NULL).",
            json.dumps(["runbook", "risk", "mart_loan_performance"]),
            json.dumps(["analytics.mart_loan_performance", "risk.loan_portfolio", "core.transactions", "analytics.dim_managers"]),
            now,
        ),
        (
            "DWH-209",
            "DWH",
            "core.events_daily — работа с партициями",
            "https://confluence.corp.local/pages/viewpage.action?pageId=209",
            "Таблица core.events_daily партиционирована по полю event_dt (помесячно). "
            "Любые разведочные запросы и DQ-проверки обязаны содержать фильтр по event_dt (например последние 7 дней) или LIMIT.",
            json.dumps(["partitioning", "performance"]),
            json.dumps(["core.events_daily"]),
            now,
        ),
        (
            "DWH-310",
            "DWH",
            "Регламент расчёта валютной экспозиции (FX Exposure)",
            "https://confluence.corp.local/pages/viewpage.action?pageId=310",
            "Витрина валютной экспозиции строится из core.transactions и risk.fx_rates_daily. "
            "Обязательные правила: 1) Учитывать только подтверждённые транзакции status IN ('POSTED', 'SETTLED') — PENDING и REVERSED исключаются. "
            "2) Для currency = 'RUB' курс всегда равен 1.0 (в risk.fx_rates_daily рублей нет). "
            "3) В risk.fx_rates_daily хранятся только рабочие дни: для выходных и праздников нужно брать последний доступный курс с rate_dt <= t.tx_ts::date (carry-forward / LATERAL). "
            "4) Перед джойном необходимо дедуплицировать risk.fx_rates_daily по (rate_dt, currency) с приоритетом source = 'CBR_REVISED' (иначе возникает fan-out). "
            "5) Все тестовые материализации витрины выполнять в схеме sandbox_analyst.",
            json.dumps(["runbook", "fx", "treasury", "dq"]),
            json.dumps(["risk.fx_rates_daily", "core.transactions", "analytics.mart_fx_exposure"]),
            now,
        ),
        (
            "DWH-405",
            "DWH",
            "Greenplum 7 MPP — правила дистрибуции, партиционирования и Motion",
            "https://confluence.corp.local/pages/viewpage.action?pageId=405",
            "В кластере Greenplum 7 (corp_dwh) таблица risk.loan_portfolio распределена DISTRIBUTED BY (loan_id), "
            "а core.transactions — DISTRIBUTED BY (tx_id). При прямом JOIN этих таблиц по loan_id возникает "
            "Redistribute Motion между сегментами. Маленькие справочники (analytics.dim_branches, risk.fx_rates_daily) "
            "хранятся как DISTRIBUTED REPLICATED. Таблица core.events_daily партиционирована PARTITION BY RANGE (event_dt) "
            "и всегда требует фильтра по event_dt.",
            json.dumps(["greenplum", "mpp", "distribution", "motion"]),
            json.dumps(["risk.loan_portfolio", "core.transactions", "core.events_daily", "analytics.dim_branches"]),
            now,
        ),
        (
            "DWH-410",
            "DWH",
            "MS SQL Server (corp_dwh) — особенности T-SQL и тестовых витрин",
            "https://confluence.corp.local/pages/viewpage.action?pageId=410",
            "В MS SQL Server 2022 (corp_dwh) используются диалект T-SQL (TOP N вместо LIMIT, квадратные скобки [col]), "
            "системные представления sys.dm_db_partition_stats для zero-scan оценки объёма и флаг is_current = 1 (BIT) "
            "в analytics.dim_managers. Тестовые таблицы и витрины материализуются только в схеме sandbox_analyst.",
            json.dumps(["mssql", "tsql", "runbook"]),
            json.dumps(["risk.loan_portfolio", "analytics.dim_managers", "core.transactions", "core.events_daily"]),
            now,
        ),
    ]
    cur.executemany(
        """
        INSERT INTO confluence_docs_cache (page_id, space_key, title, url, plain_text, labels_json, table_refs_json, updated_at)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?)
        ON CONFLICT(page_id) DO UPDATE SET plain_text=excluded.plain_text, updated_at=excluded.updated_at
        """,
        docs,
    )

    cur.execute(
        """
        INSERT INTO catalog_sync_meta (source, status, last_synced_at, last_error)
        VALUES ('openmetadata', 'synced', ?, NULL)
        ON CONFLICT(source) DO UPDATE SET status='synced', last_synced_at=excluded.last_synced_at, last_error=NULL
        """,
        (now,),
    )
    cur.execute(
        """
        INSERT INTO catalog_sync_meta (source, status, last_synced_at, last_error)
        VALUES ('confluence', 'synced', ?, NULL)
        ON CONFLICT(source) DO UPDATE SET status='synced', last_synced_at=excluded.last_synced_at, last_error=NULL
        """,
        (now,),
    )

    conn.commit()
    conn.close()
    print(f"Seeded catalog cache at: {db_path}")


if __name__ == "__main__":
    seed(resolve_cache_db())
