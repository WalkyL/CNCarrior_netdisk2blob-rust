# ADR-008: Metadata-Rebuild Port Contract (`user_visible_object_key`)

- **状态**: 已接受（2026-12）
- **关联**: R12 网盘索引就地重建（`docs/metadata-rebuild-design.md`）

## Context

`BlobBackend`（blob-core）新增 trait 方法
`user_visible_object_key(container, provider_key) -> Result<String, BlobError>`：
把网盘对象 key（含 provider 前缀）映射回用户可见的逻辑 key。网盘对象 key 自描述
`provider_object_key`：telecom = `{root_prefix}/{key}`（**不含** container）；
unicom/mobile = `{prefix}/{container}/{key}`（**含** container）。

## Decision

- trait 默认方法返回原样（后向兼容：未覆盖的 provider 行为不变）。
- telecom / unicom / mobile 覆盖：strip `managed_root` 前缀得用户可见逻辑 key。
  入参形状为 **provider 绝对 key**（`provider_object_key` 的输出，即 head/get 路径
  传入的形状）。
- strip 失败 / 空 key / managed_root 未配置 → 返回 `Err`
  （`NotFound` / `Upstream` / `Configuration`），**不静默透传**：
  R12 元数据重建按错误计数，不误建幽灵索引行。
  （telecom 的 `root_prefix` 未配置是**直通**拓扑而非 Err——见 Consequences
  「列表 key 拓扑边界」；"未配置 → Err"适用于 unicom/mobile 的
  `managed_container_root` 缺失。）
- strip 结果为空（folder-marker 形状 `"{managed_root}/"`）→ `Err`（不产出空逻辑 key）。
- provider 单测覆盖五态：前缀存在（strip 成功）/ 前缀缺失（Err）/ 空 key（Err）/
  空 strip 结果（Err）/ telecom 列表形状 key 的两种托管根拓扑（见下）。

## Consequences

- 网盘对象 key 自描述性由 provider 契约保证；R12 重建以
  `user_visible_object_key` 得用户可见逻辑 key。
- **列表 key 拓扑边界（telecom）**：`list_objects` 对 telecom 返回**已相对托管根**的
  key（列表自托管根文件夹起），而非 provider 绝对 key；unicom/mobile 返回 provider
  绝对 key。故重建把 telecom 列表 key 交给覆盖方法时，`root_prefix` **已配置**则 strip
  全失败（逐对象计数、不写错行），**未配置**则直通。telecom 重建的受支持拓扑为
  `root_prefix` 未配置。telecom 的 head/get 路径仍传 provider 绝对 key，覆盖方法
  对其保持必需——因此覆盖不删除，边界由
  `user_visible_object_key_rejects_list_shaped_key_when_root_prefix_set` 与
  `user_visible_object_key_passes_list_shaped_key_through_when_root_prefix_unset`
  配对钉住。
- provider 新增覆盖方法须保持"strip 失败 = Err"语义（回归由单测强制）。
- 未覆盖 provider（默认方法）的列表 key 形状：onedrive `list_objects` 自容器文件夹起
  返回**容器相对** key（不编入 `root_prefix`），故默认直通正确，不会写前缀化逻辑 key；
  若未来某 backend 的列表 key 带托管根前缀，须按 telecom 拓扑边界覆盖（记录于
  design doc §3）。
- **既有调用点行为变化（telecom）**：telecom 的固有 `user_visible_object_key` 新增
  `.filter(|key| !key.is_empty())`，folder-marker 形状 `"{managed_root}/"` 从
  `Ok("")` 变为 `Err(NotFound)`——对既有 head/get 调用点同样生效（其传入的是
  provider 绝对 key，正常对象 strip 后非空，不受影响；仅 folder-marker 空结果
  从静默空 key 变为计数错误，属更安全方向）。无调用点依赖 `Ok("")`（head/get 的
  正常对象与非空 key 不触发该分支）。
- 默认方法保留使既有 provider 不因 trait 扩展而破坏（契约变更向后兼容）。
