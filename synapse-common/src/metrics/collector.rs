use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use super::{histogram_buckets_for, normalize_negative_zero, render_labels, Counter, Gauge, Histogram, Metric};

/// Represents MetricsCollector.
pub struct MetricsCollector {
    counters: Arc<parking_lot::Mutex<HashMap<String, Counter>>>,
    gauges: Arc<parking_lot::Mutex<HashMap<String, Gauge>>>,
    histograms: Arc<parking_lot::Mutex<HashMap<String, Histogram>>>,
}

#[derive(Debug, Clone, Copy)]
/// Represents MetricInventory.
pub struct MetricInventory {
    /// `total_counters` field.
    pub total_counters: usize,
    /// `total_gauges` field.
    pub total_gauges: usize,
    /// `total_histograms` field.
    pub total_histograms: usize,
}

impl MetricsCollector {
    /// Constructs a new instance.
    pub fn new() -> Self {
        Self {
            counters: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            gauges: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            histograms: Arc::new(parking_lot::Mutex::new(HashMap::new())),
        }
    }

    /// Registers a new counter.
    pub fn register_counter(&self, name: String) -> Counter {
        let counter = Counter::new(name.clone());
        let mut counters = self.counters.lock();
        counters.insert(name, counter.clone());
        counter
    }

    /// Registers a new labeled counter.
    pub fn register_counter_with_labels(&self, name: String, labels: HashMap<String, String>) -> Counter {
        let key = metric_key(&name, &labels);
        let counter = Counter::with_labels(name, labels);
        let mut counters = self.counters.lock();
        counters.insert(key, counter.clone());
        counter
    }

    /// Creates a dynamic counter template for runtime label binding.
    ///
    /// # Example
    /// ```rust
    /// # use synapse_common::metrics::MetricsCollector;
    /// let collector = MetricsCollector::new();
    /// let template = collector.create_dynamic_counter_template(
    ///     "room_operations_total".to_string(),
    ///     vec!["operation", "outcome", "room_version", "visibility", "error_type"]
    /// );
    ///
    /// // Later, observe with specific label values:
    /// template.observe(&["create", "success", "12", "public", "M_FORBIDDEN"]);
    /// ```
    pub fn create_dynamic_counter_template(&self, name: String, label_names: Vec<&str>) -> DynamicCounterTemplate {
        DynamicCounterTemplate::new(name, label_names, self.counters.clone())
    }

    /// Creates a dynamic gauge template for runtime label binding.
    ///
    /// # Example
    /// ```rust
    /// # use synapse_common::metrics::MetricsCollector;
    /// let collector = MetricsCollector::new();
    /// let template = collector.create_dynamic_gauge_template(
    ///     "synapse_storage_stream_current_position".to_string(),
    ///     vec!["stream"]
    /// );
    ///
    /// // Later, set with specific label values (one series per stream):
    /// template.set(&["events"], 4242.0);
    /// template.set(&["device_lists"], 17.0);
    /// ```
    pub fn create_dynamic_gauge_template(&self, name: String, label_names: Vec<&str>) -> DynamicGaugeTemplate {
        DynamicGaugeTemplate::new(name, label_names, self.gauges.clone())
    }
}

/// 动态 Counter 模板：支持运行时传入标签值，避免预先绑定所有组合。
///
/// 典型场景：需要根据 `operation`, `outcome`, `room_version` 等动态组合进行计数，
/// 而不想为每个组合预先创建独立的 `Counter` 实例。
pub struct DynamicCounterTemplate {
    name: String,
    label_names: Vec<String>,
    counters: Arc<parking_lot::Mutex<HashMap<String, Counter>>>,
}

impl DynamicCounterTemplate {
    /// Creates a new dynamic counter template.
    fn new(name: String, label_names: Vec<&str>, counters: Arc<parking_lot::Mutex<HashMap<String, Counter>>>) -> Self {
        Self { name, label_names: label_names.into_iter().map(str::to_string).collect(), counters }
    }

    /// Observes a value with the given label values.
    ///
    /// If the number of label values doesn't match the number of label names
    /// (a programming error), a warning is logged and the observation is dropped
    /// instead of panicking, mirroring [`Self::get_counter`]'s graceful handling.
    pub fn observe(&self, label_values: &[&str]) {
        let Some(labels) = labels_from(&self.label_names, label_values) else {
            tracing::warn!(
                counter = %self.name,
                expected = self.label_names.len(),
                got = label_values.len(),
                "Dropping counter observation: label value count doesn't match label name count"
            );
            return;
        };

        // Create or reuse counter
        let label_signature = label_signature(&labels);
        let mut counters = self.counters.lock();

        if let Some(counter) = counters.get(&label_signature).cloned() {
            counter.inc();
        } else {
            let counter = Counter::with_labels(self.name.clone(), labels);
            counters.insert(label_signature, counter.clone());
            counter.inc();
        }
    }

