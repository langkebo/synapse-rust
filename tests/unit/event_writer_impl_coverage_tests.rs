//! 守卫：`EventWriter` 的每个实现都必须覆盖 trait 的**全部必需方法**。
//!
//! ## 为什么需要它
//!
//! `EventWriter`（`synapse-storage/src/event/writer.rs`）是一个超宽 trait：19 个方法、
//! 4 个实现点。其中两个是**装饰器**（`NotifyingEventWriter`、`GraphMetadataWriter`），
//! 它们的方法几乎都是 `self.inner.xxx(...)` 的一行转发。
//!
//! 漏写一个转发方法的后果分两档：
//!
//! * 装饰器漏写**非默认**方法 → 编译错（E0046 `not all trait items implemented`）。
//!   这档 **rustc 已经管住了**，本守卫在实测中抢不到它。
//! * 装饰器写了方法，但方法体里漏了 `after_commit` → **编译通过、测试也过**，
//!   线上表现为「消息要手动刷新才出现」。
//!
//! ⚠️ **本守卫抓不住第二档**——它只比对方法名集合，不读方法体。
//! 实测：删掉 `create_event` 里的 `after_commit` 调用后，本文件 3 个用例**全绿**
//! （只剩 4 个 `unused variable` 警告）。第二档由
//! `notifying_event_writer_wakeup_tests`（行为维度）覆盖。
//!
//! ## 那本守卫还剩什么用
//!
//! 一条编译器覆盖不到的：**impl 被挪走/改名**。`IMPLS` 里的路径与类型名逐字硬编码，
//! 若 `GraphMetadataWriter` 被移出 `graph_metadata/writer.rs`，编译照过（trait 仍有实现），
//! 但本守卫会报「找不到 `impl ... for GraphMetadataWriter`」。
//! 价值有限，但运行成本接近零（0.00s）。
//!
//! ## 判据
//!
//! * `required` = trait 里**没有默认实现**的方法名集合；
//! * 每个 `impl ... EventWriter for T` 的方法名集合必须 ⊇ `required`。
//!
//! 有默认实现的方法（当前是 `on_event_committed`）可以不写——`InMemoryEventStore`
//! 就没写它，这是合法的，不能红。
//!
//! ## 红证明
//!
//! 实测记录（2026-12-13）：
//!
//! * 从 `graph_metadata/writer.rs` 删掉 `report_event` → **先被 rustc 拦下**
//!   （E0046），测试根本跑不到。这是预期内的——本守卫与编译器在这一档重叠。
//! * 给 trait 加一个**必需**方法 `probe_required` → 同样先 E0046（4 个 impl 各报一次）。
//! * 给 trait 加一个**有默认实现**的方法 → 本守卫保持绿（不误报），
//!   `defaulted_methods_are_not_required` 用探针锁住这条。
//!
//! 能真正让本守卫（而非编译器）变红的只有一种：impl 被挪走或改名。
//! 把 `IMPLS` 里的 `"GraphMetadataWriter"` 改成 `"GraphMetadataWriterX"`，
//! `every_event_writer_impl_covers_all_required_methods` 会报「找不到 impl」；改回转绿。
//!
//! 反过来，给 trait 加一个有默认实现的方法（`async fn probe(&self) {}`），
//! 守卫必须**仍然绿**——`defaulted_methods_are_not_required` 用探针锁住这条，
//! 否则守卫会把「有默认实现」误判成必需，逼着每个 impl 都去写空实现。

use crate::common::repo_root;
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use regex::Regex;

/// 定义 trait 的文件（相对仓库根）。
const TRAIT_FILE: &str = "synapse-storage/src/event/writer.rs";

/// trait 名。改名时这里必须同步，否则守卫会扫到空集合而**假绿**。
const TRAIT_NAME: &str = "EventWriter";

