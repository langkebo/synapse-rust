# 前端对接说明（2026-12-01）

> 适用范围：本轮后端/SDK 侧 6 项问题的核实结论与前端对接方式。
> 契约正文仍以同目录下的 [friends.md](./friends.md)、[extensions.md](./extensions.md)、[media.md](./media.md)、[sync.md](./sync.md)、[e2ee.md](./e2ee.md) 为准；本文只讲"这轮改了什么、前端要怎么做"。
> 所有错误响应遵循 Matrix 标准格式：`{ "errcode": "M_XXX", "error": "人类可读描述" }`，详见 [errors.md](./errors.md)。

## 0. 结论速览

| # | 问题 | 结论 | 前端动作 |
|---|------|------|----------|
| 1 | P-30 修复未推到 SDK fork | ✅ 已推到 GitHub fork `f39557d14`；Gitee 未同步（token 过期） | 从 GitHub fork 拉取；不要从 Gitee 拉旧提交 |
| 2 | `GET /_matrix/vendor/v1/friends` 返回 400 | ✅ 服务端缺陷，已修 | 可直接调用，无需再滤掉"多余"查询参数；能力探测可保留 |
| 3 | 媒体配额接口缺失 | ❌ 不存在该问题，端点本来就有 | 改用 `quota/check` + `media/config`，去掉「配额信息暂不可用」 |
| 4 | `/voice/upload` 只认 `audio/mpeg`、`duration_ms` 必填 | ✅ MIME 一侧已放宽；`duration_ms` 仍必填（MSC3245） | 直接传 `audio/mp3` 也可以；时长必须给 |
| 5 | 加密房设备信任 / 历史消息无法解密 | ❌ 非服务端缺陷，属 Matrix E2EE 模型 | 前端维护信任库、走 key backup / 设备验证流程 |
| 6 | Sliding Sync 自检端点 | ❌ 不存在专用自检端点 | 读 `/versions` 或 `/capabilities` 的 `unstable_features` |

---

## 1. 好友列表：未知查询参数不再导致 400

### 根因

好友列表的查询参数结构体此前启用了 `deny_unknown_fields`：客户端只要多带一个服务端不认识的参数（例如 `userId=`、时间戳、缓存击穿参数），整个请求就返回 `400 M_BAD_JSON`。这与 Matrix 客户端普遍"忽略未知查询参数"的惯例、以及本仓其它 query 提取器的行为都不一致。

### 现在的行为

`GET /_matrix/vendor/v1/friends` 会**忽略所有未知查询参数**，只校验下表里的已知参数：

| 参数 | 必填 | 说明 |
|------|------|------|
| `limit` | 否 | 1..=200，缺省 50；越界 → `400 M_INVALID_PARAM` |
| `from` | 否 | 上一页返回的 `next_batch` 游标（不透明字符串） |
| `sort_by` | 否 | 缺省 `alphabet` |
| `offset` | 否 | **已废弃**：`offset > 0` 且没给 `from` → `400 M_INVALID_PARAM` |

同样的放宽也应用到了：

- `GET /_matrix/vendor/v1/friends/search`
- `POST /_matrix/vendor/v1/friends/search`（查询参数部分）
- `GET /_matrix/vendor/v1/friends/suggestions`

### 响应字段（`/friends`）

```json
{
  "friends": [
    {
      "user_id": "@alice:example.org",
      "username": "alice",
      "displayname": "Alice",
      "avatar_url": "mxc://example.org/abc",
      "note": null,
      "status": "offline",
      "online": false,
      "presence": "offline",
      "last_active_ts": 1764547200000,
      "last_seen_ts": 1764547200000,
      "added_ts": 1764540000000,
      "sort_letter": "A",
      "dm_room_id": "!abc:example.org",
      "dm_room_active": true,
      "dm_room_state": "joined",
      "dm_room_updated_ts": 1764547200000
    }
  ],
  "total": 1,
  "limit": 50,
  "offset": 0,
  "next_offset": null,
  "next_batch": null,
  "room_id": "!friends:example.org",
  "version": "v1",
  "cached": false,
  "generated_ts": 1764547200000
}
```

### 调用示例

