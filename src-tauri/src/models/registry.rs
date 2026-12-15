use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::RwLock;

use image::DynamicImage;
use ndarray::Array3;
use once_cell::sync::Lazy;
use serde::Serialize;
use tauri::{AppHandle, Manager};

use crate::commands::ModelSource;
use crate::models::descriptor::DescriptorJson;
use crate::models::visihue::VisihueVariant;
use crate::models::MattingModel;
use crate::models::ModelState;
use crate::models::PluginCapabilities;

#[derive(Debug, Clone, Serialize)]
pub struct ModelInfo {
    pub id: String,
    pub name: String,
    pub description: String,
    pub state: ModelState,
    pub filename: String,
    pub sources: Vec<ModelSource>,
    pub checksum: Option<String>,
    pub param_schema: serde_json::Value,
    pub capabilities: crate::models::PluginCapabilities,
    pub input_size: Option<u32>,
    pub mean: Option<Vec<f32>>,
    pub std: Option<Vec<f32>>,
}

pub struct ModelDescriptor {
    pub id: String,
    pub name: String,
    pub description: String,
    pub filename: String,
    pub sources: Vec<ModelSource>,
    pub checksum: Option<String>,
    pub param_schema: serde_json::Value,
    pub capabilities: crate::models::PluginCapabilities,
    pub input_size: Option<u32>,
    pub mean: Option<Vec<f32>>,
    pub std: Option<Vec<f32>>,
}

struct LoadedModel {
    model_id: String,
    model: Box<dyn MattingModel>,
}

/// Populated by scan_models_directory() at startup via the scan_models Tauri command.
/// Empty at compile time — models are discovered from models/*/descriptor.json at runtime.
pub(crate) static DESCRIPTORS: Lazy<RwLock<Vec<ModelDescriptor>>> = Lazy::new(|| {
    RwLock::new(Vec::new())
});

static ACTIVE_MODEL: Lazy<Mutex<Option<LoadedModel>>> = Lazy::new(|| {
    Mutex::new(None)
});

static MODEL_STATES: Lazy<Mutex<HashMap<String, ModelState>>> = Lazy::new(|| {
    Mutex::new(HashMap::new())
});

pub fn list_models() -> Vec<ModelInfo> {
    let descriptors = DESCRIPTORS.read().expect("DESCRIPTORS RwLock poisoned");
    let states = MODEL_STATES.lock().expect("MODEL_STATES Mutex poisoned");
    descriptors
        .iter()
        .map(|d| ModelInfo {
            id: d.id.clone(),
            name: d.name.clone(),
            description: d.description.clone(),
            state: states
                .get(&d.id)
                .cloned()
                .unwrap_or(ModelState::NotDownloaded),
            filename: d.filename.clone(),
            sources: d.sources.clone(),
            checksum: d.checksum.clone(),
            param_schema: d.param_schema.clone(),
            capabilities: d.capabilities,
            input_size: d.input_size,
            mean: d.mean.clone(),
            std: d.std.clone(),
        })
        .collect()
}

pub fn is_model_loaded() -> bool {
    ACTIVE_MODEL
        .lock()
        .expect("ACTIVE_MODEL Mutex poisoned")
        .is_some()
}

pub fn init_model(model_id: &str, model_path: PathBuf) -> Result<(), String> {
    // 1. Verify file exists
    if !model_path.exists() {
        return Err(format!("模型文件不存在: {:?}", model_path));
    }

    // 2. Read descriptor
    let descriptors = DESCRIPTORS.read().expect("DESCRIPTORS RwLock poisoned");
    let descriptor = descriptors
        .iter()
        .find(|d| d.id == model_id)
        .ok_or_else(|| format!("未知模型: {}", model_id))?;

    // 3. SHA256 checksum is advisory here: the download path already verifies it
    //    while streaming. A本地自导出/替换过的文件 legitimately has a different hash,
    //    and refusing to load it would make hand-exported models unusable.
    if let Some(ref expected_checksum) = descriptor.checksum {
        if let Ok(actual) = compute_file_sha256(&model_path) {
            if actual != *expected_checksum {
                log::warn!(
                    "模型 {} 的 SHA256 与描述符不一致（本地导出或替换的文件属正常）: 实际 {} 期望 {}",
                    model_id, actual, expected_checksum
                );
            }
        }
    }
    drop(descriptors); // Explicitly release RwLock read guard

    // 4. Set state to Loading
    {
        let mut states = MODEL_STATES
            .lock()
            .expect("MODEL_STATES Mutex poisoned");
        states.insert(model_id.to_string(), ModelState::Loading);
    }

    let model_id_owned = model_id.to_string();
    let path_clone = model_path.clone();

    // 5. Spawn OS thread for ONNX session loading with catch_unwind
    std::thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut model = create_model(&model_id_owned)?;
            model
                .init(path_clone.clone())
                .map_err(|e| format!("模型初始化失败: {}", e))?;
            Ok::<Box<dyn MattingModel>, String>(model)
        }));

        let mut states = MODEL_STATES
            .lock()
            .expect("MODEL_STATES Mutex poisoned");
        let mut active = ACTIVE_MODEL
            .lock()
            .expect("ACTIVE_MODEL Mutex poisoned");

        match result {
            Ok(Ok(model)) => {
                states.insert(model_id_owned.clone(), ModelState::Loaded);
                active.replace(LoadedModel {
                    model_id: model_id_owned.clone(),
                    model,
                });
                log::info!("Model {} loaded successfully", model_id_owned);
            }
            Ok(Err(e)) => {
                states.insert(
                    model_id_owned.clone(),
                    ModelState::Error(format!("模型加载失败: {}", e)),
                );
                log::error!("Model {} init failed: {}", model_id_owned, e);
            }
            Err(panic_err) => {
                let msg = if let Some(s) = panic_err.downcast_ref::<String>() {
                    s.clone()
                } else if let Some(s) = panic_err.downcast_ref::<&str>() {
                    s.to_string()
                } else {
                    "Unknown panic during model initialization".to_string()
                };
                states.insert(
                    model_id_owned.clone(),
                    ModelState::Error(format!("模型加载崩溃: {}", msg)),
                );
                log::error!("Model {} init panicked: {}", model_id_owned, msg);
            }
        }
    });

    Ok(()) // Return immediately — frontend polls list_models() to observe ModelState::Loading
}

