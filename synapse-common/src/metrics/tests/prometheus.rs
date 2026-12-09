use super::*;

#[test]
fn test_to_prometheus_format_includes_counter_help_and_type() {
    let collector = MetricsCollector::new();
    collector.register_counter("requests".to_string()).inc_by(5);

    let output = collector.to_prometheus_format();
    assert!(output.contains("# HELP requests"));
    assert!(output.contains("# TYPE requests counter"));
    assert!(output.contains("requests 5"));
}

#[test]
fn test_to_prometheus_format_includes_gauge_help_and_type() {
    let collector = MetricsCollector::new();
    collector.register_gauge("temperature".to_string()).set(23.5);

    let output = collector.to_prometheus_format();
    assert!(output.contains("# HELP temperature"));
    assert!(output.contains("# TYPE temperature gauge"));
    assert!(output.contains("temperature 23.5"));
}

#[test]
fn test_to_prometheus_format_includes_histogram_count_and_sum() {
    let collector = MetricsCollector::new();
    let histogram = collector.register_histogram("latency".to_string());
    histogram.observe(10.0);
    histogram.observe(20.0);

    let output = collector.to_prometheus_format();
    assert!(output.contains("latency_count 2"));
    assert!(output.contains("latency_sum 30"));
    // 直方图是**一个**指标族：TYPE 声明挂在族名上（histogram），
    // 而不是把 _count / _sum 拆成两个独立的 counter。
    assert!(output.contains("# TYPE latency histogram"), "{output}");
    assert!(!output.contains("# TYPE latency_count counter"));
    assert!(!output.contains("# TYPE latency_sum counter"));
    assert!(output.contains("latency_bucket{le=\"+Inf\"} 2"), "{output}");
}

#[test]
fn test_to_prometheus_format_with_labeled_counter() {
    let collector = MetricsCollector::new();
    let mut labels = HashMap::new();
    labels.insert("method".to_string(), "GET".to_string());
    collector.register_counter_with_labels("http_requests".to_string(), labels).inc_by(10);

    let output = collector.to_prometheus_format();
    assert!(output.contains("http_requests{method=\"GET\"} 10"));
}

#[test]
fn test_to_prometheus_format_with_labeled_gauge() {
    let collector = MetricsCollector::new();
    let mut labels = HashMap::new();
    labels.insert("env".to_string(), "prod".to_string());
    collector.register_gauge_with_labels("active_users".to_string(), labels).set(500.0);

    let output = collector.to_prometheus_format();
    assert!(output.contains("active_users{env=\"prod\"} 500"));
}

#[test]
fn test_to_prometheus_format_with_labeled_histogram() {
    let collector = MetricsCollector::new();
    let mut labels = HashMap::new();
    labels.insert("unit".to_string(), "ms".to_string());
    let histogram = collector.register_histogram_with_labels("duration".to_string(), labels);
    histogram.observe(50.0);

    let output = collector.to_prometheus_format();
    assert!(output.contains("duration_count{unit=\"ms\"} 1"));
    assert!(output.contains("duration_sum{unit=\"ms\"} 50"));
}

#[test]
fn test_to_prometheus_format_empty_returns_empty_string() {
    let collector = MetricsCollector::new();
    let output = collector.to_prometheus_format();
    assert!(output.is_empty());
}

#[test]
fn test_counter_inc_by_large_delta() {
    let counter = Counter::new("test".to_string());
    counter.inc_by(u64::MAX);
    assert_eq!(counter.get(), u64::MAX);
    // Overflow wraps to 0 with fetch_add (Relaxed).
    counter.inc();
    assert_eq!(counter.get(), 0);
}

#[test]
fn test_gauge_subtraction_can_go_negative() {
    let gauge = Gauge::new("test".to_string());
    gauge.set(5.0);
    gauge.sub(10.0);
    assert_eq!(gauge.get(), -5.0);
}

