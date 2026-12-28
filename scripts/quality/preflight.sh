#!/usr/bin/env bash
# 提交前把「会阻断 CI 的格式 / 拼写 / 契约」门禁一次跑全。
#
# 存在理由（2026-10-02 实测两次事故，都不是"改错了"而是"跑漏了"）：
#   * `416ece3c8` 漏跑 `cargo fmt` ⇒ Format Governance 红；
#   * `cf845cb35` 漏跑 `ruff format` ⇒ 同一条车道红。
# 单跑某一个门的习惯不可靠，故把 CI 的同名入口按改动集一次跑完。
#
# 用法：
#   bash scripts/quality/preflight.sh            # 快档（默认；含"受影响 crate"的 clippy）
#   bash scripts/quality/preflight.sh --slow     # 快档 + 慢档（重生成链 / format_check / 文档守卫）
#   bash scripts/quality/preflight.sh --clippy   # 换成全量 clippy 两档（约 7 分钟）
# 退出码：0 = 全部通过；非 0 = 有失败项（明细已在 stdout）。
#
# P4-6：快 / 慢分档。慢档的三个步骤实测耗时：`format_check.sh` ≈ 204 s，
# `check_route_contract.sh` ≈ 26 s，`doc_credibility_guard_tests` 含 cargo 编译。
# 它们都已在 CI 同名车道运行（format-governance.yml / route-contract.yml /
# ci.yml 的 `--test unit`），所以从 pre-commit 里移出不是放宽判据，而是把
# 反馈延迟从"分钟级"压回"秒级"；慢档仍可用 `--slow` 手工跑。
set -uo pipefail
cd "$(git rev-parse --show-toplevel)"

slow=0
clippy=0
for arg in "$@"; do
    case "$arg" in
        --slow | --full) slow=1 ;;
        --clippy) clippy=1 ;;
        *)
            echo "未知参数：$arg（可用：--slow / --clippy）" >&2
            exit 2
            ;;
    esac
done

# `npm_config_cache` 可能被环境预设成一个**当前用户不可写**的目录：实测
# `npm_config_cache=$HOME/.npm` 而该目录含 root 属主的 `_cacache` 文件 ⇒ `npx` 以
# EPERM 退出、markdownlint 步报 FAIL。那看起来像"文档格式红了"，实际是环境问题，
# 而且会拦住**所有人**的提交（2026-10-02 实测）。
#
# 探针打在 npm 自己会写的位置（`<_cacache>/tmp`），而不是缓存目录本身 —— 目录本身
# 可写、内层被 root 占有时，只探外层会误判为"可写"。
npm_cache_probe="${npm_config_cache:-/tmp/npm-cache}"
if ! mkdir -p "$npm_cache_probe/_cacache/tmp" 2>/dev/null ||
    ! (: >"$npm_cache_probe/_cacache/tmp/.preflight-write-probe") 2>/dev/null; then
    npm_cache_probe="$(git rev-parse --show-toplevel)/target/tmp/npm-cache"
    mkdir -p "$npm_cache_probe/_cacache/tmp" 2>/dev/null || true
    echo "NOTE npm_config_cache 原值不可写，本步改用 $npm_cache_probe"
fi
rm -f "$npm_cache_probe/_cacache/tmp/.preflight-write-probe" 2>/dev/null || true
export npm_config_cache="$npm_cache_probe"

fail=0
step() { printf '\n== %s ==\n' "$1"; }
run() { # run <描述> <命令...>
    local desc="$1"
    shift
    if "$@" >/tmp/preflight_step.log 2>&1; then
        echo "OK   $desc"
    else
        echo "FAIL $desc"
        tail -15 /tmp/preflight_step.log
        fail=1
    fi
}
# advise <命令...>：**只打印、不参与结论**。用于"该提醒但不该阻断"的步骤
# （例：改动面 → 必跑套件映射）。为什么必须在 preflight 里而不是只在文档里：
# 2026-10-24 的 NEW-17 改了 `rooms` 的序列化结构，当次只跑 routes 测试，
# 三条跨路径等价用例静默红了近两小时 —— 提示要出现在**提交前**才有用。
# 它也不能用 run：全量 integration 是 42 分钟，塞进 pre-commit 会把提交变成不可用。
advise() {
    local desc="$1"
    shift
    if "$@" >/tmp/preflight_advise.log 2>&1; then
        cat /tmp/preflight_advise.log
    else
        echo "NOTE $desc —— 提示步骤自身失败，不影响本次结论（请单独跑一遍看原因）"
        tail -5 /tmp/preflight_advise.log
    fi
}

