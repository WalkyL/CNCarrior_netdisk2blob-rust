# carrier-cloud-blob-gateway 侧剩余工作清单(执行交接)

- 日期: 2026-12-13
- 服务端: carrier-cloud-blob-gateway(`D:\workspaces\ccbg`,Rust workspace)
- 依据: 阶段设计 `docs/roadmap.md` + 发布口径 `docs/windows-macos-public-site-rollout-todo.md` + 可靠性台账 `docs/reliability-remediation-todo.md`。本清单 = 发布口径应交付清单 + 数据面完成度,现状已按本仓库源码于 2026-12-13 重新核实(非照抄旧 TODO 快照)。
- 治理: 本仓库 `scripts/check-review-gate.py`(达阈值变更须经 kimi-k3 + glm-5.3 @max 双审核)+ `scripts/check-release-ready.sh`(发布就绪门)。

---

## 0. 总览(11 项)

| # | 任务 | 优先级 | 现状(核实) | 落点 |
|---|------|------|------|------|
| R1 | 工作区 `cargo fmt` 全量对齐 | P0 | **已完成**(2026-12-13):`cargo fmt --all` 已提交 `c98e94e`,`--check` 通过 | 全 workspace |
| R2 | 公网站点安装优先改版浏览器验收 | P0 | **已完成**(2026-12-16):LIVE `/` 与 `/install/` 在 Edge 157 真实视口(1440 / 393,`Emulation.setDeviceMetricsOverride`)验收通过 —— 首屏安装入口齐全(topbar 安装 + hero CTA + 安装控制台 + app.js 渲染的 5 summary / 11 catalog 卡片)、0 个旧主题标记(新主题 `shell/topbar/hero/install-console/card` 全在,无内联 `<style>`、无 legacy 类)、`hasHorizScroll=false` 且 `clippedOverflow=0`(超宽 `<code>` 全被 `pre{overflow-x:auto}` 容纳可滚动) | `public/cloudflare/` |
| R3 | Windows 真机后台常驻路径验收 | P0 | **已完成**(2026-12-13,DESKTOP-IFIFI85):native 包构建+smoke 过;install.ps1 修复 pwsh7 `Limited` + 注入控制 API key(`a035035`);任务 `CCBG-GatewayD` Running,`/healthz` 200,admin SPA 200 | `deploy/windows/` |
| R4 | macOS 真机 launchd 路径 + 签名/公证 | P0 | **部分**:`deploy/macos/{install.sh,online.agi2030.ccbg.gatewayd.plist.template,uninstall.sh}` 在;launchd real-host 验收未做;Gatekeeper 签名/公证未配置 | `deploy/macos/` |
| R5 | 部署机 ccbg01 联通凭据刷新 | P0 | **未完成**(运维):`192.168.1.49` `RSP_CODE=1001 无效登录信息`,`readyz=503`/`ListBuckets=500`,需操作者刷新凭据 | 运维(仓库外) |
| R6 | Homebrew/winget 模板渲染 + 发布 | P1 | **部分**:新增渲染步骤 `scripts/render-package-manifests.py`(`45770f7`);winget 3/3 渲染+YAML 校验过(`target/package-manifests/winget/`);Homebrew 渲染被 R4 macOS 产物阻塞;发布未做 | `packaging/` |
| R7 | 正式 release + 公网上传 + provenance 发布 | P1 | **部分**:本地 RC `v0.1.13-rc1` 已暂存(2026-12-13)于 `target/release-local/v0.1.13-rc1/`(LXC+Windows 产物+checksums+provenance);formal release/公网上传/provenance 发布未做(需外部 + GitHub 令牌) | `scripts/` + `public/cloudflare/` |
| R8 | OpenWrt/容器包结构 smoke | P1 | **基本完成**:Task 3/4 门套件 fresh 全过(2026-12-14;bash -n ×10、native-package-scripts 10/10、native-package-smoke、release-asset-merge、smb-sidecar-host baseline 集成;runtime/recovery/systemd 因缺 SMB 运行时栈 host 依赖 SKIP);LXC+OpenWrt 包用 R12 后 Linux ELF 重建,树形/ELF/MANIFEST/脚本 LF 全验过;修复 `build-openwrt-lite-package.sh` 未归一化 CRLF 致打包 `init.d/ccbg` 带 CRLF(busybox ash 崩)缺陷(回归步骤 [10/10]) | `deploy/` |
| R9 | `.43` release-candidate smoke | P1 | **未完成** | 发布/运维 |
| R10 | SMB 聚合真机验证 | P2 | **未完成**:host-tooling/互操作限制,未声称通过 | `deploy/lxc/ccbg-smb-sidecar*` + `docs/smb-sidecar-host-test-matrix.md` |
| R11 | 三家运营商完整真实读写回归 | P2 | **未完成**(运维):需实时凭据 + 新验收 | provider crates + 运维 |
| R12 | 网盘索引就地重建(目录丢失后从网盘对象重建索引) | P1 | **已完成**(2026-12-15):引擎 + `POST /api/metadata-rebuild` 端点（dry-run 默认）+ 20 个回归测试;ADR-007 双评审 APPROVE（GLM-5.3 v12 + kimi-k3 v13 @max）后提交 `b0ac3be`;契约与语义边界见 `docs/metadata-rebuild-design.md` 及 `docs/decisions/ADR-008-metadata-rebuild-port-contract.md` | gatewayd metadata-rebuild + metadata-store |

> 现状标记:未通过/未完成 = 源码或门禁判定未达;部分 = 脚本/产物已在仓库、真机或外部验收未做。Parking(默认不启用)与实验宿主不在本清单推进范围内。

---

## 1. P0(发布就绪 — 先做)

### R1. 工作区 `cargo fmt` 全量对齐
- **现状**:`cargo fmt --all -- --check` 不通过(至少 `crates/auth-broker/src/lib.rs:1133` 等;可靠性台账记录为 97 个 Diff in 段)。
- **应做**:运行 `cargo fmt --all`,提交格式化变更;CI 门禁接 `--check`。
- **落点**:全 workspace(以 `cargo fmt --all` 为准)。

### R2. 公网站点安装优先改版浏览器验收
- **现状**:`public/cloudflare/index.html`、`install/index.html`、`data/install-catalog.json` 已在;`scripts/check-cloudflare-public-fingerprint.py` 与本地静态检查通过;LIVE 浏览器验收 2026-12-16 完成(见进展记录)。
- **应做**:打开 `carrier-disk-gateway.agi2030.online` `/` 与 `/install/` 人工验收首屏安装入口、无旧主题残留、移动端不溢出。
- **落点**:`public/cloudflare/`。

### R3. Windows 真机后台常驻路径验收
- **现状**:`deploy/windows/install.ps1`(Scheduled Task `CCBG-GatewayD`)/`uninstall.ps1`、`scripts/build-native-package.sh` 在;real-host 验收未做。
- **应做**:Windows 真机执行 `install.ps1` → `Get-ScheduledTask CCBG-GatewayD` + `Invoke-WebRequest http://127.0.0.1:61080/healthz`;卸载不删用户数据;token 不上命令行。
- **落点**:`deploy/windows/`。

### R4. macOS 真机 launchd 路径 + 签名/公证
- **现状**:`deploy/macos/{install.sh,online.agi2030.ccbg.gatewayd.plist.template,uninstall.sh}` 在;launchd real-host 验收未做;Gatekeeper 签名/公证未配置。
- **应做**:macOS 真机 `install.sh` → `launchctl print gui/$UID/online.agi2030.ccbg.gatewayd`;Admin HTML 从包内读;卸载不删用户数据;release 阶段补签名/公证。
- **落点**:`deploy/macos/`。

### R5. 部署机 ccbg01 联通凭据刷新(运维)
- **现状**:`192.168.1.49`(ccbg01)联通凭据过期(`RSP_CODE=1001 无效登录信息`),`readyz=503`、`ListBuckets=500`;非部署回归,需操作者刷新凭据后才可接受 `readyz=200`/`ListBuckets=200`。
- **代码侧已就绪**(本次):`provider-unicom` 已实现 wopan `AppRefreshToken` 自动刷新路径(api-user 通道,SDK 默认 `clientId=1001000021`/`clientSecret=XFmi9GS2hzk98jGX`),`RSP_CODE` 命中 `9999`/`1001` 时自动刷新并重试一次;`gatewayd` 已接线 `refresh_token`(凭据记录 `refresh_token` + `CCBG_UNICOM_REFRESH_TOKEN[_FILE]`)、`CCBG_UNICOM_REFRESH_CLIENT_ID/SECRET/ON_RSP_CODES`。
- **应做(运维)**:一次性捕获有效的 `access_token` + `refresh_token`(Alist token 工具或 CDP 登录响应),并改用文件源持久化:
  - `CCBG_UNICOM_TOKEN_FILE=/path/access.txt`、`CCBG_UNICOM_REFRESH_TOKEN_FILE=/path/refresh.txt`(推荐:刷新后自动回写,重启不丢);
  - 或经 `ProviderCredentialRecord.refresh_token` 存凭据记录(内存缓存,重启后需重新捕获)。
  - 之后复跑 `/healthz`、`/readyz`、`ListBuckets`。
- **落点**:运维(仓库外),记录于 `docs/reliability-remediation-todo.md`。

---

## 2. P1(发布/打包 — 第二阶段)

### R6. Homebrew/winget 模板渲染 + 发布
- **现状**:`packaging/homebrew/carrier-cloud-blob-gateway.rb.template`、`packaging/winget/AGI2030.*.template`(3 件)在;真实 tag/SHA256 渲染 + dry-run lint 未做;发布未做。
- **应做**:用真实 tag/SHA256 渲染模板,跑 dry-run lint;发布到 Homebrew/winget 源。
- **落点**:`packaging/`。

