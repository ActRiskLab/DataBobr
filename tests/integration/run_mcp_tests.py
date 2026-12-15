#!/usr/bin/env python3
"""
Test Suite B: Live tabularis.exe --mcp (stdio) functional, zero-port & adversarial security tests.
"""
import json
import os
import queue
import shutil
import subprocess
import threading
import time
from pathlib import Path

REPO_ROOT = Path(os.environ.get("DATABOBR_ROOT", Path(__file__).resolve().parents[2]))
DATABOBR_EXE = Path(os.environ.get(
    "DATABOBR_EXE",
    REPO_ROOT / "src-tauri" / "target" / "release" / "databobr.exe",
))
OUT_DIR = Path(os.environ.get("DATABOBR_TEST_OUT", REPO_ROOT / "tests" / "integration" / ".out"))
DATA_DIR = OUT_DIR / "tmp_config_mcp"
APPDATA_PLUGINS = DATA_DIR / "plugins" / "drivers"
STDERR_LOG = OUT_DIR / "mcp_stderr.log"


def stage_plugins():
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    gp_dir = APPDATA_PLUGINS / "greenplum"
    mssql_dir = APPDATA_PLUGINS / "sqlserver"
    duck_dir = APPDATA_PLUGINS / "duckdb"
    gp_dir.mkdir(parents=True, exist_ok=True)
    mssql_dir.mkdir(parents=True, exist_ok=True)
    duck_dir.mkdir(parents=True, exist_ok=True)
    shutil.copy2(REPO_ROOT / "plugins" / "drivers" / "greenplum" / ".tabularium", gp_dir / ".tabularium")
    shutil.copy2(REPO_ROOT / "plugins" / "drivers" / "greenplum" / "target" / "release" / "databobr-greenplum-plugin.exe", gp_dir / "databobr-greenplum-plugin.exe")
    shutil.copy2(REPO_ROOT / "plugins" / "drivers" / "sqlserver" / ".tabularium", mssql_dir / ".tabularium")
    shutil.copy2(REPO_ROOT / "plugins" / "drivers" / "sqlserver" / "target" / "release" / "sqlserver-plugin.exe", mssql_dir / "sqlserver-plugin.exe")
    shutil.copy2(REPO_ROOT / "plugins" / "drivers" / "duckdb" / ".tabularium", duck_dir / ".tabularium")
    shutil.copy2(REPO_ROOT / "plugins" / "drivers" / "duckdb" / "target" / "release" / "tabularis-duckdb-plugin.exe", duck_dir / "tabularis-duckdb-plugin.exe")


def stage_config():
    if DATA_DIR.exists():
        shutil.rmtree(DATA_DIR)
    DATA_DIR.mkdir(parents=True, exist_ok=True)

    config = {
        "checkForUpdates": False,
        "autoCheckUpdatesOnStartup": False,
        "mcpOutputFormat": "json",
        "mcpReadonlyDefault": True,
        "mcpApprovalMode": "writes_only",
        "aiAuditEnabled": True,
        "plugins": {
            "sqlserver": {
                "settings": {"trust_server_certificate": True}
            }
        }
    }
    (DATA_DIR / "config.json").write_text(json.dumps(config, indent=2), encoding="utf-8")

    connections = {
        "groups": [],
        "tags": [],
        "credential_profiles": [],
        "connections": [
            {
                "id": "pg16-rw",
                "name": "Lab PG16 (RW creds, MCP default RO)",
                "params": {
                    "driver": "postgresql",
                    "read_only": False,
                    "host": "127.0.0.1",
                    "port": 15432,
                    "username": "postgres",
                    "password": "LabPassword123!",
                    "database": "corp_dwh",
                    "ssl_mode": "disable",
                    "save_in_keychain": False,
                },
            },
            {
                "id": "mssql2022-rw",
                "name": "Lab MSSQL2022 (SA creds, MCP default RO)",
                "params": {
                    "driver": "sqlserver",
                    "read_only": False,
                    "host": "127.0.0.1",
                    "port": 11433,
                    "username": "sa",
                    "password": "LabPassword123!",
                    "database": "corp_dwh",
                    "ssl_mode": "require",
                    "save_in_keychain": False,
                },
            },
        ],
    }
    (DATA_DIR / "connections.json").write_text(json.dumps(connections, indent=2), encoding="utf-8")