# 改动集 = 已暂存 ∪ 未暂存（pre-commit 时改动已暂存，故两者都要看）
# 未跟踪的新文件也必须进改动集：`git diff` 看不到它们，而"新增一个 .py/.md 忘了格式化"
# 正是本脚本要防的场景之一。
#
# ⚠️ `-c core.quotePath=false` 不可省：该配置默认 true，非 ASCII 路径会被 Git 输出成
# `"docs/\346\226\207..."`（带引号 + 八进制转义），下面 `grep -E '\.md$'` 之类的
# **后缀**匹配于是全部落空 —— 实测 2026-10-08：本仓的核心方案文档
# `docs/前缀命名空间治理方案-2026-10-08.md`（中文名）被改了多轮，
# markdownlint / aspell / doc_credibility 三道文档守卫**每一次都静默 SKIP**，
# 而该文档当时真实带着 18 处 markdownlint 违规（AGENTS.md 铁律 8 的
# "门禁长期全绿 ⇒ 先怀疑它没在工作"，这里是"门禁根本没跑"）。
changed=$({
    git -c core.quotePath=false diff --name-only
    git -c core.quotePath=false diff --cached --name-only
    git -c core.quotePath=false ls-files --others --exclude-standard
} | sort -u)
md=$(printf '%s\n' "$changed" | grep -E '\.md$' | grep -v '/archive/' || true)
py=$(printf '%s\n' "$changed" | grep -E '\.py$' || true)
rs=$(printf '%s\n' "$changed" | grep -E '\.rs$' || true)

step "Rust 格式化"
run "cargo fmt --all" cargo fmt --all
run "./scripts/check_fmt_ratchet.sh" ./scripts/check_fmt_ratchet.sh

# 文件体积棘轮（--staged）：只判本次提交涉及的 .rs。
#
# 此前这道门禁**只在 CI 跑**，本地提交拦不住，于是 36 个「已认领」文件悄悄长过
# 自己的上限、另有 2 个新文件长过 600 行也没人拦（实测 2026-11-20）。
# 用 --staged 而不是全量，是因为全量此刻本来就有存量红：挂在 pre-commit 上全量
# 会让**任何人的任何提交**都被无关的历史文件拦住。存量清理由 CI 的全量扫描负责。
run "file_size_ratchet --staged" python3 scripts/ci/check_file_size_ratchet.py --staged

step "客户端访问契约单源"
run "check_client_access_contract.py" python3 scripts/contract/check_client_access_contract.py

if [ -n "$py" ] || [ -n "$rs" ] || [ -n "$(printf '%s\n' "$changed" | grep -E '\.(json|ya?ml|sh)$' || true)" ]; then
    if [ "$slow" -eq 1 ]; then
        step "Format Governance 同款入口（ruff / shfmt / yamllint / check-json / format_audit）"
        run "scripts/quality/format_check.sh" bash scripts/quality/format_check.sh
    else
        echo "NOTE 慢档未跑：format_check.sh（≈ 204 s；--slow 或 CI format-governance.yml）"
    fi
fi

step "文档：逐文件 aspell + markdownlint"
for f in $md; do
    [ -f "$f" ] || continue
    run "aspell $f" bash scripts/check_doc_spelling.sh "$f"
done
if [ -n "$md" ]; then
    # shellcheck disable=SC2086
    run "markdownlint" npx --yes markdownlint-cli@0.49.1 -c .markdownlint.json $md
fi

# 章节棘轮：`docs/audit/UPSTREAM_CHANGELOG_ALIGNMENT_PLAN_2026-10-13.md` 反复（5 次）被一份
# **陈旧且重排过表格的副本**覆盖，每次都**整段吞掉**最新章节。根因是宿主 app 进程回放它自己
# 缓存的那份旧副本（证据见文档 §11.9 / §11.12），仓库侧无法阻止写入 ⇒ 唯一能做的是让它
# **不可能静默**：markdownlint / aspell 对"少了一整节"完全无感（文件仍能解析、格式也合法）。
#
# ⚠️ 2026-10-14 修正：本步骤原先**只在文档进入改动集时**才跑（理由："文件没变结论不可能变"）。
# 那个门控恰好绕过了真正的故障形态 —— 覆盖发生在你**正在改别的文件**的时候，于是下一次提交
# （改的不是这份文档）会 SKIP 掉这条守卫，损伤就一直躺在工作区里。脚本本身 ~30ms，改为**每次都跑**。
# 判据有两条：基线棘轮（`scripts/ci/plan_doc_sections_baseline`）+ **对照 `git show HEAD:<doc>`**
# （不依赖基线，因此基线万一被误 `--update` 也拦得住）。
step "文档：章节棘轮（防整段被吞，含对照 HEAD）"
run "check_plan_doc_sections.py" python3 scripts/ci/check_plan_doc_sections.py