#[test]
fn test_gauge_concurrent_additions_are_atomic() {
    use std::thread;
    let gauge = Gauge::new("test".to_string());
    let gauge_clone = gauge.clone();
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let g = gauge_clone.clone();
            thread::spawn(move || {
                for _ in 0..1000 {
                    g.add(1.0);
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(gauge.get(), 4000.0);
}

#[test]
fn test_metric_struct_construction() {
    let mut labels = HashMap::new();
    labels.insert("key".to_string(), "value".to_string());
    let metric =
        Metric { name: "test_metric".to_string(), value: 42.0, timestamp: Instant::now(), labels: labels.clone() };
    assert_eq!(metric.name, "test_metric");
    assert_eq!(metric.value, 42.0);
    assert_eq!(metric.labels, labels);
}

#[test]
fn test_metric_inventory_struct_debug() {
    let inventory = MetricInventory { total_counters: 1, total_gauges: 2, total_histograms: 3 };
    let debug = format!("{inventory:?}");
    assert!(debug.contains("MetricInventory"));
    assert!(debug.contains("1"));
    assert!(debug.contains("2"));
    assert!(debug.contains("3"));
}

#[test]
fn test_histogram_bucket_bounds_are_strictly_ascending() {
    // `cumulative_counts` 用 partition_point 二分定位，升序是硬前提；
    // 乱序不会 panic，只会静默算错每个桶——所以这里钉死。
    for bounds in [HISTOGRAM_BUCKETS_MS, HISTOGRAM_BUCKETS_SECONDS] {
        assert!(bounds.windows(2).all(|pair| pair[0] < pair[1]), "分桶上界必须严格升序: {bounds:?}");
    }
}

#[test]
fn test_histogram_buckets_selected_by_name_suffix() {
    assert_eq!(histogram_buckets_for("db_query_duration_ms"), HISTOGRAM_BUCKETS_MS);
    assert_eq!(histogram_buckets_for("auth_login_duration_seconds"), HISTOGRAM_BUCKETS_SECONDS);
    // 无单位后缀者（含测试用名）退回毫秒表。
    assert_eq!(histogram_buckets_for("latency"), HISTOGRAM_BUCKETS_MS);
}

#[test]
fn test_to_prometheus_format_histogram_buckets_are_cumulative() {
    let collector = MetricsCollector::new();
    let histogram = collector.register_histogram("latency_ms".to_string());
    for value in [0.5, 3.0, 30.0, 300.0, 3000.0] {
        histogram.observe(value);
    }

    let output = collector.to_prometheus_format();

    assert!(output.contains("# TYPE latency_ms histogram"), "{output}");
    // 累积语义：每个桶是「v <= le」的累计数，不是区间计数。
    assert!(output.contains("latency_ms_bucket{le=\"1\"} 1"), "{output}");
    assert!(output.contains("latency_ms_bucket{le=\"2.5\"} 1"), "{output}");
    assert!(output.contains("latency_ms_bucket{le=\"5\"} 2"), "{output}");
    assert!(output.contains("latency_ms_bucket{le=\"50\"} 3"), "{output}");
    assert!(output.contains("latency_ms_bucket{le=\"500\"} 4"), "{output}");
    assert!(output.contains("latency_ms_bucket{le=\"5000\"} 5"), "{output}");
    assert!(output.contains("latency_ms_bucket{le=\"+Inf\"} 5"), "{output}");
    assert!(output.contains("latency_ms_count 5"), "{output}");
    assert!(output.contains("latency_ms_sum 3333.5"), "{output}");
}

#[test]
fn test_to_prometheus_format_histogram_buckets_never_decrease() {
    // 累积不变量：按输出顺序解析 le 计数，必须单调不减，且 +Inf == 观测总数。
    let collector = MetricsCollector::new();
    let histogram = collector.register_histogram("mono_ms".to_string());
    for value in [0.1, 1.0, 7.0, 42.0, 999.0] {
        histogram.observe(value);
    }

    let output = collector.to_prometheus_format();
    let counts: Vec<u64> = output
        .lines()
        .filter_map(|line| line.strip_prefix("mono_ms_bucket{"))
        .filter_map(|rest| rest.rsplit_once('}'))
        .filter_map(|(_, value)| value.trim().parse::<u64>().ok())
        .collect();

    assert_eq!(counts.len(), HISTOGRAM_BUCKETS_MS.len() + 1, "应含全部有限桶 + +Inf 桶");
    assert!(counts.windows(2).all(|pair| pair[0] <= pair[1]), "桶计数必须单调不减: {counts:?}");
    assert_eq!(counts.last().copied(), Some(5), "+Inf 桶应等于观测总数");
}

#[test]
fn test_to_prometheus_format_seconds_histogram_uses_seconds_buckets() {
    let collector = MetricsCollector::new();
    let histogram = collector.register_histogram("auth_login_duration_seconds".to_string());
    histogram.observe(0.05);

    let output = collector.to_prometheus_format();
    assert!(output.contains("auth_login_duration_seconds_bucket{le=\"0.005\"} 0"), "{output}");
    assert!(output.contains("auth_login_duration_seconds_bucket{le=\"0.025\"} 0"), "{output}");
    assert!(output.contains("auth_login_duration_seconds_bucket{le=\"0.05\"} 1"), "{output}");
}

#[test]
fn test_to_prometheus_format_empty_histogram_still_exposes_buckets() {
    // 未被观测过的直方图也必须铺满 le 系列，否则 histogram_quantile 连序列都取不到。
    let collector = MetricsCollector::new();
    collector.register_histogram("idle_ms".to_string());

    let output = collector.to_prometheus_format();
    assert!(output.contains("# TYPE idle_ms histogram"), "{output}");
    for bound in HISTOGRAM_BUCKETS_MS {
        let expected = format!("idle_ms_bucket{{le=\"{bound}\"}} 0");
        assert!(output.contains(&expected), "缺少零值桶: {expected}\n{output}");
    }
    assert!(output.contains("idle_ms_bucket{le=\"+Inf\"} 0"), "{output}");
    assert!(output.contains("idle_ms_count 0"), "{output}");
    assert!(output.contains("idle_ms_sum 0"), "{output}");
    // 空直方图的 sum 在 f64 上是 `-0.0`，必须归一，否则渲染出 `-0`。
    assert!(!output.contains("idle_ms_sum -0"), "负零必须归一:\n{output}");
}

#[test]
fn test_to_prometheus_format_histogram_bucket_merges_metric_labels() {
    let collector = MetricsCollector::new();
    let mut labels = HashMap::new();
    labels.insert("unit".to_string(), "ms".to_string());
    let histogram = collector.register_histogram_with_labels("db_query_duration_ms".to_string(), labels);
    histogram.observe(50.0);

    let output = collector.to_prometheus_format();
    assert!(output.contains("db_query_duration_ms_bucket{unit=\"ms\",le=\"1\"} 0"), "{output}");
    assert!(output.contains("db_query_duration_ms_bucket{unit=\"ms\",le=\"50\"} 1"), "{output}");
    assert!(output.contains("db_query_duration_ms_bucket{unit=\"ms\",le=\"+Inf\"} 1"), "{output}");
    assert!(output.contains("db_query_duration_ms_sum{unit=\"ms\"} 50"), "{output}");
    assert!(output.contains("db_query_duration_ms_count{unit=\"ms\"} 1"), "{output}");
}

#[test]
fn test_to_prometheus_format_drops_user_supplied_le_label() {
    // 重复标签名会让该条样本被 Prometheus 拒收，必须由渲染层剔除用户传入的 le。
    let collector = MetricsCollector::new();
    let mut labels = HashMap::new();
    labels.insert("le".to_string(), "999".to_string());
    let histogram = collector.register_histogram_with_labels("weird_ms".to_string(), labels);
    histogram.observe(5.0);

    let output = collector.to_prometheus_format();
    assert!(!output.contains("le=\"999\""), "用户传入的 le 必须被剔除:\n{output}");
    assert!(output.contains("weird_ms_bucket{le=\"5\"} 1"), "{output}");
}

#[test]
fn test_to_prometheus_format_escapes_label_values() {
    // 未转义的 `"` 会把整条样本写坏，而 Prometheus 会因此丢弃整个 scrape。
    let collector = MetricsCollector::new();
    let mut labels = HashMap::new();
    labels.insert("route".to_string(), "/a\"b\\c".to_string());
    collector.register_counter_with_labels("escaped_total".to_string(), labels).inc();

    let output = collector.to_prometheus_format();
    assert!(output.contains("escaped_total{route=\"/a\\\"b\\\\c\"} 1"), "{output}");
}

#[test]
fn test_to_prometheus_format_orders_metric_families_by_name() {
    // HashMap 迭代序每个进程都不同 → 输出必须排序才稳定可比。
    // 排序范围是「同一族内部」；族与族之间保持 counter → gauge → histogram 的固定分块。
    let collector = MetricsCollector::new();
    collector.register_counter("zeta_total".to_string()).inc();
    collector.register_counter("alpha_total".to_string()).inc();
    collector.register_gauge("beta".to_string()).set(1.0);

    let output = collector.to_prometheus_format();
    let alpha = output.find("# TYPE alpha_total counter").expect("alpha 应存在");
    let zeta = output.find("# TYPE zeta_total counter").expect("zeta 应存在");
    let beta = output.find("# TYPE beta gauge").expect("beta 应存在");

    assert!(alpha < zeta, "同族内应按名字升序:\n{output}");
    assert!(zeta < beta, "counter 块应整体排在 gauge 块之前:\n{output}");
}

#[test]
fn test_to_prometheus_format_dedups_help_and_type_for_dynamic_gauge_family() {
    // 多标签动态 gauge ⇒ 同族多系列共存。若逐 entry 输出元数据行会出多份
    // `# TYPE` —— Prometheus 遇重复 `# TYPE` 会拒绝**整个** scrape。
    let collector = MetricsCollector::new();
    let template =
        collector.create_dynamic_gauge_template("synapse_storage_stream_current_position".to_string(), vec!["stream"]);
    template.set(&["events"], 42.0);
    template.set(&["device_lists"], 7.0);

    let output = collector.to_prometheus_format();
    assert_eq!(
        output.matches("# TYPE synapse_storage_stream_current_position gauge").count(),
        1,
        "同族只应输出一份 # TYPE:\n{output}"
    );
    assert_eq!(
        output.matches("# HELP synapse_storage_stream_current_position").count(),
        1,
        "同族只应输出一份 # HELP:\n{output}"
    );
    assert!(
        output.contains("synapse_storage_stream_current_position{stream=\"events\"} 42"),
        "events 系列应存在:\n{output}"
    );
    assert!(
        output.contains("synapse_storage_stream_current_position{stream=\"device_lists\"} 7"),
        "device_lists 系列应存在:\n{output}"
    );
}

#[test]
fn test_to_prometheus_format_dedups_help_and_type_for_dynamic_counter_family() {
    // 回归：`room_operations_total` / `cache_operations_total` 在生产中被多系列
    // 喂入，去重前会输出重复 `# TYPE`（现存 bug）。
    let collector = MetricsCollector::new();
    let template = collector.create_dynamic_counter_template("room_operations_total".to_string(), vec!["operation"]);
    template.observe(&["create"]);
    template.observe(&["join"]);

    let output = collector.to_prometheus_format();
    assert_eq!(output.matches("# TYPE room_operations_total counter").count(), 1, "同族只应输出一份 # TYPE:\n{output}");
    assert!(output.contains("room_operations_total{operation=\"create\"} 1"), "create 系列应存在:\n{output}");
    assert!(output.contains("room_operations_total{operation=\"join\"} 1"), "join 系列应存在:\n{output}");
}

#[test]
fn test_snapshot_ignores_non_finite_observations() {
    // NaN / +Inf 只落 +Inf 桶，不污染有限桶（Prometheus 官方语义）。
    let histogram = Histogram::new("edge_ms".to_string());
    histogram.observe(1.0);
    histogram.observe(f64::NAN);
    histogram.observe(f64::INFINITY);

    let snapshot = histogram.snapshot(&[1.0, 10.0]);
    assert_eq!(snapshot.cumulative, vec![1, 1]);
    assert_eq!(snapshot.count, 3, "count 含 NaN/+Inf，+Inf 桶才能与它相等");
}

#[test]
fn test_snapshot_returns_empty_buckets_for_empty_bounds() {
    let histogram = Histogram::new("edge_ms".to_string());
    histogram.observe(1.0);
    let snapshot = histogram.snapshot(&[]);
    assert!(snapshot.cumulative.is_empty());
    assert_eq!(snapshot.count, 1);
    assert_eq!(snapshot.sum, 1.0);
}

#[test]
fn test_snapshot_sum_and_count_are_consistent_with_last_bucket() {
    // 不变量：_count == +Inf 桶；单次加锁保证三者同刻。
    let histogram = Histogram::new("consistent_ms".to_string());
    for value in [3.0, 700.0, 9000.0] {
        histogram.observe(value);
    }
    let bounds = histogram_buckets_for("consistent_ms");
    let snapshot = histogram.snapshot(bounds);
    assert_eq!(snapshot.count, 3);
    assert_eq!(snapshot.sum, 9703.0);
    assert_eq!(snapshot.cumulative.last().copied(), Some(3), "+Inf 桶必须等于 count");
}