/// 参与检查的实现（相对仓库根的路径 + `for` 之后的类型写法，逐字照抄源码）。
///
/// 两个 Postgres/内存实现也列进来：它们同样必须覆盖全部必需方法，
/// 且「新加方法后忘了在 mock 里写」是同一个漏改模式。
///
/// 类型名必须与源码**逐字一致**（含路径限定），否则守卫会报「找不到 impl」——
/// 这是刻意的：它让「有人把 impl 挪走/改名」也变成可见的红，而不是静默跳过。
const IMPLS: [(&str, &str); 4] = [
    ("synapse-storage/src/event/writer.rs", "super::EventStorage"),
    ("synapse-storage/src/test_mocks/event/writer_impl.rs", "InMemoryEventStore"),
    ("synapse-services/src/notifying_event_writer/impls.rs", "NotifyingEventWriter"),
    ("synapse-services/src/graph_metadata/writer.rs", "GraphMetadataWriter"),
];

/// 单行方法签名（不匹配带方法体的默认实现）。
///
/// `async fn f(&self) {`（同一行开括号）视为**有默认实现**，由
/// [`parse_trait_methods`] 单独识别；这里的正则只负责抓方法名。
fn fn_name_regex() -> Regex {
    Regex::new(r"^\s+(?:async\s+)?fn\s+([a-z_][a-z0-9_]*)").expect("fn 正则必须能编译")
}

/// 从 trait 定义体里分离出（必需方法, 有默认实现的方法）。
///
/// 判定「有默认实现」的判据是**签名行末尾是否有 `{`**：
/// `async fn f(&self) {}` 与 `async fn f(&self) {` 都算有体；
/// `async fn f(&self) -> R;` 以 `;` 结尾，算必需。
fn parse_trait_methods(src: &str, trait_name: &str) -> (BTreeSet<String>, BTreeSet<String>) {
    let re = fn_name_regex();
    let mut required = BTreeSet::new();
    let mut defaulted = BTreeSet::new();

    // 只取 trait 定义体：从 `pub trait <name>` 到下一个顶格 `}`。
    let start_marker = format!("pub trait {trait_name}");
    let Some(start) = src.find(&start_marker) else {
        return (required, defaulted);
    };
    let body = &src[start..];
    let end = body.find("\n}").map_or(body.len(), |i| i + 2);
    let body = &body[..end];

    // 逐个方法：截取「签名行」到下一个分号或左花括号，判断是 `;` 还是 `{`。
    let lines: Vec<&str> = body.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if let Some(caps) = re.captures(line) {
            let name = caps[1].to_string();
            // 往后找到第一个 `;` 或 `{`（跨行签名，如 create_event 的参数列表）。
            let mut has_body = false;
            let mut j = i;
            'scan: while j < lines.len() {
                let tail = lines[j];
                for ch in tail.chars() {
                    if ch == '{' {
                        has_body = true;
                        break 'scan;
                    }
                    if ch == ';' {
                        break 'scan;
                    }
                }
                j += 1;
            }
            if has_body {
                defaulted.insert(name);
            } else {
                required.insert(name);
            }
            i = j.max(i);
        }
        i += 1;
    }

    (required, defaulted)
}

/// 从 `impl ... Trait for Type {` 体里收集方法名。
fn parse_impl_methods(src: &str, trait_name: &str, type_name: &str) -> Option<BTreeSet<String>> {
    let re = fn_name_regex();
    // `impl` 头可能被 `#[async_trait]` 等属性包围，用宽松匹配：
    // 在同一行里同时出现 trait 名与 `for <type>`。
    let mut found = None;
    for (idx, line) in src.lines().enumerate() {
        if !line.trim_start().starts_with("impl ") {
            continue;
        }
        if !line.contains(trait_name) || !line.contains(&format!("for {type_name}")) {
            continue;
        }
        found = Some(idx);
        break;
    }
    let start = found?;

    let mut out = BTreeSet::new();
    let mut depth = 0i32;
    let mut seen_open = false;
    for line in src.lines().skip(start) {
        for ch in line.chars() {
            match ch {
                '{' => {
                    depth += 1;
                    seen_open = true;
                }
                '}' => depth -= 1,
                _ => {}
            }
        }
        if seen_open {
            if let Some(caps) = re.captures(line) {
                out.insert(caps[1].to_string());
            }
        }
        if seen_open && depth <= 0 {
            break;
        }
    }
    Some(out)
}