/// Switch the active model to a different model_id, using a directly specified
/// model directory (for testing without a Tauri AppHandle).
///
/// Per D-07: if inference is running, the ACTIVE_MODEL Mutex ensures we wait.
/// Per D-08: drop old model BEFORE loading new to prevent RSS doubling.
/// Per D-10: Loading state -> background load -> success/failure.
///
/// Returns immediately; frontend polls list_models() to detect completion.
pub(crate) fn switch_model_with_dir(model_id: &str, model_dir: &Path) -> Result<(), String> {
    // 1. Verify the model_id is known and get its filename
    let descriptors = DESCRIPTORS.read().map_err(|e| e.to_string())?;
    let filename = descriptors
        .iter()
        .find(|d| d.id == model_id)
        .ok_or_else(|| format!("未知模型: {}", model_id))?
        .filename
        .clone();
    drop(descriptors);

    let model_id_owned = model_id.to_string();

    // 2. Resolve model file path. Downloads land flat (models/<filename>) while the
    //    descriptor scan expects models/<id>/descriptor.json, so accept both layouts.
    let flat_path = model_dir.join(&filename);
    let nested_path = model_dir.join(&model_id_owned).join(&filename);
    let model_path = if flat_path.exists() { flat_path } else { nested_path };
    if !model_path.exists() {
        return Err(format!("模型文件不存在: {:?}", model_path));
    }

    // 3. Set new model state to Loading
    {
        let mut states = MODEL_STATES.lock().map_err(|e| e.to_string())?;
        states.insert(model_id_owned.clone(), ModelState::Loading);
    }

    // 4. Capture old model to enable revert on switch failure. Per D-08, we still
    // drop the old model BEFORE loading new to prevent RSS doubling, but we keep
    // the value so the spawned thread can restore it if the new model fails.
    let old_model = {
        let mut active = ACTIVE_MODEL.lock().map_err(|e| e.to_string())?;
        active.take()
    };
    if old_model.is_some() {
        log::info!("Captured old model for potential revert on switch failure");
    }

    let path_clone = model_path.clone();

    // 5. Spawn OS thread for new ONNX session loading (same pattern as init_model)
    std::thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut model = create_model(&model_id_owned)?;
            model
                .init(path_clone)
                .map_err(|e| format!("模型初始化失败: {}", e))?;
            Ok::<Box<dyn MattingModel>, String>(model)
        }));

        let mut states = MODEL_STATES.lock().expect("MODEL_STATES poisoned");
        let mut active = ACTIVE_MODEL.lock().expect("ACTIVE_MODEL poisoned");

        match result {
            Ok(Ok(model)) => {
                log::info!("Dropped old model (replaced by '{}')", model_id_owned);
                states.insert(model_id_owned.clone(), ModelState::Loaded);
                active.replace(LoadedModel {
                    model_id: model_id_owned.clone(),
                    model,
                });
                log::info!("Model switched to '{}' successfully", model_id_owned);
            }
            Ok(Err(e)) => {
                states.insert(
                    model_id_owned.clone(),
                    ModelState::Error(format!("模型切换失败: {}", e)),
                );
                // Revert: restore the old model on failure (Gap 1)
                if let Some(prev) = old_model {
                    log::warn!("Model switch failed, reverting to '{}'", prev.model_id);
                    states.insert(prev.model_id.clone(), ModelState::Loaded);
                    active.replace(prev);
                }
                log::error!("Model switch to '{}' failed: {}", model_id_owned, e);
            }
            Err(panic_err) => {
                let msg = if let Some(s) = panic_err.downcast_ref::<String>() {
                    s.clone()
                } else if let Some(s) = panic_err.downcast_ref::<&str>() {
                    s.to_string()
                } else {
                    "Unknown panic during model switch".to_string()
                };
                states.insert(
                    model_id_owned.clone(),
                    ModelState::Error(format!("模型切换崩溃: {}", msg)),
                );
                // Revert: restore the old model on failure (Gap 1)
                if let Some(prev) = old_model {
                    log::warn!("Model switch panicked, reverting to '{}'", prev.model_id);
                    states.insert(prev.model_id.clone(), ModelState::Loaded);
                    active.replace(prev);
                }
                log::error!("Model switch to '{}' panicked: {}", model_id_owned, msg);
            }
        }
    });

    Ok(()) // Return immediately — frontend polls list_models() to observe Loading state
}