# 文档数字随访：方案文档引用的棘轮数字必须与基线/实测一致。
# 与上面那条**同理每次都跑**（~10ms）：2026-10-15 的故障形态正是"棘轮口径改了/基线动了，
# 而文档照旧声称全绿"—— 只在该文档进入改动集时才跑，就恰好绕过它。
step "文档：方案数字随访（对照棘轮基线 + .sqlx 条数）"
run "check_plan_numbers_fresh.sh" bash scripts/ci/check_plan_numbers_fresh.sh

# 文档度量一致性：测试文件数 / 基线索引数必须等于脚本从真源现算的值。
# 与上面两条**同理每次都跑**（~0.2s）：漂移的形态就是"改了别的文件、没动文档"——
# 新增一个测试文件或一条 CREATE INDEX，四处手抄的数字同时失效且无人察觉
# （实测漂移过 300/238/111/116 与 342/347/349/351）。审计 TEST-07/PERF-12 的修法。
step "文档：度量随访（测试文件数 / 索引数，对照真源）"
run "check_doc_metrics.py" python3 scripts/ci/check_doc_metrics.py

# 部署隐私（B-7）：仓库内任何部署配置都不得启用服务端 megolm。
# 配了 `megolm_device_id` 服务端就持有房间密钥、能读所有加密房间，
# 「私聊是 E2EE」立刻变成假话。这条事实运行时可观测（/health +
# security_audit 日志），但**默认值**只能靠静态检查守住。
# 与上面两条文档棘轮同理每次都跑（~50ms）：故障形态恰恰是"改的是别的文件"。
step "部署隐私：服务端不得持有房间密钥（B-7）"
run "check_deploy_privacy.sh" bash scripts/check_deploy_privacy.sh

# 时序列决胜键棘轮：`ORDER BY <x>_ts` 单键会让同毫秒事件在页边界重复/漏掉。
# 每次都跑（~30ms）：故障形态是"新写了一条按 ts 排序的查询"，与改动集无关。
# 此前它只存在于脚本自身 —— CI 与 preflight 都没调用，等于没有门禁（审计 TEST-04）。
step "时序列决胜键棘轮（ORDER BY <x>_ts）"
run "check_ts_order_tiebreak.py" python3 scripts/ci/check_ts_order_tiebreak.py

# N3：`ApiError::internal(format!("...{e}"))` 把底层错误拼进 `message`，
# 而 `message` 会进客户端响应体；它还丢掉了诊断（无结构化日志、`source()` 为 None）。
# 迁移已完成（0 处），只许下降。故障形态与改动集无关，因此每次都跑。
step "内部错误细节泄漏棘轮（禁止 internal(format!(…))）"
run "check_internal_error_detail.py" python3 scripts/ci/check_internal_error_detail.py

# 元门禁：每个 `check_*` 脚本都必须真的被某条车道调用，或显式登记为手动入口。
# 每次都跑（~0.2s，只做 git ls-files + 文本闭包）：上面那一步之所以能被发现"从来没跑"，
# 靠的就是它。删掉任意一处调用，它立刻把对应脚本报成 DEAD。
step "门禁可达性（每个 check_* 都要有人调用，或显式登记）"
run "check_gate_reachability.py" python3 scripts/ci/check_gate_reachability.py

# `ci-summary` 哨兵把"车道必须真的跑过"变成退出码，但它自己读 `needs.<job>.result`。
# 2026-10-28 实测：Code Coverage 那一行被包在 `case "$INTEGRATION_RESULT" in success)`
# 里，而 `coverage.needs` 只有 `changes` —— integration 一红，coverage 被 skip 也没人报。
# 每次都跑（~30ms，只读 ci.yml）：故障形态是"改工作流"和"改别人的 job 依赖"，与改动集无关。
step "CI 汇总哨兵的依赖一致性"
run "check_ci_summary_dependencies.py" python3 scripts/ci/check_ci_summary_dependencies.py --mutation-check

# PR 覆盖率车道的两个前提（`pr-coverage` job 用的就是这三条命令）：
# ① 映射完整 —— `git diff` → crate 的规则必须覆盖**每一个**跟踪的 `.rs`。新开一个顶层目录
#    放源码时，这里就会红，而不是等某个 PR 的覆盖率数字莫名偏低（那形态没人归因得出来）。
#    ~0.5s（一次 `cargo metadata` + `git ls-files`），与改动集无关。
# ② 判据自证 —— 阈值/分母/缺失判定四组合成输入必须各落在预期退出码上。
#    ~50ms，纯计算。
step "覆盖率：改动 → crate 映射完整（PR 车道）"
run "affected_crates.py" python3 scripts/ci/affected_crates.py --self-check

