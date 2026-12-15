# 网盘索引就地重建（R12）设计

> 目标：**SQLite 目录丢失后，从网盘上的块对象重新组织出索引**（`logical_objects` / `object_placements` / `object_protection_plans`），不依赖数据备份。
> 场景：容器重建 / `ccbg.db` 丢失 / 误删库 → 网关以空库启动（`Connection::open` 自动建库）→ 运行本工具从网盘重建索引。

## 1. 可行性依据（已核实）

| 事实 | 依据 |
|---|---|
| 网盘对象 key 自描述 | `provider_object_key`：unicom/mobile = `{prefix}/{container}/{key}`；telecom = `{root_prefix}/{key}`（**不含 bucket**） |
| 反推逻辑路径 | `user_visible_object_key`（strip `managed_root` 前缀） |
| 加密头嵌入对象 | `EncryptedObjectMetadata{profile_id,key_id,algorithm,chunk_plaintext_bytes,plaintext_size,stored_size,logical_content_type}` 随对象存储 |
| 读头早停（不全量下载） | `read_envelope_header` 只读 50 字节 fixed + header_len 变量段；`ENVELOPE_MAGIC=b"CCBGENC1"` |
| 密钥独立于 SQLite | EnvVar / FilePath / ExternalKms / `{credentials_dir}/managed-encryption-keys/{key_id}.json` |
| 空库可启动 | `Connection::open` 缺失自动建库 + `init_schema`（CREATE IF NOT EXISTS） |
| 全量枚举 | `BlobBackend::list_objects(prefix)` 递归分页，返回 `Vec<ObjectInfo{key,size,etag,content_type,last_modified}>` |
| 写入 | `upsert_object_placement(provider,bucket,key,ts)`、`upsert_logical_object(&LogicalObjectRecord)`、`upsert_object_protection_plan(&ObjectProtectionPlanRecord)` |

## 2. 数据流（按 bucket 遍历）

```
POST /api/metadata-rebuild（`dry_run` 默认 true 区分 preview/execute）
  └─ 对每个 (provider, bucket) 组合（默认：配置全部 providers × 配置 buckets）
       ├─ backend.list_objects(container=bucket, prefix=None, limit=上限+1)   // 每 provider ≤ 上限+1 条（§7）
       └─ 对每个 ObjectInfo：
            ├─ 逻辑 key = backend.user_visible_object_key(bucket, obj.key)   // ADR-008 端口契约（strip 托管根前缀）
            ├─ 读对象头前缀（流式，50 B fixed + 变量段 ≤ 1 MiB）判断加密：
            │     ├─ CCBGENC1 → 解析 EncryptedObjectMetadata（profile/key_id/algorithm/chunk/plaintext_size/stored_size/content_type）
            │     └─ 非 CCBGENC1 → 未加密（encrypted=false；plaintext_size=stored_size=obj.size；content_type=obj.content_type）
            ├─ 归并：同一 (bucket,key) 在多个 provider 发现 → 一条 logical + 一个 home placement + 其余进 sync_targets
            │     // home 选择：配置 primary_provider 优先，否则首次发现顺序
            └─ upsert logical_objects / object_placements / object_protection_plans
```

## 3. 语义边界（近似，必须明示）

