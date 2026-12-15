# 索引治理文档

> **2026-09-17（DB review §1）**：本表原本还列有 28 个**与 PK/UNIQUE 约束完全重复**的
> 索引（同一 (表, 列集, 唯一性, 方法, 谓词)），它们是折叠历史迁移时被折进两份的产物，
> 只造成写放大，已从 baseline 删除；约束索引仍然提供同样的查找能力。
> 判据与证据见 `docs/audit/DB_REVIEW_2026-09-17.md` §1；防复发守卫见
> `scripts/check_baseline_consolidation.py` 的 `duplicate_indexes()`。

> **2026-12-07（STO-34b 阶段 2）**：`events` 是 `PARTITION BY HASH (event_id)` 的 16 分区表。
> 下表中所有 `events` 索引都是**父表索引**，PG 会自动在每个子分区上建同名索引
> （`events_p0_<idx>` … `events_p15_<idx>`），维护时不要只改父表而漏掉子分区。
> ⚠️ 分区表不支持 `CREATE INDEX CONCURRENTLY`，因此 `idx_events_sync_covering` /
> `idx_events_friend_list` 在基线里是普通 `CREATE INDEX`（新库空表，无需并发建）；
> 存量库由 `scripts/migration/partition_events.sql` 转换，转换期间持有 `ACCESS EXCLUSIVE` 锁。

> 版本: v1.4.0
> 更新日期: 2026-10-06
> 数据源: `migrations/00000000_unified_schema_v12.sql`（唯一真相源；
> 原 `20260904*_schema_p*.sql` 审计迁移已删除，其对象已**全部**折入 baseline 尾部
> 的"完整性约束与性能索引折入块"）

> **覆盖率说明**：下面的数字由 `scripts/ci/check_doc_metrics.py` 从**基线 SQL 与本文档人工表
> 现算**，不是手抄。手改块里的数字必红（审计 PERF-12 / DOC-07 的修法：不允许再出现
> 一个"看起来权威、其实是过期读数"的计数）。
>
> 计数口径与
> `tests/unit/migration_consistency_tests.rs::baseline_declares_each_object_exactly_once`
> **逐字一致**：跳过整行 `--` 注释，只认
> `CREATE [UNIQUE] INDEX [CONCURRENTLY] IF NOT EXISTS` 四种前缀。两处口径一旦分叉，
> 就会出现两个互相矛盾的"权威数字"——`351 / 349 / 347 / 342` 这串读数就是这么来的。
>
> 守卫见 `tests/unit/migration_consistency_tests.rs::baseline_declares_each_object_exactly_once`
> （重名即红）。

<!-- doc-metrics:start -->
<!-- 本块由 scripts/ci/check_doc_metrics.py --print 生成；手改必红。 -->

BASELINE_INDEXES=379
INDEXES_DOC_ROWS=144

<!-- doc-metrics:end -->

> `BASELINE_INDEXES` 是基线 SQL 里的索引**定义数**；`INDEXES_DOC_ROWS` 是下面两张人工表
> 去重后登记的索引名数——**少的那部分不是遗漏**：人工表只登记核心查询路径，并附上
> "为什么需要这个索引"的原因，而 SQL 里的用途无法从 DDL 反推。两个数字都要留，但只有
> 前者能由 SQL 生成，后者只能由人写；因此它们分别受"实测一致"和"表格行数自洽"两条判据约束。
>
> **沿革（纯历史，一律以上面的块为准）**：`351`（裸 `grep -c "CREATE INDEX"`，把注释行
> 也算进去，与守卫口径不同）、`349`、`347`、`342`、`350/350`、`358`、`351/141` 均系历次
> 手抄或换口径的读数。2026-10-23 起本文件不再手写当前值。
>
> **2026-10-06（PERF-02）**：新增复合索引 `idx_events_type_origin_ts`
> （`events(event_type, origin_server_ts DESC)`），服务 `get_daily_message_count`
> 的「事件类型等值 + 时间范围」谓词。
> 完整索引清单请直接查看 `00000000_unified_schema_v12.sql` 中的 `CREATE INDEX`
> 语句，或在数据库中执行 `SELECT indexname FROM pg_indexes WHERE schemaname = 'public'`。
>
> **2026-09-25（U-3）复核**：本行的计数在 2026-09-18 记为 358，但此后 baseline 删除了
> `search_index` 的 4 条索引与 E2EE 设备验证模块的 6 条索引（`793304d36eee7917` 前后两批），
> 该值**未同步**。本轮 U-3 新增 `idx_media_metadata_content_hash` 时按上面的命令重算：
> HEAD 为 **349/349**，加一条后 **350/350**（均为当时读数，现已过期，见上）。
>
> **2026-09-18 事实核对（Task 5）**：本文档原先的"369 条 / 369 个不同名"与"97 个"
> 均为**过期读数**，已按实测更正为上列数字。核对方法（可复现）：
> 把 baseline 应用进克隆 schema，再把本文档表格中的索引名与该 schema 的
> `pg_indexes` 做差集，**逐条**以目录为准修正。本次修正了 **11 个本文档有、
> 目录无**的索引名（原表把"不存在的索引"当成在建对象记录），清单与依据见
> `docs/audit/DB_REVIEW_2026-09-17.md` §14.4。判据：文档中的每个索引名都必须在
> `pg_indexes` 里存在；被 baseline 主动删除的（如 v11-10 块删掉的 `uq_*`）
> 必须标注为"已删除"，不得继续以"在建索引"出现。
>
> 复现"342/342"的命令（先剥掉 `--` 注释行，再匹配
> `CREATE\s+(UNIQUE\s+)?INDEX\s+(CONCURRENTLY\s+)?IF\s+NOT\s+EXISTS\s+<name>`）：
> ```bash
> python3 -c "
> import re
> L=[l for l in open('migrations/00000000_unified_schema_v12.sql') if not l.strip().startswith('--')]
> n=re.findall(r'CREATE\s+(?:UNIQUE\s+)?INDEX\s+(?:CONCURRENTLY\s+)?IF\s+NOT\s+EXISTS\s+([A-Za-z0-9_]+)','\n'.join(L),re.I)
> print(len(n), len(set(n)))"   # → 342 342
> ```
> （2026-10-06 重测：当前 baseline 中该 `CREATE INDEX` 模式无论是否剥除注释行，
> 结果均为 342/342——旧注记"裸用 `grep -c` 会多算 1 行注释续行"已不再成立。）