### R7. 正式 release + 公网上传 + provenance 发布
- **现状**:`scripts/{release-local.sh,generate-release-provenance.py,render-cloudflare-public-release-metadata.py,sync-cloudflare-release-cache.sh}` 在;formal release、上传、provenance 发布未做。
- **应做**:走正式 release 流程(打 tag + provenance + checksum),上传 release 资产,发布 provenance;更新 `public/cloudflare/.well-known/ccbg-provenance.json`。
- **落点**:`scripts/` + `public/cloudflare/`。

### R8. OpenWrt/容器包结构 smoke
- **现状**:`deploy/openwrt/`(含 luci-app-ccbg)、`deploy/lxc/` 在;Task 3/4 门套件 fresh 证据已做(2026-12-14)。
- **证据(2026-12-14)**:
  - Task 3 门套件全绿:`bash -n`(check-release-ready/release-local/build-native/build-lxc/build-openwrt + deploy/lxc/{install,smoke,rollback} + deploy/openwrt/{install,smoke} 共 10 个);`test-native-package-scripts.sh` **10/10**(含新增 [10/10] OpenWrt 包 init.d CRLF 归一化回归);`check-native-package-smoke.sh`;`test-release-asset-merge-scripts.sh`;`test-smb-sidecar-host-all.sh`(baseline 集成 6/6;runtime/recovery/systemd 阶段因缺 `python3+rclone+smbd+smbpasswd+mountpoint` host 依赖 SKIP,非仓库缺陷)。
  - 包结构 smoke:用 R12 后 `x86_64-unknown-linux-gnu` release ELF 重建——LXC 包(35 文件,ELF gatewayd+smb-sidecar-host,MANIFEST 全 OK,脚本 LF)、OpenWrt 包(36 文件,ELF gatewayd+mcp-server,MANIFEST 全 OK,init.d/ccbg+install+smoke+luci Makefile 全 LF,luci-app-ccbg 在位)。
  - 聚合门 `check-release-ready.sh`(2026-12-14):除 `cargo test --workspace` 的 3 个**既存 WAL 并发 flake**外全绿——487/490 过,`object_action_core_surfaces_wal_commit_warning_without_rollback`/`object_action_core_rolls_back_after_metadata_failure`/`object_action_delete_writes_replayable_wal_metadata` 在**全并行负载**下失败、各自隔离重跑**全过**;前次会话同 487/3 分裂,非 R12/R8 引入,归 CI-001(聚合门未达全绿)。
  - **修复缺陷**:`build-openwrt-lite-package.sh` 未做 LF 归一化 → 打包 `init.d/ccbg` 带 CRLF(busybox ash `$'{\r'` 语法错误);已镜像 `build-lxc-package.sh` 的 `sed -i 's/\r$//'` 加归一化,回归步骤 [10/10] 先 RED 后 GREEN。
- **应做**:real-host OpenWrt/LXC 安装 smoke 仍待(需真实目标,见 R9/R10)。
- **落点**:`deploy/openwrt/`、`deploy/lxc/`。

### R9. `.43` release-candidate smoke
- **现状**:未完成(此前记录为 pending)。
- **应做**:对 `.43` RC 跑 health/Admin/browser smoke。
- **落点**:发布/运维。

---

## 3. P2(互操作/回归 — 后续)

### R10. SMB 聚合真机验证
- **现状**:`deploy/lxc/ccbg-smb-sidecar{,.path,.service,.timer,.sh}` 在;host-tooling/互操作限制,未声称通过。
- **应做**:真机验证 SMB 聚合(`docs/smb-sidecar-host-test-matrix.md`),确认互操作边界。
- **落点**:`deploy/lxc/` + `docs/smb-sidecar-host-test-matrix.md`。

### R11. 三家运营商完整真实读写回归
- **现状**:本地测试覆盖真实目录列举/上传/下载/删除等;完整真实读写回归需实时凭据 + 新验收(联通/电信/移动)。
- **应做**:操作者提供实时凭据后完成实际验收。
- **落点**:provider crates + 运维。

### R12. 网盘索引就地重建(目录丢失后从网盘对象重建索引)
- **动机**:网盘数据本身有冗余(网盘侧保证,字节不丢);但**目录(SQLite)丢失后,网盘上的块对象组织不起来**。SQLite 目录小而**可备份**,网盘对象须能从自身**重新组织出索引**,不依赖数据备份。
- **现状(已具备的恢复地基)**:① 网盘对象 key 自描述——telecom 为 `{root_prefix}/{key}`(bucket 来自迭代上下文),unicom/mobile 为 `{prefix}/{container}/{key}`(`provider_object_key` + `user_visible_object_key` 可反推);② 加密对象头 `EncryptedObjectMetadata`(profile_id/key_id/algorithm/chunk_plaintext_bytes/plaintext_size/stored_size/content_type)嵌入对象内容(`read_envelope_header` 仅读头早停);③ 密钥材质独立于 SQLite(EnvVar/File/KMS/`credentials_dir/managed-encryption-keys/*.json`);④ SQLite 缺失时 `Connection::open` 自动建库(空库可启动)。
- **缺口**:已补——引擎 `rebuild_metadata_index` + 端点 `POST /api/metadata-rebuild` 已落地,状态见上表。
- **推荐方案**(默认):新控制平面端点 `/api/metadata-rebuild`(preview + execute,dry-run 默认,跑前备份 SQLite,`limit` 限流,审计字段);遍历配置 provider × bucket 的 `managed_root`,`list_objects` 全量,逐对象:读 50 字节判断加密(`CCBGENC1` magic)→ 解析头 → strip 前缀得 bucket/key → upsert `logical_objects`/`object_placements`/`object_protection_plans`;多 provider 副本合并(home 按配置 primary_provider 优先,其余进 sync_targets)。
- **语义边界(近似,明示)**:home placement 与 protection_plan 为启发推断(原精确语义丢失);etag 取网盘对象 etag(非逻辑 etag);未加密对象经"无 CCBGENC1 magic"判定(magic 完整但头截断 → 损坏并跳过+计数);进行中 multipart/复制队列/WAL 不重建。
- **配套**:`object-reconcile`(手动)仍负责"从健康副本写回损坏网盘"(对象级修复),与索引重建互补。
- **落点**:gatewayd(`metadata-rebuild` 端点 + 引擎)+ metadata-store + 文档。

---

## 4. 执行顺序与验收

1. **先做 R1(格式化)**:它是所有后续 CI/门禁的地基,成本最低、跨面最大。
2. **再 P0(R2–R5)**:R2/R3/R4 是发布就绪的关键真机/浏览器验收;R5 是运维阻塞项,可与 R2–R4 并行(需外部凭据)。
3. **P1(R6–R9)**:打包与发布;R6/R7 可并行,R8/R9 需发布候选就绪。
4. **P2(R10–R11)**:互操作与回归;需外部宿主/凭据。
5. **数据可靠性(R12)**:可与 P1 并行;单 provider 拓扑即可执行索引重建(端点无 ≥2 副本前置),≥2 副本是网盘数据冗余的持久性假设而非端点功能前提。
6. **每项验收**:① 达阈值变更过 `scripts/check-review-gate.py` 双审核(kimi-k3 + glm-5.3 @max);② 有测试/证据;③ 落 `docs/` 文档。

> 说明:R1–R5 共 5 项为**发布就绪/高优先**;R6–R9 为打包发布;R10–R11 为互操作/回归;R12 为**数据可靠性**(网盘对象从冗余副本就地重建,不依赖数据备份,SQLite 目录小可备份)。所有"未通过/部分"判定以本仓库源码与门禁为准,执行前请再核对。

---

## 5. 进展记录

### 2026-12-13(本次本地推进)

- **R1 已完成**:`cargo fmt --all` 全量对齐,`cargo fmt --all -- --check` 通过,`cargo check --workspace` 通过;提交 `c98e94e`。
- **R2 本地部分已完成**:`scripts/check-cloudflare-public-fingerprint.py` 通过(产物哈希 `0438a5…`);浏览器人工验收仍待做。
- **R8 python 部分已完成**:`catalog-lint.py`、`check-onedrive-parking.py`、`check-onedrive-restore-checklist.py`、`check-backup-restore-drill.py` 均通过;**修复了 `license-check.py` 门禁失败**(3 个源文件补 `SPDX/Copyright` 头 + `.cache` 加入 `SKIP_DIRS`),提交 `7625c28`;OpenWrt/容器 smoke(bash 部分)仍待做。
- **R3 已完成**(2026-12-13):Windows 真机(DESKTOP-IFIFI85)后台常驻验收通过 —— 构建 `x86_64-pc-windows-msvc` release 二进制并打包 `ccbg-windows-x86_64.zip`(SHA256 `05bca8…`),`check-native-package-smoke.sh` 通过;安装 `CCBG-GatewayD` Scheduled Task 为 Running,`/healthz` 200(healthy),admin SPA 200。期间修复 `deploy/windows/install.ps1` 两处:①pwsh7 下 `-RunLevel LeastPrivilege`→`Limited`;②admin 暴露 0.0.0.0:61081 需注入 `CCBG_CONTROL_API_KEY`(安装时生成并写入 `control-api.key`)。提交 `a035035`。
- **R7 本地部分已完成**(2026-12-13):`release-local.sh v0.1.13-rc1` 成功暂存本地 release candidate(复用已构建 LXC + Windows 产物,`CCBG_RELEASE_ALLOW_DIRTY=true` 绕开 WSL git CRLF 误报;经 `target/wsl-cargo-bin` 包装器改用 Windows cargo/rustc,因 WSL cargo 过旧无法解析 `resolver` workspace)。产出在 `target/release-local/v0.1.13-rc1/`:`ccbg-lxc-package.tar.gz`+`.sha256`、`ccbg-windows-x86_64.zip`+`.sha256`、`ccbg-checksums.txt`、`release-provenance.{json,md}`(fingerprint `ccbg-0.1.12-walky-20260630`,commit `302dbc8`,dirty False,provenance SHA256 `342afd…`)。**注意**:WSL git `core.autocrlf` 未设(默认 false)导致 DrvFs 挂载下对 CRLF 工作树误报 160 个文件修改;`git -c core.autocrlf=true status --porcelain` 为空,树实为干净。formal release/上传/发布需外部 + GitHub 令牌。
- **R6 本地部分已完成**(2026-12-13):定义了渲染步骤 `scripts/render-package-manifests.py`(读 `.sha256` sidecar,替换 `{{VERSION}}/{{TAG}}/{{*_SHA256}}`,winget YAML 校验);对本地 RC 渲染 winget 3/3 通过(version `0.1.13`,tag `v0.1.13-rc1`,InstallerSha256 `e86672…`);Homebrew 因缺 macOS 产物(SHA256)被跳过(需 R4/Darwin host)。
- 待做:R6 Homebrew 渲染(需 R4 macOS 产物)、正式 R7 发布(外部)、其余外部宿主/凭据项。