| 项 | 重建后 | 说明 |
|---|---|---|
| `object_placements.provider`（home） | 启发：配置 primary_provider 优先 | 原精确主放置丢失 |
| `object_protection_plans` | 近似：= 发现副本 provider 集合 | 原 sync_targets / fallback 顺序丢失 |
| `etag` | 取网盘对象 `ObjectInfo.etag` | 非逻辑 etag；条件请求语义可能变 |
| 加密判断 | 无 magic（含 <8 字节碎片）→ 视为未加密 | magic 完整但头截断 / header_len 越界（<50 或 >1 MiB）→ 损坏（跳过+计数），不误判为明文 |
| 进行中 multipart / 复制队列 / WAL | **不重建** | 会话状态只在 SQLite |
| `key_source_kind/ref` | 从配置 `EncryptionProfile(profile_id)` 回填 | 配置缺失该 profile → 计数 missing_profile_count（行写 None；审计 message 明示，不静默） |
| 已存在的索引行（网盘无此对象） | **不删除**（仅 upsert） | 重跑在非空库上不清理幽灵行；delete-stale 另行负责 |
| home 副本分类/大小 | 整体采纳 home 副本的头 | 副本间不一致（home 明文/副本加密）不 reconcile |
| `application_id` | `None` | 重建不恢复 application_id；旧对象缺失上下文，需显式迁移 |
| 多 bucket × telecom | 每对象只 upsert 一次 | `container_scope` 对 `root`/`family` 单射（无效容器 → `list_objects` 失败入 errors，安全计数）；无跨 bucket 别名，故无重复逻辑行 |
| telecom `root_prefix` 配置 | strip 全失败（计数，不写错行） | telecom `list_objects` 返回已**相对 managed root** 的 key（列表从 managed root 文件夹起），而 `user_visible_object_key` 剥 `{managed_root}/` 前缀 → 每对象 strip 失败；受支持拓扑为 `root_prefix` 未配置（strip 直通） |
| onedrive 等非三运营商 backend | `user_visible_object_key` 默认直通 | onedrive `list_objects` 从容器文件夹起返回**容器相对** key（`object_key = join_relative_key(folder_prefix, name)`，起点 `String::new()`，不编入 `root_prefix`），故直通正确——不会写前缀化逻辑 key。若未来某 backend 的列表 key 带托管根前缀，须覆盖 `user_visible_object_key`（同 telecom 拓扑边界） |
| 加密对象 `logical_content_type` | 信封头无该字段 → 写 `NULL`（不回落） | 不回落 provider 类型：加密上传时 provider 存的是密文占位符 `application/vnd.ccbg.encrypted`，永非逻辑类型；写路径同场景存 `NULL`，重建保持一致（明文对象才取 provider 类型即逻辑类型） |

## 4. 实现清单

- **object-crypto**：暴露 `pub async fn try_read_encrypted_object_metadata`（+ typed 变体 `MissingEnvelopeMagic`/`EnvelopeHeaderTruncated`，消除按错误消息子串分类），读对象流前缀判加密，不消费整个流。
- **gatewayd**：
  - 单端点 `metadata_rebuild_handler`（`/api/metadata-rebuild`，`dry_run` 默认 true 区分 preview/execute，execute 走 `with_object_mutation_lock` + 审计 24 字段 + `limit` 默认 10_000 限流 + 跑前备份到持久目录）。
  - `rebuild_metadata_index(...)`（枚举 + 读头 + 归并 + upsert；错误/条目限流带 truncated 标志）。
  - 跑前备份现有 `ccbg.db`（`backup_password` 提供时；缺失跳过 = `skipped-no-password`）；dry-run 默认；返回 preview 行（字段同 §7 `entries`）。
- **测试**（20 个已实现并过）：明文对象建索引；加密对象不全量下载建索引；加密对象信封头无 `logical_content_type` → 写 `NULL`（不回落密文占位符）；`resolve_key_source` 正向（`key_source_kind/ref` 回填）；多 provider 副本归并（home=primary）；端点 preview 不写（含其余 provider 空 "root" 容器 stub 使确定性）；端点 execute 写索引（同 stub + audit 断言）；**execute + 真实跑前备份端到端**（有效备份目录 + `backup_password` → 成功，`backup_status` 为归档路径且文件存在，审计 `outcome="success"` 且 message 含归档路径）；**execute + 超限 bucket 引擎级失败审计**（有效备份目录 + 超限 → handler 返 `Configuration`，审计 `outcome="failed"` 且 message/`consistency_note` 含"跑前备份归档"路径）；头损坏（固定头 49 字节截断 + 变量段截断）跳过 + 计数；limit 截断（indexed=limit / truncated）；错误样本封顶 100 + `errors_truncated`（101 个损坏对象 → `errors.len()==100 && error_count==101`）；备份失败 → audit `outcome="failed"` + 不写索引行；空 buckets → 400；`limit:0` → 400；零 provider → 400；重复 bucket → 去重只扫一次；空 buckets 回退 `onedrive_policy.selected_buckets`；单 bucket 发现记录数超上限 → 整次失败（`Configuration`，preview **与** execute 两模式对称，非静默截断）。引擎级写入中途失败分支由故障注入 seam 缺失**延后**（见 §7 延后项），由备份失败审计测试覆盖同一条失败审计写入路径。
- **provider 契约测试**（telecom/unicom/mobile 各覆盖）：前缀存在（strip 成功）/ 前缀缺失（Err）/ 空 key（Err）/ 空 strip 结果（Err）；telecom 额外配对钉住列表形状 key 两拓扑（`root_prefix` 配置 → Err；未配置 → 直通），见 ADR-008 Consequences。