```ts
async function listFriends(baseUrl: string, token: string, cursor?: string) {
  const params = new URLSearchParams({ limit: "50", sort_by: "alphabet" });
  if (cursor) params.set("from", cursor);

  const res = await fetch(`${baseUrl}/_matrix/vendor/v1/friends?${params}`, {
    headers: { Authorization: `Bearer ${token}` },
  });
  if (!res.ok) {
    const err = await res.json(); // { errcode, error }
    throw new Error(`${err.errcode}: ${err.error}`);
  }
  return res.json(); // 见上方响应字段
}

// 曾导致 400 的写法现在也安全（未知参数被忽略）：
// GET /_matrix/vendor/v1/friends?userId=@bob:example.org&foo=bar&limit=10 -> 200
```

### 仍然会 400 的合法情况

- `limit` 不在 `1..=200`（错误信息会带上实际值）
- `offset > 0` 但没有 `from`（旧的 offset 分页已废弃）
- `from` 不是合法游标

---

## 2. 语音上传：MIME 放宽，`duration_ms` 仍必填

### `POST /_matrix/vendor/v1/voice/upload`

`multipart/form-data` 字段：

| 字段 | 必填 | 说明 |
|------|------|------|
| `file` | ✅ | 音频字节；缺失 → `400 M_BAD_JSON` |
| `content_type` | 否 | 缺省时按文件魔数推断，再退回 `audio/ogg` |
| `room_id` | 否 | 给了就必须是房间成员，否则 `403 M_FORBIDDEN` |
| `duration_ms` | ✅ | 正整数（MSC3245 要求语音必须带时长） |
| `waveform` | 否 | 逗号分隔的采样值，例如 `0,12,30,18` |

### `content_type` 的接受规则（本轮修复）

- 大小写不敏感：`Audio/MP3`、`AUDIO/OGG` 都行
- 自动截掉 `;` 之后的参数：`audio/ogg; codecs=opus` 按 `audio/ogg` 处理
- 接受 `audio/mp3` 别名，内部归一为 `audio/mpeg`
- 白名单：`audio/ogg`、`audio/mpeg`、`audio/mp4`、`audio/webm`、`audio/wav`、`audio/aac`、`audio/flac`
- 其它值 → `400 M_BAD_JSON`，错误信息会列出允许列表
- 落库的 `content_type` 统一为规范 MIME（传 `audio/mp3` 会存成 `audio/mpeg`）

`duration_ms` 的错误文案：

- 缺失 → `400 M_BAD_JSON`，`duration_ms is required`
- `<= 0` → `400 M_BAD_JSON`，`duration_ms must be a positive integer`

### 成功响应

```json
{
  "content_uri": "mxc://example.org/media_id",
  "content": {
    "body": "Voice message",
    "msgtype": "m.audio",
    "url": "mxc://example.org/media_id",
    "info": { "mimetype": "audio/mpeg", "size": 12345, "duration": 3200 },
    "org.matrix.msc3245.voice": { "waveform": [0, 12, 30] }
  },
  "content_type": "audio/mpeg",
  "duration_ms": 3200,
  "size": 12345
}
```

`content` 可以直接作为 `m.room.message` 的事件内容发送。

### `GET /_matrix/vendor/v1/voice/config`（上传前读取）

```json
{
  "enabled": true,
  "max_duration": 600,
  "max_duration_ms": 600000,
  "max_size_bytes": 52428800,
  "allowed_formats": ["audio/ogg", "audio/mpeg", "audio/wav", "audio/webm", "audio/mp4", "audio/aac", "audio/flac"],
  "supported_formats": ["audio/ogg", "audio/mpeg", "audio/wav", "audio/webm", "audio/mp4", "audio/aac", "audio/flac"],
  "content_type": "m.audio",
  "voice_extension": "org.matrix.msc3245.voice",
  "auto_transcribe": false,
  "server_side_processing": { "convert": false, "optimize": false, "transcription": false }
}
```

注意：

- `max_size_bytes` 与媒体上传上限同源（`config.server.max_upload_size`），不要再用 2 MiB 之类的旧常量
- `/{media_id}/convert`、`/{media_id}/optimize`、`/{media_id}/transcription` 三个端点是**有意不提供**，恒返回 `404 M_UNRECOGNIZED`。语音转码/转写按 MSC3245 在客户端完成（Web Speech API / 本地模型），不要再调用或等待服务端支持

### 加密房里的语音

加密房不要走 `/voice/upload`（它存储的是明文媒体）。正确顺序是：

1. 前端按 `m.encrypted` 加密音频
2. 用 `POST /_matrix/media/v3/upload` 上传密文
3. 调 `POST /_matrix/vendor/v1/voice/register` 登记元数据：

```json
{
  "media_id": "<上一步返回的 media_id>",
  "room_id": "!room:example.org",
  "content_type": "audio/ogg",
  "duration_ms": 3200,
  "size_bytes": 12345
}
```