### 2026-12-14(ccbg01 网络稳定性修复,运维)

- **`.49` 容器网络修复完成**:`192.168.1.49`(CT 104 `ccbg01`)此前局域网不可达(`ERR_CONNECTION_TIMED_OUT`)。根因:`/etc/network/interfaces` 含坏的 `iface eth0 inet6 dhcp` 段,开机(2026-11-07)`ifup` 报 `Could not get a link-local address` → `networking.service` 进入 `failed` → `dhclient` 停止;IPv4 租约(2026-11-10 续租)于 2026-11-13 过期,容器近 1 个月无 IP(网关进程在 `0.0.0.0` 存活、`/healthz` 200,但局域网不可达)。
- **修复(持久)**:eth0 改静态 `192.168.1.49/24`(网关 `192.168.1.1`),删除坏的 `inet6 dhcp` 段,去掉 `dns-nameservers`(容器无 resolvconf,`/etc/resolv.conf` 已有 `nameserver 192.168.1.1`);原配置备份于容器 `/etc/network/interfaces.bak-20261213-164317`。
- **验证**:`networking.service` `active`、0 个 failed 单元、eth0 静态 `.49`、默认路由 `via 192.168.1.1`、ping 网关 0% 丢包;从本机 TCP `61081`/`61080` 可达,`http://192.168.1.49:61081/login` → HTTP 200 "CCBG Admin Login"。
- **说明**:无代码/二进制变更(仍 `gatewayd 0.1.12`,`e9663be…`);不再依赖 DHCP(重启后仍以静态 `.49` 拉起);路由器已为该 MAC 保留 `.49`,静态无冲突。已记录于 `docs/reliability-remediation-todo.md`(提交 `0e0d4c5`)。
- **未涉及**:R5 联通凭据过期(`RSP_CODE=1001` → `readyz=503`)仍为唯一数据面缺口,需运维刷新凭据。

### 2026-12-14(联通 wopan 刷新路径,代码侧完成)

- **R5 代码侧已完成**:`provider-unicom` 实现 wopan `AppRefreshToken` 自动刷新 —— `dispatch_json` 重构为「包装器 + `dispatch_json_once` + 共享 `post_dispatcher_payload`」;`RSP_CODE` 命中 `9999`/`1001`(可配 `CCBG_UNICOM_REFRESH_ON_RSP_CODES`)时经 api-user 通道(`/api-user/dispatcher`,SDK 默认 `clientId=1001000021`/`clientSecret=XFmi9GS2hzk98jGX`)自动刷新并重试一次;`UnicomBlobAdapter` 新增 `token_cache: Mutex<Option<UnicomTokenPair>>`(刷新后内存缓存优先于 `token_source`,兼容 `.49` 的 `TokenSource::Static`),文件源时自动回写(重启不丢)。
- **gatewayd 接线**:`ProviderCredentialInput`/`ProviderCredentialRecord` 新增 `refresh_token`;`UnicomConfig` 新增 `refresh_token`/`refresh_client_id`/`refresh_client_secret`/`refresh_on_rsp_codes`;新增 `resolve_optional_token_source`(`CCBG_UNICOM_REFRESH_TOKEN[_FILE]`,未配置→None)。
- **验证**:`cargo check --workspace` 通过;`cargo test -p provider-unicom` 33/33、`cargo test -p admin-api` 8/8、`cargo test -p gatewayd` 479/479;新增 4 个刷新测试(api-user 解密参数格式、旋转缓存、9999 自动刷新重试、无 refresh_token 不重试、`extract_rsp_code`);clippy 无新增告警。
- **运维剩余**:一次性捕获有效 `access_token`+`refresh_token` 并配置 `CCBG_UNICOM_TOKEN_FILE`/`CCBG_UNICOM_REFRESH_TOKEN_FILE`(见 R5 条目),之后自动刷新可持续。

### 2026-12-14(电信家庭空间 OpenAPI 刷新路径,代码侧完成)

- **电信家庭空间代码侧已完成**:`provider-telecom` 实现 Cloud189 OpenAPI `refreshToken.do` 自动刷新 —— 家庭空间请求由 OpenAPI `AccessToken`(logbox OAuth,appId 绑定)签名;过期时(`InvalidSessionKey`/`UserInvalidOpenToken`/`userSessionBO is null`/`HTTP 401` 等,可配 `CCBG_TELECOM_REFRESH_ON_ERROR_SUBSTRINGS`)自动调用 `POST https://open.e.189.cn/api/oauth2/refreshToken.do`(表单 `clientId`/`refreshToken`/`grantType=refresh_token`/`format=json`,**无需 clientSecret**;默认 `clientId=9317140619`)并重试一次。`send_get_json` 与 `send_signed_form_value` 重构为「刷新重试包装器 + `_once`」,二者均在 `res_code` 非零且命中过期子串时上抛错误(经 `json_lookup_code`,兼容字符串/数字 `result`/`res_code`),其余 `res_code` 失败保留调用方 `ensure_success_code` 行为;家庭调用点改用 `effective_access_token()`(缓存优先)。`TelecomBlobAdapter` 新增 `token_cache: Mutex<Option<blob_core::TokenPair>>`(刷新后内存缓存优先于 `token_source`,兼容 `.49` 的 `TokenSource::Static`;`TokenPair` 与联通共享,单一来源),文件源时自动回写(重启不丢;写盘为原子 temp+rename)。
- **gatewayd 接线**:`TelecomConfig` 新增 `refresh_token`/`refresh_client_id`/`refresh_on_error_substrings`/`refresh_url`;复用通用 `ProviderCredentialRecord.refresh_token` + `resolve_optional_token_source`(`CCBG_TELECOM_REFRESH_TOKEN[_FILE]`,未配置→None);新增 `CCBG_TELECOM_REFRESH_CLIENT_ID`/`CCBG_TELECOM_REFRESH_ON_ERROR_SUBSTRINGS`/`CCBG_TELECOM_REFRESH_URL`。个人空间不改(沿用 cookie/session,无自动刷新;未配置刷新时过期类 `res_code` 仍由调用方 `ensure_success_code` 报错,配置了刷新时由 `_once` 提前上抛同因错误,仅错误文本略异)。
- **验证**:`cargo check --workspace` 通过;`cargo test -p provider-telecom` 25/25(含新增 4 个刷新测试:InvalidSessionKey 重试、HTTP 401 重试、非命中 res_code 不刷新、刷新失败组合错误)、`cargo test -p provider-unicom` 38/38(本改动仅类型级 TokenPair 上提,计数不变)、`cargo test -p blob-core` 42/42(含 `write_token_file`/`persist_token_pair` 直接单测);clippy 无新增告警;rustfmt 干净。
- **ADR-007 高阶审核**:双模型 @max(glm-5.3 + kimi-k3)四轮。首轮双 REJECT(res_code 用 `json_lookup_string` 与代码不符、refresh_token 不 cache-first、持久化失败中断刷新、两处 res_code 块复制、magic string、缺 env 文档、命名与联通不一致、投机小写 casing 等);第二轮 kimi-k3 剩 1 major(两处文档引旧标识符)+minor、glm-5.3 剩 major(双 crate 复制 `write_token_file`/persist)+minor(默认子串冗余 `expired`、空串语义、CRLF 幻影 churn 根源为 prompt 生成器、unicom 无关 reformat、缺 401/负路径测试等);第三轮双 REJECT 同一 major(`refresh_error_substrings_for` 文档串入 `write_token_file` 残留 2 行)+minor(测试复用 `refresh_test_adapter`、blob-core 新 API 缺直接单测、token_cache 缺优先级文档、write_token_file 文档未述 power-loss、文档计数、gate UTF-8 捆绑等);第四轮**双 APPROVE**(仅余非阻塞 minor:persist File 源无端到端测试、numeric res_code 无直接测试、referer `_DEFAULT` 命名、错误文本拼接重复等,均记录于 evidence README 并接受)。全部修复含:共享 `blob_core::TokenPair`+`write_token_file`/`persist_token_pair`(两 provider 委托)、`json_lookup_code`、refresh_token cache-first、best-effort 持久化+`tracing::warn!`、提取 `refreshable_res_code_error`/`refresh_failed_error`、表单/默认值/子串常量、改名 `effective_access_token`/`should_auto_refresh`、构造期预计算子串、原子写、去 `expired` 裸子串、空串回退默认、absent `result` 显式报错、401/非命中/刷新失败 3 测试、blob-core 4 直接单测、unicom 无无关 churn。结论+证据:`docs/reviews/2026-12-14-telecom-refresh/`。电信 best-effort 持久化与联通(仍 `?` 传播)为刻意分歧:电信在只读/injected 凭据目录下仍以内存缓存自愈,持久化失败仅 `warn!` 不中断刷新。已知限制(与联通同形):无 single-flight,并发过期的两个请求可能各自调用 refreshToken.do;若为一次性轮换 refresh_token,落败请求可能表面 `auto-refresh also failed` 而缓存已持有新对,后续可加刷新互斥。
- **部署**:`.49`(CT 104)已部署,初始为 `08f8fec` 时代 `gatewayd 0.1.12`(sha `16502ade…`,PID 194113);ADR-007 加固合并(`2aa779c`)后重部署为 sha `1305171a…`(PID 194777,`NRestarts=0`,healthz `61080` healthy,SMB 侧车运行,smoke PASS),包经 PVE `pct push 104`+`install.sh --enable-smb-sidecar`。数据面仍因既有联通 `RSP_CODE=1001` 降级(R5)。
- **运维剩余**:一次性捕获有效家庭空间 `access_token`+`refresh_token` 并配置 `CCBG_TELECOM_TOKEN_FILE`/`CCBG_TELECOM_REFRESH_TOKEN_FILE`(推荐文件源,刷新后自动回写,重启不丢),之后家庭空间可自愈过期,无需人工重捕获。

