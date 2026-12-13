//! 守卫：零引用的 `pub` 项不得再增加。
//!
//! 背景（AGENTS.md 反冗余铁律 1、2、8）：rustc 的 `dead_code` lint 对库 crate 里的
//! `pub` 项不生效——只要一项是 `pub`，编译器就假定外部会调用。结果是 2026-12 的一次
//! 清理里，全仓有 100 多个 `pub fn`/`pub struct`/`pub const` 除了自己的定义行之外
//! 再没有任何出现：整条「服务端持有 Olm 账号」的路径、几十个从未被调用的 service
//! 方法、只能靠 `#![allow(dead_code)]` 活着的测试辅助函数，全部长期全绿地死着。
//!
//! 判据：把每个 `.rs` 文件的注释和字符串/字符字面量剥掉之后，统计标识符的出现
//! 次数；一个 `pub` 项的名字在全仓只出现一次（即只有定义行）即为违规。
//!
//! # 已知盲区（判据偏保守，只会漏报，不会误报）
//! * 同名项共享计数：两个 crate 各有一个 `pub fn new`，其中一个是死的也不会被报出。
//! * 具名再导出**不算**引用（见 [`blank_reexports`]）：`pub use module::Item;` 只是把
//!   名字搬到另一个路径，不构成「有人用过」。此前把 re-export 计入引用，等于给所有
//!   `pub const` 开了豁免通道——只要在 `lib.rs` 里 `pub use` 一次就永不报警，
//!   `MAX_VOICE_DATA_SIZE` 正是这样活下来的。glob 再导出（`pub use module::*;`）不含
//!   项名，本来就不影响判定。
//! * 只按名字计数，不区分类型：`a.stop()` 会让所有 crate 的 `stop` 都算作被引用。
//! * 宏拼接的名字（`paste!`/`concat_idents!`）看不到。
//!
//! # 基线
//! `scripts/ci/unreferenced_pub_baseline` 逐行列出「已知零引用、等取舍」的项
//! （`path<TAB>name`）。这些是「功能存在但没有任何入口」的缺口（GAP），要么补上调用
//! 方，要么连实现一起删掉，两种做法都会让对应行变 stale。门禁是双向的：
//! * 出现基线之外的零引用项 → 失败（新增死代码）；
//! * 基线里的项不再零引用 → 失败（逼着把基线删干净，不让它变成永久白名单）。
//!
//! # 红证明
//! 下面的 `scanner_*` / `gate_*` / `strip_tests` 元测试在临时目录里用探针文件跑
//! 同一套扫描和判定逻辑：未引用的 `pub fn` 必须被报出、被引用的不得被报出、注释和
//! 文档链接里的出现不算引用、原始字符串里的引号不能让剥离器失步、只有 `pub use`
//! 的项必须被报出、基线外的新违规和基线内的过期行都必须让判定失败。扫描逻辑被改坏
//! 时，元测试先变红。
//!
//! 对真实仓库的探针验证（新增本守卫时已做，改动扫描逻辑后必须重做）：在任一
//! crate 的 `src/lib.rs` 里加一行 `pub fn unreferenced_probe() {}`，
//! `no_unreferenced_pub_items_beyond_baseline` 失败并列出 `path → name`；删掉探针后转绿。
//!
//! # 退役条件与合并对象
//! * **退役条件**：基线清空，且出现能替代本判据的编译期检测（rustc/clippy 对「库
//!   crate 里没有任何调用路径的 `pub` 项」给出 lint，并已在 CI 以 `-D warnings` 强制）。
//!   基线清空只是必要条件：那时把基线文件和本文件的基线读取一并删掉，门禁降为
//!   「零违规」；编译期检测落地之日，本文件整个删除。
//! * **合并对象**：`tests/unit/dead_field_guard_tests.rs`——两者都是「AGENTS.md 铁律 1
//!   的源码扫描守卫」，若再出现第三个同类守卫，应把 `strip`/遍历抽到 `tests/common`，
//!   而不是再复制一份。

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use regex::Regex;

use crate::common::repo_root;

/// 基线文件（相对仓库根）。
const BASELINE_PATH: &str = "scripts/ci/unreferenced_pub_baseline";

/// 不参与扫描的目录名：`target`/`vendor`/`node_modules` 不是本仓库的源码。
/// 隐藏目录一律跳过。注意只能按「目录是什么」排除，不能按目录名猜——源码里
/// 就有 `src/media/`，按名字跳过它会把那里的引用全部漏数，让存活的项被误报。
const SKIPPED_DIRS: [&str; 3] = ["target", "vendor", "node_modules"];