返回 `{ "content_uri": "mxc://…", "exists": false }`；同一用户重复登记返回 `exists: true`（幂等）。

---

## 3. 媒体配额：端点已存在，不需要后端新增

前端显示「配额信息暂不可用」是探测了错误路径。以下端点均已上线（都需要 `Authorization: Bearer <access_token>`）：

| 端点 | 用途 |
|------|------|
| `GET /_matrix/media/v1/quota/check` | 当前用户配额快照 |
| `GET /_matrix/media/v1/quota/stats` | 存储用量与媒体数量统计 |
| `GET /_matrix/media/v1/quota/alerts` | 配额告警列表 |
| `GET /_matrix/media/v1/config` | 上传上限（`m.upload.size`，字节） |
| `GET /_synapse/admin/v1/media/quota` | 管理员：全站配额（需管理员 token） |

`quota/check` 响应（**已同时合成用户级与服务端级配额**，返回真正会拦住上传的上限）：

```json
{
  "limit": 1073741824,
  "used": 73400320,
  "remaining": 1000341504,
  "unlimited": false,
  "limit_source": "server",
  "max_file_size": 104857600,
  "rule": "global",
  "user":   { "limit": 0, "used": 73400320, "max_file_size": 0 },
  "server": { "limit": 1073741824, "used": 524288000, "max_file_size": 104857600, "unlimited": false }
}
```

- **判定"不限额"必须读布尔 `unlimited`，不要再读 `limit <= 0`**。旧写法会把"不限"误判成
  「配额信息暂不可用」/「已用满」，这正是设置页恒显示「暂不可用」的根因。
- `unlimited == true` 时 `remaining` 为 `null`（不是 `0`）；客户端应显示「不限」，不要用 `remaining ?? 0`。
- `limit_source` ∈ `user` / `server` / `none`，说明生效上限来自哪一侧；`none` ⇔ `unlimited`。
- `max_file_size` 是**单文件**上限（0 表示不限），与存储上限分开。
- `used` 与 `limit_source` **同维度**：生效上限来自 `server` 时它是全站用量，来自 `user` 时是该用户用量。
  `user.*` / `server.*` 是两侧原始明细。
- 设置页建议：`unlimited` 显示「不限」，否则显示 `used / limit` 进度条；`remaining == 0` 时禁用上传并提示。

`quota/stats` 响应：

```json
{
  "user_id": "@alice:example.org",
  "storage_bytes": 73400320,
  "media_count": 42,
  "limit_bytes": 0,
  "unlimited": false,
  "limit_source": "server",
  "effective_limit_bytes": 1073741824,
  "max_file_size": 104857600,
  "statistics": { },
  "server": { "limit": 1073741824, "used": 524288000, "max_file_size": 104857600 }
}
```

```ts
const [quota, cfg] = await Promise.all([
  fetch(`${baseUrl}/_matrix/media/v1/quota/check`, { headers: auth }).then(r => r.json()),
  fetch(`${baseUrl}/_matrix/media/v1/config`, { headers: auth }).then(r => r.json()),
]);
// 以显式 unlimited 为准；不要在 limit <= 0 时禁用整个配额卡片
const text = quota.unlimited ? "不限" : `${quota.used} / ${quota.limit} 字节`;
const maxUploadSize = cfg["m.upload.size"]; // 与 /voice/config 的 max_size_bytes 同源
```

---

## 4. 加密房设备信任与历史消息解密

### 事实

- 服务端**没有**"设备是否被用户信任"的判定接口。原 `/_matrix/vendor/v1/device_trust`、`/security/summary` 已移除，请求会得到 404
- 服务端只负责中转：`/devices`、`/keys/query`、`/keys/upload`、`/keys/claim`，以及 to-device 的 `m.key.verification.*` 与交叉签名事件
- "91 台未验证设备"是**客户端信任库**的状态，不是服务端字段
- "历史消息 Unable to decrypt"通常表示本设备没有对应的 Megolm 会话密钥（另一台设备没把密钥转发过来，且没有可用的 key backup），服务端不持有明文，也无法代解

### 前端排查顺序

1. 确认本设备已在登录时完成 `keys/upload`，并在 `/keys/query` 中能看到自己的设备
2. 检查是否启用了 key backup（`m.megolm_backup.v1`）且恢复密钥可用；有备份先恢复再解密历史
3. 新设备加入后，由已解锁的旧设备通过 to-device 验证并转发会话密钥（`m.room_key_request` / `m.forwarded_room_key`）
4. 设备验证走 SAS / QR 等 to-device 流程，验证结果只存客户端信任库