---

## 一、Partial Index 列表

Partial Index（部分索引）通过 `WHERE` 子句仅索引满足条件的行，可显著减少索引体积并提升特定查询性能。

| 表名 | 索引名 | 索引字段 | WHERE 条件 | 用途说明 |
|------|--------|----------|------------|----------|
| users | idx_users_locked | locked_until | locked_until IS NOT NULL | 查找被锁定的用户 |
| users | idx_users_displayname_trgm | displayname (GIN) | — | displayname 模糊搜索（trigram，v11 替换原 v10 的 name 字段） |
| users | ~~idx_users_name_trgm~~ | ~~name (GIN)~~ | ~~v10 era~~ | **已废弃**：v11 中 `users.name` 字段已移除，改用 `displayname` |
| access_tokens | idx_access_tokens_valid | is_revoked | is_revoked = FALSE | 查找有效的 access token |
| access_tokens | idx_access_tokens_user_revoked | user_id, is_revoked | is_revoked = FALSE | 按用户查找有效 token |
| access_tokens | idx_access_tokens_device_id | device_id | device_id IS NOT NULL | 按设备查找 token（排除空设备） |
| access_tokens | idx_access_tokens_expires | expires_at | is_revoked = FALSE | 查找未撤销且有过期时间的 token |
| refresh_tokens | idx_refresh_tokens_revoked | is_revoked | is_revoked = FALSE | 查找有效的 refresh token |
| refresh_tokens | idx_refresh_tokens_device_id | device_id | device_id IS NOT NULL | 按设备查找 refresh token |
| token_blacklist | idx_token_blacklist_user_id | user_id | user_id IS NOT NULL | 按用户查找黑名单 token |
| rooms | idx_rooms_creator | creator | creator IS NOT NULL | 按创建者查找房间 |
| rooms | idx_rooms_is_public | is_public | is_public = TRUE | 查找公开房间 |
| rooms | idx_rooms_last_activity | last_activity_ts DESC | last_activity_ts IS NOT NULL | 按最近活跃时间排序房间 |
| room_memberships | idx_room_memberships_joined | user_id, room_id | membership = 'join' | 查找已加入的成员关系 |
| events | idx_events_not_redacted | room_id, origin_server_ts DESC | is_redacted = FALSE | 查找未删除事件（按房间+时间） |
| events | idx_events_type_state | room_id, event_type, state_key | event_type LIKE 'm.room.%' | 查找房间状态事件 |
| events | idx_events_room_stream_ordering_not_redacted | room_id, stream_ordering DESC | is_redacted = FALSE | 按流序号查找未删除事件 |
| events | idx_events_friend_room | sender, room_id, origin_server_ts DESC | event_type = 'm.room.create' AND content->>'type' = 'm.friends' | 查找好友房间创建事件 |
| events | idx_events_friend_list | room_id, state_key, origin_server_ts DESC | event_type = 'm.friends.list' | 查找好友列表事件（W5 分片：含 legacy `''` 与 `A`..`Z`/`#` 各 shard） |
| events | idx_events_media_id | SPLIT_PART(SUBSTRING(content->>'url' FROM 7), '/', 2) | event_type IN ('m.room.message', 'm.sticker') | SEC-06/MSC3916：按 mxc 媒体 id 反查房间归属（表达式须与 `MediaRoomAccessStorage::lookup` 逐字一致） |
| room_summaries | idx_room_summaries_space | is_space | is_space = TRUE | 查找 Space 类型的房间摘要 |
| room_directory | idx_room_directory_public | is_public | is_public = TRUE | 查找公开房间目录 |
| ~~room_invites~~ | ~~uq_room_invites_invite_code~~ | ~~invite_code (UNIQUE)~~ | — | **已删除**：baseline 的 v11-10 去重块（`DO $$` 循环删除非约束 `uq_*`）在建后即删；目录中不存在 |
| room_retention_policies | idx_room_retention_policies_server_default | is_server_default | is_server_default = TRUE | 查找服务器默认保留策略 |
| device_keys | idx_device_keys_fallback | user_id, device_id | is_fallback = TRUE | 查找回退设备密钥 |
| olm_sessions | idx_olm_sessions_expires | expires_at | expires_at IS NOT NULL | 查找有过期时间的 Olm 会话 |
| e2ee_key_requests | idx_e2ee_key_requests_pending | is_fulfilled | is_fulfilled = FALSE | 查找未完成的密钥请求 |
| one_time_keys | idx_one_time_keys_used | is_used | is_used = FALSE | 查找未使用的 OTK |
| dehydrated_devices | idx_dehydrated_devices_expires | expires_at | expires_at IS NOT NULL | 查找有过期时间的脱水设备 |
| user_media_quota | idx_user_media_quota_used | used_bytes DESC | used_bytes > 0 | 查找有使用量的媒体配额 |
| media_quota_config | idx_media_quota_config_enabled | is_enabled | is_enabled = TRUE | 查找启用的配额配置 |
| media_quota_alerts | idx_media_quota_alerts_user | user_id | is_read = FALSE | 查找未读的配额告警 |
| media_quota_alerts | idx_media_quota_alerts_is_read | is_read | is_read = FALSE | 查找未读告警 |
| upload_progress | idx_upload_progress_user_created_active | user_id, created_ts DESC | status <> 'finalized' | 查找进行中的上传任务 |
| push_device | idx_push_device_user_enabled | user_id | is_enabled = TRUE | 查找启用的推送设备 |
| pushers | idx_pushers_enabled | is_enabled | is_enabled = TRUE | 查找启用的推送器 |
| spaces | idx_spaces_public | is_public | is_public = TRUE | 查找公开 Space |
| spaces | idx_spaces_parent | parent_space_id | parent_space_id IS NOT NULL | 查找有父级 Space 的条目 |
| federation_blacklist_rule | idx_federation_blacklist_rule_enabled | is_enabled | is_enabled = TRUE | 查找启用的联邦黑名单规则 |
| federation_queue | idx_federation_queue_pending | destination, created_ts | status = 'pending' | 查找待发送的联邦消息 |
| federation_queue | idx_federation_queue_retry | destination, next_retry_ts | next_retry_ts IS NOT NULL AND status = 'retry' | 查找需重试的联邦消息（P3 审计新增，`20260904030000`） |
| threepid_validation_session | idx_threepid_session_expires | expires_at | is_validated = FALSE | 查找未验证且有过期时间的会话 |
| background_updates | idx_background_updates_running | is_running | is_running = TRUE | 查找正在运行的后台更新 |
| background_updates | idx_background_updates_running_job | job_name, started_ts | status = 'running' | 查找运行中的后台任务 |
| background_updates | idx_background_updates_pending | status, job_type, created_ts | status IN ('pending', 'scheduled') | 查找待处理的后台更新 |
| workers | idx_workers_heartbeat | last_heartbeat_ts | last_heartbeat_ts IS NOT NULL | 查找有心跳的 Worker |
| burn_after_read_pending | idx_burn_pending_delete_ts | delete_ts | is_processed = FALSE | 查找未处理的阅后即焚删除任务 |
| burn_after_read_pending | idx_burn_pending_dead_letter_id | id | is_processed = FALSE AND is_dead_letter = TRUE | 死信分页按 id 升序翻页（R2 审计新增） |
| megolm_session_keys | idx_megolm_session_keys_expiry | expires_at | expires_at IS NOT NULL | 查找有过期时间的 Megolm 会话密钥 |
| feature_flags | idx_feature_flags_expires_at | expires_at | expires_at IS NOT NULL | 查找有过期时间的特性标志 |
| refresh_token_families | idx_refresh_token_families_device | device_id | device_id IS NOT NULL | 按设备查找 token 族 |
| registration_tokens | idx_registration_tokens_expires | expires_at | expires_at IS NOT NULL | 查找有过期时间的注册令牌 |
| registration_tokens | idx_registration_tokens_enabled | is_enabled | is_enabled = TRUE | 查找启用的注册令牌 |
| registration_token_batches | idx_registration_token_batches_enabled_created | created_ts DESC | is_enabled = TRUE | 查找启用的令牌批次 |
| application_services | idx_application_services_enabled | is_enabled | is_enabled = TRUE | 查找启用的应用服务 |
| application_service_transactions | idx_application_service_transactions_processed | is_processed | is_processed = FALSE | 查找未处理的应用服务事务 |
| presence | idx_presence_last_active_ts | last_active_ts | last_active_ts IS NOT NULL | 查找有活跃时间的在线状态 |
| rendezvous_session | idx_rendezvous_session_expires | expires_at | expires_at IS NOT NULL | 查找有过期时间的 Rendezvous 会话（原表名误写为 `rendezvous_sessions`，该表不存在） |
| qr_login_transactions | idx_qr_login_transactions_expires | expires_at | expires_at IS NOT NULL | 查找有过期时间的二维码登录码（原表名误写为 `qr_login_codes`，该表不存在） |
| rooms_summaries_mv | idx_rooms_summaries_mv_public_activity | is_public, joined_members DESC, last_activity_ts DESC | is_public = TRUE | 物化视图：公开房间排序 |
| event_self_destruct | idx_event_self_destruct_due | expiry_ts | is_done = FALSE AND vanished_ts IS NULL | 取到期自毁事件（IMP-01 sweeper 热路径：`expiry_ts <= now AND next_retry_ts <= now ORDER BY expiry_ts, event_id LIMIT n`） |
| event_self_destruct | idx_event_self_destruct_vanished | vanished_ts | is_done = FALSE AND vanished_ts IS NOT NULL | 列出"到期前就被 retention/purge 删掉"的自毁事件（#20493 现象，运维排查） |
| event_archive_manifests | idx_event_archive_manifests_status | status, started_ts | — | ARCH-04 冷归档：按状态取待续跑/待删除 manifest（`pending_manifests` 热路径） |
| event_archive_manifests | idx_event_archive_manifests_room | room_id, cutoff_ts DESC | — | ARCH-04 冷归档：按房间回溯历史批量 manifest |
| event_archive_manifests | uq_event_archive_manifests_active_room | room_id | status IN ('exporting', 'exported', 'deleting') | ARCH-04 冷归档：同一房间同时只允许一个未完成 manifest（部分唯一索引，防并发重复导出/删除） |
| ~~key_rotation_pending~~ | ~~idx_key_rotation_pending_unprocessed~~ | — | — | **不存在**：baseline 中无此索引，全部 Rust 源码里也无创建处；`key_rotation_pending` 只有 `key_rotation_pending_pkey(room_id, triggered_by_user_id)` 与 `idx_key_rotation_pending_room(room_id)` |

