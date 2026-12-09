use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;
use thiserror::Error;

mod collector;
#[cfg(test)]
mod tests;
pub use collector::{DynamicCounterTemplate, DynamicGaugeTemplate, MetricInventory, MetricsCollector};

#[derive(Debug, Error)]
/// Represents MetricsError; see per-variant docs.
pub enum MetricsError {
    #[error("Histogram value comparison error: {0}")]
    /// `ValueComparisonError` variant.
    ValueComparisonError(String),
}

#[derive(Debug, Clone)]
/// Represents Metric.
pub struct Metric {
    /// `name` field.
    pub name: String,
    /// `value` field.
    pub value: f64,
    /// `timestamp` field.
    pub timestamp: Instant,
    /// `labels` field.
    pub labels: HashMap<String, String>,
}

#[derive(Debug, Clone)]
/// Represents Counter.
pub struct Counter {
    pub(super) name: String,
    value: Arc<AtomicU64>,
    pub(super) labels: HashMap<String, String>,
}

impl Counter {
    /// Constructs a new instance.
    pub fn new(name: String) -> Self {
        Self { name, value: Arc::new(AtomicU64::new(0)), labels: HashMap::new() }
    }

    /// Constructs a new instance with labels attached.
    pub fn with_labels(name: String, labels: HashMap<String, String>) -> Self {
        Self { name, value: Arc::new(AtomicU64::new(0)), labels }
    }

    /// Increments by one.
    pub fn inc(&self) {
        self.value.fetch_add(1, Ordering::Relaxed);
    }

    /// Increments by the given delta.
    pub fn inc_by(&self, delta: u64) {
        self.value.fetch_add(delta, Ordering::Relaxed);
    }

    /// Returns the current value.
    pub fn get(&self) -> u64 {
        self.value.load(Ordering::Relaxed)
    }

    /// Resets to its initial state.
    pub fn reset(&self) {
        self.value.store(0, Ordering::Relaxed);
    }
}

#[derive(Debug, Clone)]
/// Represents Gauge.
pub struct Gauge {
    pub(super) name: String,
    value: Arc<AtomicU64>,
    pub(super) labels: HashMap<String, String>,
}

impl Gauge {
    /// Constructs a new instance.
    pub fn new(name: String) -> Self {
        Self { name, value: Arc::new(AtomicU64::new(0.0f64.to_bits())), labels: HashMap::new() }
    }

    /// Constructs a new instance with labels attached.
    pub fn with_labels(name: String, labels: HashMap<String, String>) -> Self {
        Self { name, value: Arc::new(AtomicU64::new(0.0f64.to_bits())), labels }
    }

    /// Sets the value.
    pub fn set(&self, value: f64) {
        self.value.store(value.to_bits(), Ordering::Relaxed);
    }

    /// Increments by one.
    pub fn inc(&self) {
        self.add(1.0);
    }

    /// Decrements by one.
    pub fn dec(&self) {
        self.sub(1.0);
    }

    /// Adds the given delta.
    pub fn add(&self, delta: f64) {
        self.update(|current| current + delta);
    }

    /// Subtracts the given delta.
    pub fn sub(&self, delta: f64) {
        self.update(|current| current - delta);
    }

    /// Returns the current value.
    pub fn get(&self) -> f64 {
        f64::from_bits(self.value.load(Ordering::Relaxed))
    }

    fn update(&self, f: impl Fn(f64) -> f64) {
        let mut current = self.value.load(Ordering::Relaxed);
        loop {
            let current_value = f64::from_bits(current);
            let next = f(current_value).to_bits();
            match self.value.compare_exchange(current, next, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => break,
                Err(observed) => current = observed,
            }
        }
    }
}

/// Prometheus 原生直方图的默认分桶上界（单位：毫秒）。
///
/// 覆盖 `*_ms` 类时长指标：从亚毫秒的缓存命中断点到数秒的 DB / 联邦请求。
/// 必须**严格升序**——`Histogram::cumulative_counts` 用 `partition_point`
/// 二分定位，乱序会静默算错每个桶。
const HISTOGRAM_BUCKETS_MS: &[f64] =
    &[1.0, 2.5, 5.0, 10.0, 25.0, 50.0, 100.0, 250.0, 500.0, 1000.0, 2500.0, 5000.0, 10000.0];