## 5. 工作量

约 700–1200 行（含测试）；复用现有骨架（route / object-reconcile / metadata-store 写入）；含 provider 契约变更（`user_visible_object_key`，ADR-008）+ 3 provider strip 修复与单测；读头走现有 `get_object` 流，无整对象缓冲。

## 6. 配套

`object-reconcile`（手动）仍负责"从健康副本写回损坏网盘"（对象级修复）；本工具负责"网盘 → 索引"。两者互补，均以 SQLite 备份 + 网盘自描述为地基。

## 7. 使用文档（端点契约 + 操作步骤）

### 端点契约

`POST /api/metadata-rebuild`（单端点；`dry_run` 区分 preview/execute）

| 请求字段 | 类型 | 默认 | 语义 |
|---|---|---|---|
| `buckets` | `string[]` | 空 → 控制面 `onedrive_policy.selected_buckets` | 显式限定重建桶；重复 → 保持首次出现顺序去重 |
| `limit` | `int?` | `10000`（`null` = 无界） | 最多索引条目（跨 bucket 累计）；扫描按 bucket 全量，截断在 bucket 边界；`null` 显式无界时 entries/响应不设上限（大网盘慎用） |
| `dry_run` | `bool` | `true` | `true`=预览（只扫描不写库）；`false`=执行写入 |
| `backup_password` | `string?` | `null` | 执行写入前备份元数据库的归档密码；缺失则跳过（`skipped-no-password`） |
| `operator`/`ticket`/`notes` | `string?` | `null` | 审计操作者/工单/备注 |

| 响应字段 | 语义 |
|---|---|
| `dry_run` | 是否预览 |
| `backup_status` | `skipped-preview` / `skipped-no-password` / 归档路径 |
| `scanned_objects` | 扫描对象数（bucket 主序流式，当前 bucket 全量）；**按 provider 侧对象计**——同一逻辑对象在 k 个 provider 有副本时计 k（故 `scanned_objects >= indexed_objects`） |
| `indexed_objects` | 索引条目数（受 `limit` 约束） |
| `errors` | 错误样本（≤100 条） |
| `error_count` | 失败总数（含未入样本部分）：**对象级失败各计一**（头损坏 / strip 失败等），**provider×bucket 枚举失败（`list_objects` 报错）各计一**，且该组合的对象未被扫描 |
| `missing_profile_count` | 加密对象但 profile 无密钥源（行写 None；审计 message 明示） |
| `truncated` | 达到 `limit` 截断（达到后不再枚举后续 bucket；当前 bucket 中超 limit 对象"已扫描不索引"） |
| `errors_truncated` | 错误样本达上限被截断 |
| `entries` | 条目（bucket/key/home_provider/replica_providers/encrypted/...） |

### 语义边界