---

## 二、复合索引列表

复合索引（多字段索引）用于优化多条件查询，字段顺序按查询频率和选择性排列。

| 表名 | 索引名 | 索引字段 | 是否唯一 | 用途说明 |
|------|--------|----------|----------|----------|
| matrixrtc_sessions | idx_matrixrtc_sessions_room_session | room_id, session_id | UNIQUE | MatrixRTC 会话唯一标识 |
| matrixrtc_memberships | idx_matrixrtc_memberships_room_session_user_device | room_id, session_id, user_id, device_id | UNIQUE | MatrixRTC 成员唯一标识 |
| matrixrtc_encryption_keys | idx_matrixrtc_encryption_keys_room_session_idx | room_id, session_id, key_index | UNIQUE | MatrixRTC 加密密钥唯一标识 |
| access_tokens | idx_access_tokens_user_id | user_id | 否 | 按用户查找 access token |
| access_tokens | idx_access_tokens_user_revoked | user_id, is_revoked | 否 | 按用户和撤销状态查找 token（Partial） |
| refresh_tokens | idx_refresh_tokens_user_id | user_id | 否 | 按用户查找 refresh token |
| room_memberships | idx_room_memberships_user_membership | user_id, membership | 否 | 按用户和成员状态查询 |
| room_memberships | idx_room_memberships_user_status | user_id, membership, joined_ts DESC | 否 | 按用户状态和时间查询成员 |
| room_memberships | idx_room_memberships_room_status | room_id, membership | 否 | 按房间和状态查询成员 |
| room_memberships | idx_memberships_user_room | user_id, room_id | 否 | 按用户和房间查询成员 |
| room_memberships | idx_room_memberships_user_updated | user_id, updated_ts DESC, room_id | 否 | `/sync` 同步房间分页（PRF-03，按最近活跃排序取前 N） |
| room_memberships | idx_room_memberships_joined | user_id, room_id | 否 | 查找已加入的成员（Partial） |
| events | idx_events_room_time | room_id, origin_server_ts DESC | 否 | 按房间和时间范围查询事件 |
| events | idx_events_room_unread | room_id, origin_server_ts | 是 | 未读/高亮计数范围聚合（PRF-04，`WHERE soft_failed = FALSE AND state_key IS NULL`） |
| events | idx_events_sender_type | sender, event_type | 否 | 按发送者和事件类型查询 |
| events | idx_events_sender_time | sender, origin_server_ts DESC | 否 | 按发送者和时间查询事件 |
| events | idx_events_room_stream_ordering | room_id, stream_ordering DESC | 否 | 按房间和流序号查询事件 |
| events | idx_events_sync_covering | room_id, stream_ordering DESC INCLUDE (event_id, sender, event_type, origin_server_ts) | 否 | 覆盖索引：同步查询优化（**不含 `content`**，见 §3.4 BE-12） |
| events | idx_events_not_redacted | room_id, origin_server_ts DESC | 否 | 未删除事件查询（Partial） |
| events | idx_events_type_state | room_id, event_type, state_key | 否 | 房间状态事件查询（Partial） |
| events | idx_events_type_origin_ts | event_type, origin_server_ts DESC | 否 | 按事件类型+时间范围查询（get_daily_message_count，PERF-02） |
| events | idx_events_room_stream_ordering_not_redacted | room_id, stream_ordering DESC | 否 | 未删除事件流序号查询（Partial） |
| events | idx_events_friend_room | sender, room_id, origin_server_ts DESC | 否 | 好友房间事件查询（Partial） |
| events | idx_events_friend_list | room_id, state_key, origin_server_ts DESC | 否 | 好友列表事件查询（Partial，W5 分片） |
| events | idx_events_prev_events_gin | prev_events（GIN `jsonb_path_ops`） | 否 | 反向 DAG 查询：`prev_events @> jsonb_build_array(event_id)`（STO-34a，取代 `event_edges`） |
| events | idx_events_media_id | SPLIT_PART(SUBSTRING(content->>'url' FROM 7), '/', 2) | 是 | 按 mxc 媒体 id 反查房间归属（SEC-06/MSC3916，Partial：仅消息/贴纸事件） |
| event_relations | idx_event_relations_unique | event_id, relation_type, sender | UNIQUE | 事件关系唯一约束 |
| event_relations | idx_event_relations_room_event | room_id, relates_to_event_id, relation_type | 否 | 按房间和关联事件查询关系 |
| event_relations | idx_event_relations_sender | sender, relation_type | 否 | 按发送者和关系类型查询 |
| event_relations | idx_event_relations_origin_ts | room_id, origin_server_ts DESC | 否 | 按房间和时间查询关系 |
| room_summary_members | idx_room_summary_members_user_membership_room | user_id, membership, room_id | 否 | 按用户成员状态查询摘要 |
| room_summary_members | idx_room_summary_members_room_membership_hero_active | room_id, membership, is_hero DESC, last_active_ts DESC | 否 | 按房间和活跃状态查询摘要成员 |
| room_summary_members | idx_room_summary_members_room_hero_user | room_id, is_hero DESC, user_id | 否 | 按房间和 Hero 用户查询 |
| room_summary_update_queue | idx_room_summary_update_queue_status_priority_created | status, priority DESC, created_ts ASC | 否 | 按状态和优先级处理更新队列 |
| room_sticky_events | idx_room_sticky_events_user_sticky | user_id, is_sticky, room_id | 否 | 按用户和置顶状态查询事件 |
| device_keys | idx_device_keys_user_device | user_id, device_id | 否 | 按用户和设备查找密钥 |
| device_signatures | idx_device_signatures_user_device | user_id, device_id | 否 | 设备签名按用户+设备查（P1 审计新增） |
| device_signatures | idx_device_signatures_target | target_user_id, target_device_id | 否 | 设备签名按目标用户+设备查（P1 审计新增） |
| key_signatures | idx_key_signatures_target | target_user_id, target_key_id | 否 | 按目标用户和密钥 ID 查询签名 |
| key_rotation_log | idx_key_rotation_log_user_rotated | user_id, rotated_at DESC | 否 | 按用户和轮换时间查询日志 |
| olm_sessions | idx_olm_sessions_user_device | user_id, device_id | 否 | 按用户和设备查找 Olm 会话 |
| one_time_keys | idx_one_time_keys_user_device | user_id, device_id | 否 | 按用户和设备查找 OTK |
| e2ee_audit_log | idx_e2ee_audit_log_user_created | user_id, created_ts DESC | 否 | 按用户和时间查询审计日志 |
| e2ee_stored_secrets | idx_e2ee_stored_secrets_user_name | user_id, secret_name | UNIQUE | 存储密钥唯一约束 |
| voice_usage_stats | idx_voice_usage_stats_user | user_id, created_ts DESC | 否 | 按用户和时间查询语音统计 |
| voice_usage_stats | idx_voice_usage_stats_room | room_id, created_ts DESC | 否 | 按房间和时间查询语音统计 |
| space_events | idx_space_events_space_type_ts | space_id, event_type, origin_server_ts DESC | 否 | 按 Space、类型和时间查询事件 |
| space_events | idx_space_events_space_ts | space_id, origin_server_ts DESC | 否 | 按 Space 和时间查询事件 |
| federation_queue | idx_federation_queue_dest_status | destination, status, created_ts | 否 | 按目标和状态查询联邦队列 |
| federation_queue | idx_federation_queue_pending | destination, created_ts | 否 | 待发送联邦消息查询（Partial） |
| background_updates | idx_background_updates_running_job | job_name, started_ts | 否 | 运行中任务查询（Partial） |
| background_updates | idx_background_updates_pending | status, job_type, created_ts | 否 | 待处理任务查询（Partial） |
| background_update_history | idx_background_update_history_job_start | job_name, execution_start_ts DESC | 否 | 按任务名和执行时间查询历史 |
| worker_task_assignments | idx_worker_task_assignments_status_priority_created | status, priority DESC, created_ts ASC | 否 | 按状态和优先级查询任务分配 |
| worker_task_assignments | idx_worker_task_assignments_worker_status | assigned_worker_id, status | 否 | 按 Worker 和状态查询任务 |
| modules | idx_modules_type_enabled_priority | module_type, is_enabled, priority | 否 | 按类型和启用状态查询模块 |
| module_execution_logs | idx_module_execution_logs_module_name_executed | module_name, executed_ts DESC | 否 | 按模块名和执行时间查询日志 |
| spam_check_results | idx_spam_results_sender_checked | sender, checked_ts DESC | 否 | 按发送者和检查时间查询 |
| third_party_rule_results | idx_third_party_results_event_checked | event_id, checked_ts DESC | 否 | 按事件和检查时间查询 |
| media_callbacks | idx_media_callbacks_type_enabled | callback_type, is_enabled | 否 | 按回调和启用状态查询 |
| media_metadata | idx_media_metadata_content_hash | content_hash | 否 | 按内容 SHA-256 反查已隔离媒体（hash 级自动隔离，U-3） |
| audit_events | idx_audit_events_actor_created | actor_id, created_ts DESC | 否 | 按操作者和时间查询审计 |
| audit_events | idx_audit_events_resource_created | resource_type, resource_id, created_ts DESC | 否 | 按资源和时间查询审计 |
| audit_events | idx_audit_events_request_created | request_id, created_ts DESC | 否 | 按请求 ID 和时间查询审计 |
| feature_flags | idx_feature_flags_scope_status | target_scope, status, updated_ts DESC | 否 | 按范围和状态查询特性标志 |
| friend_requests | idx_friend_requests_receiver_status | receiver_id, status, created_ts DESC | 否 | 按接收者和状态查询好友请求 |
| friend_requests | idx_friend_requests_sender_status | sender_id, status, created_ts DESC | 否 | 按发送者和状态查询好友请求 |
| sliding_sync_lists | idx_sliding_sync_lists_unique | user_id, device_id, COALESCE(conn_id, ''), list_key | UNIQUE | Sliding Sync 列表唯一约束 |
| sliding_sync_lists | idx_sliding_sync_lists_user_device | user_id, device_id | 否 | 按用户和设备查询同步列表 |
| sliding_sync_tokens | idx_sliding_sync_tokens_token | token | UNIQUE | B9: 每轮同步插入新行，唯一键落在 token |
| sliding_sync_tokens | idx_sliding_sync_tokens_user | user_id, device_id | 否 | 按用户和设备查询同步 Token |
| sliding_sync_tokens | idx_sliding_sync_tokens_conn_pos | user_id, device_id, conn_id, pos DESC | 否 | B9 续传窗口：连接内按 pos 命中与裁剪 |
| sliding_sync_rooms | idx_sliding_sync_rooms_unique | user_id, device_id, room_id, COALESCE(conn_id, '') | UNIQUE | Sliding Sync 房间唯一约束 |
| sliding_sync_rooms | idx_sliding_sync_rooms_user_device | user_id, device_id | 否 | 按用户和设备查询同步房间 |
| to_device_messages | idx_to_device_ordered | recipient_user_id, recipient_device_id, stream_id | 否 | 按收件人+设备有序取消息；文档旧名 `idx_to_device_recipient` / `idx_to_device_stream` 在 baseline 中从未存在（baseline 注释已于 Task 5 commit `d77d1fcf` 更正，见 DB_REVIEW §14.5） |
| room_account_data | uq_room_account_data_user_room_type | user_id, room_id, data_type | UNIQUE | 按用户+房间查询账户数据（原文档名 `idx_room_account_data_user_room` 不存在） |
| read_markers | idx_read_markers_room_user | room_id, user_id | 否 | 按房间+用户查询已读标记（原文档名 `idx_read_markers_user_room` 不存在；唯一性由 `uq_read_markers_room_user_type` 提供） |
| lazy_loaded_members | pk_lazy_loaded_members | user_id, device_id, room_id, member_user_id | UNIQUE | 懒加载成员主键（原文档名 `idx_lazy_loaded_members_user_room` 不存在） |
| thread_subscriptions | uq_thread_subscriptions | room_id, thread_id, user_id | UNIQUE | 按房间+线程查询订阅（原文档名 `idx_thread_subscriptions_room_thread` 不存在） |
| thread_read_receipts | idx_thread_read_receipts_user_room | user_id, room_id | 否 | 按用户和房间查询线程已读回执 |
| quarantined_media_changes | idx_quarantined_media_changes_media | media_id, server_name | 否 | 按媒体和服务器查询隔离变更 |
| rooms_summaries_mv | idx_rooms_summaries_mv_creator | creator, created_ts DESC | 否 | 物化视图：按创建者查询 |
| rooms_summaries_mv | idx_rooms_summaries_mv_members | joined_members DESC, last_activity_ts DESC | 否 | 物化视图：按成员数排序 |
| public_room_directory | idx_public_room_directory_members | joined_members DESC, last_event_ts DESC | 否 | 物化视图：公开房间按成员排序 |

