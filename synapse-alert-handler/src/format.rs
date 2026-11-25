//! Alertmanager payload → 人能读的文本 → 下游渠道要的 JSON。
//!
//! 这三个函数是纯函数，Python 版对应 `_truncate` / `_summarize` / `_render`，
//! 行为必须逐条对齐 —— 它们决定"群里看到什么"，错了不会报错，只会让人读不懂告警。

use serde_json::{json, Map, Value};

use crate::config::Format;

/// 单条消息的体积上限（字节）。钉钉 text 上限 20000、企业微信 markdown 上限 4096，
/// 取小的那个 ⇒ 两种格式都不会被下游拒收。
pub const MAX_BODY_BYTES: usize = 4000;

/// 一条消息里最多列几条告警。告警风暴时把 200 条糊进一条消息，人在群里根本读不了，
/// 不如给"共 N 条" + 前几条样本。
pub const MAX_ALERTS_IN_MESSAGE: usize = 10;

/// 解析请求体。非法 JSON、非对象（数组/标量）一律当空对象 —— 与 Python 版
/// `request.get_json(silent=True) or {}` + 后续 `isinstance(payload, dict)` 等价：
/// 接收器不能因为对方发了什么就 4xx，那会让 Alertmanager 无限重试。
pub fn parse_payload(body: &[u8]) -> Value {
    match serde_json::from_slice::<Value>(body) {
        Ok(value @ Value::Object(_)) => value,
        _ => Value::Object(Map::new()),
    }
}

/// 按**字节**截断且不切断多字节字符。
///
/// 两个容易错的地方（Python 版注释里记过同样的坑）：
/// ① 按字符截断数的是字符，而下游的 4096/20000 都是**字节**；中文一字 3 字节，
///    按字符截会把消息撑到三倍上限；
/// ② 截断标记本身也占字节，必须从预算里扣掉，否则 `MAX_BODY_BYTES=4000` 会发出
///    4043 字节 —— 名字和行为对不上。
pub fn truncate(text: &str, limit: usize) -> String {
    let encoded = text.as_bytes();
    if encoded.len() <= limit {
        return text.to_string();
    }
    let marker = format!("\n…（已截断，原消息 {} 字节）", encoded.len());
    let budget = limit.saturating_sub(marker.len());
    // 向前退到 char boundary，等价于 Python 的 `decode("utf-8", "ignore")`（丢弃不完整尾字节），
    // 而不是 `from_utf8_lossy` 那样插入 U+FFFD。
    let mut cut = budget.min(encoded.len());
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}{}", &text[..cut], marker)
}

/// 把 Alertmanager payload 压成人能读的几行文本。
///
/// 只取 `labels.alertname`、`annotations.summary`（缺失时退 `description`）、`status`——
/// 其余字段（`startsAt`、`generatorURL`、`fingerprint`）对值班的人没有即时价值，
/// 塞进群里只会把关键信息挤出屏幕。
pub fn summarize(severity: &str, payload: &Value) -> String {
    let alerts: &[Value] = payload.get("alerts").and_then(Value::as_array).map_or(&[], Vec::as_slice);
    let status =
        payload.get("status").map(display).filter(|value| !value.is_empty()).unwrap_or_else(|| "unknown".to_string());

    let total = alerts.len();
    let shown = total.min(MAX_ALERTS_IN_MESSAGE);
    let mut head = format!("[{}] {} 条告警 · {}", severity.to_uppercase(), total, status);
    // "只列了前 N 条"必须写在**头部**：写在尾部会被 truncate 砍掉，于是群里看到 10 条
    // 会以为总共就 10 条 —— 一个只报总数不报警的摘要。
    if total > shown {
        head.push_str(&format!("（仅列前 {shown} 条）"));
    }

    let mut lines = vec![head];
    for alert in alerts.iter().take(shown) {
        if !alert.is_object() {
            continue;
        }
        let name = alert
            .get("labels")
            .and_then(|labels| labels.get("alertname"))
            .map(display)
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "（无 alertname）".to_string());
        let summary = alert
            .get("annotations")
            .and_then(|annotations| {
                annotations
                    .get("summary")
                    .map(display)
                    .filter(|value| !value.is_empty())
                    .or_else(|| annotations.get("description").map(display).filter(|value| !value.is_empty()))
            })
            .unwrap_or_default();
        // Python `" ".join(str(summary).split())`：按任意空白切分并折成单行。
        let one_line = summary.split_whitespace().collect::<Vec<_>>().join(" ");
        if one_line.is_empty() {
            lines.push(format!("- {name}"));
        } else {
            lines.push(format!("- {name}: {one_line}"));
        }
    }

    truncate(&lines.join("\n"), MAX_BODY_BYTES)
}

/// 按 `ALERT_FORWARD_FORMAT` 渲染成下游要的 JSON 结构。
pub fn render(format: Format, severity: &str, payload: &Value) -> Value {
    match format {
        Format::Raw => payload.clone(),
        Format::Dingtalk => json!({
            "msgtype": "text",
            "text": { "content": summarize(severity, payload) },
        }),
        Format::Wecom => {
            // 企微 markdown 支持 `**加粗**`；只把**首行的** `[severity]` 加粗，
            // 不动正文里的方括号（summary 里出现 `[` 时整体替换会把格式搞坏）。
            let text = summarize(severity, payload);
            let (first, rest) = match text.split_once('\n') {
                Some((first, rest)) => (first, Some(rest)),
                None => (text.as_str(), None),
            };
            let bold = first.replace('[', "**[").replacen(']', "]**", 1);
            let content = match rest {
                Some(rest) => format!("{bold}\n{rest}"),
                None => bold,
            };
            json!({ "msgtype": "markdown", "markdown": { "content": content } })
        }
    }
}

