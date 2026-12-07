use image::{imageops, DynamicImage};
use ndarray::{Array2, Array3, Array4};
use ort::session::{builder::GraphOptimizationLevel, Session};
use std::path::PathBuf;

use crate::commands::ModelSource;
use crate::models::{MattingModel, PluginCapabilities};

/// Generic ONNX background-removal plugin for the BiRefNet family contract:
///
/// * input  [1, 3, S, S] — RGB / 255, ImageNet mean/std, NCHW
/// * output a mask tensor, either [1, C, H, W] (multi-hypothesis) or [1, 1, H, W]
///
/// Node names and output arity differ between exports (BiRefNet v1 uses
/// input_image/output_image, BEN3 ships mask+scores, the v2 export ships a single
/// mask), so everything is resolved from the session at init instead of hardcoded.
/// Callers pick a variant through the constructors at the bottom of this file.
pub struct OnnxMaskModel {
    id: &'static str,
    display: &'static str,
    desc: &'static str,
    filename: &'static str,
    input_size: u32,
    mean: [f32; 3],
    std: [f32; 3],
    /// Some(default) when the graph exposes several candidate masks per image.
    hypothesis: Option<usize>,
    uncertainty_mask: bool,
    session: Option<Session>,
    input_name: String,
    output_names: Vec<String>,
}

impl OnnxMaskModel {
    fn base(
        id: &'static str,
        display: &'static str,
        desc: &'static str,
        filename: &'static str,
        hypothesis: Option<usize>,
        uncertainty_mask: bool,
    ) -> Self {
        Self {
            id,
            display,
            desc,
            filename,
            input_size: 1024,
            mean: [0.485, 0.456, 0.406],
            std: [0.229, 0.224, 0.225],
            hypothesis,
            uncertainty_mask,
            session: None,
            input_name: "image".to_string(),
            output_names: Vec::new(),
        }
    }

    /// BEN3 (Background Erase Network): DINOv3 ViT-B/16 + DPT, 3 hypotheses.
    pub fn ben3() -> Self {
        Self::base(
            "ben3",
            "BEN3",
            "Background Erase Network，DINOv3 编码器 + 多假设分割，细节保留更好",
            "ben3.onnx",
            Some(0),
            true,
        )
    }

    /// BiRefNet v2 (ZhengPeng7/BiRefNet-V2-*): DINOv3 encoder + dual-branch decoder.
    pub fn birefnet_v2() -> Self {
        Self::base(
            "birefnet-v2",
            "BiRefNet v2",
            "BiRefNet 第二代 DIS5K 通用档（DINOv3-L），发丝与细线更完整",
            "birefnet_v2.onnx",
            None,
            false,
        )
    }

    /// lite 档：DINOv3-S+ 骨干，35M 参数，官方标注约 2 倍速度、精度略降。
    pub fn birefnet_v2_lite() -> Self {
        Self::base(
            "birefnet-v2-lite",
            "BiRefNet v2 Lite",
            "BiRefNet 第二代轻量档（DINOv3-S+），约 2 倍速度，精度略降",
            "birefnet_v2_lite.onnx",
            None,
            false,
        )
    }

    /// COD 档：伪装物体检测训练，用于与背景融为一体的目标。
    pub fn birefnet_v2_cod() -> Self {
        Self::base(
            "birefnet-v2-cod",
            "BiRefNet v2 COD",
            "BiRefNet 第二代伪装物体档（DINOv3-L），适合与背景融为一体的主体",
            "birefnet_v2_cod.onnx",
            None,
            false,
        )
    }

    /// HRSOD 档：高分辨率显著物体，适合高像素照片里的主体抠图。
    pub fn birefnet_v2_hrsod() -> Self {
        Self::base(
            "birefnet-v2-hrsod",
            "BiRefNet v2 HRSOD",
            "BiRefNet 第二代高分辨率显著物体档（DINOv3-L），适合高像素照片",
            "birefnet_v2_hrsod.onnx",
            None,
            false,
        )
    }
}