> **2026-09-18 核对：`docs/audit/DB_REVIEW_2026-09-17.md` §2 所列 8 个"前缀冗余"索引的当前状态。**
> 逐条查 `pg_indexes`（克隆 schema）后确认：**8 个全部仍在 baseline 中**（即 §2 的删除建议
> 一条都**未执行**）。逐条判定如下，"短索引 ⊂ 长索引"的结论与目录一致，但**不能据此直接删**：
>
> | 短索引 | 长索引（同表） | 目录状态 | 判定 |
> |---|---|---|---|
> | `key_signatures.idx_key_signatures_target` | `uq_key_signatures_signature` | 均在 | 严格前缀，**未被实测证明"无人使用"** |
> | `space_hierarchy.idx_space_hierarchy_space` | `uq_space_hierarchy` | 均在 | 严格前缀，同上 |
> | ~~`push_devices.idx_push_devices_user`~~ | ~~`uq_push_devices_user_device_pushkey`~~ | **已删除** | 死表清理：复数表 `push_devices` 无任何代码引用（代码实际使用单数表 `push_device`），表与索引已从 baseline 移除 |
> | ~~`device_lists_outbound_pokes.idx_device_lists_outbound_pokes_user`~~ | ~~`pk_device_lists_outbound_pokes`~~ | **已删除** | 该表同样已不在 baseline（上表"均在"是陈旧记录）。2026-10-15 实测：**老库仍残留**该表及其 3 个索引 ⇒ 见下方"死表清理"注 |
>
> **2026-10-15 死表清理（方案 B5.3）**：上表的"已从 baseline 移除"只对**新库**成立 ——
> 基线此前是 **create-only + `IF NOT EXISTS`**（`DROP TABLE` 计数 = 0），所以**老库永久残留**。
> 实测残留 4 张（`device_lists_outbound_pokes` / `room_state_events` / `leak_alerts` / `push_devices`，
> 均 0 行、代码侧零引用），现已：
> ① 逐表 `pg_dump -t` 存证（仓库外 `…/hu_ts/backups/pre-drop-evidence-2026-10-15/`）；
> ② 在 baseline 末尾新增幂等 `DROP TABLE IF EXISTS` 段（对全新库是 no-op）；
> ③ 在 dev 库执行并复核 —— 孤儿对象从 4 表/7 索引/5 约束归 **0**。
> 复核工具：`scripts/report_orphan_db_objects.py`（只读）。
> | `device_keys.idx_device_keys_fallback` | `uq_device_keys_user_device_key` | 均在 | **§2 分类有误**：前者是**部分索引** `WHERE is_fallback AND NOT fallback_used`，谓词选择性与体积收益真实存在，**不是**长索引的严格前缀（本文件 §1 已把它记为有意的部分索引） |
> | `room_memberships.idx_room_memberships_user_membership` | `idx_room_memberships_user_status` | 均在 | **不可删**：`synapse-storage/src/schema_health_check.rs` 的 `REQUIRED_INDEXES` 把它列为必需索引，删除会让启动健康检查持续报缺失 |
> | ~~`sliding_sync_tokens.idx_sliding_sync_tokens_user`~~ | ~~`idx_sliding_sync_tokens_unique`~~ | **不再成立** | B9：唯一键已从 `(user_id, device_id, COALESCE(conn_id,''))` 改为 `token`，二者不再是前缀关系；`idx_sliding_sync_tokens_user` 继续服务按 (user, device) 取最新位点，**保留** |
> | `sliding_sync_lists.idx_sliding_sync_lists_user_device` | `idx_sliding_sync_lists_unique`（含表达式） | 均在 | 同上 |
>
> **本轮不改 baseline 的依据**：删除判据要求"`EXPLAIN` 证明该索引在任何查询形状下不被选中，
> 或被同表另一索引严格支配"，且本轮为**实测驱动**任务。对 `room_memberships` 的实测
> （15 万合成行）显示规划器**确实会选中**短索引/长索引/部分索引中的不同成员
> （见 DB_REVIEW §14.3），删除属"改变计划"而非"消除死对象"，因此不在无真实负载证据时执行。
> 结论：**这 8 个索引保留原样**，删除建议挂起，待有真实查询负载（`pg_stat_user_indexes.idx_scan`）后再定。