/// Prometheus 原生直方图的默认分桶上界（单位：秒）。
///
/// 覆盖 `*_seconds` 类时长指标（如 `auth_login_duration_seconds`）。
/// 同样必须**严格升序**。
const HISTOGRAM_BUCKETS_SECONDS: &[f64] = &[0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0];

/// 按指标名后缀挑选分桶表。
///
/// 本仓所有时长直方图的**单位写在名字里**（`_ms` / `_seconds`），而 `Histogram`
/// 的观测值本身不携带单位元数据，因此只能按名字推断。非 `_seconds` 结尾者
/// （含测试用的无单位名称）一律走毫秒表。
pub(super) fn histogram_buckets_for(name: &str) -> &'static [f64] {
    if name.ends_with("_seconds") {
        HISTOGRAM_BUCKETS_SECONDS
    } else {
        HISTOGRAM_BUCKETS_MS
    }
}

/// 单个直方图保留的未折叠观测值上限。
///
/// 达到上限即把已有观测折叠进分桶计数后清空 live 缓冲，使每个直方图的内存
/// 占用有界（O(分桶数) 而非 O(观测次数)）。此前 `values: Vec<f64>` 只增不减，
/// 是长跑实例里唯一随运行时长单调增长的内存放大点。
const HISTOGRAM_MAX_LIVE_SAMPLES: usize = 4096;

/// 直方图的内部状态，由单个互斥锁保护，保证 `count` / `sum` / 分桶来自同一时刻。
#[derive(Debug)]
struct HistogramData {
    /// 尚未折叠的观测值；长度恒 `<= HISTOGRAM_MAX_LIVE_SAMPLES`。
    live: Vec<f64>,
    /// 已折叠观测按 `Histogram::bounds` 的**区间计数**（非累积）；长度 == bounds.len()。
    folded_buckets: Vec<u64>,
    /// 观测总数（含已折叠与 live），用于 `_count` 与 `+Inf` 桶。
    count: u64,
    /// 观测值之和（含已折叠与 live），用于 `_sum`。
    sum: f64,
}

#[derive(Debug, Clone)]
/// Represents Histogram.
pub struct Histogram {
    pub(super) name: String,
    /// 由 `name` 推断并固定的分桶上界；折叠时按它归桶。
    bounds: &'static [f64],
    data: Arc<parking_lot::Mutex<HistogramData>>,
    pub(super) labels: HashMap<String, String>,
}

/// 直方图的单次加锁快照：`count` / `sum` / 各桶累积计数取自**同一时刻**。
pub(super) struct HistogramSnapshot {
    /// 观测总数；同时用于 `_count` 与 `le="+Inf"` 桶。
    pub(super) count: u64,
    /// 观测值之和；已归一负零，用于 `_sum`。
    pub(super) sum: f64,
    /// 各分桶上界上的累积计数，与请求的 `bounds` 一一对应。
    pub(super) cumulative: Vec<u64>,
}

impl Histogram {
    /// Constructs a new instance.
    pub fn new(name: String) -> Self {
        let bounds = histogram_buckets_for(&name);
        Self {
            name,
            bounds,
            data: Arc::new(parking_lot::Mutex::new(HistogramData {
                live: Vec::new(),
                folded_buckets: vec![0; bounds.len()],
                count: 0,
                sum: 0.0,
            })),
            labels: HashMap::new(),
        }
    }

    /// Constructs a new instance with labels attached.
    pub fn with_labels(name: String, labels: HashMap<String, String>) -> Self {
        let bounds = histogram_buckets_for(&name);
        Self {
            name,
            bounds,
            data: Arc::new(parking_lot::Mutex::new(HistogramData {
                live: Vec::new(),
                folded_buckets: vec![0; bounds.len()],
                count: 0,
                sum: 0.0,
            })),
            labels,
        }
    }