/// 真实仓库里 `pub` 定义的数量下限。低于它说明遍历/剥离已经失效，而不是代码干净。
const MIN_EXPECTED_DEFINITIONS: usize = 5_000;

/// `pub` 项的定义行。`(?:...)*` 吃掉 `async`/`unsafe`/`const` 修饰符，所以
/// `pub const fn f` 记为 `fn f`、`pub const C` 记为 `const C`。不匹配 `pub mod`：
/// 模块名不出现在别处往往只是因为它的项经 glob 再导出后被直接使用。
const DEFINITION_PATTERN: &str =
    r"^\s*pub\s+(?:(?:async|unsafe|const)\s+)*(fn|struct|enum|const|static|type|trait)\s+([A-Za-z_][A-Za-z0-9_]*)";

/// 一条违规：`(相对路径, 项名)`。
type Item = (String, String);

/// 一次扫描的结果。
#[derive(Debug)]
pub(crate) struct ScanReport {
    /// 零引用的 `pub` 项。
    pub violations: BTreeSet<Item>,
    /// 扫到的 `pub` 定义总数（含被引用的）。
    pub definitions: usize,
}

fn is_ident_byte(b: u8) -> bool {
    b == b'_' || b.is_ascii_alphanumeric()
}

/// `bytes[i]` 是否是原始字符串的开头（`r"` / `r#"` / `br"` / `cr"`）。
///
/// 前缀里的 `r` 之前若是标识符字符，那它只是某个标识符的结尾（如 `bar"`），不是前缀。
fn raw_string_starts_at(bytes: &[u8], i: usize) -> bool {
    let prefix_ok = match bytes.get(i.wrapping_sub(1)) {
        Some(b'b') | Some(b'c') => bytes.get(i.wrapping_sub(2)).is_none_or(|b| !is_ident_byte(*b)),
        Some(b) => !is_ident_byte(*b),
        None => true,
    };
    if bytes.get(i) != Some(&b'r') || !matches!(bytes.get(i + 1), Some(b'"') | Some(b'#')) {
        return false;
    }
    // `#` 之后必须紧跟 `"`：否则是原始标识符（`r#type`），不是字符串。
    let mut j = i + 1;
    while bytes.get(j) == Some(&b'#') {
        j += 1;
    }
    bytes.get(j) == Some(&b'"') && prefix_ok
}

/// 从 `i` 处的开引号起，把一个字符串字面量替换成空格，返回结束位置。
///
/// `hashes == 0` 是普通字符串（处理转义、遇到下一个 `"` 结束）；否则是原始字符串，
/// 遇到 `"` 后紧跟同样数量的 `#` 才结束。
fn blank_quoted(bytes: &[u8], out: &mut Vec<u8>, mut i: usize, hashes: usize) -> usize {
    let start = i;
    i += 1;
    while i < bytes.len() {
        if hashes == 0 && bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'"' && bytes[i + 1..].iter().take(hashes).all(|b| *b == b'#') {
            i += 1 + hashes;
            break;
        }
        i += 1;
    }
    let end = i.min(bytes.len());
    out.extend(bytes[start..end].iter().map(|b| if *b == b'\n' { b'\n' } else { b' ' }));
    end
}

