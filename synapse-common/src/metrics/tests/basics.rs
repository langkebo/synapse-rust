use super::*;

#[test]
fn test_counter() {
    let counter = Counter::new("test_counter".to_string());
    assert_eq!(counter.get(), 0);
    counter.inc();
    assert_eq!(counter.get(), 1);
    counter.inc_by(5);
    assert_eq!(counter.get(), 6);
    counter.reset();
    assert_eq!(counter.get(), 0);
}

#[test]
fn test_counter_with_labels() {
    let mut labels = HashMap::new();
    labels.insert("method".to_string(), "GET".to_string());
    let counter = Counter::with_labels("test_counter".to_string(), labels);
    counter.inc();
    assert_eq!(counter.get(), 1);
}

#[test]
fn test_gauge() {
    let gauge = Gauge::new("test_gauge".to_string());
    assert_eq!(gauge.get(), 0.0);
    gauge.set(42.0);
    assert_eq!(gauge.get(), 42.0);
    gauge.inc();
    assert_eq!(gauge.get(), 43.0);
    gauge.dec();
    assert_eq!(gauge.get(), 42.0);
    gauge.add(10.0);
    assert_eq!(gauge.get(), 52.0);
    gauge.sub(2.0);
    assert_eq!(gauge.get(), 50.0);
}

#[test]
fn test_histogram() {
    let histogram = Histogram::new("test_histogram".to_string());
    histogram.observe(1.0);
    histogram.observe(2.0);
    histogram.observe(3.0);
    assert_eq!(histogram.get_count(), 3);
    assert_eq!(histogram.get_sum(), 6.0);
    assert_eq!(histogram.get_avg(), 2.0);
    assert_eq!(histogram.get_percentile(50.0).unwrap(), 2.0);
}

#[test]
fn test_metrics_collector() {
    let collector = MetricsCollector::new();
    let counter = collector.register_counter("test_counter".to_string());
    counter.inc();
    assert_eq!(collector.get_counter("test_counter").unwrap().get(), 1);

    let gauge = collector.register_gauge("test_gauge".to_string());
    gauge.set(42.0);
    assert_eq!(collector.get_gauge("test_gauge").unwrap().get(), 42.0);

    let histogram = collector.register_histogram("test_histogram".to_string());
    histogram.observe(1.0);
    assert_eq!(collector.get_histogram("test_histogram").unwrap().get_count(), 1);

    let metrics = collector.collect_metrics();
    assert!(!metrics.is_empty());
}

#[test]
fn test_gauge_with_labels() {
    let mut labels = HashMap::new();
    labels.insert("method".to_string(), "GET".to_string());
    let gauge = Gauge::with_labels("test_gauge".to_string(), labels);
    assert_eq!(gauge.get(), 0.0);
    gauge.set(42.0);
    assert_eq!(gauge.get(), 42.0);
}