/// Switch the active model. Resolves model directory from AppHandle.
pub fn switch_model(model_id: &str, app: &AppHandle) -> Result<(), String> {
    let dir = model_dir(app)?;
    switch_model_with_dir(model_id, &dir)
}

pub fn infer(image: DynamicImage, params: serde_json::Value) -> Result<Array3<u8>, String> {
    let mut lock = ACTIVE_MODEL
        .lock()
        .expect("ACTIVE_MODEL Mutex poisoned");
    let loaded = lock
        .as_mut()
        .ok_or_else(|| "模型未初始化，请先加载模型".to_string())?;
    loaded
        .model
        .infer(image, params)
        .map_err(|e| format!("推理失败: {}", e))
}

pub fn model_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let path = app
        .path()
        .app_data_dir()
        .map_err(|e| e.to_string())?
        .join("models");
    fs::create_dir_all(&path).map_err(|e| e.to_string())?;
    Ok(path)
}

pub fn model_filename_for(model_id: &str) -> Option<String> {
    let descriptors = DESCRIPTORS
        .read()
        .expect("DESCRIPTORS RwLock poisoned");
    descriptors
        .iter()
        .find(|d| d.id == model_id)
        .map(|d| d.filename.clone())
}

pub fn model_sources_for(model_id: &str) -> Option<Vec<ModelSource>> {
    let descriptors = DESCRIPTORS
        .read()
        .expect("DESCRIPTORS RwLock poisoned");
    descriptors
        .iter()
        .find(|d| d.id == model_id)
        .map(|d| d.sources.clone())
}

fn create_model(id: &str) -> Result<Box<dyn MattingModel>, String> {
    match id {
        "birefnet" => Ok(Box::new(crate::models::birefnet::BirefnetModel::new())),
        "rmbg-fp32" => Ok(Box::new(crate::models::rmbg::RmbgModel::new("rmbg-fp32"))),
        "rmbg-fp16" => Ok(Box::new(crate::models::rmbg::RmbgModel::new("rmbg-fp16"))),
        "ben3" => Ok(Box::new(crate::models::onnx_mask::OnnxMaskModel::ben3())),
        "birefnet-v2" => Ok(Box::new(crate::models::onnx_mask::OnnxMaskModel::birefnet_v2())),
        "birefnet-v2-lite" => Ok(Box::new(crate::models::onnx_mask::OnnxMaskModel::birefnet_v2_lite())),
        "birefnet-v2-cod" => Ok(Box::new(crate::models::onnx_mask::OnnxMaskModel::birefnet_v2_cod())),
        "birefnet-v2-hrsod" => Ok(Box::new(crate::models::onnx_mask::OnnxMaskModel::birefnet_v2_hrsod())),
        // visihue-mini 的 id → 变体映射只维护在 VisihueVariant 一处
        id => match crate::models::visihue::VisihueModel::from_id(id) {
            Some(model) => Ok(Box::new(model)),
            None => Err(format!("不支持的模型: {}", id)),
        },
    }
}

/// Scan the models directory for subdirectories containing descriptor.json + model.onnx.
/// Returns all valid ModelDescriptors found. Silently skips invalid/missing descriptors.
/// Per D-18: each subdirectory represents a model with model.onnx and descriptor.json.
/// Per D-19: scan happens at startup, results cached in DESCRIPTORS RwLock.
pub fn scan_models_directory(base_dir: &Path) -> Vec<ModelDescriptor> {
    let mut descriptors = Vec::new();
    let entries = match std::fs::read_dir(base_dir) {
        Ok(e) => e,
        Err(_) => return descriptors,
    };

    for entry in entries.flatten() {
        let model_dir = entry.path();
        if !model_dir.is_dir() {
            continue;
        }

        let desc_path = model_dir.join("descriptor.json");
        if !desc_path.exists() {
            continue;
        }

        let content = match std::fs::read_to_string(&desc_path) {
            Ok(c) => c,
            Err(_) => continue,
        };

        let desc: DescriptorJson = match serde_json::from_str(&content) {
            Ok(d) => d,
            Err(e) => {
                log::warn!("Skipping invalid descriptor.json in {:?}: {}", model_dir, e);
                continue;
            }
        };

        // Validate: filename must not contain path separators (security — T-B03-01)
        if desc.filename.contains('/') || desc.filename.contains('\\') || desc.filename.contains("..") {
            log::warn!("Skipping model {}: filename contains path separators", desc.id);
            continue;
        }

        // Validate: id must not be empty
        if desc.id.is_empty() {
            log::warn!("Skipping model in {:?}: empty id", model_dir);
            continue;
        }

        descriptors.push(ModelDescriptor {
            id: desc.id,
            name: desc.name,
            description: desc.description,
            filename: desc.filename,
            sources: desc.sources,
            checksum: desc.checksum,
            param_schema: desc.param_schema,
            capabilities: desc.capabilities,
            input_size: desc.input_size,
            mean: desc.mean,
            std: desc.std,
        });
    }

    descriptors
}

fn compute_file_sha256(path: &std::path::Path) -> Result<String, String> {
    crate::commands::download::compute_file_sha256(path)
}