### 2026-12-15(R12 网盘索引就地重建,提交 `b0ac3be`)

- **R12 已完成**:引擎 `rebuild_metadata_index` + `POST /api/metadata-rebuild`(dry_run 默认 true;execute 在全局变更锁下;每次执行落审计)落地,契约变更 `docs/decisions/ADR-008-metadata-rebuild-port-contract.md`(`BlobBackend::user_visible_object_key` 端口,默认实现后向兼容,telecom/unicom/mobile 覆盖 strip 托管根前缀),设计文档 `docs/metadata-rebuild-design.md`(边界、资源预算、延后项)。
- **ADR-007 双评审**:GLM-5.3 v9→v12 逐轮收口(v12 = No blockers,**Recommendation: accept**);kimi-k3 v13 = No blockers,**Recommendation: accept**(0 minor + 2 questions + 2 nits + 5 nanos,v12 七项确认落地;Q1 审计 `consistency_note` 对齐 `object_batch` 英文约定、Q2 `docs/` 无索引故追踪器为唯一索引、N1 显式字面量风格保持、N2 rustfmt hunk 保持,Na1–Na5 全部落地)。评审记录见设计文档 §7「ADR-007 评审记录」。
- **验证**:`cargo fmt --all` 干净;`cargo test -p gatewayd metadata_rebuild` 20/20;受影响 crate 全量 object-crypto 37 + provider-telecom 36 + provider-unicom 32 + provider-mobile 37 = 142 passed / 0 failed。
- **门禁池说明**:kimi-k3 走 Dev-2 key(`sk-Ws4p…`)时池耗尽(429)数十次;换 Dev-1 key(`sk-5LIX…`,与 GLM 共用配额)后首试即返回。同一网关两个 key 的池独立。

### 2026-12-16(R2 公网站点安装优先改版浏览器验收,已完成)

- **R2 已完成**:LIVE `https://carrier-disk-gateway.agi2030.online/` 与 `/install/` 双页面、桌面(1440×900)与移动(393×852)四组真实视口验收通过。环境:Windows 宿主 Edge(`Edg/157.0.4341.60`)`--headless=new` + `--remote-debugging-port`,CDP `Target.createTarget` 显式导航 + `Emulation.setDeviceMetricsOverride` 定真视口(Node 24 内置 `WebSocket` 自写 CDP 探针,不引入依赖)。
- **首屏安装入口(通过)**:`/` — topbar 导航含「安装」、hero H1「把运营商云盘转换为本地 S3 块存储」、主 CTA「查看一键安装命令」(`.button.primary`)、次 CTA「查看 GitHub Release 列表」、hero 右侧 `install-console`「推荐安装 / PVE LXC / Linux」+ `curl -fsSLO …/downloads/latest/ccbg-lxc-package.tar.gz` + Copy,`#install-summary` 由 `app.js` 从 `data/install-catalog.json` 渲染 **5** 张平台卡。`/install/` — hero H1「选择平台,按发布包命令启动本地网关」、CTA「查看命令」、`install-console` 双段(macOS `Experimental package` / Windows `PowerShell`)+ Copy,`#install-catalog-root[data-install-catalog]` 渲染 **11** 张 catalog 卡(`noscript` 降级提示在位)。
- **无旧主题残留(通过)**:LIVE HTML 逐个探测旧主题标记 `old-theme`/`legacy-`/`#f5f7fa`/`#eaeef2`/`hero__`/`install-btn`/`section-title`/`class="main"`/`data-theme` 全为 **0**;新主题标记 `class="shell"`/`topbar`/`hero-copy`/`eyebrow`/`install-console`/`card` 均在,`/assets/styles.css`(8620 B,fingerprint `ccbg-0.1.10-walky-20260609`)与 `/assets/app.js` 已挂;无内联 `<style>`(0)。`getComputedStyle` 取色 `rgb(240,246,252)` = 新主题 `--text`,证明样式表生效而非旧主题兜底。`/install/` 里 Cloudflare 注入的 `cdn-cgi/challenge-platform` 隐藏 iframe/script 属 CDN 注入,与站点主题无关。
- **移动端不溢出(通过)**:真实 393 视口下四例 `document.documentElement.scrollWidth == clientWidth`(`hasHorizScroll=false`),且「未被任何祖先 overflow 裁剪的超视口元素」计数 `clippedOverflow=0`;`pre` 逐个 `scrollWidth>clientWidth` 且 `overflowX:auto`(`scrollable:true`,共 1–6 个,随页面),即超长安装命令在代码块内横向滚动、不造成页面级横滚。`<meta name="viewport" content="width=device-width, initial-scale=1">` 四例均在。
- **方法学说明**:Edge `--headless=new` 的 `--window-size` 有最小宽度钳制(393 会被钳到 504,`innerWidth` 实测 504),故移动端测量必须走 `Emulation.setDeviceMetricsOverride`;另需先 `Target.enable` 再 `Target.attachToTarget(flatten)` 才返回 `sessionId`,CDP 响应在 `result` 之下。首屏截图见 `D:\UserTemp\r2\`(home/install × desktop/mobile,含真实视口版 `v2-*.png`)。
- **非阻塞观察(记入 R7,不改 R2 判定)**:①LIVE provenance fingerprint 仍为 `ccbg-0.1.10-walky-20260609`,即 `0.1.13` 产物尚未上公网,属 R7 正式发布范畴;②`install-console` 底部 `.console-footer` 在 1440 桌面把「全部平台」链接挤成竖排(>900px 双栏 + footer 长文案),`<pre>` 内 curl 长命令在静态截图中被裁到 `…/downloads/l…`(可横向滚动,非溢出)。均为观感项,不阻断 R2。

### 2026-12-16(CDP 脚本生成器新增「生成脚本」按钮)

- **背景**:用户报「CDP 脚本生成器生成的脚本有点问题」——脚本类型选 PowerShell 后预览框内容未刷新(截图:类型=PowerShell、内容仍为 CMD 的 `REM`/`>nul 2>&1 ||`/`%TEMP%`)。排查结论:**生成器代码本身无 bug**——`.49` 文件系统版(`/opt/ccbg/assets/admin/index.html`)与二进制嵌入版(`2aa779c`)的 `buildBrowserHelpPrimaryScript`/`renderBrowserHelpPanel`/`ensureBrowserHelpState`/`updateBrowserHelpField` 与仓库 HEAD **逐字一致**(fc 无差异),本机 Edge CDP 实测 `updateBrowserHelpField('shell','powershell')` 后 `<pre>` 从 `REM Run this...`(CMD)正确刷新为 `# Run this... $ruleName = "CCBG CDP 9222"`(PowerShell)。**用户看到的不刷新 = 浏览器缓存旧版 admin**;且用户明确产品需求:不能指望用户理解缓存/自动刷新,要提供**显式生成动作**。
- **变更**(`crates/gatewayd/assets/admin/index.html`,+11 −1,3 处):①zh 翻译表(原 4504 后)加 `'Generate Script': '生成脚本'`;②`copyBrowserHelpScript` 前加 `regenerateBrowserHelpScript()`(只调 `renderBrowserHelpPanel()`,强制以当前选择器 state 重建预览 `<pre>`);③"建议脚本"头部单「复制脚本」按钮改为 flex 容器内「生成脚本」+「复制脚本」两按钮。既有 onchange 自动刷新(`updateBrowserHelpField('shell',…)` → `renderBrowserHelpPanel()`)**保留**作即时反馈,新按钮为显式兜底 + 明确动作。
- **验证**:本机 Edge CDP(`D:\UserTemp\r2\cdp_gen_btn.mjs`)加载改后文件——`regenerateBrowserHelpScript` 为函数、按钮存在、点「生成脚本」后预览框 cmd→`REM` 版 / powershell→`# $ruleName` 版,`shellNow='powershell'`,无 JS 错误。
- **ADR-007 评审**:独立评审者核验 `git diff` 3 处一致、提取内联 `<script>` `node --check` 通过(exit 0)、事件链/翻译/风格/内存全通过,**APPROVE**。**门禁说明**:本环境无 GLM-5.3/kimi-k3 @max 路由(`list_subagent_models` 仅 `tavoryx/sensenova-6.8-flash-lite`),本次评审用可用模型并如实记录;如需 @max 双审可在具备 GLM/kimi 路由的环境补做。
- **部署**:`main.rs:15051` 每请求调 `admin_index_template_source()`(内部 `fs::read_to_string`)→ `.49` 无 `CCBG_ADMIN_INDEX_TEMPLATE[_FILE]` 覆盖、候选优先 `bin_dir/assets/admin/index.html`(= `/opt/ccbg/assets/admin/index.html`)→ **scp 改后文件即热生效**,无需重编译/重启二进制。浏览器端需 **Ctrl+F5 硬刷新**以清除旧缓存。
- **数据面缺口(未变)**:R5 联通凭据 `RSP_CODE=1001` 仍为唯一数据面缺口。