- home = `primary_provider` 优先，否则首次发现 provider；副本 = 其余发现 provider 进 `sync_targets`/`fallback_read_order`。
- `etag` 取网盘对象 etag；未加密按"无 CCBGENC1 头"判定（magic 完整但头截断 / header_len 越界 → 损坏跳过+计数）；multipart/复制队列/WAL 不重建。
- execute 中途失败（如 upsert 错误）**可能留下部分索引**：幂等重跑收敛或从跑前备份恢复；失败也落审计（`outcome="failed"`，message 含错误），不留无痕失败。
- 跑前备份确含元数据库内容（`backup_metadata_database` → `build_gateway_backup_archive_file` 的标准网关备份归档）：归档 bundle 带 `metadata.logical_objects` / `metadata.object_placements` / `metadata.object_protection_plans`（逻辑导出，非仅配置/凭据）+ 备份 checkpoint LSN；还原路径为 `import_gateway_backup_archive`，其往返恢复由 `gateway_backup_archive_round_trip_restores_credentials_keys_and_metadata` 测试证明。故"或从跑前备份恢复"成立。
- 资源预算：全量枚举 + 逐对象读加密头前缀（`get_object` 流式早停，非整对象缓冲）按 `docs/resource-budget.md` 的 RAM/Flash 模型核算；对象头读取有界（`read_envelope_header` 上限 50 字节 fixed + `header_len ≤ 1 MiB` 提前失败），跨 bucket 累计条目不超 `limit`（默认 10_000），错误样本封顶 100。`resource-budget.md` 是平台分型静态基线模型（host / client / small-device 取舍与实测基线），**非**逐特性预算注册表——本功能的逐特性预算以本节内联记账为准，不另设注册表条目。**主内存项 = 单 bucket 发现集 `discovered_bucket` 的记录数**（跨 provider 副本，`BTreeMap<String, Vec<DiscoveredProviderObject>>`，每记录约 250–400 B：`ObjectInfo` + 可选 `EncryptedObjectMetadata` + map/Vec 开销）——`limit` 不约束它（`limit` 只约束写出的条目）。**`limit: null`（无界）下 `entries` 累计项也按此每记录尺度增长**（跨 bucket 累计，字段表已标"大网盘慎用"；上限常量只约束单 bucket 发现集，不约束 entries 总数——操作员显式选择无界即接受相应内存）。**峰值内存还需计入当前 provider 的 `list_objects` 返回列表与对象头读取缓冲**（头缓冲有界：50 B fixed + ≤ 1 MiB 变量段）；单 provider 返回列表 ≤ `limit`（≤ 上限 + 1 条 × 每记录约 250–400 B ≈ 20 MiB），故峰值 ≈ 发现集 + 单 provider 列表 + 头缓冲 ≈ 20 + 20 + 1 MiB（base_rss 另计），OpenWrt-lite 128 MiB 内有余量**（该余量仅对 telecom / unicom / mobile 与 stub 成立——它们的内部结构恒 ≤ limit；onedrive 例外：其 provider 内部枚举先全量再 `truncate`，小设备上超大 bucket 的 provider 侧内存不受本上限约束，见延后项）**。故单 bucket 发现**记录**硬上限 `MAX_REBUILD_DISCOVERED_RECORDS_PER_BUCKET = 50_000`（按记录而非逻辑 key 计数：k 个 provider 各持一份的 bucket 有 k × 逻辑 key 数条记录）；超限**整次失败**（`Configuration`，preview/execute 对称），不静默截断（截断会破坏 preview→execute 条目集合一致）。50_000 × 400 B ≈ 20 MiB，加 base_rss ≈ 9 MiB + SQLite 写库余量，落在 `resource-budget.md` OpenWrt-lite 128 MiB RAM 下限内（同前提：provider 集合为增量裁剪者；onedrive 见延后项）。**超限不物化整份发现集**：`list_objects` 以 `limit = 上限 + 1` 请求；四个 provider 均精确按 `limit` 裁剪返回列表——telecom / unicom / mobile 用 BTreeMap **增量**裁剪（`trim_objects_to_limit` 在插入循环内调用，内部结构恒 ≤ limit）；onedrive 全枚举后 `truncate(limit)`（其**内部枚举**对超限 bucket 不受本变更约束，属既有 provider 行为；但返回列表仍 ≤ limit，引擎增量 bail 因此仍能约束发现集）；stub 走 `blob-core` 默认 `.take(limit)`。故单 provider 返回列表本身有界；逐对象 push 时**增量计数**，一超限立即失败，故 `discovered_bucket` 与单 provider 列表均不超上限 + 1 条记录。单桶超上限（超大目录/海量对象）无 bucket 内分批路径——提高 `MAX_REBUILD_DISCOVERED_RECORDS_PER_BUCKET` 并重新部署（错误消息同此语义）。该上限是**编译期常量**而非 `CCBG_*` env：有意为之——它是内存边界而非运行时调优旋钮，避免新增配置面（§2a 无新配置义务）；若未来需运行时调整，再评估引入 env。
- 跑前备份落点：`backup_metadata_database` 解析 `gateway_backup_policy.local_directory`，缺失回落 `default_gateway_backup_local_directory(&config)`；归档文件名与路径在响应 `backup_status`（非 `skipped-*` 时）与审计 message 中返回，操作员据此恢复（还原路径 `import_gateway_backup_archive`）。`backup_status` 的 `skipped-*` 前缀是**保留命名空间**（`skipped-preview` / `skipped-no-password`）：凡以 `skipped-` 开头的值表示未产出归档，消费方不得按文件路径解释；`metadata_rebuild_backup_reference_suffix` 以 `starts_with("skipped-")` 判空（前缀哨兵是内部约定，勿以真实归档文件名 `skipped-*` 开头）。
- 审计 `authenticated_principal`：三处审计写入（备份失败/引擎失败/成功）均置 `String::new()`——与同族变更性操作 `object-reconcile` / `reconcile` 的审计负载约定一致（两者亦硬编码空；带认证上下文并填充的 handler 是另一类端点）。审计可信度依赖显式 `operator`/`ticket`/`notes` 字段，符合既有控制面惯例。
- 操作步骤注册：本 design doc §7「操作步骤」是 R12 恢复规程的**canonical 位置**（`docs/ccbg-remaining-work.md` R12 行与本节互相链接）；仓库无独立运维 runbook 登记处，R12 规程以本节 + 端点契约为准。
- 审计 `outcome` 约定与既有变更性操作一致：`error_count == 0 → "success"`，否则 `"failed"`——与 `object-reconcile` 的 `failed_count == 0 → "success"` 同一约定（`record_object_action_history` 均按失败计数非零判 failed）。**执行前失败分支**分两类：
  - **备份失败**：`outcome="failed"` 且 `requested/completed/failed` 均为 0——操作**尚未开始**（备份先于任何写入），无成功/失败对象可计数；恢复信息在 `message`/`description`（如"备份未完成（…），重建未开始"）。
  - **引擎级失败**：`outcome="failed"` 且计数亦为 0——但这是错误路径**丢弃未完成的 partial report** 所致，**不代表未写入任何行**（execute 中途失败可能已部分写入，见"语义边界"）。消费方不得由计数 0 反推"未发生写入"；以 `outcome` + `message`/`consistency_note` 为准。