---

## 三、索引设计原则

### 3.1 主键索引

- 自动创建，使用 `BIGSERIAL` 或 `TEXT PRIMARY KEY`
- 无需手动创建主键索引

### 3.2 唯一索引

- 用于业务唯一约束字段（如 `token_hash`、`room_alias`、`invite_code`）
- 对可为空的唯一字段，使用 Partial Index 排除 NULL 值：`WHERE column IS NOT NULL`

### 3.3 Partial Index（部分索引）

- **核心原则**：仅索引满足特定条件的行，减少索引体积
- **适用场景**：
  - 布尔字段筛选：`WHERE is_revoked = FALSE`、`WHERE is_enabled = TRUE`
  - 可空字段非空筛选：`WHERE expires_at IS NOT NULL`、`WHERE device_id IS NOT NULL`
  - 状态筛选：`WHERE status = 'pending'`、`WHERE is_processed = FALSE`
  - 特定事件类型：`WHERE event_type = 'm.room.create' AND content->>'type' = 'm.friends'`
- **命名约定**：索引名应体现筛选条件语义，如 `idx_xxx_enabled`、`idx_xxx_pending`

### 3.4 复合索引

- **字段顺序**：按查询频率和选择性排列，高选择性字段在前
- **排序方向**：与查询 `ORDER BY` 方向一致
- **覆盖索引**：对高频查询使用 `INCLUDE` 子句避免回表
  ```sql
  CREATE INDEX idx_events_sync_covering ON events(room_id, stream_ordering DESC)
      INCLUDE (event_id, sender, event_type, origin_server_ts);
  ```
  ⚠️ **`INCLUDE` 只放定长/小字段，绝不放 `content`**（BE-12）：PostgreSQL btree v4
  单个索引元组上限 2704 字节（压缩后），把整份 `content` 放进覆盖索引会让任何
  大事件（好友列表快照、≳2.6KB 正文、加密密文）在 `INSERT` 时直接报
  `index row size ... exceeds btree version 4 maximum 2704`（SQLSTATE 54000），
  整条事件写不进去。覆盖索引省的是回表，不该成为写入前提。

