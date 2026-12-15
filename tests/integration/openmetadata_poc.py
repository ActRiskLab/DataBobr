#!/usr/bin/env python3
"""
Test Suite C: Live OpenMetadata 2.1.1 REST API + MCP Endpoint + Local SQLite Cache PoC
"""
import base64
import json
import os
import sqlite3
import urllib.error
import urllib.request
from pathlib import Path

REPO_ROOT = Path(os.environ.get("DATABOBR_ROOT", Path(__file__).resolve().parents[2]))
OUT_DIR = Path(os.environ.get("DATABOBR_TEST_OUT", REPO_ROOT / "tests" / "integration" / ".out"))
BASE = os.environ.get("OPENMETADATA_URL", "http://127.0.0.1:8585")


def http_req(method: str, path: str, data=None, headers=None):
    h = dict(headers or {})
    body = None
    if data is not None:
        body = json.dumps(data).encode("utf-8")
        h.setdefault("Content-Type", "application/json")
    req = urllib.request.Request(f"{BASE}{path}", data=body, headers=h, method=method)
    try:
        with urllib.request.urlopen(req, timeout=15) as resp:
            return resp.status, resp.read().decode("utf-8")
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode("utf-8")


def api(method: str, path: str, token: str, data=None):
    st, body = http_req(method, path, data=data, headers={"Authorization": f"Bearer {token}"})
    return st, (json.loads(body) if body else {})


def ensure_put(path: str, token: str, payload: dict):
    st, obj = api("PUT", path, token, payload)
    if st not in (200, 201):
        raise RuntimeError(f"PUT {path} failed ({st}): {obj}")
    return obj