/// Pick the largest spatial output, skipping classifier/score tensors such as
/// BEN3's (B, num_outputs) logits.
pub(crate) fn pick_mask_output(
    collected: &[(Vec<usize>, Vec<f32>)],
) -> Option<(Vec<usize>, Vec<f32>)> {
    collected
        .iter()
        .filter(|(shape, _)| {
            (shape.len() == 4 && shape[2] > 1 && shape[3] > 1)
                || (shape.len() == 3 && shape[1] > 1 && shape[2] > 1)
        })
        .max_by_key(|(shape, _)| match shape.len() {
            4 => shape[2].saturating_mul(shape[3]),
            _ => shape[1].saturating_mul(shape[2]),
        })
        .cloned()
}

/// Take one hypothesis plane out of a mask tensor ([1, C, H, W] or [C, H, W]),
/// upscale bilinearly to the original image size and quantize to 8-bit alpha.
pub(crate) fn mask_to_alpha(
    tensor: ort::value::Tensor<f32>,
    channel: usize,
    original_dims: (u32, u32),
) -> Result<Array3<u8>, Box<dyn std::error::Error>> {
    let (original_width, original_height) = original_dims;
    let (shape_ref, output_data) = tensor.try_extract_tensor::<f32>()?;
    let dims: Vec<usize> = shape_ref.iter().map(|&d| d as usize).collect();

    let (planes, h, w) = match dims.len() {
        4 => (dims[1], dims[2], dims[3]),
        3 => (dims[0], dims[1], dims[2]),
        _ => return Err(format!("mask 输出维度不支持: {:?}", dims).into()),
    };

    let channel = channel.min(planes.saturating_sub(1));
    let offset = channel * h * w;
    let mask_2d = Array2::from_shape_fn((h, w), |(y, x)| output_data[offset + y * w + x]);

    let upscaled =
        super::birefnet::bilinear_resize_f32(&mask_2d, original_width, original_height);
    let alpha = upscaled.mapv(|x| (x * 255.0).clamp(0.0, 255.0).round() as u8);

    let output_array = Array3::from_shape_vec(
        (original_height as usize, original_width as usize, 1_usize),
        alpha.into_raw_vec_and_offset().0,
    )?;

    Ok(output_array)
}

impl MattingModel for OnnxMaskModel {
    fn id(&self) -> &str {
        self.id
    }

    fn name(&self) -> &str {
        self.display
    }

    fn description(&self) -> &str {
        self.desc
    }

    fn init(&mut self, model_path: PathBuf) -> Result<(), Box<dyn std::error::Error>> {
        // These graphs are far heavier than the v1 BiRefNet: one image at 1024px on a
        // single intra-op thread takes minutes, so use the available cores.
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .min(8) as _;
        let session = Session::builder()?
            .with_optimization_level(GraphOptimizationLevel::Level1)?
            .with_intra_threads(threads)?
            .commit_from_file(&model_path)?;

        if let Some(input) = session.inputs().first() {
            self.input_name = input.name().to_string();
        }
        self.output_names = session.outputs().iter().map(|o| o.name().to_string()).collect();
        log::info!(
            "[{}] 输入节点: {}, 输出节点: {:?}",
            self.id, self.input_name, self.output_names
        );

        self.session = Some(session);
        Ok(())
    }

    fn is_loaded(&self) -> bool {
        self.session.is_some()
    }