/// 把注释和字符串/字符字面量替换成空格，保留换行，所以行号与原文件一致。
///
/// 生命周期（`'a`）不是字符字面量，但它的名字同样不能算作对某个项的引用，一并抹掉。
///
/// 剥离器一旦失步（例如把 `r#"…"#` 里的引号当成字符串边界），后面的整段源码都会被
/// 当成字符串抹掉，被抹掉的引用会让存活的项被误报成零引用。所以结束时校验括号配平：
/// 合法 Rust 源码的 `()`/`[]`/`{}` 在剥掉注释和字面量之后必然配平，不配平即失步，
/// 直接 panic，而不是输出一份看似正常的错误结果。
pub(crate) fn strip_comments_and_literals(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut depth = [0i64; 3];
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                out.push(b' ');
                i += 1;
            }
        } else if c == b'/' && bytes.get(i + 1) == Some(&b'*') {
            // 嵌套块注释
            let mut level = 0usize;
            loop {
                if bytes.get(i) == Some(&b'/') && bytes.get(i + 1) == Some(&b'*') {
                    level += 1;
                    out.extend_from_slice(b"  ");
                    i += 2;
                } else if bytes.get(i) == Some(&b'*') && bytes.get(i + 1) == Some(&b'/') {
                    level -= 1;
                    out.extend_from_slice(b"  ");
                    i += 2;
                    if level == 0 {
                        break;
                    }
                } else {
                    out.push(if bytes[i] == b'\n' { b'\n' } else { b' ' });
                    i += 1;
                }
            }
        } else if c == b'"' {
            i = blank_quoted(bytes, &mut out, i, 0);
        } else if raw_string_starts_at(bytes, i) {
            let mut j = i + 1;
            while bytes.get(j) == Some(&b'#') {
                j += 1;
            }
            i = blank_quoted(bytes, &mut out, j, j - i - 1);
        } else if c == b'\'' && (bytes.get(i + 1) == Some(&b'\\') || bytes.get(i + 2) == Some(&b'\'')) {
            // 字符字面量
            i += 1;
            while i < bytes.len() && bytes[i] != b'\'' {
                i += if bytes[i] == b'\\' { 2 } else { 1 };
            }
            i = (i + 1).min(bytes.len());
            out.resize(out.len() + 3, b' ');
        } else if c == b'\'' {
            // 生命周期（含 `'_`）：连同名字一起抹掉
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident_byte(bytes[i]) {
                i += 1;
            }
            out.resize(out.len() + (i - start), b' ');
        } else {
            match c {
                b'(' => depth[0] += 1,
                b')' => depth[0] -= 1,
                b'[' => depth[1] += 1,
                b']' => depth[1] -= 1,
                b'{' => depth[2] += 1,
                b'}' => depth[2] -= 1,
                _ => {}
            }
            out.push(c);
            i += 1;
        }
    }
    assert!(depth == [0; 3], "unreferenced_item_guard: 剥离注释/字面量后括号不配平 {depth:?}，剥离器失步");
    String::from_utf8(out).expect("ASCII 替换不改变 UTF-8 合法性")
}

/// 把 `pub use ...;`（含 `pub(crate)` / `pub(super)` 等可见性限定）整条抹成空格。
///
/// 具名再导出只是把名字搬到另一个路径，不构成「有人调用过」。若把它计入引用，
/// `pub use` 就成了零引用项的豁免通道：任何 `pub const` 只要在 `lib.rs` 里再导出一次
/// 就永不报警（RED-28 的 `MAX_VOICE_DATA_SIZE` 即为此类）。glob 再导出不含项名，
/// 不受影响。
pub(crate) fn blank_reexports(src: &str, pattern: &Regex) -> String {
    let mut out = String::with_capacity(src.len());
    let mut last = 0;
    for matched in pattern.find_iter(src) {
        out.push_str(&src[last..matched.start()]);
        out.extend(matched.as_str().chars().map(|c| if c == '\n' { '\n' } else { ' ' }));
        last = matched.end();
    }
    out.push_str(&src[last..]);
    out
}

/// 递归收集 `*.rs` 文件（不依赖 walkdir）。
fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("unreferenced_item_guard: cannot read {} ({error})", dir.display()));
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            if name.starts_with('.') || SKIPPED_DIRS.contains(&name) {
                continue;
            }
            collect_rs_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// 扫描 `root`，返回零引用的 `pub` 项（`path` 是相对 `root` 的路径）。