step "覆盖率：变更行判据自证（PR 车道）"
run "check_changed_line_coverage.py" python3 scripts/ci/check_changed_line_coverage.py --mutation-check

# `updated_ts` 可空性棘轮（ARCH-06）：两种形态并存是现状，规则已改口为"新表必须显式选"，
# 本步只是不让计数悄悄朝可空方向漂。~20ms，且只读基线 SQL，与改动集无关。
# `sleep` 站点棘轮（TEST-05）：分三桶计数，只许下降。~0.3s，只读 .rs 源码。
step "测试：sleep 站点棘轮"
run "check_sleep_ratchet.py" python3 scripts/ci/check_sleep_ratchet.py

# 生产路径静默吞错棘轮（P3-2）：仅生产、按风险分档（DB 吞错 / let _ / .ok() /
# if let Ok / unwrap_or_default），panic 守卫防"改成 unwrap 消数字"；只许下降。
step "质量：生产静默吞错棘轮"
run "check_silent_error_ratchet.py" python3 scripts/ci/check_silent_error_ratchet.py

# 房间读取前置检查的收敛棘轮（ROOM-SEM-02）：`room_exists` + `ensure_room_view_access`
# 原先在 36 处 / 7 个文件里各自手抄，顺序（400 → 404 → 403）就是语义 —— 房间不存在时
# 必须先答 404，哪怕调用者不是成员。散着写时改一处文案、挪一次判断都不留痕迹。
# 判据落在**函数体**上：同函数体内两者并存，或 `ensure_room_view_access` 调用点增加，
# 都判红（基线只许下降）。~50ms，只读 git ls-files 命中的 .rs，与改动集无关 ⇒ 每次都跑。
step "测试：房间读取前置检查的收敛棘轮（room_access）"
run "check_room_access_ordering.py" python3 scripts/ci/check_room_access_ordering.py

# Rust 重复率棘轮（jscpd）：CI 已接（ci.yml `duplication ratio ratchet`），
# 但 preflight 一直没接 —— `check_gate_reachability.py` 因此判它"不可达"。
# 口径同 CI：`git archive HEAD` 快照 + `--format rust`，只降不升。
step "质量：重复率棘轮"
run "check_duplication_ratchet.py" python3 scripts/ci/check_duplication_ratchet.py

# 注释掉的源码声明（P4-1 防复发）：`synapse-common/src/config/mod.rs` 曾积累 867 行
# 注释掉的 `pub struct`，编译不报错、测试也不会红，只有读代码的人会信以为真。
# 每次都跑（~0.2s，只读 git ls-files 命中的 .rs），与改动集无关。
step "源码：注释掉的声明（P4-1 防复发）"
run "check_no_commented_structs.py" python3 scripts/ci/check_no_commented_structs.py
run "check_no_commented_structs.py --mutation-check" python3 scripts/ci/check_no_commented_structs.py --mutation-check

# 配置段"定义了但没接上"（§10.3-1）：P2-1 / P2-2 都新增了 `*Config` 却没把它
# 接进聚合 `Config`，于是 config.toml 写了也不生效，编译与测试全都不红。
# ~20ms，只读源码，与改动集无关 ⇒ 每次都跑。
step "配置：配置段必须被字段引用（§10.3-1）"
run "check_config_sections_wired.py" python3 scripts/ci/check_config_sections_wired.py
run "check_config_sections_wired.py --mutation-check" python3 scripts/ci/check_config_sections_wired.py --mutation-check

# 整文件 feature 门控的测试文件（TEST-06）：`#![cfg(feature = "X")]` 写在测试文件里时，
# X 不在测试车道的 feature 集里就**整个文件不参与编译**，nextest 连"0 个用例"都不报。
# 静态检查（~20ms，只读 git ls-files + ci.yml）：每个这样的文件都必须在
# `scripts/ci/feature_gated_test_matrix` 登记，且登记的车道真的显式启用了该 feature。
# 与上面那条同理每次都跑：故障形态是"新增/改名一个门控测试文件"，与改动集无关。
step "测试：整文件 feature 门控的覆盖（TEST-06）"
run "check_test_feature_gates.py" python3 scripts/ci/check_test_feature_gates.py

