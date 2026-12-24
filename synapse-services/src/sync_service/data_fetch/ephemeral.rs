use serde_json::json;

use super::SyncService;

impl SyncService {
    /// See [`aggregate_ephemeral_events`].
    pub(crate) fn aggregate_ephemeral_events(events: Vec<serde_json::Value>) -> Vec<serde_json::Value> {
        let events_len = events.len();
        let mut receipt_content = serde_json::Map::new();
        let mut typing_events: Vec<serde_json::Value> = Vec::with_capacity(8);
        // BUS-08: `m.typing` 的语义是「当前完整集合」，客户端按整份替换处理。
        // 旧实现按行下发多条单元素事件，客户端最终只剩最后一条。这里把同一房间
        // 的多行合并成一份并集，保证即使库里残留多行也只会下发一个完整集合。
        let mut typing_user_ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let mut has_typing = false;

        for event in events {
            let event_type = event.get("type").and_then(|v| v.as_str()).unwrap_or("");
            match event_type {
                "m.receipt" => {
                    if let Some(content) = event.get("content").and_then(|v| v.as_object()) {
                        for (event_id, receipt_data) in content {
                            let entry = receipt_content
                                .entry(event_id.clone())
                                .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
                            if let Some(entry_obj) = entry.as_object_mut() {
                                if let Some(data_obj) = receipt_data.as_object() {
                                    for (receipt_type, user_data) in data_obj {
                                        entry_obj.insert(receipt_type.clone(), user_data.clone());
                                    }
                                }
                            }
                        }
                    }
                }
                "m.typing" => {
                    has_typing = true;
                    if let Some(ids) = event.pointer("/content/user_ids").and_then(|v| v.as_array()) {
                        for id in ids.iter().filter_map(|v| v.as_str()) {
                            typing_user_ids.insert(id.to_string());
                        }
                    }
                }
                _ => {
                    typing_events.push(event);
                }
            }
        }

        let mut result: Vec<serde_json::Value> = Vec::with_capacity(events_len.min(64));

        if !receipt_content.is_empty() {
            result.push(json!({
                "type": "m.receipt",
                "content": serde_json::Value::Object(receipt_content)
            }));
        }

        if has_typing {
            result.push(json!({
                "type": "m.typing",
                "content": { "user_ids": typing_user_ids.into_iter().collect::<Vec<String>>() }
            }));
        }

        result.extend(typing_events);
        result
    }
}