    fn infer(
        &mut self,
        original_image: DynamicImage,
        params: serde_json::Value,
    ) -> Result<Array3<u8>, Box<dyn std::error::Error>> {
        let channel = match self.hypothesis {
            Some(default) => params
                .get("hypothesis")
                .and_then(|v| v.as_u64())
                .unwrap_or(default as u64) as usize,
            None => 0,
        };

        let mut session = self.session.take().ok_or("Session not initialized")?;
        let original_width = original_image.width();
        let original_height = original_image.height();
        log::info!(
            "[{}] 原始图片尺寸: {}x{}",
            self.id, original_width, original_height
        );

        let input_tensor = self.preprocess(original_image)?;

        let collected: Vec<(Vec<usize>, Vec<f32>)> = {
            let input_name = self.input_name.as_str();
            let mut outputs = session.run(ort::inputs![input_name => input_tensor])?;
            let names = self.output_names.clone();
            let mut collected: Vec<(Vec<usize>, Vec<f32>)> = Vec::new();
            for name in &names {
                if let Some(value) = outputs.remove(name.as_str()) {
                    if let Ok((shape, data)) = value.try_extract_tensor::<f32>() {
                        let dims: Vec<usize> = shape.iter().map(|&d| d as usize).collect();
                        collected.push((dims, data.to_vec()));
                    }
                }
            }
            collected
        };

        let (shape, data) =
            pick_mask_output(&collected).ok_or("模型输出中没有找到 mask 张量")?;
        let output_array = ndarray::ArrayD::from_shape_vec(shape, data)?;
        let output_tensor = ort::value::Tensor::from_array(output_array)?;

        self.session = Some(session);
        mask_to_alpha(output_tensor, channel, (original_width, original_height))
    }

    fn filename(&self) -> &str {
        self.filename
    }

    /// Neither upstream ships ONNX: BEN3 publishes ben3.pth, BiRefNet v2 publishes
    /// model.safetensors. BEN3 has a verified community export (compared against this
    /// project's own export: diff 0.00000, IoU 1.0000). BiRefNet v2 has none, so it
    /// must be exported locally with scripts/export_birefnet_v2_onnx.py.
    fn sources(&self) -> Vec<ModelSource> {
        if self.id != "ben3" {
            return vec![];
        }
        vec![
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
        ]
    }

    fn param_schema(&self) -> serde_json::Value {
        if self.hypothesis.is_some() {
            serde_json::json!({
                "type": "object",
                "properties": {
                    "hypothesis": {
                        "type": "integer",
                        "title": "假设通道",
                        "description": "多假设输出时选择第几个候选 mask（0-2）。导出为单通道时无影响。",
                        "minimum": 0,
                        "maximum": 2,
                        "default": 0
                    }
                }
            })
        } else {
            serde_json::json!({ "type": "object", "properties": {} })
        }
    }

    fn capabilities(&self) -> PluginCapabilities {
        PluginCapabilities {
            matting: true,
            background_replace: false,
            edge_refinement: false,
            uncertainty_mask: self.uncertainty_mask,
        }
    }

    fn preprocess(
        &self,
        image: DynamicImage,
    ) -> Result<ort::value::Tensor<f32>, Box<dyn std::error::Error>> {
        let mask_size = self.input_size as usize;

        let resized_img = image.resize_exact(self.input_size, self.input_size, imageops::Lanczos3);
        let rgb_img = resized_img.to_rgb8();

        let mut input_data = Vec::with_capacity(mask_size * mask_size * 3);
        let raw = rgb_img.as_raw();
        let plane = mask_size * mask_size;
        for c in 0..3 {
            let (mean, std) = (self.mean[c], self.std[c]);
            for i in 0..plane {
                input_data.push((raw[i * 3 + c] as f32 / 255.0 - mean) / std);
            }
        }

        let input_array = Array4::from_shape_vec((1, 3, mask_size, mask_size), input_data)?;
        Ok(ort::value::Tensor::from_array(input_array)?)
    }