# 出货 feature 串的单一真相源（RD-15）：`docker/Dockerfile` 的 `ARG CARGO_FEATURE_ARGS`
# 默认值。此前同一个串被 7 个入口各抄一份、全部停在"7 项"，导致
# `docker compose build` 的镜像比 `deploy.sh --all` 少 5 项能力、而 Trivy 扫的正是那份
# 少功能的镜像（"扫的镜像 ≠ 发的镜像"）。静态检查（<100ms），与改动集无关 ⇒ 每次都跑。
step "构建：出货 feature 串只允许一个真相源（RD-15）"
run "check_feature_arg_consistency.py" python3 scripts/ci/check_feature_arg_consistency.py

# WAL 归档的三个开关必须自洽（RD-16）。2026-10-30 的事故是"archive_mode=on + 没有
# archive_cleanup_command + archive_command 用 `test ! -f` 做守卫"三者叠加：归档目录
# 9 天涨到 59GB，同时归档永久死锁（failed_count=26967、WAL 无法回收）。当时的处置
# （关归档 + 删告警 + 卸挂载）只写在注释里，注释不会红 —— 本门禁把它变成判据：
# 开归档就必须同时有清理命令 / 幂等命令 / 两条告警 / promtool 用例 / PGDATA 外挂载；
# 关归档就必须没有那两条会永久 firing 的告警。静态检查（<50ms），每次都跑。
step "数据库：WAL 归档开关必须自洽（RD-16）"
run "check_postgres_archive_invariant.py" python3 scripts/ci/check_postgres_archive_invariant.py

# workflow 的 `run:` 里不得内插**用户可控**上下文（RD-17）。Actions 的 `${{ … }}` 是
# 脚本落盘前的文本替换 ⇒ `FILTER="${{ inputs.x }}"` 里的 `$(…)` 照样执行，双引号挡不住。
# 2026-10-30 实测修掉 4 处；这里守住"下一处"。零依赖（缩进扫描，不 import yaml）。
step "CI：run 脚本不得内插用户可控上下文（RD-17）"
run "check_run_interpolation.py" python3 scripts/ci/check_run_interpolation.py

# 「自证测试」面（NEW-05）：`*_shape_only_tests.rs` 必须登记 + 文件头声明，且登记的真覆盖文件
# 真的发请求/碰 DB；`*_{api,route}_tests.rs` 要么调生产符号、要么发请求，否则就是"名字在
# 声称覆盖、内容在自己造字面量"。静态检查（~40ms），与改动集无关 ⇒ 每次都跑。
step "测试：只锁形状的测试文件必须自报家门（NEW-05）"
run "check_shape_only_tests.py" python3 scripts/ci/check_shape_only_tests.py

# 测试夹具不得 fail-open（R1）。缺库/建池失败时返回 None 会被调用点的 `else { return; }`
# 折叠成 `ok` —— 实测让语音上传体积上限（含 CVE-2026-102592 的大小写绕过项）、媒体 2 MiB
# 边界、worker surface gate 共 9 条安全用例在 DB 不可达时**全部 PASS 且一条断言不跑**，
# 其中一条耗时还比真跑更长（30s vs 6s），"跑得快 = 没跑"的巡检看不见它。
# 见 `docs/audit/TEST_COMPROMISE_AUDIT_2026-10-25.md` §2；守的是夹具本体而不是 559 个调用点。
step "测试：夹具不得 fail-open（R1）"
run "check_test_setup_fail_closed.py" python3 scripts/ci/check_test_setup_fail_closed.py

# 测试替身不得再"忽略参数却假装成功"（审计 §4.2.1）。
# `unimplemented!()` 是 fail-loud（调用即 panic ⇒ 测试红），安全；真正危险的是
# `fn get_user_rooms(_user_id) -> Ok(所有房间)` 这类：参数被忽略却返回成功，
# 于是"用户只看得到自己的房间""typing 被正确记录""泄露族已被封禁"这些断言在 mock 下**恒真**。
# 实测 106 处 / 429 个方法（24.7%），棘轮只许下降；`--print` 看完整清单。
step "测试替身：忽略参数假装成功的方法不得增加（棘轮）"
run "check_mock_stub_drift.py" python3 scripts/ci/check_mock_stub_drift.py

# 改动面 → 必跑套件（**提示，不阻断**）。
# 2026-10-24 的 NEW-17 改了 `rooms` 的序列化分桶，当次只跑 routes 测试，三条跨路径等价用例
# 静默红了近两小时 —— 这类"改了 A 却该跑 B 的测试"不在任何单文件的视野里，只能在提交前提示。
# 用 advise 而不是 run：跑不跑得成不该决定这次提交，漏跑才是真问题。
step "测试：改动面 → 必跑套件（提示，不阻断）"
advise "check_test_impact.py" python3 scripts/ci/check_test_impact.py