    /// Records a new observed value.
    ///
    /// `count` / `sum` 单调累加；`live` 达上限时把已有观测折叠进分桶计数并清空，
    /// 从而把内存占用限制在 `HISTOGRAM_MAX_LIVE_SAMPLES` 以内。
    pub fn observe(&self, value: f64) {
        let mut data = self.data.lock();
        data.live.push(value);
        data.count += 1;
        data.sum += value;
        if data.live.len() >= HISTOGRAM_MAX_LIVE_SAMPLES {
            Self::fold_live(self.bounds, &mut data);
        }
    }

    /// 把 `data.live` 按 `bounds` 归入区间计数后清空；`count` / `sum` 不受影响。
    fn fold_live(bounds: &[f64], data: &mut HistogramData) {
        let largest = bounds.last().copied();
        for &value in &data.live {
            // NaN 比较恒 false、`+Inf > largest`，二者都不计入任何有限桶。
            if let Some(largest) = largest {
                if value <= largest {
                    data.folded_buckets[bounds.partition_point(|bound| *bound < value)] += 1;
                }
            }
        }
        data.live.clear();
    }

    /// Returns the live (not yet folded) observations.
    ///
    /// 这是一个**有界窗口**（最多 `HISTOGRAM_MAX_LIVE_SAMPLES` 个），不保证包含
    /// 全部历史观测；供诊断/测试使用，不用于生产渲染。
    pub fn get_values(&self) -> Vec<f64> {
        let data = self.data.lock();
        data.live.clone()
    }

    /// Returns the number of recorded values.
    pub fn get_count(&self) -> usize {
        let data = self.data.lock();
        data.count as usize
    }

    /// Returns the sum of recorded values.
    pub fn get_sum(&self) -> f64 {
        let data = self.data.lock();
        data.sum
    }

    /// Returns the average of recorded values.
    pub fn get_avg(&self) -> f64 {
        let data = self.data.lock();
        if data.count == 0 {
            0.0
        } else {
            data.sum / data.count as f64
        }
    }

    /// Returns the value at the given percentile.
    ///
    /// 仅基于 live 窗口计算（折叠后历史观测不可还原），因此对长跑实例是近似值。
    pub fn get_percentile(&self, percentile: f64) -> Result<f64, MetricsError> {
        let mut data = self.data.lock();
        if data.live.is_empty() {
            return Ok(0.0);
        }
        data.live.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let index = ((percentile / 100.0) * (data.live.len() - 1) as f64).floor() as usize;
        Ok(data.live[index.min(data.live.len() - 1)])
    }

    /// 一次加锁取出渲染直方图所需的全部数据。
    ///
    /// 必须**单次加锁**取全：`_count` / `_sum` / 各 `_bucket` 若分多次加锁读取，
    /// 并发 `observe()` 会在两次加锁之间追加观测值，产出「`_count` 比 `+Inf` 桶还大」
    /// 这类自相矛盾的抓取输出。Prometheus 不会因此报错，但分位数与 rate 计算会失真，
    /// 且这类偏差只在高并发下偶发，极难排查。
    ///
    /// `bounds` 必须**严格升序**（`partition_point` 的二分前提）。非有限观测值按
    /// Prometheus 语义落位：`NaN` 与 `+Inf` 不计入任何有限桶（只体现在 `+Inf` 桶），
    /// `-Inf` 计入所有桶。
    ///
    /// 单趟 O(n log b)：每个观测值先挂到「第一个 >= 它的桶」，再前缀和还原累积计数。
    /// 既避免 O(n*b) 的全量扫桶，也避免在抓取路径上对观测值排序。
    ///
    /// `count` / `sum` 取自累积状态（含已折叠观测）；各桶先按 `bounds` 统计 live，
    /// 再在 `bounds` 与 `self.bounds` 一致时合并已折叠的分桶计数。
    pub(super) fn snapshot(&self, bounds: &[f64]) -> HistogramSnapshot {
        let data = self.data.lock();
        let largest = bounds.last().copied();
        let mut deltas = vec![0u64; bounds.len()];

        for &value in data.live.iter() {
            // `NaN` 比较恒为 false，`+Inf > largest`，二者都自然落在 `+Inf` 桶里。
            if let Some(largest) = largest {
                if value <= largest {
                    deltas[bounds.partition_point(|bound| *bound < value)] += 1;
                }
            }
        }

        // 折叠数据按 `self.bounds` 归桶，只有调用方请求同一张分桶表时才能合并。
        if bounds == self.bounds {
            for (delta, folded) in deltas.iter_mut().zip(data.folded_buckets.iter()) {
                *delta += *folded;
            }
        } else {
            debug_assert!(
                data.folded_buckets.iter().all(|&count| count == 0),
                "snapshot 传入非本直方图分桶表时，已折叠数据无法还原"
            );
        }

        let mut running = 0u64;
        for delta in &mut deltas {
            running += *delta;
            *delta = running;
        }

        HistogramSnapshot {
            count: data.count,
            sum: normalize_negative_zero(data.sum),
            // 空直方图的求和落在 `-0.0`（`Sum` 的加法单位元），必须归一。
            cumulative: deltas,
        }
    }