### 3.5 GIN 索引

- 用于全文搜索和 trigram 模糊匹配
- 使用 `jsonb_path_ops` 减少索引体积：`USING GIN (content jsonb_path_ops)`
- 使用 `gin_trgm_ops` 支持模糊搜索：`USING GIN (username gin_trgm_ops)`

### 3.6 必需索引

以下表必须创建复合索引以保证查询性能：

| 表名 | 索引字段 | 说明 |
|------|----------|------|
| presence_subscriptions | (subscriber_id, target_id) | 在线状态订阅查询（主键） |
| events | (room_id, origin_server_ts DESC) | 时间范围查询 |
| room_memberships | (user_id, membership) | 成员状态查询 |
| access_tokens | (user_id, is_revoked) | Token 验证查询 |

---

## 四、索引维护指南

### 4.1 何时添加索引

1. **新查询性能问题**：通过 `EXPLAIN ANALYZE` 确认存在全表扫描或低效查询
2. **新表创建**：在迁移文件中同步创建必要索引
3. **新功能上线**：评估新功能的查询模式，提前创建索引
4. **数据量增长**：当表数据量显著增长导致查询变慢时

### 4.2 添加索引的步骤

1. 在迁移文件中使用 `CREATE INDEX IF NOT EXISTS`
2. 更新本文档，记录索引信息
3. 在测试环境验证索引效果（使用 `EXPLAIN ANALYZE`）
4. 评估对写入性能的影响