# 活文档里的 `scripts/...` 引用必须解析到真实文件（NEW-04）。归档与 .workbuddy 笔记不查：
# 那里写"当年调用过 X，已删除"是**历史叙述**，要求它存在就是错的。部署文档的相对路径
# 按 `docker/` 与 `docker/deploy/` 两个工作目录解析。当前未解析数由
# `scripts/ci/script_ref_baseline` 钉住，只许下降。~90ms。
step "文档：scripts 引用可达性（NEW-04）"
run "check_script_refs.py" python3 scripts/ci/check_script_refs.py

# 文档行号引用的漂移信号（DOC-04）：正文里的 `path:line` 已全部改成符号名；表格里的保留
# （能力台账的 C2 判据要解析 `path:line`），但**指向空行/纯注释/孤立 `}`** 说明那段代码挪过位置。
# 基线 `scripts/ci/doc_line_ref_baseline` 钉住当前 52 处，只许下降。~60ms。
step "文档：行号引用的漂移信号（DOC-04）"
run "check_doc_line_refs.py" python3 scripts/ci/check_doc_line_refs.py

step "Schema：updated_ts 可空性棘轮"
run "check_schema_timestamp_convention.py" python3 scripts/ci/check_schema_timestamp_convention.py

# ── 契约 gate ────────────────────────────────────────────────────────────────
#
# ⚠️ `ROUTE_CONTRACT.md` 的头行是「自动生成于 <date>」，**每天都变**。而 `changed`
# 是 `git diff --name-only`，于是"工作区里躺着一份仅日期不同的 ROUTE_CONTRACT.md"
# 会被算成"本次改动了契约链"，gate 随即 SKIP。
#
# 这个 SKIP 是**粘性的**：丢弃那份改动没用（下一次任何生成动作又把它写回来），
# 只要它还在工作区，之后**每一次**提交都命中 SKIP —— 契约链从此再没被校验过，
# 而 SKIP 在输出里看起来像通过（"exit 0 ≠ 绿"的又一例）。实测 2026-10-27 → 10-28
# 跨午夜时连续命中。
#
# 所以判据不能是"这个路径是否出现在改动集"，而是"它的差异是不是结构性的"：
# 把日期行剥掉后若与 HEAD 相同（与 `check_route_contract.sh` 自身的 normalize 同口径），
# 就当它没被改动，照常跑 gate。
route_contract_structurally_changed() {
    local doc="docs/synapse-rust/ROUTE_CONTRACT.md"
    git diff --quiet -- "$doc" && return 1
    python3 - "$doc" <<'PY'
import re
import subprocess
import sys

doc = sys.argv[1]


def norm(text: str) -> str:
    return "\n".join(
        line.rstrip()
        for line in text.splitlines()
        if not re.search("自动生成于", line)
    )


try:
    old = subprocess.check_output(["git", "show", f"HEAD:{doc}"], text=True)
except subprocess.CalledProcessError:
    sys.exit(0)  # 未跟踪：任何内容都算结构性改动
new = open(doc, encoding="utf-8").read()
sys.exit(0 if norm(old) != norm(new) else 1)
PY
}

step "契约 sidecar 新鲜度（快档也跑）"
run "gen_route_handlers.py --check" python3 scripts/contract/gen_route_handlers.py --check

if [ "$slow" -eq 1 ]; then
    step "契约 gate（慢档：重生成链）"
    contract_chain=$(
        printf '%s\n' "$changed" |
            grep -E 'ledger_annotations|extract_registered|derived_route|ledger_export|route-table\.json|route_ledger' ||
            true
    )
    if [ -z "$contract_chain" ] && ! route_contract_structurally_changed; then
        run "check_route_contract.sh" bash scripts/contract/check_route_contract.sh
    else
        echo "SKIP 本次改动了契约链文件 ⇒ 该 gate 在提交前构造性红（它把重生成的 ROUTE_CONTRACT.md 与 HEAD 比），"
        echo "     改在提交后复核（参见 docs/audit/OPTIMIZATION_EXECUTION_PLAN_2026-09-15.md §8.3 L-6）"
        echo "     （仅日期漂移不算：判据是 route_contract_structurally_changed，与 gate 自身的 normalize 同口径）"
    fi
else
    echo "NOTE 慢档未跑：check_route_contract.sh 重生成链（≈ 26 s；--slow 或 CI route-contract.yml）"
fi