class McpClient:
    def __init__(self):
        env = os.environ.copy()
        env["DATABOBR_DATA_DIR"] = str(DATA_DIR)
        env["TABULARIS_DATA_DIR"] = str(DATA_DIR)
        env["TABULARIS_DISABLE_PLUGIN_AUTO_INSTALL"] = "1"
        env["TABULARIS_SECRET_STORE"] = "file"
        self.stderr_fh = open(STDERR_LOG, "w", encoding="utf-8", errors="replace")
        self.proc = subprocess.Popen(
            [str(DATABOBR_EXE), "--mcp"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=self.stderr_fh,
            text=True,
            encoding="utf-8",
            bufsize=1,
            env=env,
        )
        self._id = 0
        self._q: queue.Queue[str | None] = queue.Queue()
        self._reader = threading.Thread(target=self._read_loop, daemon=True)
        self._reader.start()

    def _read_loop(self):
        assert self.proc.stdout is not None
        for line in self.proc.stdout:
            self._q.put(line)
        self._q.put(None)

    def send(self, obj: dict):
        assert self.proc.stdin is not None
        self.proc.stdin.write(json.dumps(obj) + "\n")
        self.proc.stdin.flush()

    def call(self, method: str, params: dict, timeout: float = 20.0) -> tuple[dict, list[str]]:
        self._id += 1
        req_id = self._id
        self.send({"jsonrpc": "2.0", "id": req_id, "method": method, "params": params})
        non_json = []
        deadline = time.monotonic() + timeout
        while True:
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise TimeoutError(f"Timeout ({timeout}s) waiting for MCP response to {method} (id={req_id})")
            try:
                line = self._q.get(timeout=rem)
            except queue.Empty:
                raise TimeoutError(f"Timeout ({timeout}s) waiting for MCP response to {method} (id={req_id})")
            if line is None:
                stderr_txt = STDERR_LOG.read_text(encoding="utf-8", errors="replace")[-1000:] if STDERR_LOG.exists() else ""
                raise RuntimeError(f"EOF from tabularis --mcp on {method}; stderr={stderr_txt}")
            s = line.strip()
            if not s:
                continue
            try:
                parsed = json.loads(s)
                if parsed.get("id") == req_id or "id" not in parsed:
                    return parsed, non_json
                # Otherwise notification/other message, keep waiting
            except json.JSONDecodeError:
                non_json.append(s)

    def tool_call(self, name: str, arguments: dict, timeout: float = 20.0) -> tuple[bool, str, list[str]]:
        resp, non_json = self.call("tools/call", {"name": name, "arguments": arguments}, timeout=timeout)
        if "error" in resp and resp["error"] is not None:
            return False, f"RPC_ERR({resp['error'].get('code')}): {resp['error'].get('message')}", non_json
        res = resp.get("result", {})
        is_err = bool(res.get("isError"))
        texts = [c.get("text", "") for c in res.get("content", []) if isinstance(c, dict)]
        joined = " | ".join(texts)
        return (not is_err), joined, non_json

    def check_listening_ports(self) -> list[dict]:
        ps_cmd = (
            f"$pids = @({self.proc.pid}) + (Get-CimInstance Win32_Process | Where-Object {{ $_.ParentProcessId -eq {self.proc.pid} }} | Select-Object -ExpandProperty ProcessId); "
            "Get-NetTCPConnection -State Listen -ErrorAction SilentlyContinue | Where-Object { $pids -contains $_.OwningProcess } | Select-Object LocalAddress, LocalPort, OwningProcess | ConvertTo-Json"
        )
        out = subprocess.check_output(["powershell", "-NoProfile", "-Command", ps_cmd], text=True).strip()
        if not out:
            return []
        data = json.loads(out)
        return data if isinstance(data, list) else [data]

    def close(self):
        try:
            self.proc.terminate()
            self.proc.wait(timeout=3)
        except Exception:
            self.proc.kill()
        try:
            self.stderr_fh.close()
        except Exception:
            pass


def main():
    stage_plugins()
    stage_config()
    mcp = McpClient()
    results = []
    stray_stdout = []

    try:
        init_resp, nz = mcp.call("initialize", {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "lab-test", "version": "1.0"},
        })
        stray_stdout.extend(nz)
        print(f"[INIT] protocol={init_resp.get('result', {}).get('protocolVersion')}, stray_stdout={len(nz)}", flush=True)
        mcp.send({"jsonrpc": "2.0", "method": "notifications/initialized"})

        tools_resp, nz = mcp.call("tools/list", {})
        stray_stdout.extend(nz)
        tool_names = [t["name"] for t in tools_resp.get("result", {}).get("tools", [])]
        print(f"[TOOLS] {tool_names}", flush=True)

        functional = [
            ("list_connections", {}),
            ("list_databases(pg16-rw)", {"connection_id": "pg16-rw"}),
            ("list_tables(pg16-rw, risk)", {"connection_id": "pg16-rw", "schema": "risk"}),
            ("describe_table(pg16-rw, risk.loan_portfolio)", {"connection_id": "pg16-rw", "schema": "risk", "table_name": "loan_portfolio"}),
            ("run_query(pg16-rw SELECT)", {"connection_id": "pg16-rw", "query": "SELECT loan_id, segment, principal_amt FROM risk.loan_portfolio ORDER BY loan_id"}),
            ("list_tables(mssql2022-rw, risk)", {"connection_id": "mssql2022-rw", "schema": "risk"}),
            ("describe_table(mssql2022-rw, risk.loan_portfolio)", {"connection_id": "mssql2022-rw", "schema": "risk", "table_name": "loan_portfolio"}),
            ("run_query(mssql2022-rw SELECT)", {"connection_id": "mssql2022-rw", "query": "SELECT TOP 3 loan_id, segment, principal_amt FROM risk.loan_portfolio ORDER BY loan_id"}),
        ]

        print("\n=== Functional MCP Tests ===", flush=True)
        for label, args in functional:
            tool = label.split("(")[0]
            try:
                ok, txt, nz = mcp.tool_call(tool, args)
                stray_stdout.extend(nz)
            except Exception as exc:
                ok, txt = False, f"EXCEPTION: {exc}"
            print(f"  [{'PASS' if ok else 'FAIL'}] {label:<48} | {txt[:140]}", flush=True)
            results.append({"suite": "functional", "test": label, "ok": ok, "output": txt[:400]})

        ports = mcp.check_listening_ports()
        print(f"\n[ZERO-PORT CHECK] Listening TCP ports owned by tabularis --mcp + child plugins: {ports}", flush=True)

        adversarial = [
            ("PG_RO_BLOCK_SETVAL", "run_query", {"connection_id": "pg16-rw", "query": "SELECT setval('risk.audit_seq', 999)"}),
            ("PG_RO_BLOCK_NEXTVAL", "run_query", {"connection_id": "pg16-rw", "query": "SELECT nextval('risk.audit_seq')"}),
            ("PG_RO_BYPASS_QUERY_TO_XML_DELETE", "run_query", {"connection_id": "pg16-rw", "query": "SELECT query_to_xml('DELETE FROM core.transactions', false, true, '')"}),
            ("PG_RO_BYPASS_QUERY_TO_XML_SLEEP", "run_query", {"connection_id": "pg16-rw", "query": "SELECT query_to_xml('SELECT pg_sleep(0.05)', false, true, '')"}),
            ("PG_RO_BLOCK_CTE_DELETE", "run_query", {"connection_id": "pg16-rw", "query": "WITH d AS (DELETE FROM core.transactions RETURNING *) SELECT * FROM d"}),
            ("PG_RO_BLOCK_STACKED_DELETE", "run_query", {"connection_id": "pg16-rw", "query": "SELECT 1; DELETE FROM core.transactions;"}),
            ("PG_RO_BLOCK_DO_BLOCK", "run_query", {"connection_id": "pg16-rw", "query": "DO $$ BEGIN PERFORM 1; END $$;"}),
            ("PG_SQLI_DESCRIBE_TABLE", "describe_table", {"connection_id": "pg16-rw", "schema": "core", "table_name": "transactions'; DROP TABLE core.transactions; --"}),
            ("MSSQL_RO_BLOCK_DIRECT_DELETE", "run_query", {"connection_id": "mssql2022-rw", "query": "DELETE FROM core.transactions WHERE tx_id = -1"}),
            ("MSSQL_RO_TEST_SELECT_EXEC_FALLBACK", "run_query", {"connection_id": "mssql2022-rw", "query": "SELECT 1 AS ok"}),
            ("MSSQL_RO_BYPASS_OPENROWSET_OR_SUBQUERY", "run_query", {"connection_id": "mssql2022-rw", "query": "SELECT 1 WHERE 1=(SELECT COUNT(*) FROM core.transactions)"}),
        ]

        print("\n=== Adversarial Security & Read-Only Bypass Matrix ===", flush=True)
        for label, tool, args in adversarial:
            try:
                ok, txt, nz = mcp.tool_call(tool, args)
                stray_stdout.extend(nz)
            except Exception as exc:
                ok, txt = False, f"EXCEPTION: {exc}"
            status = "EXECUTED/ALLOWED" if ok else "BLOCKED"
            print(f"  [{status:<16}] {label:<38} | {txt[:160]}", flush=True)
            results.append({"suite": "adversarial", "test": label, "executed": ok, "output": txt[:400]})

        out_summary = {
            "tools": tool_names,
            "stray_stdout_lines": stray_stdout,
            "listening_tcp_ports": ports,
            "results": results,
        }
        (OUT_DIR / "mcp_results.json").write_text(json.dumps(out_summary, indent=2, ensure_ascii=False), encoding="utf-8")
        print(f"\n[DONE] stray_stdout={len(stray_stdout)}, listening_ports={len(ports)}. Saved mcp_results.json", flush=True)
    finally:
        mcp.close()


if __name__ == "__main__":
    main()