    /// Resets to its initial state.
    pub fn reset(&self) {
        let mut data = self.data.lock();
        data.live.clear();
        data.folded_buckets.iter_mut().for_each(|count| *count = 0);
        data.count = 0;
        data.sum = 0.0;
    }
}

/// 归一 IEEE 754 负零：`-0.0 + 0.0 == +0.0`，其它取值（含 NaN、正负无穷）不变。
///
/// 必要性：`f64` 的 `Sum` 实现以 `-0.0` 为加法单位元，因此**空**直方图的
/// `get_sum()` 返回 `-0.0`，直接渲染就是 `..._sum -0`——语法上 Prometheus 能解析，
/// 但毫无意义，而且看起来像渲染 bug，会误导排障。
pub(crate) fn normalize_negative_zero(value: f64) -> f64 {
    value + 0.0
}

/// 按 Prometheus 文本格式转义标签值：`\` → `\\`、`"` → `\"`、换行 → `\n`。
///
/// 未转义的 `"` 会把整条样本写坏，而 Prometheus 遇到无法解析的样本会丢弃
/// **整个** scrape（不只是这一条），所以这是必须堵的口子，不是美观问题。
fn push_label_value(output: &mut String, value: &str) {
    for character in value.chars() {
        match character {
            '\\' => output.push_str("\\\\"),
            '"' => output.push_str("\\\""),
            '\n' => output.push_str("\\n"),
            _ => output.push(character),
        }
    }
}

/// 把一组标签渲染成 `{k="v",...}`；无标签且无 `bound` 时返回空字符串（调用方据此省略花括号）。
///
/// - 标签按 key 排序：`HashMap` 的迭代序每个进程都不同，排序后输出才稳定可比。
/// - `le` 由 `bound` 传入并**固定排在最后**；若标签集合里本就带 `le`，会被剔除，
///   避免出现重复标签名——重复标签同样会让该条样本被 Prometheus 拒收。
pub(crate) fn render_labels(labels: &HashMap<String, String>, bound: Option<&str>) -> String {
    let mut keys: Vec<&str> = labels.keys().map(String::as_str).filter(|key| *key != "le").collect();
    keys.sort_unstable();

    if keys.is_empty() && bound.is_none() {
        return String::new();
    }

    let mut output = String::with_capacity(2 + keys.len() * 16 + bound.map_or(0, str::len));
    output.push('{');
    for (index, key) in keys.iter().enumerate() {
        if index > 0 {
            output.push(',');
        }
        output.push_str(key);
        output.push_str("=\"");
        push_label_value(&mut output, labels.get(*key).map_or("", String::as_str));
        output.push('"');
    }
    if let Some(bound) = bound {
        if !keys.is_empty() {
            output.push(',');
        }
        output.push_str("le=\"");
        push_label_value(&mut output, bound);
        output.push('"');
    }
    output.push('}');
    output
}