# 契约面静态检查（P4-6：9 个门禁的单一入口）。
# 此前只有鉴权口径（SEC-15）挂在 pre-commit，其余 7 个散在 CI 各车道，没人说得清
# "谁在跑"。现在统一走 `scripts/contract/gates.py fast`（8 个只读静态检查，≈ 5 s）：
# 路由鉴权白名单、三口径对账、client/v1 退役棘轮、query_unknown 裁决表、
# by-design 不支持端点、能力台账、可疑空响应、SDK ⊆ ledger。
# 重生成链（`gates.py slow`，≈ 26 s）改由慢档 / CI route-contract.yml 运行。
step "契约面静态检查（gates.py fast）"
run "gates.py fast" python3 scripts/contract/gates.py fast

# 401 错误码边界（BE-2）：`M_UNAUTHORIZED` 只允许出现在**非 access-token** 凭据上
# （federation X-Matrix、复制密钥、OIDC/SAML）。客户端 access token 与 appservice
# `as_token`、签名媒体缺失/无效必须是 `M_MISSING_TOKEN` / `M_UNKNOWN_TOKEN`。
# 为什么需要门禁：这条规则此前只写在 `synapse-common/src/error.rs` 的注释里，于是签名媒体
# 下载（`synapse-web/src/routes/media/download.rs`）长期返回自造码 `M_UNAUTHORIZED`，直到
# 2026-11-15 才修 —— 注释不是门禁。本步静态扫描 `synapse-web/src` 与 `synapse-services/src`，
# 每个构造点都必须在
# `scripts/ci/unauthorized_errcode_allowlist.txt` 里带理由登记；登记项陈旧也判红。
# 只读源码 + 白名单，不与 HEAD 比，因此不受上面契约链 SKIP 分支影响。~0.1s。
step "401 错误码边界：M_UNAUTHORIZED 仅限非 access-token 凭据（BE-2）"
run "check_unauthorized_errcode.py" python3 scripts/ci/check_unauthorized_errcode.py

# 事件写路由（P1-3）：`write_stream_map.txt` 的棘轮（`tests/unit/worker_write_stream_tests.rs`）
# 比的是**路由集合**，它的头注释自认盲区：「一条已经存在的路由**开始**写事件，这份清单不会变红」。
# 这一步填那个洞：静态扫描每条路由的 handler（含 3 层 helper 传递）是否出现造事件的入口
# （`create_event` / `send_message` / `join_room` / `invite_user` / `redact_event` …），
# 命中的路由必须在清单里有一个非 `-` 的流；确属本地写（审计表 / space 表）的逐条登记在
# `scripts/contract/event_writer_allowlist.txt`，且登记项陈旧（路由已不再写）也判红。
# 故障形态：给一条既有 admin 路由补上"写房间事件"而忘了声明流 ⇒ 那一路悄悄回到多写者状态，
# 无任何运行期症状。只读源码 + 两份清单，不与 HEAD 比，因此不受上面契约链 SKIP 分支影响。~0.7s。
step "事件写路由：写房间 DAG 的路由必须声明流向（P1-3）"
run "check_event_writer_routes.py" python3 scripts/ci/check_event_writer_routes.py

# 文档可信度守卫：`docs/synapse-rust-vs-synapse-comparison.md` 的计数必须等于
# `ROUTE_CONTRACT.md`，引用的路径必须存在，五个历史章节必须带 §18 指针。
#
# 存在理由（2026-10-02 实测）：该守卫**早就存在**，但从未进提交前脚本；L-6 把
# `ROUTE_CONTRACT.md` 更新到 1,154 后，对比报告三处仍写 1,152，守卫长期**判红**
# 而无人察觉 —— "守卫存在"不等于"守卫在跑"（AGENTS.md 铁律 8 推论）。
# 只在文档或契约链变动时运行：守卫读的两个文件都没变时它的结论不可能变。
# P4-6：本步含 cargo 编译，归入慢档；CI 侧由 ci.yml 的 `cargo nextest run --test unit`
# 兜底（该 target 包含 doc_credibility_guard_tests）。
step "文档可信度守卫（计数 / 路径 / 历史章节指针）"
if [ "$slow" -ne 1 ]; then
    echo "NOTE 慢档未跑：doc_credibility_guard_tests（含 cargo 编译；--slow 或 CI ci.yml）"
elif [ -n "$md" ] || [ -n "$(printf '%s\n' "$changed" | grep -E 'ROUTE_CONTRACT|route_ledger|ledger_export|derived_route' || true)" ]; then
    run "doc_credibility_guard_tests" env SQLX_OFFLINE=true cargo nextest run --test unit --features test-utils -E 'test(doc_credibility_guard_tests)'
else
    echo "SKIP 本次未改动 .md / 契约链 ⇒ 守卫读的文件未变"
fi