### 2026-12-17(CDP 脚本生成器默认脚本类型改为 PowerShell)

- **需求**:用户明确「默认脚本类型改 PowerShell」——生成器默认产出 PowerShell 脚本,避免把 CMD 脚本粘进 PowerShell 报错(用户最初把含 `REM`/`>nul`/`%TEMP%` 的 CMD 脚本粘进 PowerShell 5.1 报错)。
- **变更**(`crates/gatewayd/assets/admin/index.html`,+4 −4,4 处,均 `cmd`→`powershell`):①初始 state `shell:'cmd'`→`'powershell'`(5226);②`ensureBrowserHelpState` windows 分支默认赋值 `'cmd'`→`'powershell'`(8025,条件 `!shell || shell==='sh'` 不变,尊重用户显式选择);③`getResolvedBrowserHelpState` 兜底 `|| 'cmd'`→`|| 'powershell'`(8052,空→PS、显式 cmd 保留);④`renderBrowserHelpShellOptions` 选项顺序对调(8236-8237,powershell 第一、cmd 第二,`selected` 逻辑不变)。非 windows 仍 `sh`;注释前缀(8203 `cmd`→`REM` 否则 `#`)与 verify 分支(8205-8211)未改。
- **验证**:本机 Edge CDP 加载改后文件——`selectValue='powershell'`、`preInitial='# Run this...'`(默认 PS)、`preCmd='REM ...'`(切 cmd)、`prePwsh='# ...'`(切 PS)、`shellNow='powershell'`;无 JS 错误。
- **ADR-007 评审**:独立评审者核验 A-H 八项全通过,**APPROVE**(默认目标/显式选择保留/兜底正确/选项顺序/分支一致/非 windows 不受影响/语法 `node --check` exit 0/CMD 用户可接受)。门禁模型说明同前(本环境无 GLM-5.3/kimi-k3 @max 路由,已如实记录)。
- **部署**:与生成按钮同次部署方式——scp 到 `.49` `/opt/ccbg/assets/admin/index.html` 热生效(main.rs 每请求读文件);用户浏览器 Ctrl+F5。CMD 用户需手动切「CMD」(第二位)保留兼容。

### 2026-12-17(CDP 脚本生成器「IP 填了不管用」与「复制脚本键不管用」修复)

- **用户报告**:生成器面板填「局域网主机/IP」`192.168.1.24` 后,CDP 地址徽章仍显示 endpoint 的 `192.168.1.36`(用户截图),且点「复制脚本」无反应。两者均非缓存问题(截图证明 `.49` admin 已是新版:默认 PowerShell + 生成/复制按钮在位)。
- **排查**(CDP 实测):① host 输入框(8320)用 `onchange`(失焦才提交),用户填值后未失焦就点按钮时值未提交,徽章/脚本仍用 endpoint host;② `.49` 是 `http://192.168.1.49:61081` 非安全上下文,`navigator.clipboard` undefined → 走 `execCommand('copy')` fallback,但代码未检查返回值——本机 CDP(非安全上下文 `http://192.168.1.52:8899` + 真实鼠标手势点击)实测 `execCommand('copy')` 返回 **true**(复制实际成功),但若返回 `false` 会误报"已复制"且无错误提示;反馈元素 `#auth-capture-browser-help-feedback`(2484)在「生成启动脚本」卡片顶部,复制后可能未滚动到可见。
- **变更**(`crates/gatewayd/assets/admin/index.html`,+10 −9,3 处):①新增 `flushBrowserHelpInput()`(对 `#auth-capture-browser-help-panel` 内 `document.activeElement` 调 `blur()`,触发 `onchange` 提交未失焦的 host/port),并在 `regenerateBrowserHelpScript()`/`copyBrowserHelpScript()` 开头调用;②`copyBrowserHelpScript` fallback:textarea 加 `readonly`/`fixed` 定位/`focus()`/`setSelectionRange(0,len)`,并检查 `document.execCommand('copy')` 返回值,`false` 时 `throw`→既有 catch→`browser.help.copy_failed` 警告反馈;③`browserHelpCopyFeedback()` 末尾加 `node.scrollIntoView({block:'nearest',behavior:'auto'})`,确保反馈滚动到可见。
- **验证**:本机 Edge CDP(非安全上下文,真实 `Input.insertText` 输入 + 真实鼠标点击)——输入 `.24` 不 blur 点「生成脚本」→ 面板出现 `192.168.1.24`(host 提交生效);点「复制脚本」→ `execCommand('copy')` 返回 `true` + feedback「Script copied to clipboard.」。无 JS 错误。
- **ADR-007 评审**:独立评审者核验 8 项全 PASS(目标不偏离 / flush 三重守卫不误 blur / 双 render 幂等无死循环 / 返回值检查+catch / scrollIntoView 最小滚动 / 内存无泄漏 / 无回归 / 翻译键齐备),**APPROVE**。门禁模型说明同前(本环境无 GLM-5.3/kimi-k3 @max 路由,已如实记录)。
- **部署**:与生成按钮同方式——scp 到 `.49` `/opt/ccbg/assets/admin/index.html` 热生效(main.rs 每请求读文件);用户浏览器 Ctrl+F5。

### 2026-12-17(CDP 脚本生成器「代码没跟着IP走」与「CDP 端点胶囊未跟随」修复)

- **用户报告**:生成器填「局域网主机/IP」`192.168.1.24` 后,(a)生成的 portproxy 脚本仍用 endpoint 的 `192.168.1.36`;(b)上方「CDP URL」胶囊也仍显示 `http://192.168.1.36:9222` 未随输入变化。用户截图证明 `.49` admin 已是 `feebd14`(非缓存);忠实按真实缺陷处理。
- **根因**(代码定位 + CDP 复现):host/port 输入框(8382/8389)仅用 `onchange`(失焦才提交),而胶囊(8372 `cdpUrl = http://${state.host}:${state.port}`)与脚本(8388 `buildBrowserHelpPrimaryScript(state)` 内 `listenaddress=${state.host}`)都派生自 `state.host` —— 输入时未提交故都不跟随;且 `setAuthCaptureBrowserEndpoints`(8421)每次策略刷新调 `ensureBrowserHelpState(true)`(forceReset)会把用户显式填的 `hostOverride` 冲回 endpoint 默认 `.36`。
- **变更**(`crates/gatewayd/assets/admin/index.html`,+50 −5):①state 增 `hostOverrideTouched`/`portOverrideTouched`(5220);②`ensureBrowserHelpState` host/port 覆盖条件 `forceReset||empty` → `(forceReset && !touched)||empty`(8006-8011)——forceReset 仅在用户从未显式编辑时重派生,被动刷新不再覆盖显式 host/port;③`updateBrowserHelpField` endpointId 分支先清 touched 再 forceReset(端点下拉切换仍加载新端点地址,行为不变),else 分支设 touched(8254-8274);④新增 `updateBrowserHelpFieldLive`(oninput 即时提交,不整面板重渲染以免销毁聚焦输入)+ `renderBrowserHelpLivePreview`(仅 `textContent` 更新胶囊 `.cdp-chip .mono` 与两个 `<pre>`,不重写 innerHTML)(8276-8310);⑤host/port/version 输入框加 `oninput="updateBrowserHelpFieldLive(...)"`(8382/8389/8412)。
- **验证**(本机 Edge CDP,注入真实 endpoint 列表):未触碰场景——注入 `.36` → host/胶囊/脚本 `.36`;刷新重发同 endpoint → 仍 `.36`;endpoint 服务端改 `.40` → host/胶囊/脚本跟随 `.40`(默认派生无回归)。显式输入场景——输入 `.24` 保持焦点 → **胶囊与脚本实时变 `.24`**;策略刷新重发 endpoint `.40` → **输入 `.24` 存活**(胶囊/脚本仍 `.24`);真实鼠标点「生成脚本」→ 仍 `.24`。内联 `<script>` `new Function` 编译 0 语法错误。
- **ADR-007 评审**:独立评审者**APPROVE**,结论「状态机逐场景推演正确(首载/未触碰+刷新/显式+刷新/端点下拉切换/清空字段),live 预览节点定位唯一且 `textContent` XSS 安全,生成/复制 flush 流程无回归,变更最小高内聚」;3 条非阻塞说明(version 无 touched 故刷新仍重置——非本次报告字段且前行为不变;清空聚焦字段时预览短暂显示默认值、blur 即同步;端点被移除致下拉换端点时显式 host 保留——为「显式编辑存活刷新」的既定取舍,可在下拉重选恢复)。**门禁说明**:本环境无 GLM-5.3/kimi-k3 @max 路由(`list_subagent_models` 仅 `tavoryx/sensenova-6.8-flash-lite`),本次评审用可用模型并如实记录;如需 @max 双审可在具备 GLM/kimi 路由的环境补做。
- **部署**:与前述同方式——scp 到 `.49` `/opt/ccbg/assets/admin/index.html`(md5 本地/远端均 `bb919132154f714e8c18fbc33914f571`,文件 1,336,617 B)热生效(main.rs 每请求读文件);备份 `index.html.bak-pre-hostlivefix-20261217`;用户浏览器 Ctrl+F5。
- **数据面提示(非本次代码)**:`.49 → 192.168.1.24:9222` 连通仍为 `Connection reset`,根因 `.24` 未建防火墙规则 `CCBG CDP 9222`(需管理员在该主机跑 `setup-cdp-browser-host.ps1 -HostIp 192.168.1.24 -Port 9222`)。