    fn postprocess(
        &self,
        tensor: ort::value::Tensor<f32>,
        original_dims: (u32, u32),
    ) -> Result<Array3<u8>, Box<dyn std::error::Error>> {
        mask_to_alpha(tensor, self.hypothesis.unwrap_or(0), original_dims)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::RgbaImage;

    fn three_channel_tensor() -> ort::value::Tensor<f32> {
        // 3 hypotheses of 8x8: channel 0 = 0.0, channel 1 = 0.5, channel 2 = 1.0
        let mut data = Vec::with_capacity(3 * 64);
        data.extend(std::iter::repeat(0.0f32).take(64));
        data.extend(std::iter::repeat(0.5f32).take(64));
        data.extend(std::iter::repeat(1.0f32).take(64));
        let arr = ndarray::Array4::from_shape_vec((1, 3, 8, 8), data).unwrap();
        ort::value::Tensor::from_array(arr).unwrap()
    }

    #[test]
    fn ben3_identity_and_schema() {
        let model = OnnxMaskModel::ben3();
        assert_eq!(model.id(), "ben3");
        assert_eq!(model.filename(), "ben3.onnx");
        assert!(model.capabilities().matting);
        assert_eq!(model.param_schema()["properties"]["hypothesis"]["default"], 0);
    }

    #[test]
    fn birefnet_v2_has_no_parameters() {
        let model = OnnxMaskModel::birefnet_v2();
        assert_eq!(model.id(), "birefnet-v2");
        assert_eq!(model.filename(), "birefnet_v2.onnx");
        assert!(model.param_schema()["properties"].as_object().unwrap().is_empty());
        assert!(!model.capabilities().uncertainty_mask);
    }

    #[test]
    fn birefnet_v2_variants_have_distinct_ids_and_filenames() {
        let variants = [
            OnnxMaskModel::birefnet_v2(),
            OnnxMaskModel::birefnet_v2_lite(),
            OnnxMaskModel::birefnet_v2_cod(),
            OnnxMaskModel::birefnet_v2_hrsod(),
        ];
        let ids: std::collections::HashSet<&str> = variants.iter().map(|m| m.id()).collect();
        let files: std::collections::HashSet<&str> = variants.iter().map(|m| m.filename()).collect();
        assert_eq!(ids.len(), 4, "each variant needs its own model id");
        assert_eq!(files.len(), 4, "each variant needs its own onnx filename");
        for m in &variants {
            assert!(m.filename().ends_with(".onnx"), "{}", m.id());
            assert!(m.param_schema()["properties"].as_object().unwrap().is_empty());
            assert!(m.capabilities().matting);
        }
    }

    #[test]
    fn preprocess_output_shape() {
        let model = OnnxMaskModel::birefnet_v2();
        let img = RgbaImage::from_fn(256, 320, |x, y| {
            let v = ((x + y) * 2 % 256) as u8;
            image::Rgba([v, v, v, 255])
        });
        let tensor = model
            .preprocess(DynamicImage::ImageRgba8(img))
            .expect("preprocess should succeed");
        let (shape, _) = tensor.try_extract_tensor::<f32>().unwrap();
        assert_eq!(&**shape, &[1i64, 3, 1024, 1024]);
    }

    #[test]
    fn mask_to_alpha_selects_requested_channel() {
        let out = mask_to_alpha(three_channel_tensor(), 2, (4, 4)).expect("postprocess");
        assert_eq!(out.shape(), &[4, 4, 1]);
        assert_eq!(out[[0, 0, 0]], 255);
    }

    #[test]
    fn mask_to_alpha_clamps_out_of_range_channel() {
        let out = mask_to_alpha(three_channel_tensor(), 7, (4, 4)).expect("postprocess");
        assert_eq!(out[[0, 0, 0]], 255, "falls back to the last channel");
    }

    #[test]
    fn mask_to_alpha_single_channel_output() {
        let arr = ndarray::Array4::from_shape_vec((1, 1, 8, 8), vec![0.25f32; 64]).unwrap();
        let tensor = ort::value::Tensor::from_array(arr).unwrap();
        let out = mask_to_alpha(tensor, 0, (8, 8)).expect("postprocess");
        assert_eq!(out.shape(), &[8, 8, 1]);
        assert_eq!(out[[0, 0, 0]], 64);
    }

    #[test]
    fn pick_mask_output_ignores_classifier_logits() {
        let collected = vec![
            (vec![1usize, 3usize], vec![0.1f32, 0.2, 0.3]),
            (vec![1usize, 3usize, 64usize, 64usize], vec![0.5f32; 3 * 64 * 64]),
        ];
        let picked = pick_mask_output(&collected).expect("should pick 4D mask");
        assert_eq!(picked.0, vec![1, 3, 64, 64]);
    }
}