# API 响应快照新鲜度（P4-5）：基线是 `scripts/api_test/expectations.yaml` 的 `baseline:`
# 段（2026-12-14 起与人工期望同一个文件，不再有单独的 response_schemas.json）。
# 没有活服务器 / 缺 curl 或 PyYAML 时它打印 `SKIP`（退出 0）——显式跳过，
# 不允许"没跑也算绿"。有服务器时重采同一批路由，`status` 或归一化响应结构漂移即红。
# 故障形态：改了某条公开路由的响应却没同步重采 ⇒ 基线变成"看起来权威的过期事实"。
# 不用 run：`run` 会吞掉成功时的 stdout，SKIP 理由就看不见了。
# 必须带 `--anonymous`：快照是按匿名口径采集的（见 probe_responses.py 顶部说明）；
# 不带时本机一旦能登录到测试账号，鉴权端点会从 401 变 200/404，门禁就会因为
# "有凭据"而随机变红——同一份存档出现两种口径。
step "API 响应快照新鲜度（P4-5）"
if python3 scripts/api_test/probe_responses.py --check --anonymous >/tmp/preflight_probe.log 2>&1; then
    tail -2 /tmp/preflight_probe.log
else
    echo "FAIL probe_responses.py --check"
    tail -20 /tmp/preflight_probe.log
    fail=1
fi

# 公开路由 × 期望覆盖门禁（问题 13）：契约（route_auth_public.txt）声明「这条路由本该
# 公开」，期望（expectations.yaml）声明「它公开时应该返回什么」。两边缺任一边即红 ——
# 匿名 2xx 会被自动判 PASS，缺期望等于给鉴权回归开绿灯。判据只有一份实现（
# scripts/api_test/expectation_coverage.py），run_api_tests.py 也调用它。
step "公开路由 × 期望覆盖（问题 13）"
if python3 scripts/api_test/expectation_coverage.py >/tmp/preflight_expectations.log 2>&1; then
    tail -2 /tmp/preflight_expectations.log
else
    echo "FAIL expectation_coverage.py"
    tail -20 /tmp/preflight_expectations.log
    fail=1
fi

if [ "$clippy" -eq 1 ]; then
    step "clippy（两档，CI 同款）"
    # 命令只在 `scripts/ci/check_clippy.sh` 定义（RD-8），与 ci.yml / pre-push 共用。
    run "clippy (test-utils)" bash scripts/ci/check_clippy.sh all
    run "clippy (all-features)" bash scripts/ci/check_clippy.sh all --all-features
    # CODE-01：生产代码（lib+bins）禁 `unreachable!()`。作用域与 ci.yml / pre-push
    # 的同名步骤共用同一份脚本（守卫：`ci_test_scope_tests::production_code_denies_unreachable_macro`）。
    run "clippy (无 unreachable!)" bash scripts/ci/check_clippy.sh production
else
    # 快速档（默认）：只 lint **暂存改动涉及的 crate**。全量两档仍是 pre-push / CI 的职责。
    # 2026-12 起默认开这一档：此前 clippy 完全 opt-in，`-D warnings` 的回归只有推到 CI 才看得见
    # （2026-10-24 实测两次因此红推送）。
    step "clippy（受影响的 crate，快速档）"
    run "clippy (changed)" bash scripts/ci/check_clippy.sh changed
fi

printf '\n== 结论 ==\n'
if [ "$fail" -eq 0 ]; then
    # ⚠️ 不能笼统写"全部通过"：默认只对**受影响的 crate** 跑 clippy。
    # 2026-10-24 实测两次：`media_thumbnail` 加到 8 个参数（too_many_arguments）、
    # 删掉 `notify_device_revocation` 后 `json`/`BackgroundJob` 变成未用导入 ——
    # 两次都是 `-D warnings` 会红，而提交时看到的是"OK 一大片 + 全部通过"，
    # 直到手工跑 CI 那条 clippy 才发现。结论行必须把覆盖范围说出来。
    if [ "$clippy" -eq 1 ]; then
        echo "全部通过（CI 同名门禁 + clippy 两档 + unreachable!）"
    else
        echo "通过（clippy 只覆盖受影响的 crate；全量两档由 pre-push / CI 兜底，本地全跑用 --clippy）"
    fi
    if [ "$slow" -eq 0 ]; then
        echo "NOTE 慢档未跑（--slow）：format_check.sh / 契约重生成链 / doc_credibility；"
        echo "     CI 同名车道：format-governance.yml / route-contract.yml / ci.yml 的 --test unit"
    fi
else
    echo "有失败项 —— 修完再提交"
fi
exit "$fail"
