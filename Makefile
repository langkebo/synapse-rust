# Synapse-Rust Makefile
# 格式化 / 迁移只读查询 / 覆盖率入口；数据库迁移的执行入口见 docker/db_migrate.sh
#
# 测试与 lint 的权威命令在 AGENTS.md「Common commands」与 TESTING.md，这里不再重复：
# 根 Cargo.toml 既是 workspace 根又是 package，不带 --workspace 的 cargo test/clippy
# 只覆盖 root package，会漏掉成员 crate（假绿）。

.PHONY: help migrate-status migrate-audit
.PHONY: test-coverage test-coverage-check
.PHONY: format format-check format-install format-audit format-cycle route-contract-check
.PHONY: db-start db-stop db-logs

# 默认目标
help:
	@echo "Synapse-Rust Make Targets"
	@echo ""
	@echo "Usage: make [target]"
	@echo ""
	@echo "Migration Commands (只读查询；执行入口只有一个，不在 Makefile 里):"
	@echo "  migrate-status   - Show migration status (compose 栈内 psql)"
	@echo "  migrate-audit    - Show migration audit log (compose 栈内 psql)"
	@echo "  执行/校验迁移请用唯一入口: bash docker/db_migrate.sh {init|migrate|status|validate}"
	@echo ""
	@echo "Test Commands:"
	@echo "  test-coverage         - Run tests with coverage (llvm-cov, 分两步 + schema 复用)"
	@echo "  test-coverage-check   - Coverage threshold check (per-file ratchet)"
	@echo "  (其余测试命令见 AGENTS.md「Common commands」)"
	@echo ""
	@echo "Code Quality:"
	@echo "  format           - Run repository-wide formatters"
	@echo "  format-check     - Run repository-wide format compliance checks"
	@echo "  format-install   - Install pre-commit hooks"
	@echo "  format-audit     - Generate formatting drift audit report"
	@echo "  format-cycle     - Refresh the rolling three-cycle format tracking report"
	@echo "  route-contract-check - Regenerate ROUTE_CONTRACT.md and diff against the committed copy"
	@echo ""

# 数据库配置
#
# 只读查询走容器 exec —— migrate-status / migrate-audit 用 compose 栈里的 postgres
# 容器，不需要宿主端口。默认指向 dev 栈（docker/docker-compose.yml 的服务 `db`），
# 查 deploy 栈覆盖变量即可。
#
# 为什么不用宿主 psql 连 localhost:5432：那个端口通常被本机 Homebrew
# PostgreSQL 占着（上面没有 synapse 库），而 compose 栈默认根本不发布 5432；
# 即便叠加 dev-host-access overlay 也会撞端口。走容器 exec 则两者都不受影响。

# compose 栈定位（只影响走容器 exec 的查询目标；路径相对仓库根）
#   dev 栈（默认）: make migrate-status
#   deploy 栈:      make migrate-status COMPOSE_DIR=docker/deploy DB_SERVICE=postgres
COMPOSE_DIR ?= docker
COMPOSE_FILES ?= -f docker-compose.yml
DB_SERVICE ?= db
DB_USER ?= synapse
DB_NAME ?= synapse

# docker compose 调用前缀：必须在 compose 目录内执行，否则 project name 与
# 相对挂载路径都会解析错。
DC = cd $(COMPOSE_DIR) && docker compose $(COMPOSE_FILES)

# 注意不要出现反引号，否则会被 shell 当命令替换执行。
DB_CONNECT_HINT = 提示：该查询走 compose 栈内的 postgres 容器，需先启动对应栈。dev 栈执行 make db-start；查 deploy 栈请 make migrate-status COMPOSE_DIR=docker/deploy DB_SERVICE=postgres

# Migration 只读查询
#
# 迁移的**执行**入口只有一个：bash docker/db_migrate.sh {init|migrate|status|validate}
# （记账表 schema_migrations，含扩展门控）。这里刻意不提供 `make migrate`：Makefile
# 一旦转发，它自带的 DATABASE_URL 默认值就会让脚本误以为"调用方显式指定了目标"，
# 于是打到宿主自装的那台 PostgreSQL —— 那正是 H-14。
migrate-status:
	@echo "Migration status ($(COMPOSE_DIR) / $(DB_SERVICE)):"
	@$(DC) exec -T $(DB_SERVICE) psql -U $(DB_USER) -d $(DB_NAME) -c "SELECT version, name, is_success, applied_ts, executed_at FROM schema_migrations ORDER BY COALESCE(applied_ts, executed_at) DESC NULLS LAST, id DESC LIMIT 10;" || { echo "$(DB_CONNECT_HINT)"; exit 1; }

