#!/usr/bin/env python3
"""配置段"定义了但没接上"的防复发门禁（§10.3-1，P2-1 / P2-2 的回归守卫）。

## 为什么需要

P2-1 / P2-2 都是同一模式：`synapse-common/src/config/` 里新增了一个
`pub struct XxxConfig`，但聚合结构体 `Config`（以及任何别的结构体）里都没有
对应的 `xxx: XxxConfig` 字段 —— 于是这份配置永远不会被读到，`config.toml`
里写了也不生效，而编译、测试、clippy 全都不会红。同类事故此前还有 `livekit` 段。

## 判据

- **定义**：`synapse-common/src/config/**/*.rs` 里的 `pub struct <Name>Config`。
  限定在配置模块内 —— 其它 crate 里的 `*Config`（如 `CaptchaConfig`、
  `StorageBackendConfig`）是领域类型，不是"配置段"，不在本门禁职责内。
- **接上**：扫描 `synapse-*/src/**/*.rs` 与 `src/**/*.rs`，存在某个结构体字段
  声明 `...: <Name>Config`，或 `Option< / Vec< / Box< / Arc<` 包裹的同名类型。
- 二者都不满足 ⇒ 违规。

只认"字段引用"而不是"任意出现"：构造函数、函数参数里的出现说明它只是被
就地用完，仍不构成"配置段被接进聚合配置"。

## 用法

    python3 scripts/ci/check_config_sections_wired.py                    # 校验
    python3 scripts/ci/check_config_sections_wired.py --mutation-check   # 判据自证
    python3 scripts/ci/check_config_sections_wired.py --print            # 列出全部定义

退出码：0 = 干净；1 = 有未接上的配置段 / 判据自证失败。
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent.parent

DEF_GLOB = "synapse-common/src/config/**/*.rs"
USAGE_GLOBS = ("synapse-*/src/**/*.rs", "src/**/*.rs")

DEF_RE = re.compile(r"(?m)^\s*pub struct (\w+Config)\b")


def field_reference_re(name: str) -> re.Pattern[str]:
    """匹配"某个结构体字段的类型里出现了 `name`"。

    按字段声明行匹配（`字段名: 类型`），因此 `Option<`、`Vec<Arc<..>>`、
    `HashMap<String, ..>` 这类包裹都覆盖；`impl` 行、构造表达式
    （`LeakyConfig { a: 1 }`）不会被误判。
    """
    return re.compile(
        r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?\w+\s*:[^;{}\n]*\b" + re.escape(name) + r"\b"
    )


def definitions(text: str) -> list[tuple[str, int]]:
    """返回 [(结构体名, 行号)]。"""
    return [
        (m.group(1), text.count("\n", 0, m.start()) + 1) for m in DEF_RE.finditer(text)
    ]


def unwired(names: list[str], corpus: dict[str, str]) -> list[str]:
    """`names` 中没有任何字段引用的那些。"""
    return [
        n
        for n in names
        if not any(field_reference_re(n).search(t) for t in corpus.values())
    ]


def read_files(globs: tuple[str, ...]) -> dict[str, str]:
    return {
        p.relative_to(REPO).as_posix(): p.read_text(encoding="utf-8", errors="replace")
        for pattern in globs
        for p in sorted(REPO.glob(pattern))
    }


def scan_repo() -> list[str]:
    config_files = read_files((DEF_GLOB,))
    corpus = read_files(USAGE_GLOBS)

    found: list[tuple[str, str, int]] = []
    for rel, text in config_files.items():
        found.extend((name, rel, line) for name, line in definitions(text))

    if not found:
        return [
            f"未在 {DEF_GLOB} 里找到任何 `pub struct *Config` —— 扫描口径可能被改坏了"
        ]

    violations = [
        f"{rel}:{line}: `{name}` 没有任何结构体字段引用它（配置段定义了但没接进聚合配置）"
        for name in unwired([n for n, _, _ in found], corpus)
        for n, rel, line in found
        if n == name
    ]
    return violations


MUTATIONS = [
    ("pub struct LeakyConfig {\n    pub a: i32,\n}\n", {}, 1, "完全没被引用"),
    (
        "pub struct LeakyConfig {\n    pub a: i32,\n}\n",
        {"agg.rs": "pub struct Config {\n    pub leaky: LeakyConfig,\n}\n"},
        0,
        "直接字段引用",
    ),
    (
        "pub struct LeakyConfig {\n    pub a: i32,\n}\n",
        {"agg.rs": "pub struct Config {\n    pub leaky: Option<LeakyConfig>,\n}\n"},
        0,
        "Option 包裹",
    ),
    (
        "pub struct LeakyConfig {\n    pub a: i32,\n}\n",
        {"agg.rs": "pub struct Config {\n    pub leaky: Vec<Arc<LeakyConfig>>,\n}\n"},
        0,
        "Vec<Arc<..>> 包裹",
    ),
    (
        "pub struct LeakyConfig {\n    pub a: i32,\n}\n",
        {
            "agg.rs": "pub struct Config {\n    pub per_app: HashMap<String, LeakyConfig>,\n}\n"
        },
        0,
        "HashMap<K, ..> 包裹",
    ),
    (
        "pub struct LeakyConfig {\n    pub a: i32,\n}\n",
        {
            "use.rs": "pub fn build(v: &Value) -> LeakyConfig {\n    LeakyConfig { a: 1 }\n}\n"
            "impl LeakyConfig {\n    fn x(&self) {}\n}\n"
        },
        1,
        "只有构造/impl，没有字段引用",
    ),
    ("pub struct Unrelated {\n    pub a: i32,\n}\n", {}, 0, "不是 *Config，不在口径内"),
    ("// pub struct DeadConfig;\n", {}, 0, "注释里的定义不算定义"),
]


def mutation_check() -> int:
    failures = []
    for source, others, expected, label in MUTATIONS:
        corpus = {"fixture.rs": source, **others}
        names = [n for n, _ in definitions(source)]
        got = len(unwired(names, corpus))
        if got != expected:
            failures.append(f"  {label}: 期望 {expected} 处，实际 {got} 处")
    if failures:
        print("FAIL 判据自证失败：")
        print("\n".join(failures))
        return 1
    print(f"OK 判据自证：{len(MUTATIONS)} 个合成输入全部符合预期")
    return 0


def main(argv: list[str]) -> int:
    if "--mutation-check" in argv:
        return mutation_check()

    if "--print" in argv:
        found = [
            (n, rel, line)
            for rel, text in read_files((DEF_GLOB,)).items()
            for n, line in definitions(text)
        ]
        for name, rel, line in sorted(found):
            print(f"  {rel}:{line}: {name}")
        print(f"共 {len(found)} 个 `*Config` 定义")
        return 0

    violations = scan_repo()
    if violations:
        print(
            "FAIL 发现未接上的配置段（编译与测试都不会红，读 config.toml 的人却以为它生效）："
        )
        for v in violations:
            print(f"  - {v}")
        print("\n处理方式：把该配置段作为字段接进聚合 `Config`（或删除这个结构体）。")
        return 1
    print("OK 配置模块里的每个 `*Config` 都被某个结构体字段引用")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