/// Scan the models dir and merge compile-time defaults, so built-in models that
/// were never downloaded still show up in the picker. Filesystem descriptors win
/// on id collision (a downloaded descriptor.json carries its own sources/checksum).
pub(crate) fn load_descriptors(base_dir: &Path) -> Vec<ModelDescriptor> {
    let mut descriptors = scan_models_directory(base_dir);
    for fallback in default_descriptors() {
        if !descriptors.iter().any(|d| d.id == fallback.id) {
            descriptors.push(fallback);
        }
    }
    descriptors
}

/// Compile-time default descriptors for known model types.
/// Used as fallback when no descriptor.json files exist on disk (first launch).
pub(crate) fn default_descriptors() -> Vec<ModelDescriptor> {
    vec![
        ModelDescriptor {
            id: "birefnet".into(),
            name: "BiRefNet".into(),
            description: "通用高精度抠图模型，支持各类主体（人物、物体、动物等）".into(),
            filename: "birefnet.onnx".into(),
            sources: vec![
                ModelSource {
                    id: "modelscope".into(),
                    name: "ModelScope".into(),
                    description: "魔搭社区，国内可直接访问".into(),
                    url: "https://modelscope.cn/models/onnx-community/BiRefNet-ONNX/resolve/main/onnx/model.onnx".into(),
                    default: true,
                },
                ModelSource {
                    id: "huggingface".into(),
                    name: "HuggingFace".into(),
                    description: "海外源，需科学上网".into(),
                    url: "https://huggingface.co/onnx-community/BiRefNet-ONNX/resolve/main/onnx/model.onnx".into(),
                    default: false,
                },
                ModelSource {
                    id: "hf-mirror".into(),
                    name: "HF Mirror".into(),
                    description: "HuggingFace 国内镜像".into(),
                    url: "https://hf-mirror.com/onnx-community/BiRefNet-ONNX/resolve/main/onnx/model.onnx".into(),
                    default: false,
                },
            ],
            checksum: None,
            param_schema: serde_json::json!({"type": "object", "properties": {}}),
            capabilities: PluginCapabilities { matting: true, ..Default::default() },
            input_size: Some(1024),
            mean: Some(vec![0.485, 0.456, 0.406]),
            std: Some(vec![0.229, 0.224, 0.225]),
        },
        ModelDescriptor {
            id: "rmbg-fp32".into(),
            name: "RMBG 1.4 (FP32)".into(),
            description: "BRIA 背景移除模型，基于 BiRefNet 架构训练".into(),
            filename: "rmbg.onnx".into(),
            sources: vec![
                ModelSource {
                    id: "modelscope".into(),
                    name: "ModelScope".into(),
                    description: "魔搭社区，国内可直接访问".into(),
                    url: "https://modelscope.cn/models/briaai/RMBG-1.4/resolve/main/onnx/model.onnx".into(),
                    default: true,
                },
                ModelSource {
                    id: "huggingface".into(),
                    name: "HuggingFace".into(),
                    description: "海外源，需科学上网".into(),
                    url: "https://huggingface.co/briaai/RMBG-1.4/resolve/main/onnx/model.onnx".into(),
                    default: false,
                },
                ModelSource {
                    id: "hf-mirror".into(),
                    name: "HF Mirror".into(),
                    description: "HuggingFace 国内镜像".into(),
                    url: "https://hf-mirror.com/briaai/RMBG-1.4/resolve/main/onnx/model.onnx".into(),
                    default: false,
                },
            ],
            checksum: None,
            param_schema: serde_json::json!({"type": "object", "properties": {"threshold": {"type": "number", "description": "二值化阈值，0-1，默认 0.5", "default": 0.5}}}),
            capabilities: PluginCapabilities { matting: true, ..Default::default() },
            input_size: Some(1024),
            mean: Some(vec![0.5, 0.5, 0.5]),
            std: Some(vec![0.5, 0.5, 0.5]),
        },
        ModelDescriptor {
            id: "rmbg-fp16".into(),
            name: "RMBG 1.4 (FP16)".into(),
            description: "BRIA 背景移除模型，FP16 精度，更小内存占用".into(),
            filename: "rmbg_fp16.onnx".into(),
            sources: vec![
                ModelSource {
                    id: "modelscope".into(),
                    name: "ModelScope".into(),
                    description: "魔搭社区，国内可直接访问".into(),
                    url: "https://modelscope.cn/models/briaai/RMBG-1.4/resolve/main/onnx/model_fp16.onnx".into(),
                    default: true,
                },
                ModelSource {
                    id: "huggingface".into(),
                    name: "HuggingFace".into(),
                    description: "海外源，需科学上网".into(),
                    url: "https://huggingface.co/briaai/RMBG-1.4/resolve/main/onnx/model_fp16.onnx".into(),
                    default: false,
                },
                ModelSource {
                    id: "hf-mirror".into(),
                    name: "HF Mirror".into(),
                    description: "HuggingFace 国内镜像".into(),
                    url: "https://hf-mirror.com/briaai/RMBG-1.4/resolve/main/onnx/model_fp16.onnx".into(),
                    default: false,
                },
            ],
            checksum: None,
            param_schema: serde_json::json!({"type": "object", "properties": {"threshold": {"type": "number", "description": "二值化阈值，0-1，默认 0.5", "default": 0.5}}}),
            capabilities: PluginCapabilities { matting: true, ..Default::default() },
            input_size: Some(1024),
            mean: Some(vec![0.5, 0.5, 0.5]),
            std: Some(vec![0.5, 0.5, 0.5]),
        },
        ModelDescriptor {
            id: "ben3".into(),
            name: "BEN3".into(),
            description: "Background Erase Network，DINOv3 编码器 + 多假设分割，细节与边缘保留更好".into(),
            filename: "ben3.onnx".into(),
            // 官方仓库只发布 ben3.pth；这里用社区的 ONNX 导出（输入 ImageNet 归一化、
            // 输出单通道 alpha，已与本项目导出逐像素比对：diff 0.00000、IoU 1.0000）。
            sources: vec![
                ModelSource {
                    id: "hf-mirror".into(),
                    name: "HF Mirror".into(),
                    description: "HuggingFace 国内镜像，社区 ONNX 导出（Crealika）".into(),
                    url: "https://hf-mirror.com/Crealika/BEN3-ONNX/resolve/main/ben3.onnx".into(),
                    default: true,
                },
                ModelSource {
                    id: "huggingface".into(),
                    name: "HuggingFace".into(),
                    description: "海外源，需科学上网".into(),
                    url: "https://huggingface.co/Crealika/BEN3-ONNX/resolve/main/ben3.onnx".into(),
                    default: false,
                },
            ],
            checksum: Some("798ff57f5cd8eef08eb8475f663369644ace44af14e2f3f261146e2322379af2".into()),
            param_schema: serde_json::json!({"type": "object", "properties": {"hypothesis": {"type": "integer", "title": "假设通道", "description": "多假设输出时选择第几个候选 mask（0-2）", "minimum": 0, "maximum": 2, "default": 0}}}),
            capabilities: PluginCapabilities { matting: true, uncertainty_mask: true, ..Default::default() },
            input_size: Some(1024),
            mean: Some(vec![0.485, 0.456, 0.406]),
            std: Some(vec![0.229, 0.224, 0.225]),
        },
        ModelDescriptor {
            id: "birefnet-v2".into(),
            name: "BiRefNet v2".into(),
            description: "BiRefNet 第二代，DINOv3 编码 + 双分支解码，发丝与细线更完整".into(),
            filename: "birefnet_v2.onnx".into(),
            // 官方仓库只有 PyTorch 权重（model.safetensors），无官方 ONNX。
            // 用 scripts/export_birefnet_v2_onnx.py 导出后放入 models 目录，或在 src-tauri/.env 设 MODEL_URL。
            sources: vec![],
            checksum: None,
            param_schema: serde_json::json!({"type": "object", "properties": {}}),
            capabilities: PluginCapabilities { matting: true, ..Default::default() },
            input_size: Some(1024),
            mean: Some(vec![0.485, 0.456, 0.406]),
            std: Some(vec![0.229, 0.224, 0.225]),
        },
        ModelDescriptor {
            id: "birefnet-v2-lite".into(),
            name: "BiRefNet v2 Lite".into(),
            description: "BiRefNet 第二代轻量档（DINOv3-S+），约 2 倍速度，精度略降".into(),
            filename: "birefnet_v2_lite.onnx".into(),
            // 官方仓库 ZhengPeng7/BiRefNet-V2_lite-DIS5K 只发布 PyTorch 权重（bf16 state dict），无 ONNX。
            // 用 scripts/export_birefnet_v2_onnx.py --variant lite 导出后放入 models 目录。
            sources: vec![],
            checksum: None,
            param_schema: serde_json::json!({"type": "object", "properties": {}}),
            capabilities: PluginCapabilities { matting: true, ..Default::default() },
            input_size: Some(1024),
            mean: Some(vec![0.485, 0.456, 0.406]),
            std: Some(vec![0.229, 0.224, 0.225]),
        },
        ModelDescriptor {
            id: "birefnet-v2-cod".into(),
            name: "BiRefNet v2 COD".into(),
            description: "BiRefNet 第二代伪装物体档（DINOv3-L），适合与背景融为一体的主体".into(),
            filename: "birefnet_v2_cod.onnx".into(),
            // 官方仓库 ZhengPeng7/BiRefNet-V2-COD 只发布 PyTorch 权重（bf16 state dict），无 ONNX。
            // 用 scripts/export_birefnet_v2_onnx.py --variant cod 导出后放入 models 目录。
            sources: vec![],
            checksum: None,
            param_schema: serde_json::json!({"type": "object", "properties": {}}),
            capabilities: PluginCapabilities { matting: true, ..Default::default() },
            input_size: Some(1024),
            mean: Some(vec![0.485, 0.456, 0.406]),
            std: Some(vec![0.229, 0.224, 0.225]),
        },
        ModelDescriptor {
            id: "birefnet-v2-hrsod".into(),
            name: "BiRefNet v2 HRSOD".into(),
            description: "BiRefNet 第二代高分辨率显著物体档（DINOv3-L），适合高像素照片".into(),
            filename: "birefnet_v2_hrsod.onnx".into(),
            // 官方仓库 ZhengPeng7/BiRefNet-V2-HRSOD 只发布 PyTorch 权重（bf16 state dict），无 ONNX。
            // 用 scripts/export_birefnet_v2_onnx.py --variant hrsod 导出后放入 models 目录。
            sources: vec![],
            checksum: None,
            param_schema: serde_json::json!({"type": "object", "properties": {}}),
            capabilities: PluginCapabilities { matting: true, ..Default::default() },
            input_size: Some(1024),
            mean: Some(vec![0.485, 0.456, 0.406]),
            std: Some(vec![0.229, 0.224, 0.225]),
        },
    ]
    .into_iter()
    .chain(visihue_descriptors())
    .collect()
}