    /// Gets the underlying counter by label values (if already created).
    pub fn get_counter(&self, label_values: &[&str]) -> Option<Counter> {
        let labels = labels_from(&self.label_names, label_values)?;
        let label_signature = label_signature(&labels);
        let counters = self.counters.lock();
        counters.get(&label_signature).cloned()
    }
}

/// 由标签名/值构造标签表；个数不匹配（编程错误）返回 `None`。
fn labels_from(label_names: &[String], label_values: &[&str]) -> Option<HashMap<String, String>> {
    if label_values.len() != label_names.len() {
        return None;
    }
    Some(label_names.iter().zip(label_values).map(|(name, value)| (name.clone(), (*value).to_string())).collect())
}

/// 标签表的稳定签名，用作动态模板的注册表 key：**同一个指标名按标签组合各存一条**，
/// 这样同名不同标签的序列不会互相覆盖（Prometheus 的数据模型）。
fn label_signature(labels: &HashMap<String, String>) -> String {
    let mut pairs: Vec<_> = labels.iter().collect();
    pairs.sort_by(|a, b| a.0.cmp(b.0));

    pairs.iter().map(|(k, v)| format!("{}={}", k, v)).collect::<Vec<_>>().join(",")
}

/// 注册表 key：无标签时就是指标名（与 `register_xxx(name)` 保持一致），
/// 有标签时是 `name{排序后的标签}`。标签参与 key 后，同名而标签组合不同的
/// 序列各存一条、互不覆盖（INF-02）。
fn metric_key(name: &str, labels: &HashMap<String, String>) -> String {
    if labels.is_empty() {
        name.to_string()
    } else {
        format!("{name}{{{}}}", label_signature(labels))
    }
}

/// 动态 Gauge 模板：支持运行时传入标签值。
///
/// 与 [`DynamicCounterTemplate`] 同构，存在的理由也一样：`MetricsCollector::gauges`
/// 以 **name** 为 key，直接连调两次 `register_gauge_with_labels` 会让同名不同标签的
/// 序列互相覆盖（渲染里只剩最后一条）。运行时才知道标签值的 gauge（如
/// `synapse_storage_stream_current_position{stream="…"}`）必须走本模板：
/// **每个标签组合一条独立条目、共享同一个指标名**。
pub struct DynamicGaugeTemplate {
    name: String,
    label_names: Vec<String>,
    gauges: Arc<parking_lot::Mutex<HashMap<String, Gauge>>>,
}

impl DynamicGaugeTemplate {
    /// Creates a new dynamic gauge template.
    fn new(name: String, label_names: Vec<&str>, gauges: Arc<parking_lot::Mutex<HashMap<String, Gauge>>>) -> Self {
        Self { name, label_names: label_names.into_iter().map(str::to_string).collect(), gauges }
    }

    /// Sets the gauge for the given label values, creating it on first use.
    ///
    /// 标签值个数与标签名个数不匹配（编程错误）时记一条 warn 并丢弃，
    /// 与 [`DynamicCounterTemplate::observe`] 的处理一致。
    pub fn set(&self, label_values: &[&str], value: f64) {
        let Some(labels) = labels_from(&self.label_names, label_values) else {
            tracing::warn!(
                gauge = %self.name,
                expected = self.label_names.len(),
                got = label_values.len(),
                "Dropping gauge update: label value count doesn't match label name count"
            );
            return;
        };

        let signature = label_signature(&labels);
        let mut gauges = self.gauges.lock();
        if let Some(gauge) = gauges.get(&signature).cloned() {
            gauge.set(value);
        } else {
            let gauge = Gauge::with_labels(self.name.clone(), labels);
            gauge.set(value);
            gauges.insert(signature, gauge);
        }
    }

    /// Gets the gauge for the given label values (if that combination was set before).
    pub fn get(&self, label_values: &[&str]) -> Option<Gauge> {
        let labels = labels_from(&self.label_names, label_values)?;
        let signature = label_signature(&labels);
        self.gauges.lock().get(&signature).cloned()
    }
}