pub(crate) fn scan(root: &Path) -> ScanReport {
    let mut files = Vec::new();
    collect_rs_files(root, &mut files);
    files.sort();

    let definition = Regex::new(DEFINITION_PATTERN).expect("DEFINITION_PATTERN 必须能编译");
    let identifier = Regex::new(r"[A-Za-z_][A-Za-z0-9_]*").expect("identifier pattern 必须能编译");
    // 整条 `pub use ...;`，允许跨行（`pub use a::{B, C};`）与可见性限定。
    let reexport = Regex::new(r"(?ms)^[ \t]*pub(?:\s*\([^)]*\))?\s+use\b.*?;").expect("reexport pattern 必须能编译");

    // 第一遍：剥注释/字面量，并收集定义。
    let mut stripped = Vec::with_capacity(files.len());
    let mut definitions: Vec<(usize, String)> = Vec::new();
    for (index, path) in files.iter().enumerate() {
        let text = fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("unreferenced_item_guard: cannot read {} ({error})", path.display()));
        let text = strip_comments_and_literals(&text);
        // 再导出不算引用：先整条抹掉，避免 `pub use` 把零引用项藏起来。
        let text = blank_reexports(&text, &reexport);
        // 紧邻定义的连续属性行里若有 `#[test]` / `#[tokio::test]`，该函数由测试框架
        // 按名字调用，不算零引用。
        let mut attribute_run_is_test = false;
        for line in text.lines() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("#[") {
                attribute_run_is_test |= trimmed.contains("test");
                continue;
            }
            if !attribute_run_is_test {
                if let Some(caps) = definition.captures(line) {
                    definitions.push((index, caps[2].to_string()));
                }
            }
            if !trimmed.is_empty() {
                attribute_run_is_test = false;
            }
        }
        stripped.push(text);
    }

    // 第二遍：只统计定义名的出现次数。
    let names: BTreeSet<&str> = definitions.iter().map(|(_, name)| name.as_str()).collect();
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for text in &stripped {
        for word in identifier.find_iter(text).filter(|word| names.contains(word.as_str())) {
            *counts.entry(word.as_str()).or_default() += 1;
        }
    }

    let definitions_found = definitions.len();
    let violations = definitions
        .into_iter()
        .filter(|(_, name)| counts.get(name.as_str()) == Some(&1))
        .filter_map(|(index, name)| {
            let relative = files[index].strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/");
            Some((relative, name))
        })
        .collect();
    ScanReport { violations, definitions: definitions_found }
}

/// 门禁判定：返回所有问题描述；空列表即通过。
pub(crate) fn evaluate(violations: &BTreeSet<Item>, baseline: &BTreeSet<Item>) -> Vec<String> {
    let mut problems = Vec::new();
    for (path, name) in violations.difference(baseline) {
        problems.push(format!("新增零引用 pub 项: {path} → {name}"));
    }
    for (path, name) in baseline.difference(violations) {
        problems.push(format!("基线已过期（该项不再零引用，或已被删除）: {path} → {name}"));
    }
    problems
}

fn load_baseline() -> BTreeSet<Item> {
    let path = repo_root().join(BASELINE_PATH);
    let text = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("unreferenced_item_guard: cannot read {} ({error})", path.display()));
    parse_baseline(&text)
}

pub(crate) fn parse_baseline(text: &str) -> BTreeSet<Item> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let (path, name) = line
                .split_once('\t')
                .unwrap_or_else(|| panic!("unreferenced_item_guard: 基线行必须是 `path\\tname`，得到 {line:?}"));
            (path.to_string(), name.to_string())
        })
        .collect()
}

#[test]
fn no_unreferenced_pub_items_beyond_baseline() {
    let report = scan(&repo_root());
    assert!(
        report.definitions >= MIN_EXPECTED_DEFINITIONS,
        "只扫到 {} 个 pub 定义（下限 {}），遍历或剥离可能已失效",
        report.definitions,
        MIN_EXPECTED_DEFINITIONS
    );
    let problems = evaluate(&report.violations, &load_baseline());
    assert!(
        problems.is_empty(),
        "发现零引用的 pub 项（rustc 的 dead_code 对 pub 项不生效，见本文件文档）：\n{}",
        problems.join("\n")
    );
}

/// 正对照：未被引用的 `pub fn` 必须被报出，被引用的不得被报出。
#[test]
fn scanner_flags_only_unreferenced_pub_items() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(&dir, "a.rs", "pub fn orphan_probe() {}\npub fn used_probe() {}\n");
    write(&dir, "b.rs", "fn caller() { a::used_probe(); }\n");
    assert_eq!(scan(dir.path()).violations, set(&[("a.rs", "orphan_probe")]));
}

/// 负对照：注释、文档链接、字符串里的出现都不算引用；`pub mod` 不参与判定。
#[test]
fn scanner_ignores_comments_strings_doc_links_and_mod_declarations() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(&dir, "a.rs", "pub fn orphan_probe() {}\npub mod quiet;\n");
    write(
        &dir,
        "b.rs",
        "// orphan_probe()\n/// See [`orphan_probe`].\n/* orphan_probe(); */\nlet s = \"orphan_probe\";\n",
    );
    assert_eq!(scan(dir.path()).violations, set(&[("a.rs", "orphan_probe")]));
}

/// 带测试属性的 `pub` 函数由测试框架调用，不算零引用（属性可以有多个）。
#[test]
fn scanner_skips_test_functions() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(&dir, "a.rs", "#[test]\n#[ignore]\npub fn sync_probe() {}\n#[tokio::test]\npub async fn async_probe() {}\n");
    assert!(scan(dir.path()).violations.is_empty());
}