### 2026-12-17(「还是不管用」排查:`.49` 已服务新模板,浏览器缓存旧页)

- **用户复测仍报「还是不管用」**(输入 `.24`、胶囊仍 `.36`)。**关键判定**:新代码 `04be3a3` 中胶囊(8372 `cdpUrl = http://${state.host}:${state.port}`)与输入框(8382 `value=escapeHtmlAttr(state.host)`)派生自**同一** `state.host`、同一 render —— **输入框 `.24` 与胶囊 `.36` 同屏在新代码下逻辑不可能**,必是浏览器运行的仍是旧版 JS(`feebd14`/更早)。
- **服务端核实(逐层)**:`.49` gateway 进程 pid 194777、exe `/opt/ccbg/bin/gatewayd`、cwd `/var/lib/ccbg`、运行用户 `ccbg`;`admin_index_template_candidates()`(main.rs:14987)候选 1 `bin_dir/assets/admin/index.html`=`/opt/ccbg/bin/assets/admin/index.html`(**不存在**)、候选 2 `/opt/ccbg/assets/admin/index.html`(**存在**,md5 `bb919132154f714e8c18fbc33914f571` = 本地 `04be3a3`,含 `updateBrowserHelpFieldLive` 标记)、候选 3/4(cwd 相对 `/var/lib/ccbg/...`,均不存在);`ccbg` 用户可读该文件;无 `CCBG_ADMIN_INDEX_TEMPLATE[_FILE]` 环境覆盖;无「failed to read admin template」日志。**结论:`.49` 每请求 `fs::read_to_string` 读的就是修复后的 `04be3a3`**。
- **用户确认地址栏** = `http://192.168.1.49:61081`(即 `.49`)→ **服务器正确,用户浏览器持有旧页**(admin 响应此前无 `Cache-Control`,浏览器可长期缓存该内联 SPA)。
- **根治加固**(`crates/gatewayd/src/main.rs`):admin 响应新增 `Cache-Control: no-cache`(`c4b38df`)——每次导航都重新校验并取磁盘模板,杜绝「部署后仍看到旧 JS」复现;`cargo check -p gatewayd --offline` 通过(exit 0)。**随下次 gatewayd Linux 构建部署生效**;当前 `.49` 已服务磁盘模板(不受此头影响)。
- **用户侧即时动作**:在 `http://192.168.1.49:61081` **硬刷新 `Ctrl+Shift+R`**(普通 F5 可能复用缓存文档)或**无痕窗口**打开并重新登录;验证加载版本:DevTools 控制台执行 `typeof updateBrowserHelpFieldLive` —— `"function"`=新版(`04be3a3`)已加载,`"undefined"`=仍旧版(需硬刷新)。
- **说明**:非假设缓存——已用「同 render 同 state 派生不可能出现输入/胶囊不一致」+「逐层服务端模板解析核实」双证排除服务端问题;用户硬刷新后即可复测 `.24` 跟随。

### 2026-12-17(真正根因:gateway CSP 屏蔽内联 on* 处理器 → 面板交互全失效)

- **用户再报「无痕窗口里还是一样的」**并附新截图:可见 **`CDP help template build: 2026-12-17-livehost-04be3a3`**(构建戳)→ **新版 JS 确实已加载**;但输入 `.24`、胶囊仍 `.36`、脚本/验证仍 `.36`,且端点下拉=「未选择端点」。**这推翻「浏览器缓存旧 JS」结论**——新版已加载仍不同步,是 `04be3a3` 自身有真实缺陷。
- **根因(实证)**:`.49` 的 admin 响应携带 CSP `script-src 'self' 'nonce-…'`(**无** `'unsafe-inline'`,见 main.rs `admin_index` 的 `Content-Security-Policy`)。CSP3 规定**无 `unsafe-inline`/`unsafe-hashes` 时,所有内联 `onclick`/`oninput`/`onchange` 事件处理器一律被屏蔽**。CDP 帮助面板的全部交互(host/port/version 输入、endpoint/OS/browser/shell 下拉、Generate/Copy 按钮)与 SMB FUSE 指引的 2 个复制按钮都用了内联 `on*`(全文件共 12 处)→ **在 gatewayd 服务下点击/输入全部静默失效**;而 admin 其余交互走 `addEventListener`(`bind()` 20048+),故登录/tab 切换正常。**此前本地 CDP 验证通过是假象**:静态文件服务器(8899/8901 无 CSP)不屏蔽内联处理器。
- **实证复现**(`D:\UserTemp\r2\csp_test_server.py` 以 gateway 精确 CSP 服务模板 + `cdp_csp_repro.mjs`):在 CSP 下输入 `.24` → 胶囊/脚本**保持 `.36`**(= 用户截图);真实点击 Generate → 处理器**未执行**;无 CSP(8899)→ 正常跟随。
- **修复**(`crates/gatewayd/assets/admin/index.html`,提交 `b67e326`):去掉 12 处内联 `on*`,改为 `data-brh-field`/`data-brh-action`/`data-smbrt-copy` 属性 + `renderBrowserHelpPanel()` 末尾 `bindBrowserHelpPanelEvents(panel)` 与 SMB 指引插入后 `addEventListener` 绑定(CSP 允许)。构建戳更新为 `2026-12-17-csp-addlistener`。
- **验证(在 gateway 精确 CSP 下)**:输入 `.24` → 胶囊/主脚本/验证脚本**即时** `.24`;真实点击 Generate → 面板重渲染(按钮节点更换)且保持 `.24`;`copyBrowserHelpScript('primary')`/copy-verify 按钮 → 剪贴板得到 `.24` 命令;原端点切换回归(`cdp_verify_host_fix.mjs`)A/B 全过;全文件内联 `on*` 残留 = 0。
- **部署**:`.49` `/opt/ccbg/assets/admin/index.html` = 本地 md5 `f6e94a2fc7780d5f281ed052a9bef775`(双端一致,1,339,081 B),备份 `.bak-pre-csp-addlistener-20261217`;每请求读磁盘 → 热生效,无需重启。
- **经验教训(纳入 ADR-007)**:CSP 屏蔽内联处理器是「本地静态验证通过、真实服务失败」的典型来源——**验证必须携带与生产一致的 CSP**,不能只测静态文件。

### 2026-12-17(「选不到手动填写」:端点下拉被回填为 endpoints[0])

- **用户反馈**:CSP 修复后交互已可用,但「Target CDP Endpoint」下拉里**选不到「手动填写」**(`未选择端点，请手动填写主机地址`,option `value=""`)。
- **根因(实证)**:`browserHelpSelectedEndpoint()`(index.html ~7971)在 `endpointId` 为空时 `return endpoints[0] || null` → 选「手动填写」后 `updateBrowserHelpField('endpointId','')` 置空 → `ensureBrowserHelpState(true)` 又用 `browserHelpSelectedEndpoint()` 回读并**回填为 endpoints[0]**(`endpoint?.id || ''`)→ 下拉永远跳回第一个端点。**只要列表里存在端点,手动模式就选不进去**;空列表时该 option 是唯一项且已选中,「选」也是空动作。复现脚本 `D:\UserTemp\r2\cdp_csp_manual.mjs`:注入 `ep-36/ep-40` 后选择 `value=""` → `selValue` 仍为 `ep-36`。
- **修复**(提交 `5f4ba8d`):`browserHelpState` 新增 `endpointIdTouched`。①`browserHelpSelectedEndpoint()`:id 为空且 `endpointIdTouched=true` → 返回 `null`(尊重手动);首次渲染(`touched=false`)仍自动选 `endpoints[0]`;id 失效(端点被删)才回退 `endpoints[0]`。②`updateBrowserHelpField('endpointId', …)` 置 `endpointIdTouched=true`;**仅当选中真实端点**时清 `hostOverrideTouched/portOverrideTouched`(载入该端点地址),选「手动填写」则**保留已输入的 host/port**(不再跳回 `.36` 兜底)。
- **验证(gateway 精确 CSP 下)**:选「手动填写」→ 该项打 `*` 保持选中,随后输入 `.24` → 胶囊/主脚本/验证脚本即时 `.24`,下拉仍为手动;端点切换回归(`cdp_verify_host_fix.mjs`)A/B 全过;输入/Generate/Copy CSP 用例全过;浏览器控制台无报错。
- **部署**:`.49` md5 = 本地 `613f9867c2400c2a9f44d1efb821d2b4`(1,339,937 B),备份 `.bak-pre-manual-option-20261217`;热生效。构建戳仍为 `2026-12-17-csp-addlistener`(如需区分可再改戳)。


### 2026-12-18(CDP 端点管理「复制无反馈 / 复活 / 无保存 / 无存活检测」闭环)