### 4.3 何时删除索引

1. **索引未被使用**：通过 `pg_stat_user_indexes` 确认 idx_scan 长期为 0
2. **查询模式变更**：原查询不再使用该索引
3. **重复索引**：新索引完全覆盖旧索引的查询场景
4. **写入性能影响**：索引维护成本超过查询收益

### 4.4 删除索引的步骤

1. 确认索引无查询依赖（检查代码和查询日志）
2. 在迁移文件中使用 `DROP INDEX IF EXISTS`
3. 更新本文档，移除索引记录
4. 在测试环境验证无性能退化

### 4.5 索引健康检查

```sql
-- 查找未使用的索引
SELECT schemaname, relname AS table_name, indexrelname AS index_name,
       idx_scan AS index_scans, idx_tup_read, idx_tup_fetch
FROM pg_stat_user_indexes
WHERE idx_scan = 0
ORDER BY pg_relation_size(indexrelid) DESC;

-- 查找重复索引
SELECT pg_size_pretty(sum(pg_relation_size(idx))::bigint) AS size,
       (array_agg(idx))[1] as idx1, (array_agg(idx))[2] as idx2,
       (array_agg(idx))[3] as idx3, (array_agg(idx))[4] as idx4
FROM (
    SELECT indexrelid::regclass AS idx, indrelid::regclass AS table,
           array_to_string(indkey, ',') AS cols,
           array_to_string(indclass, ',') AS opclasses,
           indpred IS NOT NULL AS is_partial
    FROM pg_index
) sub
GROUP BY table, cols, opclasses, is_partial
HAVING count(*) > 1;

-- 查看索引大小
SELECT indexrelname AS index_name,
       pg_size_pretty(pg_relation_size(indexrelid)) AS index_size
FROM pg_stat_user_indexes
ORDER BY pg_relation_size(indexrelid) DESC
LIMIT 20;
```

### 4.6 索引创建最佳实践

1. **使用 `IF NOT EXISTS`**：避免重复创建导致错误
2. **避免在生产环境直接创建大表索引**：使用 `CONCURRENTLY` 选项
   ```sql
   CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_name ON table_name(column);
   ```
3. **迁移文件中使用安全模板**：
   ```sql
   CREATE INDEX IF NOT EXISTS idx_name ON table_name(column);
   ```
4. **定期审查**：每次版本发布前检查索引使用情况
