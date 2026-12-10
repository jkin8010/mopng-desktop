---
gsd_state_version: 1.0
milestone: v1.0
milestone_name: milestone
status: executing
stopped_at: v0.5.0 released (BEN3 + BiRefNet v2)
last_updated: "2026-12-07T08:15:00.000Z"
last_activity: 2026-12-07
progress:
  total_phases: 6
  completed_phases: 0
  total_plans: 0
  completed_plans: 0
  percent: 0
---

# Project State

## Project Reference

See: .planning/PROJECT.md (updated 2026-04-28)

**Core value:** One-click matting, multiple models, unified experience — users drag in an image and get a high-quality matting result without knowing AI model details; model selection and parameter adjustment are managed automatically by the platform.

**Current focus:** Phase B-plugin-descriptor-multi — Plugin Descriptor + Multi-Model

## Current Position

Phase: B-plugin-descriptor-multi-model
Plan: Not started
Status: Executing Phase B-plugin-descriptor-multi
Last activity: 2026-04-30

Progress: [                    ] 0%

## Performance Metrics

**Velocity:**

- Total plans completed: 7
- Average duration: N/A
- Total execution time: 0 hours

| Phase | Plans | Total | Avg/Plan |
|-------|-------|-------|----------|
| A. Foundation Stabilization | 0 | N/A | N/A |
| B. Plugin Descriptor + Multi-Model | 0 | N/A | N/A |
| C. Manual Mask Refinement | 0 | N/A | N/A |
| D. Badge + Measurement Tools | 0 | N/A | N/A |
| E. Industrial Production | 0 | N/A | N/A |
| F. Plugin Marketplace | 0 | N/A | N/A |
| B-plugin-descriptor-multi-model | 7 | - | - |

*Updated after each plan completion*

## Accumulated Context

### Decisions

Key decisions are logged in PROJECT.md Key Decisions table.

Recent decisions affecting current work:

- Phase A: Split `Mutex<RegistryInner>` into `RwLock<Vec<ModelDescriptor>>` + `Mutex<Option<Box<dyn MattingModel>>>` to prevent inference from blocking descriptor reads
- Phase A: Add SHA256 checksum to model descriptors and verify after download before model init
- Phase A: Cache ORT binaries in CI (GitHub Actions cache) to prevent download-binaries auto-fetch failures
- v0.5.0: 模型 checksum 在校验失败时只告警（下载路径已做流式校验），否则用户自己导出的 ONNX 无法加载
- v0.5.0: `switch_model` 同时接受 `models/<file>` 与 `models/<id>/<file>` 两种布局（下载与 scan 的约定此前不一致）
- v0.5.0: `ModelState` 序列化统一 camelCase，前端 `state === "loaded"` 才第一次真正生效
- v0.5.0: BEN3 与 BiRefNet v2 共用 `OnnxMaskModel`，节点名运行时从 session 解析，不硬编码
- v0.5.0: 默认模型改为 `birefnet-v2`，persist `version: 2` 迁移旧默认值（首版 version:1 已落盘导致迁移失效，故提版本号）
- v0.5.0: CI 给 `pnpm/action-setup` 显式指定版本（v2 action 缺少 packageManager 时必失败）
- v0.5.0: CI 给 Intel / Windows 与 Notarize 加条件式 `continue-on-error`，环境层面的死结不阻塞 arm64 / Linux 发布

### Pending Todos

None yet.

### Blockers/Concerns

- **ORT RC dependency:** `ort = "2.0.0-rc.12"` is a pre-release with download-binaries auto-fetch. CI builds may break if download URL changes. Phase A must stabilize this before adding a second model in Phase B.
- **Model URL consolidation:** Model download URLs are configured in 3+ locations (download.rs, birefnet.rs, .env.example, CI config). Phase A must consolidate to a single source of truth before Phase B's multi-model work.

## Deferred Items

Items acknowledged and carried forward from previous milestone close:

| Category | Item | Status | Deferred At |
|----------|------|--------|-------------|
| (none) | | | |

## Session Continuity

Last session: 2026-12-07T08:15:00.000Z
Stopped at: v0.5.0 发布（BEN3、BiRefNet v2 四档、默认模型切换、模型源修复）
Resume file: .planning/phases/A-foundation-stabilization/A-CONTEXT.md

### v0.5.0 变更摘要

- 新增模型：BEN3（社区 ONNX，可应用内下载并校验）、BiRefNet v2（DIS5K / Lite / COD / HRSOD 四档，本地导出接入）
- 新增 `OnnxMaskModel` 通用插件，替代"一模型一文件"的重复实现
- 修复：RMBG 下载源 404（改指 briaai 官方 ONNX）、fp16 变体取错文件、模型切换路径布局不一致、模型状态大小写不匹配、拖拽高亮不显示
- 性能：预处理改 raw buffer 遍历，release 构建下 7000×4672 大图从数分钟降到 33.5 秒

#### CI 平台现状（v0.5.0 发布时核对）

| 平台 | 状态 | 说明 |
|------|:----:|------|
| Linux (AppImage/deb/rpm) | ✅ | 正常出包 |
| macOS Apple Silicon | ✅ | 构建 + 签名正常；公证受 Apple 账号协议影响 |
| macOS Intel | ❌ | pyke 不提供 `x86_64-apple-darwin` 预编译（CDN 404），workflow 里的 universal2 1.18.1 既下载不到也与 ort 2.0 要求的 API 24 不匹配 |
| Windows | 🟡 | 绕过 `copy_dylibs`：CI 从 NuGet 取 `microsoft.ml.onnxruntime.1.24.4.nupkg`，`ORT_LIB_LOCATION` 必须直接指向含 `onnxruntime.lib` 的目录（ort-sys 把它当 link-search 用），`ORT_PREFER_DYNAMIC_LINK=1` 让 build script 直接返回 |

已核实：Microsoft 的 `v1.24.2` 下没有 `onnxruntime-osx-x64` / `osx-universal2` 资产（均 404），
说明该系列未发布 macOS x64 包；workflow 已改为遍历 1.23.2–1.24.3 × 两种命名，命中即用。
若全部落空，Intel 版需自编译 ONNX Runtime 才可支持。

待办：Windows 需绕过 `copy_dylibs`（用 `ORT_LIB_LOCATION` + `ORT_PREFER_DYNAMIC_LINK=1`），
并把 `onnxruntime.dll` 打进 bundle，否则装上也起不来。