/// visihue-mini 三档权重。id / 文件名 / 下载源 / 参数 schema 全部取自插件，
/// 不在这里再抄一遍——MattingModel 上那几个方法只有这里调用。
fn visihue_descriptors() -> Vec<ModelDescriptor> {
    use crate::models::visihue::{VisihueModel, INPUT_MEAN, INPUT_STD};
    VisihueVariant::ALL
        .iter()
        .map(|&variant| {
            let plugin = VisihueModel::new(variant);
            ModelDescriptor {
                id: plugin.id().to_string(),
                name: plugin.name().to_string(),
                description: plugin.description().to_string(),
                filename: plugin.filename().to_string(),
                sources: plugin.sources(),
                checksum: Some(variant.checksum().to_string()),
                param_schema: plugin.param_schema(),
                capabilities: plugin.capabilities(),
                input_size: Some(plugin.input_size()),
                mean: Some(INPUT_MEAN.to_vec()),
                std: Some(INPUT_STD.to_vec()),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    /// Create a minimal descriptor.json for testing.
    fn write_descriptor(dir: &Path, id: &str, name: &str, filename: &str) {
        fs::create_dir_all(dir).unwrap();
        let json = serde_json::json!({
            "id": id,
            "name": name,
            "description": "Test model for file-system scanning",
            "filename": filename,
        });
        fs::write(
            dir.join("descriptor.json"),
            serde_json::to_string_pretty(&json).unwrap(),
        )
        .unwrap();
    }

    fn temp_dir(label: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("mopng-test-scan-{}", label))
    }

    fn clean(path: &Path) {
        if path.exists() {
            let _ = fs::remove_dir_all(path);
        }
    }

    #[test]
    fn scan_models_directory_returns_descriptor_when_valid() {
        let root = temp_dir("valid");
        clean(&root);
        write_descriptor(&root.join("birefnet"), "birefnet", "BiRefNet", "birefnet.onnx");

        let descriptors = scan_models_directory(&root);
        assert_eq!(descriptors.len(), 1, "Should find one model");
        assert_eq!(descriptors[0].id, "birefnet");
        assert_eq!(descriptors[0].name, "BiRefNet");
        assert_eq!(descriptors[0].filename, "birefnet.onnx");

        clean(&root);
    }

    #[test]
    fn scan_models_directory_returns_empty_when_dir_missing() {
        let root = temp_dir("missing");
        clean(&root);

        let descriptors = scan_models_directory(&root);
        assert_eq!(
            descriptors.len(),
            0,
            "Should return empty vec when directory does not exist"
        );
    }

    #[test]
    fn scan_models_directory_skips_subdir_without_descriptor() {
        let root = temp_dir("nodesc");
        clean(&root);
        let model_dir = root.join("some-model");
        fs::create_dir_all(&model_dir).unwrap();
        // Create an ONNX file but NO descriptor.json
        fs::write(model_dir.join("model.onnx"), b"fake onnx data").unwrap();

        let descriptors = scan_models_directory(&root);
        assert_eq!(
            descriptors.len(),
            0,
            "Should skip subdirectory without descriptor.json"
        );

        clean(&root);
    }

    #[test]
    fn scan_models_directory_skips_invalid_json_descriptor() {
        let root = temp_dir("invalidjson");
        clean(&root);
        let model_dir = root.join("bad-model");
        fs::create_dir_all(&model_dir).unwrap();
        fs::write(model_dir.join("descriptor.json"), b"not valid json {{{").unwrap();

        let descriptors = scan_models_directory(&root);
        assert_eq!(descriptors.len(), 0, "Should skip invalid descriptor.json");

        clean(&root);
    }

    #[test]
    fn default_descriptors_include_visihue_variants() {
        let descriptors = default_descriptors();
        let mut first_urls = Vec::new();
        for variant in VisihueVariant::ALL {
            let d = descriptors
                .iter()
                .find(|d| d.id == variant.id())
                .unwrap_or_else(|| panic!("{} missing from default descriptors", variant.id()));
            assert_eq!(d.filename, variant.filename());
            // checksum 必须带上：下载路径按它流式强校验，否则 MODEL_URL 之类的
            // 高优先源把别的权重下下来也会被照单全收
            assert_eq!(d.checksum.as_deref(), Some(variant.checksum()));
            assert_eq!(d.sources.len(), 3, "{} 需要 ModelScope / HF Mirror / HuggingFace", variant.id());
            assert_eq!(d.sources[0].id, "modelscope", "国内源排第一，后端按顺序回退");
            assert!(d.sources[0].url.contains("jkin8010/visihue-mini/resolve/main/"));
            first_urls.push(d.sources[0].url.clone());
            assert_eq!(d.input_size, Some(1024));
            // 图内自带归一化，描述符里的 mean/std 只能是 0 / 1，否则会做两次归一化
            assert_eq!(d.mean, Some(vec![0.0, 0.0, 0.0]));
            assert_eq!(d.std, Some(vec![1.0, 1.0, 1.0]));
            assert_eq!(d.param_schema["properties"]["refine_edges"]["type"], "boolean");
            assert!(d.capabilities.matting && d.capabilities.edge_refinement);
        }
        first_urls.sort();
        first_urls.dedup();
        assert_eq!(first_urls.len(), 3, "三档权重各自指向不同的仓库文件");

        let ids: std::collections::HashSet<&str> = descriptors.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids.len(), descriptors.len(), "默认描述符的 id 不能重复");
    }

    /// 全新安装（models 目录为空）时的完整模型清单快照。
    /// load_descriptors(空目录) = scan_models_directory(空) + default_descriptors，
    /// 前端下拉框、下载框、「本地导出」指引全部由这份清单驱动。
    #[test]
    fn fresh_install_catalog_matches_snapshot() {
        let empty = temp_dir("fresh-install-catalog");
        clean(&empty);
        fs::create_dir_all(&empty).unwrap();

        // 空目录 scan 结果为空，合并后就是内置默认
        assert_eq!(scan_models_directory(empty.as_path()).len(), 0);
        let catalog = load_descriptors(empty.as_path());

        // (id, filename, sources 数量, 默认源下标, checksum)
        let expected: &[(&str, &str, usize, Option<usize>, Option<&str>)] = &[
            ("birefnet", "birefnet.onnx", 3, Some(0), None),
            ("rmbg-fp32", "rmbg.onnx", 3, Some(0), None),
            ("rmbg-fp16", "rmbg_fp16.onnx", 3, Some(0), None),
            ("ben3", "ben3.onnx", 2, Some(0), Some("798ff57f5cd8eef08eb8475f663369644ace44af14e2f3f261146e2322379af2")),
            ("birefnet-v2", "birefnet_v2.onnx", 0, None, None),
            ("birefnet-v2-lite", "birefnet_v2_lite.onnx", 0, None, None),
            ("birefnet-v2-cod", "birefnet_v2_cod.onnx", 0, None, None),
            ("birefnet-v2-hrsod", "birefnet_v2_hrsod.onnx", 0, None, None),
            ("visihue-mini-fp16", "visihue_mini_fp16.onnx", 3, Some(0), Some(VisihueVariant::Fp16.checksum())),
            ("visihue-mini-int8", "visihue_mini_int8.onnx", 3, Some(0), Some(VisihueVariant::Int8.checksum())),
            ("visihue-mini-fp32", "visihue_mini_fp32.onnx", 3, Some(0), Some(VisihueVariant::Fp32.checksum())),
        ];
        assert_eq!(catalog.len(), expected.len(), "新安装清单条目数不符");

        for (i, (id, filename, sources, default_idx, checksum)) in expected.iter().enumerate() {
            let d = &catalog[i];
            assert_eq!(d.id, *id, "第 {} 个模型 id 不符", i);
            assert_eq!(d.filename, *filename, "{} 文件名不符", id);
            assert_eq!(d.sources.len(), *sources, "{} 下载源数量不符", id);
            match default_idx {
                Some(idx) => {
                    let defaults = d.sources.iter().filter(|s| s.default).count();
                    assert_eq!(defaults, 1, "{} 应恰有一个默认源", id);
                    assert!(d.sources[*idx].default, "{} 第 {} 个源应为默认", id, idx);
                }
                None => {} // 无源模型：UI 显示「本地导出」指引，不显示下载按钮
            }
            assert_eq!(d.checksum.as_deref(), *checksum, "{} checksum 不符", id);
            assert_eq!(
                d.param_schema["type"], "object",
                "{} param_schema 必须是合法 JSON Schema（前端控件依赖）",
                id
            );
            assert!(d.capabilities.matting, "{} 必须声明抠图能力", id);
        }

        // 默认模型 id 必须存在于清单中，否则首启 check_model 直接报未知模型
        assert!(
            catalog.iter().any(|d| d.id == "visihue-mini-fp16"),
            "默认模型 visihue-mini-fp16 必须在新安装清单中"
        );
        // 无 checksum 的可下载模型：下载走"跳过校验"路径（BEN3 除外——它有官方社区导出哈希）
        let birefnet = catalog.iter().find(|d| d.id == "birefnet").unwrap();
        assert!(birefnet.checksum.is_none(), "BiRefNet v1 社区导出无固定哈希，不应设 checksum");

        clean(&empty);
    }

    #[test]
    fn create_model_builds_visihue_variants() {
        for variant in VisihueVariant::ALL {
            let model = create_model(variant.id()).unwrap_or_else(|e| panic!("{}", e));
            assert_eq!(model.id(), variant.id());
            assert_eq!(model.filename(), variant.filename());
            assert!(!model.is_loaded(), "工厂只构造，不加载 session");
        }
        assert!(create_model("visihue-mini").is_err(), "裸名字不是模型 id，三档要分开选");
    }

    #[test]
    fn list_models_includes_param_schema_and_capabilities() {
        // Reset DESCRIPTORS with a known test descriptor
        {
            let mut lock = DESCRIPTORS.write().unwrap();
            *lock = vec![ModelDescriptor {
                id: "test-model".into(),
                name: "Test".into(),
                description: "Test desc".into(),
                filename: "test.onnx".into(),
                sources: vec![],
                checksum: None,
                param_schema: serde_json::json!({"test_param": true}),
                capabilities: crate::models::PluginCapabilities {
                    matting: true,
                    background_replace: true,
                    edge_refinement: false,
                    uncertainty_mask: false,
                },
                input_size: None,
                mean: None,
                std: None,
            }];
        }

        let models = list_models();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].param_schema, serde_json::json!({"test_param": true}));
        assert!(models[0].capabilities.matting);
        assert!(models[0].capabilities.background_replace);
        assert!(!models[0].capabilities.edge_refinement);

        // Clean up: reset to empty
        {
            let mut lock = DESCRIPTORS.write().unwrap();
            *lock = vec![];
        }
    }

    // ── switch_model TDD tests ─────────────────────────────────────────────────
    //
    // These tests call switch_model_with_dir() which will fail to compile until
    // switch_model is implemented. This is the RED phase of TDD.
    //
    // Behavior under test:
    //   Test 1: switch_model("birefnet") when ACTIVE_MODEL is None -> sets
    //           Loading state, spawns thread, loads model
    //   Test 2: switch_model("rmbg-fp32") when ACTIVE_MODEL has birefnet loaded
    //           -> drops old birefnet session, loads rmbg
    //   Test 3: switch_model("nonexistent") -> returns Err, does not crash
    //   Test 4: After successful switch, ACTIVE_MODEL contains the new model_id
    //   Test 5: After failed switch, ACTIVE_MODEL is None (old model already
    //           dropped per D-08)

    /// Helper: register a test-model in DESCRIPTORS and create its model file.
    fn register_test_model(root: &Path, id: &str, filename: &str, file_content: &[u8]) {
        {
            let mut lock = DESCRIPTORS.write().unwrap();
            lock.push(ModelDescriptor {
                id: id.into(),
                name: format!("Test {}", id),
                description: "Test model for switch_model".into(),
                filename: filename.into(),
                sources: vec![],
                checksum: None,
                param_schema: serde_json::json!({}),
                capabilities: crate::models::PluginCapabilities::default(),
                input_size: None,
                mean: None,
                std: None,
            });
        }
        let model_subdir = root.join(id);
        fs::create_dir_all(&model_subdir).unwrap();
        fs::write(model_subdir.join(filename), file_content).unwrap();
    }

    /// Helper: reset DESCRIPTORS, MODEL_STATES, ACTIVE_MODEL to clean state.
    fn reset_globals() {
        {
            let mut lock = DESCRIPTORS.write().unwrap();
            *lock = vec![];
        }
        {
            let mut lock = MODEL_STATES.lock().unwrap();
            lock.clear();
        }
        {
            let mut lock = ACTIVE_MODEL.lock().unwrap();
            *lock = None;
        }
    }

    #[test]
    fn switch_model_rejects_nonexistent_model() {
        let root = temp_dir("reject-nonexistent");
        clean(&root);
        reset_globals();
        // No descriptors registered — every model_id is unknown.

        let result = switch_model_with_dir("nonexistent", root.as_path());
        assert!(result.is_err(), "Unknown model should return Err");

        // No state should have been set for an unknown model.
        let states = MODEL_STATES.lock().unwrap();
        assert!(!states.contains_key("nonexistent"));

        clean(&root);
    }

    #[test]
    fn switch_model_sets_loading_state_for_known_model() {
        let root = temp_dir("set-loading");
        clean(&root);
        reset_globals();
        register_test_model(&root, "test-model", "model.onnx", b"fake");

        let result = switch_model_with_dir("test-model", root.as_path());
        assert!(result.is_ok(), "Known model with file should return Ok");

        // The Loading state is set synchronously before the thread spawns.
        let states = MODEL_STATES.lock().unwrap();
        assert!(states.contains_key("test-model"), "State should be set");

        // Note: the async Error state from the spawned thread is NOT checked
        // here because leftover threads from earlier tests can interfere with
        // the global Mutexes. The thread-failure paths are verified through
        // the same pattern used in init_model (catch_unwind + Error state).

        clean(&root);
    }

    #[test]
    fn switch_model_drops_old_model_before_new_load() {
        let root = temp_dir("drop-old");
        clean(&root);
        reset_globals();
        register_test_model(&root, "test-model", "model.onnx", b"fake");

        // Ensure ACTIVE_MODEL is None before switch (fresh state).
        {
            let active = ACTIVE_MODEL.lock().unwrap();
            assert!(active.is_none(), "ACTIVE_MODEL should start empty");
        }

        switch_model_with_dir("test-model", root.as_path()).unwrap();

        // Immediately after switch_model returns, ACTIVE_MODEL should be None
        // because the old model was taken() before the thread provides a new one.
        let active = ACTIVE_MODEL.lock().unwrap();
        assert!(
            active.is_none(),
            "ACTIVE_MODEL should be None after take() before thread completes"
        );

        clean(&root);
    }

    #[test]
    fn switch_model_returns_err_for_missing_model_file() {
        let root = temp_dir("missing-file");
        clean(&root);
        reset_globals();
        register_test_model(&root, "test-model", "model.onnx", b"fake");

        // Remove the model file after registration.
        fs::remove_file(root.join("test-model").join("model.onnx")).unwrap();

        let result = switch_model_with_dir("test-model", root.as_path());
        assert!(
            result.is_err(),
            "Missing model file should return Err, got {:?}",
            result
        );
        let err_msg = result.unwrap_err();
        assert!(
            err_msg.contains("不存在") || err_msg.contains("exist"),
            "Error should mention file not found, got: {}",
            err_msg
        );

        clean(&root);
    }
}