migrate-audit:
	@echo "Migration audit log ($(COMPOSE_DIR) / $(DB_SERVICE)):"
	@$(DC) exec -T $(DB_SERVICE) psql -U $(DB_USER) -d $(DB_NAME) -c "SELECT version, name, description, execution_time_ms, applied_ts, executed_at, is_success FROM schema_migrations ORDER BY COALESCE(applied_ts, executed_at) DESC NULLS LAST, id DESC LIMIT 20;" || { echo "$(DB_CONNECT_HINT)"; exit 1; }

# Test Commands
#
# 覆盖率测量：cargo llvm-cov 两步（storage 单独单线程 + rest），唯一实现在
# `scripts/ci/run_coverage.sh`（CI 调用的同一条命令，口径不分叉）。
test-coverage:
	@echo "Running tests with coverage (llvm-cov)..."
	@bash scripts/ci/run_coverage.sh
	@python3 scripts/analyze_coverage.py

# 覆盖率阈值门禁（per-file ratchet），参数与 ci.yml 的 `Per-file coverage ratchet`
# 步骤逐字一致。注意基线路径是 `scripts/ci/coverage_baseline.json`
# （2026-09-19 从 artifacts/ 移入；旧写法 `artifacts/coverage_baseline.json` + `--threshold`
# 既指向不存在的文件、又传了已不存在的旗标 ⇒ 该 target 此前必然报错）。
test-coverage-check:
	@echo "Running tests with coverage threshold check (per-file ratchet)..."
	@bash scripts/ci/run_coverage.sh
	@python3 scripts/check_file_coverage.py \
	  --report coverage/lcov.info \
	  --baseline scripts/ci/coverage_baseline.json \
	  --global-floor 40 --new-file-floor 30 \
	  --core-files scripts/ci/core_file_coverage_prefixes.txt --core-threshold 70 \
	  --non-unit-coverable scripts/ci/non_unit_coverable_prefixes.txt

# Code Quality Commands
format:
	@echo "Running repository-wide formatters..."
	@bash scripts/quality/format_write.sh

format-check:
	@echo "Running repository-wide format compliance checks..."
	@bash scripts/quality/format_check.sh

format-install:
	@echo "Installing pre-commit hooks..."
	@pre-commit install --hook-type pre-commit --hook-type pre-push

# 输出路径与 CI（.github/workflows/format-governance.yml）相同：artifacts/ 不入库。
format-audit:
	@echo "Generating formatting drift audit report..."
	@python3 scripts/quality/format_audit.py --output artifacts/format_audit.md

format-cycle:
	@echo "Refreshing three-cycle format drift tracking report..."
	@bash scripts/quality/format_check.sh
	@label=$${CYCLE_LABEL:-manual-$$(date -u +%Y-%m-%d)}; \
	base_ref=$${BASE_REF:-HEAD~1}; \
	head_ref=$${HEAD_REF:-HEAD}; \
	python3 scripts/quality/format_cycle_report.py \
		--cycle-label "$$label" \
		--base-ref "$$base_ref" \
		--head-ref "$$head_ref" \
		--compliance-status pass

# Route Contract Drift Gate (防漂移门禁)
# 重生成 docs/synapse-rust/ROUTE_CONTRACT.md 并与已提交版本做归一化比对，
# 结构性漂移即失败。对应 CI: scripts/contract/check_route_contract.sh
route-contract-check:
	@echo "Checking ROUTE_CONTRACT.md against source route surface..."
	@bash scripts/contract/check_route_contract.sh

# Docker Database
db-start:
	@echo "Starting database..."
	@cd docker && docker compose up -d db

db-stop:
	@echo "Stopping database..."
	@cd docker && docker compose stop db

db-logs:
	@echo "Database logs:"
	@cd docker && docker compose logs -f db

# Help
.DEFAULT_GOAL := help