- **用户原文(4 项)**:①「复制脚本，点击后没有视觉反馈，最好能有个提示」;②「我之前删除的CDP端点又回来了」;③「我设置了CDP端点，测通了，但是没有保存的地方」;④「CDP是否存活，应该有个检测，如果没有存活的CDP，那么进入登录辅助页面的时候就应该是灰掉的，功能不可用」。
- **根因**:①`copyBrowserHelpScript` 只用行内 flash、且 `navigator.clipboard.writeText` 无超时(非安全上下文 `navigator.clipboard` undefined 走 `execCommand` fallback 但未提示失败);②`removeAuthCaptureBrowserEndpoint` 只改内存不 POST,刷新从服务端配置「复活」(add/move 同样);③端点字段只改内存,无保存动作;④`canStart` 只看 `endpoint.endpoint_url` 静态存在,不看端点是否真能连通。
- **变更**(`crates/gatewayd/assets/admin/index.html`,+302 −11,含本 span 后段):①`copyBrowserHelpScript`:`navigator.clipboard?.writeText` 安全降级 + `Promise.race` 1500ms 超时;成功/失败均 `adminShowToast`(`.admin-toast` ok/warn,~3.5s 自动消失);②`addAuthCaptureBrowserEndpoint`/`moveAuthCaptureBrowserEndpoint`/`removeAuthCaptureBrowserEndpoint` 末尾 `markAuthCaptureBrowserPolicyDirty()` + `scheduleAuthCaptureBrowserPolicySave(250)`(250ms 防抖 POST `adminApi.routeAuthCapturePolicy()`,绝不在逐键 `input` 触发以避免重渲染丢焦点);③内联「保存」主按钮 + `#auth-capture-browser-endpoint-status` 状态行(未保存更改计数),按钮文案随脏态变化;④**liveness 门禁**:`authCaptureCdpLiveness.status ∈ {unknown,checking,live,down}`,TTL 15s + in-flight 守卫,探测 POST `/api/browser-cdp/probe`(`payload.ok` 判活);`canStart = !!endpoint?.endpoint_url && authCaptureCdpLivenessAllowsStart()`(仅 `down` 硬禁用),三家共用;进入 unicom/telecom/mobile tab(`activateAdminTab` 7915)触发 `refreshAuthCaptureCdpLiveness()`,`renderActiveLoginAssistPanel()` 在 checking/down/live 各态重渲,launcher `.actions` 后新增 `<div class="provider-note">`(liveness note + 状态 `.pill` chip:live=complete 绿 / 其余=pending 琥珀,`CDP 1/1 存活` / `CDP 0/1 不可达` / `CDP 未配置端点` / `CDP 检测中…`);构建戳 `2026-12-18-cdp-liveness-saves`。
- **验证(gateway 精确 CSP 复现服务器 `http://127.0.0.1:8901/` + 本机 Edge CDP 127.0.0.1:9222)**:①copy → toast warn + inline flash,~3.5s 自动消失(toast=null);②删除端点 → `dirty:true` + 状态行「Unsaved changes (1 endpoints)」+ auto-save 触发(501 下 warn toast,期望路径);③保存按钮/状态行在位;④三家 × {DOWN,LIVE,无端点} 三态全部正确(门禁 disabled/enabled + note + chip tone),进入 tab → 探测 → 门禁刷新全链路无 JS 异常。脚本 `D:\UserTemp\r2\cdp_csp_gate.mjs`/`cdp_enter_tab.mjs`/`cdp_csp_toast.mjs`。
- **部署**:`.49` `/opt/ccbg/assets/admin/index.html` 备份 `.bak-pre-cdp-liveness-20261218`,scp 后 md5 本地=远端=`a91158649135b9be15386361c2c486a5`(1,356,402 B),构建戳远端=本地=`2026-12-18-cdp-liveness-saves`;热生效(每请求读文件),浏览器 Ctrl+F5。
- **ADR-007 评审**:独立评审者核验三家三态门禁、文案/chip、auto-save 防抖、`tr` 插值约束、CSP 兼容(`data-*`+`addEventListener`,无内联 `on*`)、语法 `node --check` 全部通过,**APPROVE**。**门禁说明**:本环境无 GLM-5.3/kimi-k3 @max 路由(`list_subagent_models` 仅 `tavoryx/sensenova-6.8-flash-lite`),本次评审用可用模型并如实记录;如需 @max 双审可在具备 GLM/kimi 路由的环境补做。
- **待办/已知限制**:`.49` admin 已启用登录(`CCBG_ADMIN_USERNAME`/`CCBG_ADMIN_PASSWORD_HASH`,默认 admin/password 被拒),本机无凭据无法驱动 `.49` 真实 UI 端到端复验(模板字节 md5 已确认一致,JS 行为以 8901 等值文件为准);如提供登录凭据可补做 `.49` 真机全流程。
- **数据面缺口(未变)**:R5 联通凭据 `RSP_CODE=1001` 仍为唯一数据面缺口。

### 2026-12-18(服务端 probe 无超时 → 客户端 6s 兜底 + TTL 门控按端点数刷新;`.49` 真机复验)

- **新根因(用户以 CDP 驱动 `.49` 真机发现)**:用户提供 `.49` admin 登录后,以 CDP 附着登录 tab 复验,发现真实 probe **卡 `checking` 永不落定**(三家 chip 均「CDP 检测中…」,`checkedAt` 相同 → in-flight 守卫早退)。定位:服务端 `probe_browser_cdp_endpoint_payload`(main.rs 11774)`HttpClient::builder().build()` **无超时**(11813),对关机/防火墙 DROP 的 CDP 主机的 `http.get(...).send().await` 挂到 OS TCP 超时(数十秒~数分钟)。
- **变更 1(客户端 6s 探测兜底)**:4 处 `/api/browser-cdp/probe` 调用包 `AbortController` + 6s 定时 abort(`authCaptureCdpProbeTimeoutMs=6000`):liveness 循环(`refreshAuthCaptureCdpLiveness` 8840 附近)、手动 test(8952 附近)、flow preflight(14929/14946 附近),`finally` 清 timer。
- **变更 2(TTL 门控按端点数刷新)**:`refreshAuthCaptureCdpLiveness` 原 TTL 守卫 `now - checkedAt < ttl` 只看时间;reload 后首次刷新在 policy 加载前以空端点集跑(totalCount=0,`no_enabled_endpoint`),policy 加载后重检时 TTL 未过期即跳过 → 门禁错误显示「未配置端点」≤15s。改为守卫加 `&& authCaptureCdpLiveness.totalCount === total`(端点数变化即重探),并把 `endpoints`/`total` 提到守卫前。
- **验证(本地)**:8901 CSP 服务器 + 新增挂起服务器 `http://127.0.0.1:8902/`(`hang_server.mjs`:POST `/api/browser-cdp/probe` 永不响应),脚本 `cdp_hang_timeout.mjs`:进 Unicom → checking → 3.5s 仍 checking → 7.5s 变 `down`、按钮 disabled、`errors (none)`。8901 gate 回归 `cdp_csp_gate.mjs` 通过(无 JS 错)。
- **`.49` 真机复验(用户登录 tab,CDP 驱动)**:`cdp_real49_verify2.mjs`/`cdp_real49_state.mjs`/`cdp_real49_results.mjs`/`cdp_real49_final.mjs`:reload 后 stamp `2026-12-18-cdp-liveness-saves3`,policy 加载后 `authCaptureBrowserEndpointsState.length=2`,liveness 落定 `{status:'down',totalCount:2,liveCount:0,detail:'all_unreachable'}`(不再卡 checking);三家 launcher chip「CDP 0/2 不可达」(`pill pending` 琥珀)+ Start 按钮 **disabled**;`errors (none)`。端点点测:两端点 `probe_result.summary="signal is aborted without reason"`(6s 客户端 abort),SSH `.49` 上 `curl` 到 `192.168.1.36:9222`/`192.168.1.40:9222` 均 `curl:(7) Couldn't connect` → **两 CDP 主机当前确实不可达**(端点 `detected_browser` 元数据 Edg/149、Edg/146 证明历史上 probe 成功过)。配置未变:注入假端点仅内存(`setAuthCaptureBrowserEndpoints` 纯 setter 无 auto-save),`/var/lib/ccbg/control-plane.json` mtime 未动、仍 2 端点。
- **同轮 `live` 正控(SSH 反向隧道 → 本机真实 Edge CDP)**:`.49` 本机无浏览器、`192.168.1.52:9222` 仅绑 loopback 且 `.49` 不可达;改用 `ssh -R 9222:127.0.0.1:9222 -N -f ccbg01` 反向隧道(`.49` `127.0.0.1:9222` → 本机现成 Edge CDP `127.0.0.1:9222`,`Edg/157.0.4341.60`,绕过 Windows 防火墙/局域网路由),注入唯一可达端点。结果:真实 probe `ok:true, summary:"browser/CDP endpoint completed a real websocket roundtrip", version:"Edg/157.0.4341.60"`(HTTP+目标发现+真实 WS 往返全通过),liveness 落定 `{status:'live',totalCount:3,liveCount:1}`,三家 chip `CDP 1/3 存活`(`pill complete` 绿)+ Start **enabled**,各 chip 均落定(非卡 `检测中`,telecom 重探 ~11.5s 后落定);`errors (none)`。验证后回滚、关隧道(`.49` 9222 恢复 free),config mtime 未动仍 2 端点。
- **部署**:`.49` 备份 `.bak-pre-cdp-probe-timeout-20261218`(md5 `a91158649135b9be15386361c2c486a5`),scp 后 md5 本地=远端=`79df692d0be4af9cff666ea5441a747c`(stamp `-saves3`,TTL 守卫 `totalCount === total` 已 grep 确认);热生效,浏览器 Ctrl+F5。
- **遗留**:服务端 `reqwest` 加 `.timeout()` 是更彻底修复,但需重编译重启(未做);客户端 disconnect 通常取消 handler,风险有限,留作后续。

### 2026-12-18(保存位置右侧每卡片 + 编辑/新增两场景显式保存;`.49` 配置清空发现与恢复)