fn read(rel: &str) -> String {
    let path: PathBuf = repo_root().join(rel);
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("读不到 {}: {error}", path.display()))
}

/// 主判据：每个 impl 都必须覆盖 trait 的全部**必需**方法。
#[test]
fn every_event_writer_impl_covers_all_required_methods() {
    let (required, defaulted) = parse_trait_methods(&read(TRAIT_FILE), TRAIT_NAME);

    assert!(
        !required.is_empty(),
        "没从 {TRAIT_FILE} 解析出任何 {TRAIT_NAME} 的必需方法 —— \
         扫描逻辑或 trait 名已失配，此时守卫是假绿"
    );

    let mut problems = Vec::new();
    for (path, ty) in IMPLS {
        let Some(implemented) = parse_impl_methods(&read(path), TRAIT_NAME, ty) else {
            problems.push(format!("{ty}: 在 {path} 里找不到 `impl ... {TRAIT_NAME} for {ty}`"));
            continue;
        };
        for name in &required {
            if !implemented.contains(name) {
                problems.push(format!("{ty}: 漏实现 `{name}`（{path}）"));
            }
        }
    }

    assert!(
        problems.is_empty(),
        "{TRAIT_NAME} 有实现没覆盖完必需方法 —— 装饰器漏写会静默丢掉 after_commit，\n\
         线上表现为「消息要手动刷新才出现」。缺项：\n  {}\n\
         （有默认实现的方法不必写：{}）",
        problems.join("\n  "),
        defaulted.iter().cloned().collect::<Vec<_>>().join(", ")
    );
}

/// 元测试：有默认实现的方法**不得**被当成必需。
///
/// 没有这条，解析逻辑一旦把 `async fn f(&self) {}` 判成必需，
/// 每个 impl 都会被逼着写一份空实现——守卫从「防漏改」退化成「制造样板」。
#[test]
fn defaulted_methods_are_not_required() {
    let probe = r#"
pub trait EventWriter: Send + Sync {
    fn pool(&self) -> &Arc<PgPool>;
    async fn on_event_committed(&self, _event: &RoomEvent) {}
    async fn create_event(
        &self,
        params: CreateEventParams,
    ) -> Result<RoomEvent, Error>;
    fn tail(&self) {}
}
"#;
    let (required, defaulted) = parse_trait_methods(probe, TRAIT_NAME);

    assert!(required.contains("pool"), "单行 `;` 签名必须算必需");
    assert!(required.contains("create_event"), "跨行签名（参数列表折行）也必须算必需，实际解析到 {:?}", required);
    assert!(!required.contains("on_event_committed"), "带默认实现的方法不能被算成必需，实际 required={:?}", required);
    assert!(!required.contains("tail"), "空体默认方法同样不算必需");
    assert!(defaulted.contains("on_event_committed"));
    assert!(defaulted.contains("tail"));
}

/// 元测试：impl 解析必须停在 impl 自己那个 `}`，不能把后面 impl 的方法算进来。
#[test]
fn impl_parsing_stops_at_its_own_brace() {
    let probe = r#"
impl EventWriter for Alpha {
    fn pool(&self) -> &Arc<PgPool> {
        self.inner.pool()
    }
    async fn create_event(&self, p: X) -> R { self.inner.create_event(p) }
}

impl EventWriter for Beta {
    fn pool(&self) -> &Arc<PgPool> { self.inner.pool() }
    async fn extra_only_in_beta(&self) {}
}
"#;
    let alpha = parse_impl_methods(probe, TRAIT_NAME, "Alpha").expect("Alpha 应能解析");
    assert!(alpha.contains("pool") && alpha.contains("create_event"));
    assert!(!alpha.contains("extra_only_in_beta"), "Alpha 的解析越界到了 Beta，实际 {:?}", alpha);
}