### 唯一例外：服务端持有房间密钥

登录后可读 `GET /_matrix/client/v3/capabilities` 的：

```json
{ "capabilities": { "m.hula.privacy": { "server_holds_room_keys": false } } }
```

- `false`（默认/自建部署）：服务端无明文，跨设备解密必须依赖客户端备份与密钥转发
- `true`（bridge 类部署）：服务端可代解，隐私说明应按此调整
- 不要假设"服务端能解"；先读这个 capability 再决定提示文案

---

## 5. Sliding Sync 能力探测

### 正确做法

没有专用自检端点。读取以下任意一个端点的 `unstable_features`（两者由同一来源生成，键值一致）：

- `GET /_matrix/client/v3/versions`
- `GET /_matrix/client/v3/capabilities`

关键键：

| 键 | 含义 |
|----|------|
| `org.matrix.msc3886.sliding_sync` | 标准不稳定名 |
| `org.matrix.simplified_msc3575` | Element Web 等客户端实际探测的拼写 |

两者取值相同；为 `true` 表示滑同步端点已注册。对应端点：

- `POST /_matrix/client/unstable/org.matrix.simplified_msc3575/sync`
- `POST /_matrix/client/v1/sync`
- `POST /_matrix/client/v4/sync`

### 不要再用

`io.hula.sliding_sync` 已移除。继续读它会把"服务端支持"误判成"不支持"，从而错误地回退到普通 `/sync`。

```ts
const versions = await fetch(`${baseUrl}/_matrix/client/v3/versions`).then(r => r.json());
const flags = versions.unstable_features ?? {};
const supportsSlidingSync =
  flags["org.matrix.simplified_msc3575"] === true ||
  flags["org.matrix.msc3886.sliding_sync"] === true;
```

---

## 6. SDK 版本要求（P-30）

前端消费的是 fork 的打包产物，**唯一的 pin 依据是 `meta/sdk-pin.json`**，不要按分支名或版本号猜：

| 字段 | 值 |
|------|----|
| `sdk_commit` | `f39557d1430325562537e45e71ddb378249b6091`（完整 SHA） |
| `sdk_version` | `40.2.0-langkebo.9` |
| `sdk_mode` | `tarball`（`vendor/matrix-js-sdk.tgz`） |
| `tarball_sha256` | `sha256-46d3935fc4acd392ba6f500d4d79ceb5bb9026ffbb29bd0da143628509d2a350` |

三个容易踩的坑：

1. **不能用版本号判断是否含修复**：`40.2.0-langkebo.9` 这个版本号对应过多个不同提交，只有 `sdk_commit` 能定位到 `fix(profile): extended profile 标量值显式 JSON 序列化并补 Content-Type`。
2. **不能按仓库 URL 直接装**：fork 的默认分支是 `develop`，与出货的 `release/contract-entrypoint-next` 是两条线（`develop` 不含契约迁移与本修复）。依赖声明或 CI 都必须显式带 `ref: release/contract-entrypoint-next`。
3. **不能从 Gitee 拉**：Gitee 镜像因 token 过期停在 `26e4561c7`，缺这个修复。

校验与重钉（在 `Tjg` 仓库内）：

```bash
pnpm verify:sdk-pin                 # 校验 pin 与实际安装产物一致
node scripts/refresh-sdk-pin.mjs    # 换包后重算 sdk_version / sdk_commit / tarball_sha256 / lib 指纹
```

---

## 7. 本轮错误文案变化（如有前端断言需同步）

| 场景 | 旧 | 新 |
|------|----|----|
| 语音缺失时长 | `Duration must be positive` | `duration_ms is required` |
| 语音时长非正 | `Duration must be positive` | `duration_ms must be a positive integer` |
| 音频 MIME 不支持 | 仅接受 `audio/*` 前缀 | 精确白名单，错误信息列出允许值 |
| 好友列表多带未知参数 | `400 M_BAD_JSON` | 正常 200，参数被忽略 |

---

## 8. 验证记录（2026-12-01）

- 好友：`api_friend_routes_tests` 7 passed，含新增回归用例（未知查询参数 → 200）
- 语音：`voice_routes_tests` 12 passed；音频 MIME 单元测试 5 passed
- `cargo fmt --check`、`cargo clippy --workspace --all-targets -D warnings`、`preflight.sh`（契约文档/sidecar、schema 棘轮、文档度量）全部通过
