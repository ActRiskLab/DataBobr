# DataBobr — Дорожная карта (Roadmap, Stages 0–3)

Документ фиксирует поэтапный план создания и адаптации DataBobr для корпоративной среды (CPU-only Windows multi-user RDP, Air-Gap/Portable, Greenplum 6/7, MS SQL Server, DuckDB, OpenMetadata, Confluence, локальный `GLM 5.3 Flash`, `ZCode`/`OpenCode` через `--mcp`).

---

## Stage 0 — Фундамент монорепозитория и базовые драйверы

**Цель:** развернуть единый монорепозиторий, перенести исходный код драйверных плагинов, тестовый стенд и интеграционные тесты, подтвердить воспроизводимую release-сборку всех драйверов.

- [x] Импорт чистых исходников драйверов в `plugins/drivers/{greenplum,sqlserver,duckdb}` без вложенных `.git` и сборочных артефактов.
- [x] Перенос локального стенда БД и OpenMetadata в `docker/testbench/` (`pg16`, `pg12`, `pg96`, `mssql2022`, init-скрипты).
- [x] Перенос интеграционных и аудит-скриптов (`.py`, `.ps1`) в `tests/integration/`.
- [x] Фиксация целевой архитектуры (`ARCHITECTURE.md`) и дорожной карты (`ROADMAP.md`).
- [x] Release-сборка всех 3 драйверных плагинов (`cargo build --release`) под целевую платформу Windows.

---

## Stage 1 — Ядро безопасности, драйверная адаптация и RDP IPC

**Цель:** реализовать модель 4 режимов доступа, адаптировать драйверы под корпоративные СУБД и обеспечить строгую per-user изоляцию в Windows Multi-User RDP.

1. **Движок 4 режимов доступа (`src-tauri/` + `packages/web-ui/`):**
   - AST-парсер и классификатор SQL-стейтментов (`SELECT` / `EXPLAIN` / `TEMP` / `DDL` / `DML`).
   - Реализация `read_only` (AST + `BEGIN TRANSACTION READ ONLY`, запрет `TEMP`/`sandbox_*`).
   - Реализация `sandbox_write` (чтение везде + whitelist схем `sandbox_*` и `TEMP`/`#temp`).
   - Реализация `approve_for_me` + **GUI Approval Modal** для небезопасных операций вне `sandbox_*`.
   - Реализация `full_access` + корпоративный флаг политики `allow_mcp_full_access: false` для production MCP.
2. **Адаптация драйверов (`plugins/drivers/`):**
   - `greenplum`: поддержка Greenplum 6 & 7 (корректная интроспекция системных каталогов PG 9.4/12, сегментов `gp_segment_configuration`, ключей распределения `DISTRIBUTED BY`, партиций и AO/CO таблиц).
   - `sqlserver`: жёсткое отключение Windows Integrated Auth (Kerberos/NTLM/SSPI) в конфигурации и UI/драйвере; принудительная поддержка SQL Auth + TLS (с корпоративными корневыми сертификатами / air-gap CA store).
   - `duckdb`: интеграция как локального кэша результатов и прослойки для локальных аналитических таблиц.
3. **RDP Multi-User изоляция и Shared Canvas:**
   - Named Pipe транспорт (`\\.\pipe\databobr-<user-sid>-<session-id>-...`) вместо локальных TCP-портов для Shared Canvas.
   - Разделение пользовательских профилей, кэша и секретов в пределах RDP-сессии.

---

## Stage 2 — Локальный AI, MCP-интеграция и корпоративные каталоги

**Цель:** подключить локальную модель и внешних CLI-агентов без утечки данных вовне, а также интегрировать корпоративный контекст метаданных.

1. **MCP-сервер (`--mcp`) и `ZCode` / `OpenCode`:**
   - Режим запуска бинарника/сервера `--mcp` (stdio) с пробросом контекста и операций в активную GUI-сессию через Named Pipe Shared Canvas.
   - Обязательное соблюдение выбранного режима доступа (4 режима) для каждого MCP-инструмента и маршрутизация `approve_for_me` в GUI Approval Modal.
2. **Локальный AI-провайдер (`GLM 5.3 Flash`):**
   - Коннектор к локальному OpenAI-compatible endpoint без cloud fallback.
   - Контекстная подсказка схемы с учётом ограничений прав и без отправки чувствительных данных таблиц без разрешения пользователя.
3. **Интеграция с OpenMetadata и Atlassian Confluence:**
   - Синхронизация и локальное кэширование описаний таблиц/колонок, владельцев, тегов и ссылок на страницы Confluence в DuckDB/SQLite.
   - Работа в offline/degraded-режиме по локальному кэшу при отсутствии доступа к серверам каталогов.

---

## Stage 3 — Portable Air-Gap поставка, аудит и приёмка

**Цель:** подготовить финальный портативный дистрибутив и подтвердить все требования безопасности, производительности и совместимости.

1. **Portable / Air-Gap упаковка:**
   - Сборка единого портативного комплекта Windows (Tauri app + `postgresql-plugin.exe`, `sqlserver-plugin.exe`, `tabularis-duckdb-plugin.exe` + шаблоны политик).
   - Полный запрет фоновых исходящих запросов (update-checks, CDN-шрифты, телеметрия).
2. **Комплексное тестирование и аудит:**
   - Прогон интеграционных тестов (`tests/integration/run_plugin_tests.py`, `run_mcp_tests.py`, `openmetadata_poc.py`) против `docker/testbench/`.
   - Аудит сетевых и межсессионных границ на многопользовательском Windows RDP (`tests/integration/rdp_network_audit.ps1`).
   - Проверка соблюдения политики `allow_mcp_full_access: false` и блокировки Windows Integrated Auth для MS SQL Server.