/// 加固回归：具名再导出不算引用，否则 `pub use` 就是零引用项的豁免通道
/// （RED-28 的 `MAX_VOICE_DATA_SIZE` 靠 `lib.rs` 的一行 re-export 活了下来）。
#[test]
fn scanner_does_not_count_named_reexports_as_references() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(&dir, "a.rs", "pub const ORPHAN_CONST: usize = 1;\n");
    write(&dir, "b.rs", "pub use a::{ORPHAN_CONST,};\npub(crate) use a::ORPHAN_CONST;\n");
    assert_eq!(scan(dir.path()).violations, set(&[("a.rs", "ORPHAN_CONST")]));
}

/// 再导出不掩盖真实引用：存在调用点时仍然不算零引用。
#[test]
fn scanner_still_counts_real_uses_alongside_reexports() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(&dir, "a.rs", "pub const KEPT_CONST: usize = 1;\n");
    write(&dir, "b.rs", "pub use a::KEPT_CONST;\nfn f() { let _ = KEPT_CONST; }\n");
    assert!(scan(dir.path()).violations.is_empty());
}

/// 门禁判定是双向的：基线外的新违规、基线内的过期行都必须失败。
#[test]
fn gate_fails_on_new_violations_and_on_stale_baseline_entries() {
    let violations = set(&[("a.rs", "kept"), ("b.rs", "fresh")]);
    let baseline = set(&[("a.rs", "kept"), ("c.rs", "gone")]);
    assert_eq!(
        evaluate(&violations, &baseline),
        vec!["新增零引用 pub 项: b.rs → fresh", "基线已过期（该项不再零引用，或已被删除）: c.rs → gone"]
    );
}

/// 没有任何违规且基线为空才是干净的通过；基线里有残留就不算通过。
#[test]
fn gate_passes_only_when_violations_match_baseline_exactly() {
    let empty = BTreeSet::new();
    assert!(evaluate(&empty, &empty).is_empty());
    assert_eq!(evaluate(&empty, &set(&[("a.rs", "kept")])).len(), 1);
    assert_eq!(evaluate(&set(&[("a.rs", "fresh")]), &empty).len(), 1);
}

fn set(items: &[(&str, &str)]) -> BTreeSet<Item> {
    items.iter().map(|(p, n)| (p.to_string(), n.to_string())).collect()
}

fn write(dir: &tempfile::TempDir, name: &str, body: &str) {
    fs::write(dir.path().join(name), body).expect("write fixture");
}

#[cfg(test)]
mod strip_tests {
    use super::strip_comments_and_literals;

    fn words(src: &str) -> Vec<String> {
        strip_comments_and_literals(src).split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn comments_strings_chars_and_lifetimes_are_blanked() {
        let src = "a /* outer /* inner */ still */ b // tail\nlet s = \"x\"; let c = '\\n'; \
             let l: &'static str = r\"y\"; let r = r#\"z\"#; let br = br\"w\";\n";
        let out = strip_comments_and_literals(src);
        assert_eq!(out.matches('\n').count(), src.matches('\n').count());
        let words = out.split_whitespace().collect::<Vec<_>>();
        assert_eq!(
            words,
            [
                "a", "b", "let", "s", "=", ";", "let", "c", "=", ";", "let", "l:", "&", "str", "=", ";", "let", "r",
                "=", ";", "let", "br", "=", "b", ";"
            ]
        );
    }

    /// 失步探针：原始字符串里的引号若被当成字符串边界，其后的调用会被抹掉。
    #[test]
    fn quotes_inside_raw_strings_do_not_desynchronize_the_stripper() {
        let words = words("r#\"a \" b\"#; f();");
        assert_eq!(words, [";", "f();"]);
    }

    /// 原始标识符（`r#type`）不是原始字符串，其后的代码不得被吞掉。
    #[test]
    fn raw_identifiers_are_not_raw_strings() {
        assert_eq!(words("let r#type = f();"), ["let", "r#type", "=", "f();"]);
    }

    /// 标识符结尾的 `r` 不是原始字符串前缀。
    #[test]
    fn identifier_ending_in_r_is_not_a_raw_string_prefix() {
        assert_eq!(words("let bar = 1;"), ["let", "bar", "=", "1;"]);
    }

    #[test]
    #[should_panic(expected = "剥离器失步")]
    fn unbalanced_output_means_the_stripper_lost_sync() {
        strip_comments_and_literals("fn f() { (");
    }
}