impl MetricsCollector {
    /// Registers a new gauge.
    pub fn register_gauge(&self, name: String) -> Gauge {
        let gauge = Gauge::new(name.clone());
        let mut gauges = self.gauges.lock();
        gauges.insert(name, gauge.clone());
        gauge
    }

    /// Registers a new labeled gauge.
    pub fn register_gauge_with_labels(&self, name: String, labels: HashMap<String, String>) -> Gauge {
        let key = metric_key(&name, &labels);
        let gauge = Gauge::with_labels(name, labels);
        let mut gauges = self.gauges.lock();
        gauges.insert(key, gauge.clone());
        gauge
    }

    /// Registers a new histogram.
    pub fn register_histogram(&self, name: String) -> Histogram {
        let histogram = Histogram::new(name.clone());
        let mut histograms = self.histograms.lock();
        histograms.insert(name, histogram.clone());
        histogram
    }

    /// Registers a new labeled histogram.
    pub fn register_histogram_with_labels(&self, name: String, labels: HashMap<String, String>) -> Histogram {
        let key = metric_key(&name, &labels);
        let histogram = Histogram::with_labels(name, labels);
        let mut histograms = self.histograms.lock();
        histograms.insert(key, histogram.clone());
        histogram
    }

    /// Increment `name`, registering the counter on first use.
    ///
    /// Single implementation of "register-or-get then inc" — the federation
    /// glue and the media upload path both need it, and duplicating the
    /// match is how the two drift apart.
    pub fn inc_counter(&self, name: &str) {
        if let Some(counter) = self.get_counter(name) {
            counter.inc();
        } else {
            self.register_counter(name.to_string()).inc();
        }
    }

    /// Returns the counter with the given name.
    ///
    /// 精确命中无标签注册（key == name）时直接返回；否则回退到"指标名相同"的
    /// 第一条（含标签注册的序列）。多个同标签组合并存时请用模板的
    /// `get_counter` 按标签取，避免歧义（INF-02）。
    pub fn get_counter(&self, name: &str) -> Option<Counter> {
        let counters = self.counters.lock();
        counters.get(name).cloned().or_else(|| counters.values().find(|c| c.name == name).cloned())
    }

    /// Returns the gauge with the given name.
    ///
    /// 同 [`Self::get_counter`]：精确 key 未命中时回退到按指标名匹配（INF-02）。
    pub fn get_gauge(&self, name: &str) -> Option<Gauge> {
        let gauges = self.gauges.lock();
        gauges.get(name).cloned().or_else(|| gauges.values().find(|g| g.name == name).cloned())
    }

    /// Returns the histogram with the given name.
    ///
    /// 同 [`Self::get_counter`]：精确 key 未命中时回退到按指标名匹配（INF-02）。
    pub fn get_histogram(&self, name: &str) -> Option<Histogram> {
        let histograms = self.histograms.lock();
        histograms.get(name).cloned().or_else(|| histograms.values().find(|h| h.name == name).cloned())
    }

    /// Returns a snapshot of all registered metrics.
    pub fn collect_metrics(&self) -> Vec<Metric> {
        let mut metrics = Vec::new();

        let counters = self.counters.lock();
        for counter in counters.values() {
            metrics.push(Metric {
                name: counter.name.clone(),
                value: counter.get() as f64,
                timestamp: Instant::now(),
                labels: counter.labels.clone(),
            });
        }

        let gauges = self.gauges.lock();
        for gauge in gauges.values() {
            metrics.push(Metric {
                name: gauge.name.clone(),
                value: gauge.get(),
                timestamp: Instant::now(),
                labels: gauge.labels.clone(),
            });
        }

        let histograms = self.histograms.lock();
        for histogram in histograms.values() {
            metrics.push(Metric {
                name: format!("{}_count", histogram.name),
                value: histogram.get_count() as f64,
                timestamp: Instant::now(),
                labels: histogram.labels.clone(),
            });
            metrics.push(Metric {
                name: format!("{}_sum", histogram.name),
                value: histogram.get_sum(),
                timestamp: Instant::now(),
                labels: histogram.labels.clone(),
            });
            metrics.push(Metric {
                name: format!("{}_avg", histogram.name),
                value: histogram.get_avg(),
                timestamp: Instant::now(),
                labels: histogram.labels.clone(),
            });
        }

        metrics
    }

    /// Returns a summary of registered metric counts.
    pub fn inventory(&self) -> MetricInventory {
        MetricInventory {
            total_counters: self.counters.lock().len(),
            total_gauges: self.gauges.lock().len(),
            total_histograms: self.histograms.lock().len(),
        }
    }

