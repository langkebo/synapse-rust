//! Thread-level CPU accounting for the Prometheus export.
//!
//! Upstream Synapse ships `synapse_thread_cpu_seconds_total` (v1.166 #20405).
//! Collection reads `/proc/self/task/<tid>/{stat,comm}` and aggregates by thread
//! name: Prometheus rejects the **whole** scrape when one label set appears twice,
//! and tokio worker threads share a name. Non-Linux platforms emit nothing rather
//! than substitute whole-process CPU for a metric with a different meaning.
//!
//! The metric is appended by [`MetricsCollector::to_prometheus_format_with_thread_cpu`]
//! rather than folded into `to_prometheus_format`, so every existing caller (whose
//! tests assert on exact output) keeps byte-identical output.

use std::collections::HashMap;

use crate::metrics::{normalize_negative_zero, render_labels, MetricsCollector};

impl MetricsCollector {
    /// [`MetricsCollector::to_prometheus_format`] plus the thread-level CPU metric.
    pub fn to_prometheus_format_with_thread_cpu(&self) -> String {
        let mut output = self.to_prometheus_format();
        output.push_str(&thread_cpu_prometheus());
        output
    }
}

/// 渲染 `synapse_thread_cpu_seconds_total`（上游 1.166 #20405 的等价物）。
///
/// 语义：进程内每个线程累计消耗的 CPU 秒数（用户态 + 内核态），标签 `thread`
/// 取线程名。同名线程（tokio worker 线程常同名）先按名字求和——否则同一标签集合
/// 在一次 scrape 里出现多条样本，Prometheus 会拒收**整个**抓取。
///
/// 采集只在 Linux 上可用（读 `/proc/self/task/<tid>/{stat,comm}`）。其它平台返回
/// 空串：宁可不输出，也不拿"整进程 CPU"冒充一个语义不同的线程级指标。
pub fn thread_cpu_prometheus() -> String {
    render_thread_cpu_prometheus(&collect_thread_cpu_seconds())
}

fn render_thread_cpu_prometheus(samples: &[(String, f64)]) -> String {
    if samples.is_empty() {
        return String::new();
    }
    let mut output = String::from(
        "# HELP synapse_thread_cpu_seconds_total CPU time consumed by each process thread, in seconds\n\
         # TYPE synapse_thread_cpu_seconds_total counter\n",
    );
    for (thread, seconds) in samples {
        let mut labels = HashMap::new();
        labels.insert("thread".to_string(), thread.clone());
        output.push_str(&format!(
            "synapse_thread_cpu_seconds_total{} {}\n",
            render_labels(&labels, None),
            normalize_negative_zero(*seconds)
        ));
    }
    output
}

#[cfg(target_os = "linux")]
fn collect_thread_cpu_seconds() -> Vec<(String, f64)> {
    use std::collections::BTreeMap;

    // `/proc/<pid>/stat` 的 utime/stime 以 USER_HZ 为单位。Linux 在所有支持的
    // 架构（x86/x86_64/arm/aarch64/riscv/ppc/s390）上把 USER_HZ 固定为 100；
    // 读它需要 `sysconf(_SC_CLK_TCK)`，而 `libc` 只是本 crate 的 dev-dependency
    // （测试目标的 atexit 钩子用），生产源码不得引用。
    const LINUX_USER_HZ: f64 = 100.0;
    let ticks_per_second = LINUX_USER_HZ;

    let mut totals: BTreeMap<String, u64> = BTreeMap::new();
    let Ok(tasks) = std::fs::read_dir("/proc/self/task") else {
        return Vec::new();
    };
    for task in tasks.flatten() {
        let dir = task.path();
        let Ok(stat) = std::fs::read_to_string(dir.join("stat")) else {
            continue;
        };
        let Some(ticks) = parse_proc_stat_cpu_ticks(&stat) else {
            continue;
        };
        // `comm` 是内核截断到 15 字节的线程名，不含换行；读不到就退化成 tid，
        // 保证样本仍然可辨识。
        let name = std::fs::read_to_string(dir.join("comm"))
            .map(|raw| raw.trim().to_string())
            .ok()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| format!("tid-{}", task.file_name().to_string_lossy()));
        *totals.entry(name).or_default() += ticks;
    }
    totals.into_iter().map(|(name, ticks)| (name, ticks as f64 / ticks_per_second)).collect()
}

#[cfg(not(target_os = "linux"))]
fn collect_thread_cpu_seconds() -> Vec<(String, f64)> {
    Vec::new()
}

/// 从 `/proc/<pid>/stat` 的一行里取 `utime + stime`（单位：时钟滴答）。
///
/// `comm` 字段被括号包住且**允许包含空格与右括号**，所以不能按空白切分整行；
/// 从**最后一个** `)` 之后开始切分，`state` 是字段 3，故 `utime`(14) / `stime`(15)
/// 分别落在切片下标 11 / 12。
#[cfg(any(target_os = "linux", test))]
fn parse_proc_stat_cpu_ticks(stat: &str) -> Option<u64> {
    let rest = &stat[stat.rfind(')')? + 1..];
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let utime = fields.get(11)?.parse::<u64>().ok()?;
    let stime = fields.get(12)?.parse::<u64>().ok()?;
    Some(utime + stime)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_proc_stat_cpu_ticks_handles_spaces_and_parens_in_comm() {
        // comm 里带空格和右括号：只能从最后一个 `)` 之后切分。
        // 其后第 11 / 12 个 token 是 utime / stime（state 为字段 3）。
        let stat = "4242 (tokio worker (1)) S 1 2 3 4 5 6 7 8 9 10 120 80 0 0";
        assert_eq!(parse_proc_stat_cpu_ticks(stat), Some(200));
    }

    #[test]
    fn test_parse_proc_stat_cpu_ticks_rejects_truncated_line() {
        assert_eq!(parse_proc_stat_cpu_ticks("4242 (synapse) S 1 2"), None);
        assert_eq!(parse_proc_stat_cpu_ticks("no comm here"), None);
    }

    #[test]
    fn test_render_thread_cpu_prometheus_is_empty_without_samples() {
        assert_eq!(render_thread_cpu_prometheus(&[]), "");
    }

    #[test]
    fn test_render_thread_cpu_prometheus_emits_counter_with_thread_label() {
        let rendered = render_thread_cpu_prometheus(&[("tokio-runtime-worker".to_string(), 1.5)]);
        assert!(rendered.contains("# TYPE synapse_thread_cpu_seconds_total counter"));
        assert!(
            rendered.contains("synapse_thread_cpu_seconds_total{thread=\"tokio-runtime-worker\"} 1.5"),
            "{rendered}"
        );
    }
}