/// JSON 值 → 展示字符串。Python 版用的是 `str(...)`；字符串取原文，其余取 JSON 字面量。
/// 唯一已知差异：`str(True)` 是 `True`，这里是 `true` —— 告警 label 全是字符串，
/// 这个差异不会出现在真实 payload 里。
fn display(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(raw: &str) -> Value {
        serde_json::from_str(raw).unwrap()
    }

    #[test]
    fn short_text_is_not_truncated() {
        assert_eq!(truncate("hello", 10), "hello");
        assert_eq!(truncate("", 10), "");
    }

    #[test]
    fn truncation_counts_bytes_and_keeps_marker_inside_the_budget() {
        // 1000 个汉字 = 3000 字节，未超 4000。
        let text = "警".repeat(1000);
        assert_eq!(truncate(&text, MAX_BODY_BYTES), text);

        // 2000 个汉字 = 6000 字节，必须截断，且结果**总字节数**不超过上限。
        let long = "警".repeat(2000);
        let cut = truncate(&long, MAX_BODY_BYTES);
        assert!(cut.len() <= MAX_BODY_BYTES, "截断后 {} > {}", cut.len(), MAX_BODY_BYTES);
        assert!(cut.ends_with("字节）"));
        assert!(cut.starts_with('警'));
    }

    #[test]
    fn truncation_never_splits_a_multibyte_char() {
        // 300 字节全汉字、预算 100 字节：预算里除开截断标记后不是 3 的倍数，
        // 必须退到 char boundary，而不是留半个字符（那会产出非法 UTF-8）。
        let text = "警".repeat(100);
        let limit = 100;
        let cut = truncate(&text, limit);
        assert!(cut.len() <= limit, "截断后 {} > {}", cut.len(), limit);
        assert!(cut.starts_with('警'));
        assert!(cut.ends_with("字节）"), "缺少截断标记: {cut:?}");
        // 标记之前的正文只可能由完整的汉字组成。
        let body = cut.split('\n').next().unwrap_or_default();
        assert_eq!(body.len() % 3, 0, "正文字节数必须是 3 的倍数（整汉字），实际 {body:?}");
    }

    #[test]
    fn summarize_lists_alerts_with_name_and_summary() {
        let value = payload(
            r#"{"version":"4","status":"firing","alerts":[
                 {"labels":{"alertname":"DiskFull"},"annotations":{"summary":"磁盘  只剩\n5%"}},
                 {"labels":{"alertname":"HighLatency"},"annotations":{"description":"p99 > 2s"}},
                 {"labels":{},"annotations":{}}
               ]}"#,
        );
        let text = summarize("critical", &value);
        assert!(text.starts_with("[CRITICAL] 3 条告警 · firing"), "{text}");
        assert!(text.contains("- DiskFull: 磁盘 只剩 5%"), "summary 要折成单行: {text}");
        assert!(text.contains("- HighLatency: p99 > 2s"), "summary 缺失时退 description: {text}");
        assert!(text.contains("- （无 alertname）"), "{text}");
    }

    #[test]
    fn summarize_pins_the_shown_limit_in_the_head() {
        let alerts: Vec<Value> = (0..25)
            .map(|index| json!({"labels": {"alertname": format!("A{index}")}, "annotations": {"summary": "s"}}))
            .collect();
        let value = json!({"status": "firing", "alerts": alerts});
        let text = summarize("warning", &value);
        assert!(text.starts_with("[WARNING] 25 条告警 · firing（仅列前 10 条）"), "{text}");
        assert_eq!(text.matches("\n- ").count(), 10, "只列前 10 条: {text}");
    }

    #[test]
    fn summarize_defaults_status_when_missing() {
        let text = summarize("default", &json!({"alerts": []}));
        assert_eq!(text, "[DEFAULT] 0 条告警 · unknown");
    }

    #[test]
    fn raw_render_passes_the_payload_through() {
        let value = payload(r#"{"status":"firing","alerts":[]}"#);
        assert_eq!(render(Format::Raw, "default", &value), value);
    }

    #[test]
    fn dingtalk_render_wraps_text_msgtype() {
        let value =
            payload(r#"{"status":"firing","alerts":[{"labels":{"alertname":"A"},"annotations":{"summary":"s"}}]}"#);
        let rendered = render(Format::Dingtalk, "critical", &value);
        assert_eq!(rendered["msgtype"], json!("text"));
        assert_eq!(rendered["text"]["content"], json!("[CRITICAL] 1 条告警 · firing\n- A: s"));
    }

    #[test]
    fn wecom_render_bolds_only_the_first_line_and_keeps_later_brackets_intact() {
        let value = payload(
            r#"{"status":"firing","alerts":[
                 {"labels":{"alertname":"A"},"annotations":{"summary":"[skip] 保持原样"}}
               ]}"#,
        );
        let rendered = render(Format::Wecom, "warning", &value);
        assert_eq!(rendered["msgtype"], json!("markdown"));
        let content = rendered["markdown"]["content"].as_str().unwrap();
        assert!(content.starts_with("**[WARNING]**"), "{content}");
        assert!(content.contains("- A: [skip] 保持原样"), "正文方括号不能被加粗逻辑吃掉: {content}");
    }

    #[test]
    fn malformed_body_becomes_an_empty_object() {
        assert_eq!(parse_payload(b"not json"), json!({}));
        assert_eq!(parse_payload(b"[1,2,3]"), json!({}));
        assert_eq!(parse_payload(b""), json!({}));
        assert_eq!(parse_payload(br#"{"status":"firing"}"#), json!({"status":"firing"}));
    }
}
