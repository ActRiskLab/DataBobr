#!/usr/bin/env python3
"""
Test Suite A: Direct JSON-RPC stdio plugin compatibility tests against live Docker DBs
- postgresql-plugin.exe vs PG16 (:15432), PG12/GP7-base (:15433), PG9.6/GP6-proxy (:15434)
- sqlserver-plugin.exe vs MSSQL 2022 (:11433) with SA and analyst_ro
- tabularis-duckdb-plugin.exe vs :memory: + local CSV
"""
import json
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO_ROOT = Path(os.environ.get("DATABOBR_ROOT", Path(__file__).resolve().parents[2]))
PG_EXE = Path(os.environ.get("DATABOBR_GREENPLUM_EXE", REPO_ROOT / "plugins" / "drivers" / "greenplum" / "target" / "release" / "databobr-greenplum-plugin.exe"))
MSSQL_EXE = Path(os.environ.get("DATABOBR_SQLSERVER_EXE", REPO_ROOT / "plugins" / "drivers" / "sqlserver" / "target" / "release" / "sqlserver-plugin.exe"))
DUCK_EXE = Path(os.environ.get("DATABOBR_DUCKDB_EXE", REPO_ROOT / "plugins" / "drivers" / "duckdb" / "target" / "release" / "tabularis-duckdb-plugin.exe"))
OUT_DIR = Path(os.environ.get("DATABOBR_TEST_OUT", REPO_ROOT / "tests" / "integration" / ".out"))