/// 缺陷复现（L-1 的前置）：同名不同标签的 gauge **必须**各成一条序列。
///
/// `MetricsCollector::gauges` 以 name 为 key，`register_gauge_with_labels`
/// 第二次注册会把第一次的条目**覆盖**掉：句柄仍可写，但渲染里少一条序列。
/// 上游 Synapse 的 `synapse_storage_stream_current_position{stream="…"}`
/// 正是这个形状，所以不能照搬旧的注册路径。
#[test]
fn same_name_different_labels_gauges_must_be_distinct_series() {
    let collector = MetricsCollector::new();
    let template = collector.create_dynamic_gauge_template("stream_position".to_string(), vec!["stream"]);
    template.set(&["events"], 42.0);
    template.set(&["to_device"], 7.0);
    template.set(&["events"], 43.0);

    assert_eq!(template.get(&["events"]).map(|g| g.get()), Some(43.0), "同一标签组合复用同一条序列");
    assert_eq!(template.get(&["to_device"]).map(|g| g.get()), Some(7.0), "另一个标签组合不受影响");
    assert!(template.get(&["presence"]).is_none(), "没 set 过的标签组合不该凭空出现");
    assert!(template.get(&["events", "extra"]).is_none(), "标签值个数不匹配 → 丢弃，不 panic");

    let rendered = collector.to_prometheus_format();
    assert!(rendered.contains(r#"stream_position{stream="to_device"} 7"#), "{rendered}");
    assert!(
        rendered.contains(r#"stream_position{stream="events"} 43"#),
        "同名 gauge 被后一次注册覆盖，渲染里丢了 events 序列：\n{rendered}"
    );
}

#[test]
fn test_histogram_with_labels() {
    let mut labels = HashMap::new();
    labels.insert("endpoint".to_string(), "/api/v1".to_string());
    let histogram = Histogram::with_labels("test_histogram".to_string(), labels);
    histogram.observe(1.5);
    assert_eq!(histogram.get_count(), 1);
    assert_eq!(histogram.get_sum(), 1.5);
}

#[test]
fn test_histogram_get_values_returns_all_observed() {
    let histogram = Histogram::new("test_histogram".to_string());
    histogram.observe(1.0);
    histogram.observe(2.0);
    histogram.observe(3.0);
    let values = histogram.get_values();
    assert_eq!(values.len(), 3);
    assert!(values.contains(&1.0));
    assert!(values.contains(&2.0));
    assert!(values.contains(&3.0));
}

/// 容量上限生效：live 缓冲有界，但 `_count` / `_sum` / 分桶计数在折叠后不丢失。
#[test]
fn test_histogram_memory_is_bounded_and_counts_survive_fold() {
    let histogram = Histogram::new("bounded_ms".to_string());
    let total = HISTOGRAM_MAX_LIVE_SAMPLES * 3 + 7;
    for _ in 0..total {
        histogram.observe(7.0); // 7ms 落在 le="10" 桶
    }

    assert!(
        histogram.get_values().len() < HISTOGRAM_MAX_LIVE_SAMPLES,
        "live 缓冲未折叠，内存仍无界: {}",
        histogram.get_values().len()
    );
    assert_eq!(histogram.get_count(), total, "折叠不得丢失观测总数");
    assert_eq!(histogram.get_sum(), total as f64 * 7.0, "折叠不得丢失求和");
    assert_eq!(histogram.get_avg(), 7.0);

    let bounds = histogram_buckets_for("bounded_ms");
    let snapshot = histogram.snapshot(bounds);
    assert_eq!(snapshot.count, total as u64);
    let le10 = bounds.iter().position(|bound| *bound == 10.0).expect("毫秒表应含 le=10");
    assert_eq!(snapshot.cumulative[le10], total as u64, "折叠后的分桶计数必须准确");
}

#[test]
fn test_histogram_get_percentile_empty_returns_zero() {
    let histogram = Histogram::new("test_histogram".to_string());
    // Empty histogram should return Ok(0.0) rather than error.
    let result = histogram.get_percentile(50.0).expect("percentile should succeed");
    assert_eq!(result, 0.0);
}

#[test]
fn test_histogram_get_percentile_specific_percentiles() {
    let histogram = Histogram::new("test_histogram".to_string());
    for v in [1.0, 2.0, 3.0, 4.0, 5.0] {
        histogram.observe(v);
    }

    assert_eq!(histogram.get_percentile(0.0).unwrap(), 1.0);
    assert_eq!(histogram.get_percentile(100.0).unwrap(), 5.0);
    assert_eq!(histogram.get_percentile(50.0).unwrap(), 3.0);
}

#[test]
fn test_histogram_reset_clears_all_values() {
    let histogram = Histogram::new("test_histogram".to_string());
    histogram.observe(1.0);
    histogram.observe(2.0);
    assert_eq!(histogram.get_count(), 2);

    histogram.reset();
    assert_eq!(histogram.get_count(), 0);
    assert_eq!(histogram.get_sum(), 0.0);
    assert_eq!(histogram.get_avg(), 0.0);
}

#[test]
fn test_histogram_get_avg_empty_returns_zero() {
    let histogram = Histogram::new("test_histogram".to_string());
    // Empty histogram should return 0.0 average (avoids division by zero).
    assert_eq!(histogram.get_avg(), 0.0);
}

#[test]
fn test_counter_with_labels_registered_via_collector() {
    let collector = MetricsCollector::new();
    let mut labels = HashMap::new();
    labels.insert("method".to_string(), "POST".to_string());
    let counter = collector.register_counter_with_labels("labeled_counter".to_string(), labels);
    counter.inc_by(3);
    assert_eq!(collector.get_counter("labeled_counter").unwrap().get(), 3);
}

#[test]
fn test_register_gauge_with_labels_via_collector() {
    let collector = MetricsCollector::new();
    let mut labels = HashMap::new();
    labels.insert("env".to_string(), "prod".to_string());
    let gauge = collector.register_gauge_with_labels("labeled_gauge".to_string(), labels);
    gauge.set(99.5);
    assert_eq!(collector.get_gauge("labeled_gauge").unwrap().get(), 99.5);
}

#[test]
fn test_register_histogram_with_labels_via_collector() {
    let collector = MetricsCollector::new();
    let mut labels = HashMap::new();
    labels.insert("unit".to_string(), "ms".to_string());
    let histogram = collector.register_histogram_with_labels("labeled_histogram".to_string(), labels);
    histogram.observe(42.0);
    assert_eq!(collector.get_histogram("labeled_histogram").unwrap().get_count(), 1);
}

/// INF-02：`register_*_with_labels` 的注册表 key 必须包含标签集合，
/// 否则同名不同标签的多个实例会互相覆盖，渲染里只剩最后一个。
#[test]
fn same_name_different_labels_registrations_must_not_overwrite() {
    let collector = MetricsCollector::new();

    let mut get_labels = HashMap::new();
    get_labels.insert("method".to_string(), "GET".to_string());
    let mut post_labels = HashMap::new();
    post_labels.insert("method".to_string(), "POST".to_string());

    collector.register_counter_with_labels("requests".to_string(), get_labels.clone()).inc_by(3);
    collector.register_counter_with_labels("requests".to_string(), post_labels.clone()).inc_by(5);
    collector.register_gauge_with_labels("inflight".to_string(), get_labels.clone()).set(1.0);
    collector.register_gauge_with_labels("inflight".to_string(), post_labels.clone()).set(2.0);
    collector.register_histogram_with_labels("latency".to_string(), get_labels).observe(1.0);
    collector.register_histogram_with_labels("latency".to_string(), post_labels).observe(2.0);

    let rendered = collector.to_prometheus_format();
    assert!(rendered.contains(r#"requests{method="GET"} 3"#), "{rendered}");
    assert!(rendered.contains(r#"requests{method="POST"} 5"#), "{rendered}");
    assert!(rendered.contains(r#"inflight{method="GET"} 1"#), "{rendered}");
    assert!(rendered.contains(r#"inflight{method="POST"} 2"#), "{rendered}");
    assert!(rendered.contains(r#"latency_count{method="GET"} 1"#), "{rendered}");
    assert!(rendered.contains(r#"latency_count{method="POST"} 1"#), "{rendered}");
}

#[test]
fn test_get_counter_returns_none_when_not_registered() {
    let collector = MetricsCollector::new();
    assert!(collector.get_counter("nonexistent").is_none());
}

#[test]
fn test_get_gauge_returns_none_when_not_registered() {
    let collector = MetricsCollector::new();
    assert!(collector.get_gauge("nonexistent").is_none());
}

#[test]
fn test_get_histogram_returns_none_when_not_registered() {
    let collector = MetricsCollector::new();
    assert!(collector.get_histogram("nonexistent").is_none());
}

#[test]
fn test_collect_metrics_includes_counters_gauges_and_histograms() {
    let collector = MetricsCollector::new();
    collector.register_counter("c1".to_string()).inc();
    collector.register_gauge("g1".to_string()).set(5.0);
    let histogram = collector.register_histogram("h1".to_string());
    histogram.observe(10.0);

    let metrics = collector.collect_metrics();

    // Counter (1) + Gauge (1) + Histogram metrics (count + sum + avg = 3) = 5 total.
    assert_eq!(metrics.len(), 5);

    // Verify histogram-derived metrics are emitted with proper suffixes.
    let names: Vec<String> = metrics.iter().map(|m| m.name.clone()).collect();
    assert!(names.contains(&"c1".to_string()));
    assert!(names.contains(&"g1".to_string()));
    assert!(names.contains(&"h1_count".to_string()));
    assert!(names.contains(&"h1_sum".to_string()));
    assert!(names.contains(&"h1_avg".to_string()));
}

#[test]
fn test_collect_metrics_empty_returns_empty_vec() {
    let collector = MetricsCollector::new();
    let metrics = collector.collect_metrics();
    assert!(metrics.is_empty());
}

#[test]
fn test_inventory_returns_counts() {
    let collector = MetricsCollector::new();
    collector.register_counter("c1".to_string());
    collector.register_counter("c2".to_string());
    collector.register_gauge("g1".to_string());
    collector.register_histogram("h1".to_string());

    let inventory = collector.inventory();
    assert_eq!(inventory.total_counters, 2);
    assert_eq!(inventory.total_gauges, 1);
    assert_eq!(inventory.total_histograms, 1);
}

#[test]
fn test_inventory_empty_returns_zero() {
    let collector = MetricsCollector::new();
    let inventory = collector.inventory();
    assert_eq!(inventory.total_counters, 0);
    assert_eq!(inventory.total_gauges, 0);
    assert_eq!(inventory.total_histograms, 0);
}

#[test]
fn test_default_for_metrics_collector() {
    let collector = MetricsCollector::default();
    let inventory = collector.inventory();
    assert_eq!(inventory.total_counters, 0);
}