- 审计 `non_atomic_warning` 契约：唯一置 `true` 的两处均为"重启后无法判定 in-flight provider 调用是否已提交"（`object_batch` 恢复审计：`consistency_note = "The gateway cannot determine whether the in-flight provider call committed before restart."`）。metadata-rebuild 引擎级失败**不满足**该条件——恢复是确定的（幂等重跑收敛或从跑前备份还原），故置 `false` 且以 `consistency_note` 描述可恢复路径；字段为 `false` 不表示"未发生部分写入"，而是"部分写入状态可确定且可恢复"。
- `buckets` 显式重复（或与配置重名）按首次出现顺序去重后扫描，避免双扫双计；零 provider 配置（`backends_snapshot` 为空）与空 bucket 对称返回 400，不产生误导性全零成功报告。
- 读加密头走现有 `get_object` 流式下载（`into_stream`），不缓冲整对象——provider 均有流式下载测试（telecom `get_object_allows_streaming_downloads_beyond_total_timeout...` 等）。
- 加密对象其 profile 无密钥源 → `key_source_* = None`（计数 `missing_profile_count` + 审计 message 明示，不静默）。
- DB upsert 失败（磁盘满/DB 错误）包装为 `BlobError::Configuration`——`BlobError` 无独立存储变体，语义注明，非配置错误。

### 操作步骤（runbook 条目）

1. 确认网关为**静默/空库**状态：execute 持全局 mutation 锁覆盖扫描+写（大网盘下锁窗口以分钟/小时计——须在静默窗口执行）。
2. `POST /api/metadata-rebuild`（`dry_run` 默认）→ 预览条目 + `error_count` + `missing_profile_count`。
3. 核对预览无误（home/副本/加密判定）→ `POST /api/metadata-rebuild` `{"dry_run":false,"backup_password":"..."}` → 写库 + 备份 + 审计 `metadata-rebuild`。

### port 契约登记

`BlobBackend` 新增 trait 方法 `user_visible_object_key(container, provider_key) -> Result<String, BlobError>`（默认实现返回原样；telecom/unicom/mobile 覆盖 strip `managed_root` 前缀；strip 失败返回 `Err` 入 errors，不静默透传）。默认方法保持后向兼容（provider 契约变更；修订记录见 `docs/decisions/ADR-008-metadata-rebuild-port-contract.md`）。