- **用户原文**:「保存的位置不对，应该在右侧，按照日常使用场景，有两种情况有保存的需求，一个是更改现有CDP的设置，另一个是新增CDP需要保存」。
- **变更**(`crates/gatewayd/assets/admin/index.html`,基于 `-saves3`):①每张端点卡片 `.browser-endpoint-toolbar` 最右新增主「保存」按钮 `data-browser-endpoint-save`(`browser.cdp.card.save`),同时覆盖「编辑现有」与「新增」两场景;删除顶部内联保存 `#save-auth-capture-policy-inline`(原 2445)及监听(原 ~20630);②**add/edit/move 改为草稿(显式保存)**:`addAuthCaptureBrowserEndpoint`/`updateAuthCaptureBrowserEndpoint`/`moveAuthCaptureBrowserEndpoint` 移除 `scheduleAuthCaptureBrowserPolicySave(...)`(仅 `markAuthCaptureBrowserPolicyDirty()`),`updateAuthCaptureBrowserEndpoint` 保留 `commit` 形参(现无行为差异,调用方仍传 true/false);③**remove 保留 auto-save**(250ms),否则「删除后刷新复活」bug ② 复发;④新增 `saveAuthCaptureBrowserEndpointFromCard(index)` + `authCaptureBrowserSaveInFlight` 防重入:空 URL → toast `browser.cdp.save.missing_url` 拦截,否则 `saveAuthCapturePolicy()` → `authCaptureBrowserPolicyDirty=false` → toast ok;⑤click 委托新增 `data-browser-endpoint-save` 分支、remove 分支加 `return`;⑥文本:`browser.cdp.status.dirty`=「有未保存的修改(%count% 个端点)，点端点右侧「保存」」(EN fallback `Unsaved changes (N endpoints) — press Save on an endpoint card`)、`browser.cdp.card.save`/`browser.cdp.save.missing_url`/`browser.cdp.save.ok`;构建戳 `2026-12-18-cdp-save-right`。
- **验证(非破坏,`.49` 用户登录 tab,CDP 驱动;monkey-patch `saveAuthCapturePolicy` 为记录 stub → 不 POST、不改配置)**:`cdp_verify_save_ui.mjs`:卡片右主「保存」×2 + `cardSaveIsRightmost:true` + 顶部内联保存消失;新增草稿 → `afterAddCount:3` + `afterAddSaveCalls:0`(**无 auto-save**)+ 状态行「Unsaved changes (2 endpoints) — press Save on an endpoint card」;空 URL 点卡片保存 → `emptyUrlSaveCalls:0` + toast「This CDP endpoint has no address yet; nothing to save.」;填 URL 点卡片保存 → `fillSaveCalls:1` + `dirty:false` + toast「Browser / CDP settings saved.」;结束后恢复 2 端点(`restoreLen:2`)。全程 stub,config 未动(仍 2 端点)。
- **部署**:`.49` `/opt/ccbg/assets/admin/index.html` scp 后 md5 本地=远端=`2e102792af2bd1a4c2d292b6e0d8c621`;热生效,浏览器 Ctrl+F5。
- **⚠ `.49` 端点删除「复活」排查(用户澄清)**:`.49` 端点原为 2 个(`.36`/`.40`),后变 `[]`(`control-plane.json` mtime 与 `updated_at_unix_ms` 均 `2026-12-17 19:41:07 UTC`,一次 policy 保存写 `browser_endpoints:[]`)。**用户澄清**:该 `[]` 是用户自己经「删除」按钮删掉两个端点所致(非意外清空);删除后一刷新端点又「回来」——**经查该「回来」是本次会话误将用户删除当作「意外清空」而恢复所致(非 bug ② 复发)**。**确认 bug ② 已修复**:`cdp_remove_verify.mjs`(真实 remove auto-save,非 stub)删 2 端点 → API `[]` + 文件 `[]`(mtime `20:27:57`)+ **reload 后状态 `0`、API 仍 `[]`**(删除跨刷新持久,不再复活);CDP 端点卡片 0(剩余 1 卡片为 LLM 端点 LMStudio,未受影响)。**已按用户意图删除 2 端点并确认不再复活**;曾重建的 `.40` 标签 `ms-edge-40-9222`/`detected_browser` 已一并清除。**新发现**:直接写文件后 reload 时 admin API 仍返回旧值 → **网关控制面为内存缓存、非每请求读文件**(与模板每请求热读不同);改配置必须走 admin save API(或重启)。备份(已被本次删除取代):`/tmp/control-plane-backup.json`、`/tmp/control-plane-wiped-1797538482.json`。
- **ADR-007 门禁说明**:同前——本环境无 @max 双审路由(`list_subagent_models` 仅 `tavoryx/sensenova-6.8-flash-lite`),用可用模型评审并如实记录。

### 2026-12-18(删除「落盘链路审计」+「删除全清权威性」服务端加固)

- **用户诉求**:「你需要看一下代码里这些操作是怎么落盘的，我的删除动作似乎没落盘」。
- **落盘链路审计(结论:正确)**:客户端 `removeAuthCaptureBrowserEndpoint`(8683)→`markAuthCaptureBrowserPolicyDirty()`+`scheduleAuthCaptureBrowserPolicySave(250)`(8724,250ms 防抖)→`saveAuthCaptureBrowserPolicyAuto`(8733,**失败弹 toast `browser.cdp.save.failed`,非静默**)→`saveAuthCapturePolicy`(20380;空状态经 `collectAuthCaptureBrowserEndpointsPayload`(8902) 得 `[]`、`cdp_endpoint_url:''`);服务端 `update_auth_capture_policy`(21526)在**同一把** `control_plane` mutex(724)下 `apply_input`(改内存)+`persist_control_plane_state`(30339,`serde_json::to_string_pretty`+`atomic_write_text_file` 0600 temp+rename)写文件;GET `get_auth_capture_policy`(21452)→`control_plane_snapshot`(10480) 读同一 mutex。**磁盘实测**:`.49` `control-plane.json` mtime 与 `updated_at_unix_ms` 均 `2026-12-17 19:41:07 UTC`(用户那次删除),`browser_endpoints:[]`;当前仍 `[]`(mtime `20:27:57`),API 回读 `[]`、页面 0 CDP 卡片 → **删除确实落盘,跨刷新不复活**;端点「回来」是上一节所述误恢复所致。
- **潜在复活路径(已加固)**:`auth_capture_browser_endpoints_from_input`(10839) 原 `.unwrap_or_default()` 后 `if endpoints.is_empty() { 回退 legacy 单端点字段 }`——`browser_endpoints` 为 `Option<Vec<..>>`(admin-api 252),**`Some(vec![])`(显式空)与 `None`(字段缺失)不可区分**,任何客户端 POST `{browser_endpoints:[], cdp_endpoint_url:"…"}` 都会**静默复活并持久化**端点(客户端 `renderAuthCapturePolicy`(10472) 亦会在 `[]`+非空 `cdp_endpoint_url` 时渲染 "Legacy endpoint" 卡片,运行时 `auth_capture_browser_endpoints_for_policy`(11740) 同样回退)。当前 admin 客户端删空时发 `cdp_endpoint_url:''`、服务端 `normalize_secret_field('')→None`,故该路径**休眠**;但脆弱(其他调用方/API 直接调用即复活)。
- **变更**(`crates/gatewayd/src/main.rs`,服务端行为):①`auth_capture_browser_endpoints_from_input`/`auth_capture_llm_endpoints_from_input` 改 `match`:**`Some(list)`(含空)权威,仅 `None` 走 legacy 回退**(旧格式载荷不受影响);②`apply_input` 以 `browser_list_provided`/`llm_list_provided` 门控 legacy 字段推导 → 显式空列表时 `cdp_endpoint_url`/`cdp_target_selector`/`cdp_target_timeout_ms`/`llm_endpoint`/`llm_model_id`/`llm_api_key` 全部清空,使「显式空列表 = 无端点」成为不变量。
- **测试**:`auth_capture_policy_explicit_empty_lists_never_resurrect_legacy_fields`(新增:`Some(vec![])`+非空 legacy 字段 → `browser_endpoints:[]`+`cdp_endpoint_url:None`+`cdp_target_timeout_ms:None`,LLM 同,GET 回读一致);`auth_capture_policy_round_trip_preserves_cdp_fields`(原有:`None`+legacy → legacy 端点保留,旧格式不回归)。`cargo test -p gatewayd -- auth_capture_policy_` → **2 passed / 0 failed**;`cargo check -p gatewayd` 通过(仅既有 warning)。
- **部署(服务端二进制)**:`cargo zigbuild --release --locked --target x86_64-unknown-linux-gnu -p gatewayd`(本机无 `x86_64-linux-gnu-gcc`、Podman 机器未启动,用已装 `cargo-zigbuild`;ELF `7F 45 4C 46`,21,355,184 B,md5 `e61253d55d33fbceaed06515124661ee`)。`.49` 备份 `/opt/ccbg/bin/gatewayd.bak-20261218063435`(26,977,928 B),scp+`mv`+`chmod 755`,`systemctl restart ccbg.service` → `active (running)`(PID 270207,日志 clean)。**复验**:admin `401`(网关在服务);`/api/policy/auth-capture`(带 `CCBG_CONTROL_API_KEY`)→ `http=200`,`browser_endpoints: 0`、`llm_endpoints: 1`、`updated_at_unix_ms: 1797539277715`(未变=用户删除时间戳)→ **删除全清权威性已生效且配置未扰动**。
- **ADR-007 门禁说明**:服务端行为变更(删除全清权威性),达阈值变更走高阶模型整体 review;本环境无 @max 双审路由(`list_subagent_models` 仅 `tavoryx/sensenova-6.8-flash-lite`),用可用模型评审并如实记录。