    /// Renders the metrics in Prometheus exposition format.
    ///
    /// 直方图按 **Prometheus 原生 histogram** 输出：先 `# TYPE <name> histogram`，
    /// 随后是升序的 `<name>_bucket{le="<上界>"}` 累积计数、`<name>_bucket{le="+Inf"}`、
    /// `<name>_sum`、`<name>_count`。缺少 `_bucket` 系列时 `histogram_quantile()`
    /// 无数据可算——规则里的 `rate(*_bucket[5m])` 会永远是空的。
    ///
    /// 各指标族按名字排序输出，使同一次运行内多次抓取的文本稳定可比。
    ///
    /// **`# HELP` / `# TYPE` 按指标族去重**：动态模板（counter/histogram/gauge）
    /// 允许同名指标以不同标签共存于同一 map，若逐 entry 输出元数据行，同一族会
    /// 出现多份 `# TYPE` —— Prometheus 遇到重复 `# TYPE` 会**拒绝整个 scrape**。
    /// 同族内再按渲染后的标签串排序，保证多系列顺序确定。
    pub fn to_prometheus_format(&self) -> String {
        let mut output = String::with_capacity(4096);

        {
            let counters = self.counters.lock();
            let mut sorted: Vec<_> = counters
                .values()
                .map(|counter| (counter.name.as_str(), render_labels(&counter.labels, None), counter))
                .collect();
            sorted.sort_unstable_by(|left, right| left.0.cmp(right.0).then_with(|| left.1.cmp(&right.1)));
            let mut last_name: Option<&str> = None;
            for (name, labels, counter) in sorted {
                if last_name != Some(name) {
                    output.push_str(&format!("# HELP {name} {name}\n"));
                    output.push_str(&format!("# TYPE {name} counter\n"));
                    last_name = Some(name);
                }
                output.push_str(&format!("{name}{labels} {}\n", counter.get()));
            }
        }

        {
            let gauges = self.gauges.lock();
            let mut sorted: Vec<_> =
                gauges.values().map(|gauge| (gauge.name.as_str(), render_labels(&gauge.labels, None), gauge)).collect();
            sorted.sort_unstable_by(|left, right| left.0.cmp(right.0).then_with(|| left.1.cmp(&right.1)));
            let mut last_name: Option<&str> = None;
            for (name, labels, gauge) in sorted {
                if last_name != Some(name) {
                    output.push_str(&format!("# HELP {name} {name}\n"));
                    output.push_str(&format!("# TYPE {name} gauge\n"));
                    last_name = Some(name);
                }
                output.push_str(&format!("{name}{labels} {}\n", normalize_negative_zero(gauge.get())));
            }
        }

        {
            let histograms = self.histograms.lock();
            let mut sorted: Vec<_> = histograms
                .values()
                .map(|histogram| (histogram.name.as_str(), render_labels(&histogram.labels, None), histogram))
                .collect();
            sorted.sort_unstable_by(|left, right| left.0.cmp(right.0).then_with(|| left.1.cmp(&right.1)));
            let mut last_name: Option<&str> = None;
            for (base, _, histogram) in sorted {
                let bounds = histogram_buckets_for(base);
                // 单次加锁取全：count / sum / 各桶必须来自同一时刻。
                let snapshot = histogram.snapshot(bounds);

                if last_name != Some(base) {
                    output.push_str(&format!("# HELP {base} {base}\n"));
                    output.push_str(&format!("# TYPE {base} histogram\n"));
                    last_name = Some(base);
                }

                let bound_labels: Vec<String> = bounds.iter().map(f64::to_string).collect();
                for (bound_label, bucket_count) in bound_labels.iter().zip(snapshot.cumulative.iter()) {
                    let labels = render_labels(&histogram.labels, Some(bound_label.as_str()));
                    output.push_str(&format!("{base}_bucket{labels} {bucket_count}\n"));
                }
                let inf_labels = render_labels(&histogram.labels, Some("+Inf"));
                output.push_str(&format!("{base}_bucket{inf_labels} {}\n", snapshot.count));

                let labels = render_labels(&histogram.labels, None);
                output.push_str(&format!("{base}_sum{labels} {}\n", snapshot.sum));
                output.push_str(&format!("{base}_count{labels} {}\n", snapshot.count));
            }
        }

        output
    }
}

impl Default for MetricsCollector {
    fn default() -> Self {
        Self::new()
    }
}