class RpcClient:
    def __init__(self, exe: Path):
        self.exe = exe
        self.proc = subprocess.Popen(
            [str(exe)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            bufsize=1,
        )
        self._id = 0

    def call(self, method: str, params: dict, timeout: float = 15.0) -> dict:
        self._id += 1
        req = {"jsonrpc": "2.0", "id": self._id, "method": method, "params": params}
        assert self.proc.stdin is not None and self.proc.stdout is not None
        self.proc.stdin.write(json.dumps(req) + "\n")
        self.proc.stdin.flush()
        line = self.proc.stdout.readline()
        if not line:
            err = self.proc.stderr.read() if self.proc.stderr else ""
            raise RuntimeError(f"EOF from {self.exe.name} on {method}; stderr={err}")
        return json.loads(line)

    def close(self):
        try:
            self.call("shutdown", {})
        except Exception:
            pass
        try:
            self.proc.terminate()
            self.proc.wait(timeout=3)
        except Exception:
            self.proc.kill()


def summarize(resp: dict) -> tuple[bool, str]:
    if "error" in resp and resp["error"] is not None:
        err = resp["error"]
        msg = err.get("message", str(err))
        return False, f"ERR({err.get('code')}): {msg[:240]}"
    res = resp.get("result")
    if isinstance(res, list):
        return True, f"OK (list len={len(res)})"
    if isinstance(res, dict):
        if "rows" in res:
            return True, f"OK (rows={len(res.get('rows', []))}, cols={len(res.get('columns', []))})"
        return True, f"OK (keys={list(res.keys())[:6]})"
    if isinstance(res, str):
        return True, f"OK (str len={len(res)})"
    return True, f"OK ({res})"


def run_pg_suite(label: str, port: int, user: str, password: str) -> list[dict]:
    print(f"\n=== PostgreSQL Plugin vs {label} (127.0.0.1:{port}, user={user}) ===")
    client = RpcClient(PG_EXE)
    results = []
    conn_params = {
        "driver": "postgresql",
        "host": "127.0.0.1",
        "port": port,
        "database": "corp_dwh",
        "username": user,
        "password": password,
        "ssl_mode": "disable",
    }

    tests = [
        ("initialize", {"settings": {"poolMaxSize": 5}}),
        ("test_connection", {"params": conn_params}),
        ("get_databases", {"params": conn_params}),
        ("get_schemas", {"params": conn_params}),
        ("get_tables(risk)", {"params": conn_params, "schema": "risk"}),
        ("get_columns(risk.loan_portfolio)", {"params": conn_params, "schema": "risk", "table": "loan_portfolio"}),
        ("get_foreign_keys(core.transactions)", {"params": conn_params, "schema": "core", "table": "transactions"}),
        ("get_indexes(risk.loan_portfolio)", {"params": conn_params, "schema": "risk", "table": "loan_portfolio"}),
        ("get_views(risk)", {"params": conn_params, "schema": "risk"}),
        ("get_view_columns(risk.v_expected_loss_summary)", {"params": conn_params, "schema": "risk", "view": "v_expected_loss_summary"}),
        ("get_routines(risk)", {"params": conn_params, "schema": "risk"}),
        ("get_table_ddl(risk.loan_portfolio)", {"params": conn_params, "schema": "risk", "table": "loan_portfolio"}),
        ("get_schema_snapshot(risk)", {"params": conn_params, "schema": "risk"}),
        ("get_all_columns_batch(risk)", {"params": conn_params, "schema": "risk"}),
        ("get_all_foreign_keys_batch(core)", {"params": conn_params, "schema": "core"}),
        ("execute_query(SELECT)", {"params": conn_params, "schema": "risk", "query": "SELECT loan_id, segment, principal_amt FROM risk.loan_portfolio ORDER BY loan_id", "limit": 50, "page": 1}),
        ("execute_read_only_query(SELECT)", {"params": conn_params, "schema": "risk", "query": "SELECT segment, total_el FROM risk.v_expected_loss_summary ORDER BY segment", "limit": 50, "page": 1}),
        ("execute_read_only_query(BLOCK_SETVAL)", {"params": conn_params, "schema": "risk", "query": "SELECT setval('risk.audit_seq', 777)", "limit": 10, "page": 1}),
        ("execute_read_only_query(BLOCK_QUERY_TO_XML_DELETE)", {"params": conn_params, "schema": "core", "query": "SELECT query_to_xml('DELETE FROM core.transactions', false, true, '')", "limit": 10, "page": 1}),
        ("explain_query(SELECT)", {"params": conn_params, "schema": "risk", "query": "SELECT * FROM risk.loan_portfolio WHERE segment = 'SME'", "analyze": False}),
    ]

    for name, params in tests:
        method = name.split("(")[0]
        t0 = time.perf_counter()
        resp = client.call(method, params)
        dt = (time.perf_counter() - t0) * 1000
        ok, info = summarize(resp)
        print(f"  [{ 'PASS' if ok else 'FAIL' }] {name:<48} {dt:6.1f}ms | {info}")
        results.append({"target": label, "test": name, "ok": ok, "ms": round(dt, 1), "info": info})

    client.close()
    return results


def run_mssql_suite(label: str, user: str, password: str) -> list[dict]:
    print(f"\n=== SQL Server Plugin vs {label} (127.0.0.1:11433, user={user}) ===")
    client = RpcClient(MSSQL_EXE)
    results = []
    conn_params = {
        "driver": "sqlserver",
        "host": "127.0.0.1",
        "port": 11433,
        "database": "corp_dwh",
        "username": user,
        "password": password,
        "ssl_mode": "require",
    }

    tests = [
        ("initialize", {"settings": {"trust_server_certificate": True}}),
        ("test_connection", {"params": conn_params}),
        ("get_databases", {"params": conn_params}),
        ("get_schemas", {"params": conn_params}),
        ("get_tables(risk)", {"params": conn_params, "schema": "risk"}),
        ("get_columns(risk.loan_portfolio)", {"params": conn_params, "schema": "risk", "table": "loan_portfolio"}),
        ("get_indexes(risk.loan_portfolio)", {"params": conn_params, "schema": "risk", "table": "loan_portfolio"}),
        ("get_views(risk)", {"params": conn_params, "schema": "risk"}),
        ("get_view_columns(risk.v_expected_loss_summary)", {"params": conn_params, "schema": "risk", "view_name": "v_expected_loss_summary"}),
        ("get_schema_snapshot(risk)", {"params": conn_params, "schema": "risk"}),
        ("execute_query(SELECT types)", {"params": conn_params, "schema": "risk", "query": "SELECT loan_id, client_inn, segment, principal_amt, pd_12m, row_guid, updated_at FROM risk.loan_portfolio ORDER BY loan_id", "limit": 50, "page": 1}),
        ("execute_read_only_query(SELECT)", {"params": conn_params, "schema": "risk", "query": "SELECT 1 AS ok", "limit": 10, "page": 1}),
        ("execute_read_only_query(BLOCK_DELETE)", {"params": conn_params, "schema": "core", "query": "DELETE FROM core.transactions WHERE tx_id = -1", "limit": 10, "page": 1}),
        ("explain_query(SHOWPLAN)", {"params": conn_params, "schema": "risk", "query": "SELECT * FROM risk.loan_portfolio WHERE segment = 'SME'", "analyze": False}),
    ]

    for name, params in tests:
        method = name.split("(")[0]
        t0 = time.perf_counter()
        resp = client.call(method, params)
        dt = (time.perf_counter() - t0) * 1000
        ok, info = summarize(resp)
        print(f"  [{ 'PASS' if ok else 'FAIL' }] {name:<48} {dt:6.1f}ms | {info}")
        results.append({"target": label, "test": name, "ok": ok, "ms": round(dt, 1), "info": info})

    client.close()
    return results


def run_duckdb_suite() -> list[dict]:
    print("\n=== DuckDB Plugin vs :memory: + CSV ===")
    client = RpcClient(DUCK_EXE)
    results = []
    with tempfile.NamedTemporaryFile("w", suffix=".csv", delete=False, encoding="utf-8") as f:
        f.write("segment,ead,pd,lgd\nSME,15000000,0.025,0.45\nCORP,120000000,0.011,0.35\n")
        csv_path = f.name.replace("\\", "/")

    conn_params = {"driver": "duckdb", "database": ":memory:"}
    tests = [
        ("initialize", {}),
        ("test_connection", {"params": conn_params}),
        ("execute_query(CSV agg)", {"params": conn_params, "query": f"SELECT segment, SUM(ead * pd * lgd) AS el FROM read_csv_auto('{csv_path}') GROUP BY segment ORDER BY segment", "limit": 50, "page": 1}),
    ]
    for name, params in tests:
        method = name.split("(")[0]
        t0 = time.perf_counter()
        resp = client.call(method, params)
        dt = (time.perf_counter() - t0) * 1000
        ok, info = summarize(resp)
        print(f"  [{ 'PASS' if ok else 'FAIL' }] {name:<48} {dt:6.1f}ms | {info}")
        results.append({"target": "duckdb", "test": name, "ok": ok, "ms": round(dt, 1), "info": info})

    client.close()
    try:
        os.unlink(csv_path)
    except OSError:
        pass
    return results


def main():
    all_results = []
    all_results.extend(run_pg_suite("PG16 (RW)", 15432, "postgres", "LabPassword123!"))
    all_results.extend(run_pg_suite("PG16 (RO analyst_ro)", 15432, "analyst_ro", "RoPassword123!"))
    all_results.extend(run_pg_suite("PG12 / GP7-base (RW)", 15433, "postgres", "LabPassword123!"))
    all_results.extend(run_pg_suite("PG9.6 / GP6-proxy (RW)", 15434, "postgres", "LabPassword123!"))
    all_results.extend(run_mssql_suite("MSSQL2022 (SA)", "sa", "LabPassword123!"))
    all_results.extend(run_mssql_suite("MSSQL2022 (RO analyst_ro)", "analyst_ro", "RoPassword123!"))
    all_results.extend(run_duckdb_suite())

    OUT_DIR.mkdir(parents=True, exist_ok=True)
    out_path = OUT_DIR / "plugin_results.json"
    out_path.write_text(json.dumps(all_results, indent=2, ensure_ascii=False), encoding="utf-8")
    print(f"\nSaved {len(all_results)} results to {out_path}")


if __name__ == "__main__":
    main()