def main():
    pw_b64 = base64.b64encode(b"admin").decode()
    st, login_res = http_req("POST", "/api/v1/users/login", {"email": "admin@open-metadata.org", "password": pw_b64})
    if st != 200:
        raise RuntimeError(f"Login failed: {st} {login_res}")
    token = json.loads(login_res)["accessToken"]
    print("[OK] Authenticated to OpenMetadata 2.1.1 as admin")

    # 1. Create Database Services (PG16 + MSSQL2022)
    pg_svc = ensure_put("/api/v1/services/databaseServices", token, {
        "name": "corp_pg16",
        "serviceType": "Postgres",
        "description": "Corporate DWH PostgreSQL / Greenplum proxy",
        "connection": {
            "config": {
                "type": "Postgres",
                "scheme": "postgresql+psycopg2",
                "username": "analyst_ro",
                "authType": {"password": "RoPassword123!"},
                "hostPort": "127.0.0.1:15432",
                "database": "corp_dwh",
            }
        },
    })
    mssql_svc = ensure_put("/api/v1/services/databaseServices", token, {
        "name": "corp_mssql2022",
        "serviceType": "Mssql",
        "description": "Corporate Risk MS SQL 2022",
        "connection": {
            "config": {
                "type": "Mssql",
                "scheme": "mssql+pytds",
                "username": "analyst_ro",
                "password": "RoPassword123!",
                "hostPort": "127.0.0.1:11433",
                "database": "corp_dwh",
            }
        },
    })
    print(f"[OK] Services created: {pg_svc['fullyQualifiedName']}, {mssql_svc['fullyQualifiedName']}")

    # 2. Create Database & Schema
    db = ensure_put("/api/v1/databases", token, {"name": "corp_dwh", "service": "corp_pg16"})
    schema_risk = ensure_put("/api/v1/databaseSchemas", token, {"name": "risk", "database": db["fullyQualifiedName"]})
    schema_core = ensure_put("/api/v1/databaseSchemas", token, {"name": "core", "database": db["fullyQualifiedName"]})

    # 3. Create Glossary & Terms
    glossary = ensure_put("/api/v1/glossaries", token, {
        "name": "RiskGlossary",
        "displayName": "Корпоративный риск-глоссарий",
        "description": "Единые определения метрик кредитного риска для аналитиков, риск-инженеров и ИИ",
    })
    for term_name, disp, desc in [
        ("PD", "Probability of Default (PD)", "Вероятность дефолта заемщика на горизонте 12 месяцев (базовая шкала 0..1)"),
        ("LGD", "Loss Given Default (LGD)", "Доля потерь при наступлении дефолта с учетом обеспечения (0..1)"),
        ("ExpectedLoss", "Expected Loss (EL)", "Ожидаемые кредитные потери: EL = EAD * PD * LGD в рублях"),
    ]:
        ensure_put("/api/v1/glossaryTerms", token, {
            "name": term_name,
            "displayName": disp,
            "description": desc,
            "glossary": glossary["fullyQualifiedName"],
        })
    print("[OK] Created RiskGlossary (PD, LGD, ExpectedLoss)")

    # 4. Create Tables with Russian/English descriptions, PII tags, and Glossary Term tags
    t_loan = ensure_put("/api/v1/tables", token, {
        "name": "loan_portfolio",
        "databaseSchema": schema_risk["fullyQualifiedName"],
        "description": "Витрина активного кредитного портфеля (используется для расчета EL и регуляторной отчетности)",
        "columns": [
            {"name": "loan_id", "dataType": "BIGINT", "description": "Уникальный суррогатный ID кредитного договора"},
            {
                "name": "client_inn",
                "dataType": "VARCHAR",
                "dataLength": 12,
                "description": "ИНН заемщика (ПДн / чувствительное поле)",
                "tags": [{"tagFQN": "PII.Sensitive", "source": "Classification", "labelType": "Manual", "state": "Confirmed"}],
            },
            {"name": "segment", "dataType": "VARCHAR", "dataLength": 32, "description": "Бизнес-сегмент: CORP, SME, RETAIL"},
            {"name": "principal_amt", "dataType": "NUMERIC", "description": "Текущий остаток ссудной задолженности (EAD), руб."},
            {
                "name": "pd_12m",
                "dataType": "NUMERIC",
                "description": "Вероятность дефолта 12м (откалибрована по модели v4.2)",
                "tags": [{"tagFQN": "RiskGlossary.PD", "source": "Glossary", "labelType": "Manual", "state": "Confirmed"}],
            },
            {
                "name": "lgd",
                "dataType": "NUMERIC",
                "description": "Доля потерь при дефолте с учетом дисконта залога",
                "tags": [{"tagFQN": "RiskGlossary.LGD", "source": "Glossary", "labelType": "Manual", "state": "Confirmed"}],
            },
            {"name": "origination_date", "dataType": "DATE", "description": "Дата выдачи кредита"},
            {"name": "extra_meta", "dataType": "JSON", "description": "Дополнительные атрибуты сделки (рейтинг, филиал)"},
        ],
    })
    t_metrics = ensure_put("/api/v1/tables", token, {
        "name": "pd_lgd_metrics",
        "databaseSchema": schema_risk["fullyQualifiedName"],
        "description": "Ежедневная витрина агрегированных ожидаемых потерь по сегментам",
        "columns": [
            {"name": "calc_date", "dataType": "DATE", "description": "Отчетная дата расчета"},
            {"name": "segment", "dataType": "VARCHAR", "dataLength": 32, "description": "Сегмент портфеля"},
            {"name": "avg_pd", "dataType": "NUMERIC", "description": "Средневзвешенный PD"},
            {"name": "avg_lgd", "dataType": "NUMERIC", "description": "Средневзвешенный LGD"},
            {
                "name": "expected_loss",
                "dataType": "NUMERIC",
                "description": "Итоговый Expected Loss (EL = SUM(principal_amt * pd_12m * lgd))",
                "tags": [{"tagFQN": "RiskGlossary.ExpectedLoss", "source": "Glossary", "labelType": "Manual", "state": "Confirmed"}],
            },
        ],
    })
    print(f"[OK] Tables registered: {t_loan['fullyQualifiedName']}, {t_metrics['fullyQualifiedName']}")

    # 5. Add Lineage edge: loan_portfolio -> pd_lgd_metrics
    st_lin, lin_res = api("PUT", "/api/v1/lineage", token, {
        "edge": {
            "fromEntity": {"id": t_loan["id"], "type": "table"},
            "toEntity": {"id": t_metrics["id"], "type": "table"},
            "lineageDetails": {"sqlQuery": "INSERT INTO risk.pd_lgd_metrics SELECT current_date, segment, AVG(pd_12m), AVG(lgd), SUM(principal_amt*pd_12m*lgd) FROM risk.loan_portfolio GROUP BY segment;"},
        }
    })
    print(f"[{'OK' if st_lin in (200, 201) else 'WARN'}] Lineage PUT status={st_lin}")

    # 6. Probe OpenMetadata MCP server (/mcp)
    mcp_headers = {
        "Authorization": f"Bearer {token}",
        "Accept": "application/json, text/event-stream",
    }
    st_tools, tools_body = http_req("POST", "/mcp", {
        "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}
    }, mcp_headers)
    print(f"\n[MCP /mcp tools/list] HTTP {st_tools}")
    mcp_tools = []
    if st_tools == 200:
        tools_json = json.loads(tools_body)
        mcp_tools = [t["name"] for t in tools_json.get("result", {}).get("tools", [])]
        print(f"  Exposed MCP tools ({len(mcp_tools)}): {mcp_tools}")

        # Call search_metadata or get_entity_details if available
        if "search_metadata" in mcp_tools:
            st_call, call_body = http_req("POST", "/mcp", {
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {"name": "search_metadata", "arguments": {"query": "loan_portfolio", "limit": 5}}
            }, mcp_headers)
            print(f"  [MCP tools/call search_metadata] HTTP {st_call}: {call_body[:400]}")

    # 7. Sync OpenMetadata REST -> Local SQLite Cache (PoC for DataBobr integration)
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    cache_path = OUT_DIR / "tmp_om_cache.sqlite"
    if cache_path.exists():
        cache_path.unlink()
    conn = sqlite3.connect(cache_path)
    conn.execute("""
        CREATE TABLE om_table_cache (
            fqn TEXT PRIMARY KEY,
            service TEXT,
            schema_name TEXT,
            table_name TEXT,
            description TEXT,
            columns_json TEXT,
            upstream_fqns TEXT,
            synced_at TEXT DEFAULT CURRENT_TIMESTAMP
        )
    """)

    st_list, list_res = api("GET", "/api/v1/tables?database=corp_pg16.corp_dwh&fields=columns,tags,owners&limit=50", token)
    for tbl in list_res.get("data", []):
        fqn = tbl["fullyQualifiedName"]
        # fetch lineage for table
        _, lin = api("GET", f"/api/v1/lineage/table/name/{fqn}?upstreamDepth=1&downstreamDepth=1", token)
        upstreams = [n["fullyQualifiedName"] for n in lin.get("nodes", []) if n.get("fullyQualifiedName") != fqn]
        cols_meta = []
        for c in tbl.get("columns", []):
            cols_meta.append({
                "name": c["name"],
                "dataType": c.get("dataType"),
                "description": c.get("description", ""),
                "tags": [t["tagFQN"] for t in c.get("tags", [])],
            })
        conn.execute(
            "INSERT OR REPLACE INTO om_table_cache (fqn, service, schema_name, table_name, description, columns_json, upstream_fqns) VALUES (?,?,?,?,?,?,?)",
            (fqn, "corp_pg16", tbl["databaseSchema"]["name"], tbl["name"], tbl.get("description", ""), json.dumps(cols_meta, ensure_ascii=False), json.dumps(upstreams, ensure_ascii=False)),
        )
    conn.commit()

    # Compare raw Tabularis describe vs OpenMetadata-enriched describe
    row = conn.execute("SELECT fqn, description, columns_json, upstream_fqns FROM om_table_cache WHERE table_name='loan_portfolio'").fetchone()
    conn.close()
    summary = {
        "om_version": "2.1.1",
        "mcp_endpoint": f"{BASE}/mcp",
        "mcp_tools": mcp_tools,
        "cached_loan_portfolio": {
            "fqn": row[0],
            "description": row[1],
            "columns": json.loads(row[2]),
            "related_lineage": json.loads(row[3]),
        } if row else None,
    }
    (OUT_DIR / "om_poc_results.json").write_text(json.dumps(summary, indent=2, ensure_ascii=False), encoding="utf-8")
    print(f"\n[OK] Synced OpenMetadata into {cache_path} and saved summary to om_poc_results.json")


if __name__ == "__main__":
    main()