### 无关格式化变更说明

`cargo fmt` 门禁强制对齐导致 provider-unicom 5 处纯 rustfmt 重排 + `resolve_optional_token_source` 重排，与 R12 功能无关（`cargo fmt --all` 一致性变更）。

### 延后项

`user_visible_object_key` 在 mobile/unicom 近乎逐字重复（~20 行、错误串相同，仅 `managed_container_root` 返回 Option 与否不同）——blob-core 提 `strip_managed_root_prefix` 辅助的清理**延后**（非本轮范围，已记录）。

引擎级写入失败审计分支（写入中途 DB upsert 错误 → `outcome="failed"` 审计 + 半写消息）的回归测试**延后**：迫使 upsert 失败需要 `MetadataStore` 故障注入 seam（当前无），属测试基础设施新增而非本功能缺陷；已由备份失败审计测试（`metadata_rebuild_backup_failure_records_failed_audit_and_writes_nothing`，无需 seam——备份目录指向普通文件即触发 `create_dir_all` 失败）覆盖同一条审计写入路径的失败分支。若后续引入故障注入 seam，应补该分支断言。

onedrive 的 `list_objects` provider 内部枚举不受 `limit` 约束（先全量枚举后 `truncate(limit)`）：对小设备（OpenWrt-lite 128 MiB）一个超大 bucket 会先吃下整个 bucket 的枚举内存，**削弱**本节"超限不物化整份发现集"的引擎侧保证（引擎侧仍成立；provider 侧不成立）。把 `limit` 下沉到 onedrive 枚举循环（镜像 telecom/unicom/mobile 的 `trim_objects_to_limit`）**延后**：属 provider 既有行为变更、需要 onedrive 分页/遍历测试，非本功能缺陷；当前以小设备 + onedrive 作为"不保证"边界明示（见资源预算条目），不做静默声称。

### ADR-007 评审记录

**GLM-5.3（max 推理档）**：v9 = No blockers（1 minor + 4 questions + 3 nits + 2 nano，全部落地 v10）；v10 = No blockers（3 minors + 2 questions + 2 nits + 1 nano，全部落地 v11）；v11 = No blockers（2 minors + 3 questions + 3 nits + 2 nanos，全部回应于 v12）；**v12 = No blockers，Recommendation: accept**（1 minor + 2 questions + 2 nits + 2 nanos）——v12 八项全部落地 v13（Minor 1 = 本 §7 延后项第三条 + OpenWrt-lite 余量条件化；Q1 = 编译期常量 rationale 记录；Q2 = 受影响 crate 全量 142 passed 记录；Nit 1 = §2 数据流图；Nit 2 = 引擎注释四 provider；Nano 1 = `starts_with("skipped-")` 键控；Nano 2 = `tempfile::tempdir()` 清理）。

**kimi-k3（max 推理档）**：**v13 = No blockers，Recommendation: accept**（0 minors + 2 questions + 2 nits + 5 nanos）——v12 七项全部确认落地；剩余项按 kimi 建议随本提交落地：Q1（审计 `consistency_note` 英文键——对照 `object_batch` 兄弟审计全英文约定，`message` 保持中文操作员面向 + `description` 英文机器摘要，注册表已记录）、Q2（`docs/` 与 `docs/decisions/` 均无索引/landing page，追踪器为唯一索引，无新行）、Na1（§2 图用实际符号 `user_visible_object_key`）、Na2（`InvalidEnvelopeHeaderLength` 消息捕获 `ENVELOPE_FIXED_HEADER_LEN`）、Na3（§7 预算段补 `limit: null` 下 `entries` 累计项）、Na4（半写后缀改"或从备份恢复"，失败消息"跑前备份"只出现一次）、Na5（审计字面量 operator 局部变量化 ×3）；N1（24 字段审计字面量重复 = 判断项，项目偏好显式风格，保持）、N2（rustfmt 重排 hunk 由 `cargo fmt --all` 强制，已在本节「无关格式化变更说明」披露，保持）。

**结论：双评审 APPROVE**（GLM v12 + kimi v13），可提交。
