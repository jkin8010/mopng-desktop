# 🎨 MoPNG Desktop — 模图桌面版

> **维护与需求**：需求由 MoPNG 产品侧（小明 · CPO）分诊与排序。提需求 / 报问题请直接开 issue：https://github.com/jkin8010/mopng-desktop/issues
> —— **72 小时内**给出「接受 / 拒绝 / 待定」三态答复（判「待定」时在 issue 里写明缺什么信息、由谁补、何时回看）。代码实现按单派给开发同学；本仓只做需求分诊，不在这里承诺档期。

基于 **Tauri + React + BiRefNet** 的本地 AI 抠图客户端，所有图片处理均在本地完成，无需上传云端，保护您的隐私与数据安全。

[![Version](https://img.shields.io/badge/version-0.6.1-blue)](https://github.com/jkin8010/mopng-desktop)
[![License](https://img.shields.io/badge/license-MIT-green)](LICENSE)
[![Tauri](https://img.shields.io/badge/Tauri-v2-24C8D8?logo=tauri)](https://tauri.app)
[![React](https://img.shields.io/badge/React-18-61DAFB?logo=react)](https://react.dev)

> 💡 在线版请访问 [https://mopng.cn](https://mopng.cn)

---

## ✨ 功能特性

| 功能 | 状态 | 说明 |
|------|:----:|------|
| 🖼️ 批量图片导入 | ✅ | 支持拖放或文件选择，一次处理多张 |
| 🤖 AI 智能抠图 | ✅ | 基于 BiRefNet ONNX 模型，本地推理 |
| 🎭 前景/背景分离 | ✅ | 一键提取主体或移除背景 |
| 👁️ 实时预览 | ✅ | 支持原图 / 遮罩 / 透明 / 白底 / 黑底 |
| 📐 尺寸调整 | ✅ | 等比缩放或指定宽高，多模板支持 |
| 📦 批量导出 | ✅ | PNG / JPG / WebP 格式 |
| 🔌 多模型切换 | ✅ | BiRefNet / BiRefNet v2（通用·Lite·COD·HRSOD）/ RMBG 1.4 / BEN3 / visihue-mini（FP16·INT8·FP32），热切换无需重启 |
| 🧩 插件系统 | ✅ | descriptor.json 自动发现，扩展新模型 |
| 🖥️ 无边框界面 | ✅ | 现代化毛玻璃 UI，沉浸式体验 |
| 🔒 完全本地 | ✅ | 图片不离开您的电脑 |

---

## 🖥️ 界面预览

<!-- TODO: 添加应用截图 -->

```
┌─────────────────────────────────────────────────────────────┐
│  MoPNG Desktop - 模图桌面版                            _ □ ✕ │
├──────────┬────────────────────────────────────┬─────────────┤
│          │                                    │   控制面板   │
│  缩略图   │         预览画布                    │  ┌─────────┐│
│  列表     │         (原图/透明/白底...)          │  │ 模式选择 ││
│          │                                    │  │ 前景提取 ││
│ [img1]   │                                    │  │ 背景移除 ││
│ [img2] ✓ │                                    │  └─────────┘│
│ [img3]   │                                    │  ┌─────────┐│
│ [img4]   │                                    │  │ 输出格式 ││
│          │                                    │  │ PNG ✓   ││
│          │                                    │  │ JPG     ││
│          │                                    │  │ WebP    ││
│          │                                    │  └─────────┘│
│          │                                    │  ┌─────────┐│
│          │                                    │  │ 背景设置 ││
│          │                                    │  │ 透明 ✓  ││
│          │                                    │  │ 白色    ││
│          │                                    │  │ 自定义色 ││
├──────────┴────────────────────────────────────┴─────────────┤
│  📁 导出路径: ~/Downloads/mopng-export    [导出全部] [开始处理]│
└─────────────────────────────────────────────────────────────┘
```

---

## 🚀 快速开始

### 环境要求

- [Node.js](https://nodejs.org/) ≥ 18
- [Rust](https://www.rust-lang.org/) ≥ 1.70 (通过 [rustup](https://rustup.rs/) 安装)
- macOS 10.13+ / Windows 10+ / Linux

### 安装依赖

```bash
# 克隆仓库
git clone https://github.com/jkin8010/mopng-desktop.git
cd mopng-desktop

# 安装前端依赖
pnpm install

# Rust 依赖会在首次构建时自动安装
```

### 下载 ONNX 模型

> ⚠️ **首次使用前必须下载 BiRefNet ONNX 模型**

```bash
# 创建模型目录
mkdir -p ~/.mopng-desktop/models

# 下载模型 (约 400MB)
curl -L -o ~/.mopng-desktop/models/birefnet.onnx \
  "https://huggingface.co/onnx-community/BiRefNet_lite-ONNX/resolve/main/onnx/model.onnx"

# 或使用 Python 下载
python3 -c "
from huggingface_hub import hf_hub_download
hf_hub_download(repo_id='onnx-community/BiRefNet_lite-ONNX', filename='onnx/model.onnx',
                local_dir='~/.mopng-desktop/models')
"
```

### 开发模式

```bash
# 启动热重载开发服务器
npm run tauri dev
```

### 构建生产版本

```bash
# 构建发行版应用
npm run tauri build

# 输出位置:
# macOS: src-tauri/target/release/bundle/macos/MoPNG Desktop.app
# Windows: src-tauri/target/release/bundle/msi/
# Linux: src-tauri/target/release/bundle/deb/
```

---

## 🏗️ 项目结构

```
mopng-desktop/
├── 📄 package.json              # 前端依赖与脚本
├── 📄 vite.config.ts            # Vite 构建配置
├── 📄 tailwind.config.js        # Tailwind CSS 配置
│
├── 🖥️ src/                      # 前端 (React + TypeScript)
│   ├── App.tsx                  # 根组件
│   ├── main.tsx                 # 入口文件
│   ├── index.css                # 全局样式
│   │
│   ├── components/              # UI 组件
│   │   ├── TitleBar.tsx         # 自定义标题栏
│   │   ├── DropZone.tsx         # 拖放区域
│   │   ├── ThumbnailList.tsx    # 缩略图列表
│   │   ├── PreviewCanvas.tsx    # 预览画布
│   │   ├── ControlPanel.tsx     # 右侧控制面板
│   │   ├── TaskBar.tsx          # 底部任务栏
│   │   └── ui/                  # shadcn/ui 组件
│   │
│   ├── store/                   # 状态管理 (Zustand)
│   │   └── useStore.ts
│   │
│   ├── types/                   # TypeScript 类型
│   │   └── index.ts
│   │
│   ├── lib/                     # 工具函数
│   │   ├── utils.ts
│   │   └── id.ts
│   │
│   └── hooks/                   # 自定义 Hooks
│       └── useTauri.ts
│
├── ⚙️ src-tauri/                # 后端 (Rust + Tauri)
│   ├── Cargo.toml               # Rust 依赖
│   ├── tauri.conf.json          # Tauri 配置
│   ├── build.rs                 # 构建脚本
│   │
│   ├── src/
│   │   ├── main.rs              # 入口与命令注册
│   │   ├── commands/            # Tauri 命令
│   │   │   ├── mod.rs
│   │   │   ├── download.rs      # 模型下载 + SHA256 校验
│   │   │   ├── process.rs       # 图片处理
│   │   │   ├── file.rs          # 文件操作
│   │   │   └── export.rs        # 导出功能
│   │   └── models/              # 数据模型 + 插件系统
│   │       ├── mod.rs            # MattingModel trait（插件协议）
│   │       ├── registry.rs       # 模型注册表（三层锁）
│   │       ├── birefnet.rs       # BiRefNet 模型
│   │       ├── rmbg.rs           # RMBG 1.4 模型
│   │       └── descriptor.rs     # 文件系统自动发现
│   │
│   ├── icons/                   # 应用图标
│   └── capabilities/
│       └── default.json         # 权限配置
│
└── 📄 README.md                 # 本文档
```

---

## 🧩 技术栈

### 前端
- **[React 18](https://react.dev)** — UI 框架
- **[TypeScript](https://www.typescriptlang.org/)** — 类型安全
- **[Tailwind CSS](https://tailwindcss.com)** — 原子化样式
- **[shadcn/ui](https://ui.shadcn.com)** — 无障碍 UI 组件
- **[Zustand](https://zustand-demo.pmnd.rs)** — 轻量状态管理
- **[Lucide Icons](https://lucide.dev)** — 图标库

### 后端
- **[Tauri v2](https://tauri.app)** — Rust 桌面应用框架
- **[Rust](https://www.rust-lang.org/)** — 系统编程语言
- **[image](https://docs.rs/image)** — Rust 图像处理
- **[ndarray](https://docs.rs/ndarray)** — N 维数组计算

### AI 模型

> 默认模型是 **visihue-mini (FP16)**（自研高频抠图）。历史默认（BiRefNet v1 → v2 →
> visihue-mini）会通过 persist 迁移自动跟进；仍可在下拉框里换回 v1 / v2 系列 / BEN3 / RMBG。

- **[BiRefNet](https://github.com/ZhengPeng7/BiRefNet)** — 双边参考网络抠图模型
- **[BiRefNet v2](https://huggingface.co/ZhengPeng7/BiRefNet-V2-DIS5K)** — DINOv3 编码器 + 双分支解码
- **[BEN3](https://huggingface.co/PramaLLC/BEN3)** — Background Erase Network，DINOv3 编码器 + 多假设分割
- **[visihue-mini](https://modelscope.cn/models/jkin8010/visihue-mini)** — 自研高频抠图模型（DINOv3 ViT-B + 循环解码器 + 6 尺度 BiRef 金字塔，97.6M 参数）。官方发布 ONNX，三档精度可应用内直接下载：
>
> | 变体 | 模型 id | 权重 | 特点 |
> |------|---------|------|------|
> | FP16 (W16A32) | `visihue-mini-fp16` | `model_fp16.onnx`（196MB） | 精度与 FP32 等价，推荐 |
> | INT8 (W8A32) | `visihue-mini-int8` | `model_int8_w8a32.onnx`（101MB） | 体积最小、冷加载最快 |
> | FP32 | `visihue-mini-fp32` | `model.onnx`（391MB） | 全精度基准 |
>
> 输入为 `[0,1]` RGB（图内自带 ImageNetNorm，外部不做 mean/std）；后端按形状取 `alpha` logits，
> sigmoid 后双三次放大回原图分辨率；超过 1024px 的图片默认启用原图颜色引导滤波细化边缘
> （可在「模型参数」里关闭）。Rust 管线与官方 Gradio 参考实现在真实用户图上逐像素对齐
> （1024² 输入 IoU 1.0000 / 平均差 0，2048² 输入 IoU 0.9992）。
- **ONNX Runtime** — 跨平台推理引擎

> 官方权重与 ONNX 情况（2026-12 核对）：
>
> | 模型 | 官方权重 | hf-mirror | ModelScope | 应用内可直接下载 |
> |------|---------|:---------:|:----------:|:---------------:|
> | BEN3 | `PramaLLC/BEN3`（ben3.pth） | ✅ 官方 pth + 社区 ONNX `Crealika/BEN3-ONNX` | ✅ 官方 pth，无 ONNX | ✅ 带 SHA256 校验 |
> | BiRefNet v2 系列 | `ZhengPeng7/BiRefNet-V2-*`（safetensors） | ✅ 官方仓库镜像 | ✅ 仅 Comfy-Org 打包版 | ❌ 无 ONNX，需本地导出 |
> | RMBG 1.4 | `briaai/RMBG-1.4`（自带 ONNX） | ✅ | ✅ | ✅ |
>
> 社区的 BEN3 ONNX 与本项目自己导出的结果逐像素比对：`max_abs_diff = 0.00000`、`IoU = 1.0000`，
> 输入同为 ImageNet 归一化的 `[1,3,1024,1024]`，输出单通道 alpha。
>
> BiRefNet v2 上游 README 里 ONNX 转换还挂在 `TODO(release)`，所以四个 checkpoint 只能本地导出，
> 输出文件名与模型 id 一一对应：
>
> ```bash
> python scripts/export_birefnet_v2_onnx.py --variant dis5k   # -> birefnet_v2.onnx
> python scripts/export_birefnet_v2_onnx.py --variant lite    # -> birefnet_v2_lite.onnx
> python scripts/export_birefnet_v2_onnx.py --variant cod     # -> birefnet_v2_cod.onnx
> python scripts/export_birefnet_v2_onnx.py --variant hrsod   # -> birefnet_v2_hrsod.onnx
> ```
>
> 生成的文件放进模型目录即被自动识别；模型目录路径见应用内「模型」对话框，
> 或调用 `get_model_dir` 命令获取。BEN3 也可以自己导出：`python scripts/export_ben3_onnx.py`。

---

## 📦 发布计划

| 版本 | 功能 | 状态 |
|:----:|------|:----:|
| v0.1.0 | 基础抠图、批量处理、导出 | ✅ 当前 |
| v0.2.0 | 模型自动下载、配置持久化 | ✅ 当前 |
| v0.3.0 | 批量背景替换、尺寸模板 | ✅ 已发布 |
| v0.4.0 | 插件系统、自定义模型 | ✅ 已发布 |
| v0.5.0 | BEN3、BiRefNet v2 四档、默认模型升级为 BiRefNet v2、模型源修复 | ✅ 已发布 |
| v0.5.1 | macOS Intel 的 ONNX Runtime 供给修正 | ✅ 已发布 |
| v0.5.2 | Windows 安装包打包（ONNX Runtime 供给 + dll 随包分发） | ✅ 已发布 |
| v0.5.3 | Windows 链接路径修正（ORT_LIB_LOCATION 指向 lib 目录） | ✅ 已发布 |
| v0.5.4 | macOS Intel (x86_64) 支持：ort 锁 api-18 + ORT 1.18.1 x64 dylib 随包分发 | ✅ 已发布 |
| v0.5.5 | Intel 打包链路收尾（移除旧的 Frameworks 后处理，改为校验 Resources 内的 dylib） | ✅ 已发布 |
| v0.5.6 | Intel 版 dylib 用 Developer ID 同身份签名（否则 dyld 拒载） | ✅ 已发布 |
| v0.6.0 | 接入自研模型 visihue-mini（FP16/INT8/FP32 应用内下载 + SHA256 强校验），默认模型切换为 visihue-mini-fp16，新装下载入口与进度条体验修复 | ✅ 已发布 |
| v0.6.1 | 修复同名图片结果互相覆盖：每次处理输出唯一文件名，结果与预览一一配对 | ✅ 当前 |
| v1.0.0 | 稳定版、多语言、自动更新 | 📋 |

---

## 🤝 相关项目

| 项目 | 描述 | 链接 |
|------|------|------|
| **MoPNG** | 在线 AI 修图工具 | [mopng.cn](https://mopng.cn) |
| **image-matting** | Rust 抠图核心库 (BiRefNet ONNX) | [GitHub](https://github.com/jkin8010/image-matting) |
| **BiRefNet** | 原始研究项目 | [GitHub](https://github.com/ZhengPeng7/BiRefNet) |

---

## 📄 许可证

本项目采用 [MIT License](LICENSE) 开源。

---

## 💬 反馈与支持

- 🐛 提交 Issue: [github.com/jkin8010/mopng-desktop/issues](https://github.com/jkin8010/mopng-desktop/issues)
- 📧 联系作者: jkin8010@163.com
- 🌐 在线版: [https://mopng.cn](https://mopng.cn)

---

<p align="center">
  Made with ❤️ by <a href="https://github.com/jkin8010">@jkin8010</a>
</p>
