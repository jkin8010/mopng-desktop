use image::{imageops, DynamicImage, Luma, RgbImage};
use ndarray::{s, Array2, Array3, Array4, Zip};
use ort::session::{builder::GraphOptimizationLevel, Session};
use ort::value::ValueType;
use std::path::PathBuf;

use crate::commands::ModelSource;
use crate::models::{MattingModel, PluginCapabilities};

/// 描述符里的 mean/std 采用 (x - mean) / std 约定；visihue-mini 的图内自带 ImageNetNorm，
/// 外部只做 /255，等价于 mean=0、std=1。
pub const INPUT_MEAN: [f32; 3] = [0.0, 0.0, 0.0];
pub const INPUT_STD: [f32; 3] = [1.0, 1.0, 1.0];

const HUB_REPO: &str = "jkin8010/visihue-mini";
const DEFAULT_INPUT_SIZE: u32 = 1024;

/// visihue-mini 发布的三档权重。每档是独立的模型 id 与文件名，沿用 RMBG 的 fp32 / fp16 命名。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisihueVariant {
    Fp16,
    Int8,
    Fp32,
}

impl VisihueVariant {
    /// 下拉框里的顺序：推荐档在前。
    pub const ALL: [VisihueVariant; 3] = [VisihueVariant::Fp16, VisihueVariant::Int8, VisihueVariant::Fp32];

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.id() == id)
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Fp16 => "visihue-mini-fp16",
            Self::Int8 => "visihue-mini-int8",
            Self::Fp32 => "visihue-mini-fp32",
        }
    }

    /// 模型目录里的文件名。下载是平铺到 models/<filename> 的，三个变体重名会互相覆盖。
    pub fn filename(self) -> &'static str {
        match self {
            Self::Fp16 => "visihue_mini_fp16.onnx",
            Self::Int8 => "visihue_mini_int8.onnx",
            Self::Fp32 => "visihue_mini_fp32.onnx",
        }
    }

    /// 仓库（HuggingFace / ModelScope）里的原始文件名。
    fn remote_filename(self) -> &'static str {
        match self {
            Self::Fp16 => "model_fp16.onnx",
            Self::Int8 => "model_int8_w8a32.onnx",
            Self::Fp32 => "model.onnx",
        }
    }

    /// 发布权重的 SHA256（与 HuggingFace LFS oid / MODEL_CARD 一致）。下载路径用它做
    /// 流式强校验——没有它，.env 的 MODEL_URL 指向别的模型时会把错误权重存到本变体名下。
    pub fn checksum(self) -> &'static str {
        match self {
            Self::Fp16 => "2c09fd2ded6e04e1c8bc9cf60064ed00c6dc9ff9fa36026d711e9fc9b9cc08de",
            Self::Int8 => "e8c696de6157e238d254ce9342b29d94bd10a5f08cf305c5fe05c9050be843b0",
            Self::Fp32 => "6057ad862bb2187438e24d995f3abe1e331131294c18c46f8e0ed22d8a71584e",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Fp16 => "自研高频抠图模型（DINOv3 ViT-B + 循环解码器），FP16 权重约 196MB，精度与 FP32 等价，推荐",
            Self::Int8 => "自研高频抠图模型（DINOv3 ViT-B + 循环解码器），INT8 权重约 101MB，体积最小、加载最快",
            Self::Fp32 => "自研高频抠图模型（DINOv3 ViT-B + 循环解码器），FP32 权重约 391MB，全精度基准",
        }
    }
}

/// visihue-mini 插件。图契约（参考实现 visihue-mini/examples/hf_space/app.py 的 `predict_matte`）：
///
/// * input  [1, 3, S, S] — RGB / 255，**不做** mean/std（图内自带 ImageNetNorm），S 从 session 读取
/// * mask   [1, C, S, S] — 逐类 logits，本插件不使用
/// * alpha  [1, 1, S, S] — alpha logits，sigmoid 后即 [0, 1] 软透明度
/// * class  [1, C, C]    — 类别 logits，本插件不使用
///
/// 输出节点名是导出时的张量 id（`tensor_*`），每次导出都可能变，所以只能按位置 / 形状取。
pub struct VisihueModel {
    variant: VisihueVariant,
    input_size: u32,
    refine_edges: bool,
    session: Option<Session>,
    input_name: String,
    output_names: Vec<String>,
}

impl VisihueModel {
    pub fn new(variant: VisihueVariant) -> Self {
        Self {
            variant,
            input_size: DEFAULT_INPUT_SIZE,
            refine_edges: true,
            session: None,
            input_name: "input".to_string(),
            output_names: Vec::new(),
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        VisihueVariant::from_id(id).map(Self::new)
    }

    /// 图的实际输入边长；session 加载前是缺省值。
    pub fn input_size(&self) -> u32 {
        self.input_size
    }

    fn run(
        &self,
        session: &mut Session,
        image: DynamicImage,
        refine: bool,
    ) -> Result<Array3<u8>, Box<dyn std::error::Error>> {
        let (width, height) = (image.width(), image.height());
        let size = self.input_size;
        // 边缘细化要用原图亮度做引导，所以铺完白底的 RGB 要留到后面
        let rgb = flatten_to_rgb8(&image);
        drop(image);

        let input = build_input_tensor(&rgb, size)?;
        let started = std::time::Instant::now();
        let matte = {
            let outputs = session.run(ort::inputs![self.input_name.as_str() => input])?;
            let shapes: Vec<Vec<usize>> = self
                .output_names
                .iter()
                .map(|name| {
                    outputs
                        .get(name.as_str())
                        .map(tensor_shape)
                        .unwrap_or_default()
                })
                .collect();
            let index = pick_alpha_output(&shapes).ok_or_else(|| {
                format!("模型输出里没有 [1, 1, h, w] 的 alpha 张量: {:?}", shapes)
            })?;
            let value = outputs
                .get(self.output_names[index].as_str())
                .ok_or("alpha 输出缺失")?;
            let (shape, data) = value
                .try_extract_tensor::<f32>()
                .map_err(|e| format!("alpha 输出不是 f32 张量: {}", e))?;
            sigmoid_plane(shape, data)?
        };
        log::info!(
            "[{}] ONNX 推理 {}px 输入耗时 {:?}",
            self.id(),
            size,
            started.elapsed()
        );

        let mut alpha = if (width, height) == (size, size) {
            matte
        } else {
            bicubic_resize(&matte, width, height)?
        };

        if refine && width.max(height) > size {
            let started = std::time::Instant::now();
            alpha = refine_alpha_with_original(&rgb, &alpha);
            log::info!("[{}] 边缘细化耗时 {:?}", self.id(), started.elapsed());
        }

        alpha_to_u8(alpha)
    }
}

impl MattingModel for VisihueModel {
    fn id(&self) -> &str {
        self.variant.id()
    }

    fn name(&self) -> &str {
        match self.variant {
            VisihueVariant::Fp16 => "visihue-mini (FP16)",
            VisihueVariant::Int8 => "visihue-mini (INT8)",
            VisihueVariant::Fp32 => "visihue-mini (FP32)",
        }
    }

    fn description(&self) -> &str {
        self.variant.description()
    }

    fn init(&mut self, model_path: PathBuf) -> Result<(), Box<dyn std::error::Error>> {
        // 与 OnnxMaskModel 一致：1024px 的 ViT 图单线程要跑几分钟，用满可用核心（封顶 8）
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .min(8);
        let session = Session::builder()?
            .with_optimization_level(GraphOptimizationLevel::Level1)?
            .with_intra_threads(threads)?
            .commit_from_file(&model_path)?;

        if let Some(input) = session.inputs().first() {
            self.input_name = input.name().to_string();
            if let ValueType::Tensor { shape, .. } = input.dtype() {
                if let Some(&side) = shape.last().filter(|&&d| d > 0) {
                    self.input_size = side as u32;
                }
            }
        }
        self.output_names = session.outputs().iter().map(|o| o.name().to_string()).collect();
        log::info!(
            "[{}] 输入节点: {} ({}px, {} 线程), 输出节点: {:?}",
            self.id(),
            self.input_name,
            self.input_size,
            threads,
            self.output_names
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
        let refine = params
            .get("refine_edges")
            .and_then(|v| v.as_bool())
            .unwrap_or(self.refine_edges);

        let mut session = self.session.take().ok_or("Session not initialized")?;
        // 成败都把 session 放回去，否则一次推理失败后模型会永久停在"未初始化"
        let result = self.run(&mut session, original_image, refine);
        self.session = Some(session);
        result
    }

    fn filename(&self) -> &str {
        self.variant.filename()
    }

    /// 仓库同时发布在 ModelScope 与 HuggingFace，三档权重都是官方 ONNX，无需导出。
    fn sources(&self) -> Vec<ModelSource> {
        let file = self.variant.remote_filename();
        vec![
            ModelSource {
                id: "modelscope".into(),
                name: "ModelScope".into(),
                description: "魔搭社区，国内可直接访问".into(),
                url: format!("https://modelscope.cn/models/{}/resolve/main/{}", HUB_REPO, file),
                default: true,
            },
            ModelSource {
                id: "hf-mirror".into(),
                name: "HF Mirror".into(),
                description: "HuggingFace 国内镜像".into(),
                url: format!("https://hf-mirror.com/{}/resolve/main/{}", HUB_REPO, file),
                default: false,
            },
            ModelSource {
                id: "huggingface".into(),
                name: "HuggingFace".into(),
                description: "海外源，需科学上网".into(),
                url: format!("https://huggingface.co/{}/resolve/main/{}", HUB_REPO, file),
                default: false,
            },
        ]
    }

    /// 前端按 JSON Schema 自动生成控件：boolean → 开关。
    fn param_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "refine_edges": {
                    "type": "boolean",
                    "title": "高分辨率边缘细化",
                    "description": "对超过 1024px 的图片，用原图颜色做引导滤波，让发丝、细线边缘更贴合。关闭可加快大图处理。",
                    "default": true
                }
            }
        })
    }

    fn capabilities(&self) -> PluginCapabilities {
        PluginCapabilities {
            matting: true,
            edge_refinement: true,
            ..Default::default()
        }
    }

    fn preprocess(
        &self,
        image: DynamicImage,
    ) -> Result<ort::value::Tensor<f32>, Box<dyn std::error::Error>> {
        build_input_tensor(&flatten_to_rgb8(&image), self.input_size)
    }

    /// 只拿得到 logits、拿不到原图，所以这一路不做引导滤波；`infer` 走的是带细化的完整管线。
    fn postprocess(
        &self,
        tensor: ort::value::Tensor<f32>,
        original_dims: (u32, u32),
    ) -> Result<Array3<u8>, Box<dyn std::error::Error>> {
        let (width, height) = original_dims;
        let (shape, data) = tensor.try_extract_tensor::<f32>()?;
        let matte = sigmoid_plane(shape, data)?;
        let alpha = if (width, height) == (matte.ncols() as u32, matte.nrows() as u32) {
            matte
        } else {
            bicubic_resize(&matte, width, height)?
        };
        alpha_to_u8(alpha)
    }
}

fn tensor_shape(value: &ort::value::DynValue) -> Vec<usize> {
    match value.dtype() {
        ValueType::Tensor { shape, .. } => shape.iter().map(|&d| d as usize).collect(),
        _ => Vec::new(),
    }
}

/// 透明像素铺到白底上（参考实现 `prepare_rgb_image`）。半透明处的隐藏 RGB 通常是黑，
/// 直接丢 alpha 会让模型把它当成前景边缘。
fn flatten_to_rgb8(image: &DynamicImage) -> RgbImage {
    if !image.color().has_alpha() {
        return image.to_rgb8();
    }
    let rgba = image.to_rgba8();
    if rgba.pixels().all(|p| p[3] == 255) {
        return DynamicImage::ImageRgba8(rgba).to_rgb8();
    }

    let mut out = RgbImage::new(rgba.width(), rgba.height());
    for (x, y, p) in rgba.enumerate_pixels() {
        let a = p[3] as f32 / 255.0;
        let blend = |c: u8| (c as f32 * a + 255.0 * (1.0 - a)).round() as u8;
        out.put_pixel(x, y, image::Rgb([blend(p[0]), blend(p[1]), blend(p[2])]));
    }
    out
}

/// 缩到 size×size 并排成 NCHW f32，只做 /255。
/// 缩小用 Lanczos3（抗混叠，1px 发丝不会被采样跳过），放大用 Triangle（双线性），与参考实现一致。
fn build_input_tensor(
    rgb: &RgbImage,
    size: u32,
) -> Result<ort::value::Tensor<f32>, Box<dyn std::error::Error>> {
    let (width, height) = rgb.dimensions();
    let resized: RgbImage = if (width, height) == (size, size) {
        rgb.clone()
    } else {
        let filter = if width > size || height > size {
            imageops::FilterType::Lanczos3
        } else {
            imageops::FilterType::Triangle
        };
        imageops::resize(rgb, size, size, filter)
    };

    let side = size as usize;
    let plane = side * side;
    let raw = resized.as_raw();
    let mut data = Vec::with_capacity(plane * 3);
    for c in 0..3 {
        for i in 0..plane {
            data.push(raw[i * 3 + c] as f32 / 255.0);
        }
    }
    let input = Array4::from_shape_vec((1, 3, side, side), data)?;
    Ok(ort::value::Tensor::from_array(input)?)
}

/// 按形状挑出 alpha logits 的输出下标：[1, 1, h, w]。
/// mask 是 [1, C, h, w]，C = 1 时和 alpha 同形，此时按契约位置取第 2 个输出。
/// 不认 3 维张量：class 是 [1, C, C]，C ≥ 2 时和 [1, h, w] 没法区分。
pub(crate) fn pick_alpha_output(shapes: &[Vec<usize>]) -> Option<usize> {
    let is_alpha =
        |shape: &[usize]| matches!(shape, [1, 1, h, w] if *h > 1 && *w > 1);
    let candidates: Vec<usize> = shapes
        .iter()
        .enumerate()
        .filter(|(_, shape)| is_alpha(shape))
        .map(|(index, _)| index)
        .collect();
    candidates
        .iter()
        .copied()
        .find(|&index| index == 1)
        .or_else(|| candidates.first().copied())
}

/// 参考实现把 logits 夹到 ±40 再过 sigmoid，防止 exp 溢出。
#[inline]
fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + (-x.clamp(-40.0, 40.0)).exp())
}

/// 取 [1, 1, h, w] / [1, h, w] / [h, w] 张量的最后一个平面，过 sigmoid 得到 [0, 1] 的 matte。
fn sigmoid_plane<'a>(
    shape: &[i64],
    data: &'a [f32],
) -> Result<Array2<f32>, Box<dyn std::error::Error>> {
    if shape.len() < 2 {
        return Err(format!("alpha 输出维度不支持: {:?}", shape).into());
    }
    let (h, w) = (
        shape[shape.len() - 2] as usize,
        shape[shape.len() - 1] as usize,
    );
    let plane = data
        .get(data.len().saturating_sub(h * w)..)
        .ok_or("alpha 输出长度与形状不符")?;
    Ok(Array2::from_shape_vec((h, w), plane.to_vec())?.mapv(sigmoid))
}

/// Catmull-Rom 双三次放大（a = -0.5，与 PIL BICUBIC 同族核）。image crate 对 f32 子像素
/// 会把结果夹在 [0, 1]，正好对应参考实现的 np.clip(alpha_up, 0, 1)。
fn bicubic_resize(
    src: &Array2<f32>,
    new_width: u32,
    new_height: u32,
) -> Result<Array2<f32>, Box<dyn std::error::Error>> {
    let (h, w) = src.dim();
    let buffer = image::ImageBuffer::<Luma<f32>, Vec<f32>>::from_raw(w as u32, h as u32, src.iter().copied().collect())
        .ok_or("alpha 平面与尺寸不匹配")?;
    let resized = imageops::resize(
        &buffer,
        new_width,
        new_height,
        imageops::FilterType::CatmullRom,
    );
    Ok(Array2::from_shape_vec(
        (new_height as usize, new_width as usize),
        resized.into_raw(),
    )?
    .mapv(|v| v.clamp(0.0, 1.0)))
}

fn alpha_to_u8(alpha: Array2<f32>) -> Result<Array3<u8>, Box<dyn std::error::Error>> {
    let (h, w) = alpha.dim();
    let bytes: Vec<u8> = alpha
        .into_iter()
        .map(|v| (v * 255.0).round().clamp(0.0, 255.0) as u8)
        .collect();
    Ok(Array3::from_shape_vec((h, w, 1), bytes)?)
}

/// 引导滤波窗口半径：max(2, min(8, round(最长边 / 512)))。
pub(crate) fn guided_radius(longest_side: u32) -> usize {
    ((longest_side as f32 / 512.0).round().clamp(2.0, 8.0)) as usize
}

fn luminance(rgb: &RgbImage) -> Array2<f32> {
    let (width, height) = rgb.dimensions();
    let mut guide = Array2::zeros((height as usize, width as usize));
    for (out, px) in guide.iter_mut().zip(rgb.pixels()) {
        *out = (0.299 * px[0] as f32 + 0.587 * px[1] as f32 + 0.114 * px[2] as f32) / 255.0;
    }
    guide
}

fn combine(a: &Array2<f32>, b: &Array2<f32>, f: impl Fn(f32, f32) -> f32) -> Array2<f32> {
    let mut out = Array2::zeros(a.dim());
    Zip::from(&mut out).and(a).and(b).for_each(|o, &x, &y| *o = f(x, y));
    out
}

/// 边缘保持的引导滤波（参考实现 `refine_alpha_with_original`）：用原图亮度把双三次放大后
/// 略糊的边缘"吸"回真实轮廓。只在过渡带 (0.015, 0.985) 内生效，实心前景与纯背景保持原值。
pub(crate) fn refine_alpha_with_original(rgb: &RgbImage, alpha: &Array2<f32>) -> Array2<f32> {
    const EPS: f32 = 1e-3;
    let radius = guided_radius(rgb.width().max(rgb.height()));
    let guide = luminance(rgb);
    let mean_i = box_mean_2d(&guide, radius);
    let mean_p = box_mean_2d(alpha, radius);

    // var_i / cov_ip 之后原地改写成 a / b，省掉中间缓冲：12MP 以上的图每张 f32 平面都是几十 MB
    let mut var_i = box_mean_2d(&combine(&guide, &guide, |g, _| g * g), radius);
    Zip::from(&mut var_i).and(&mean_i).for_each(|v, &m| *v = (*v - m * m).max(0.0));
    let mut a = box_mean_2d(&combine(&guide, alpha, |g, p| g * p), radius);
    Zip::from(&mut a).and(&mean_i).and(&mean_p).for_each(|c, &i, &p| *c -= i * p);
    let mut b = mean_p;
    Zip::from(&mut a).and(&var_i).for_each(|a, &v| *a /= v + EPS);
    Zip::from(&mut b).and(&a).and(&mean_i).for_each(|b, &a, &i| *b -= a * i);
    drop(var_i);
    drop(mean_i);

    let mut refined = box_mean_2d(&a, radius);
    let mean_b = box_mean_2d(&b, radius);
    drop(a);
    drop(b);
    Zip::from(&mut refined)
        .and(&guide)
        .and(&mean_b)
        .for_each(|q, &g, &mb| *q = (*q * g + mb).clamp(0.0, 1.0));
    drop(mean_b);
    drop(guide);

    let mut out = alpha.clone();
    Zip::from(&mut out).and(alpha).and(&refined).for_each(|o, &src, &q| {
        if src > 0.015 && src < 0.985 {
            *o = q;
        }
    });
    out
}

/// 窗口 2r+1 的盒式均值，边缘按复制填充（分母恒为 k）。两遍可分前缀和，O(N) 且与 r 无关。
pub(crate) fn box_mean_2d(arr: &Array2<f32>, radius: usize) -> Array2<f32> {
    let (h, w) = arr.dim();
    // 窗口不能超过任一维，否则前缀和下标会交叉
    let r = radius.min((h - 1) / 2).min((w - 1) / 2);
    if r == 0 {
        return arr.clone();
    }
    box_mean_cols(&box_mean_rows(arr, r), r)
}

fn box_mean_rows(arr: &Array2<f32>, r: usize) -> Array2<f32> {
    let (h, w) = arr.dim();
    let k = (2 * r + 1) as f32;

    // prefix[i] = 前 i 行之和
    let mut prefix = Array2::<f32>::zeros((h + 1, w));
    for i in 0..h {
        let row = arr.row(i);
        let (mut cur, prev) = prefix.multi_slice_mut((s![i + 1, ..], s![i, ..]));
        for (p, (q, v)) in cur.iter_mut().zip(prev.iter().zip(row.iter())) {
            *p = *q + *v;
        }
    }

    let mut out = Array2::<f32>::zeros((h, w));
    let top = arr.row(0);
    let bottom = arr.row(h - 1);
    for y in 0..h {
        let lo = y.saturating_sub(r);
        let hi = (y + r).min(h - 1);
        // 越界的窗口用首 / 末行复制填充
        let pad_top = r.saturating_sub(y) as f32;
        let pad_bottom = (y + r).saturating_sub(h - 1) as f32;
        let above = prefix.row(hi + 1);
        let below = prefix.row(lo);
        let mut o = out.row_mut(y);
        for x in 0..w {
            o[x] = (above[x] - below[x] + top[x] * pad_top + bottom[x] * pad_bottom) / k;
        }
    }
    out
}

/// 列方向按列切片是跨步访问，大图上缓存不友好；转置后按行处理再转回来，多拷两次换来全程连续内存。
fn box_mean_cols(arr: &Array2<f32>, r: usize) -> Array2<f32> {
    let transposed = to_standard_layout(arr.t());
    to_standard_layout(box_mean_rows(&transposed, r).t())
}

/// 拷成行主序。`ArrayBase::to_owned` 会沿用视图的步长，转置视图拷出来仍是转置布局。
fn to_standard_layout(view: ndarray::ArrayView2<f32>) -> Array2<f32> {
    let mut out = Array2::<f32>::zeros(view.dim());
    Zip::from(&mut out).and(&view).for_each(|o, &v| *o = v);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};

    fn visihue(variant: VisihueVariant) -> VisihueModel {
        VisihueModel::new(variant)
    }

    fn naive_box_mean(arr: &Array2<f32>, r: usize) -> Array2<f32> {
        let (h, w) = arr.dim();
        let r = r.min((h - 1) / 2).min((w - 1) / 2);
        Array2::from_shape_fn((h, w), |(y, x)| {
            let mut sum = 0.0;
            for dy in -(r as i64)..=(r as i64) {
                for dx in -(r as i64)..=(r as i64) {
                    let yy = (y as i64 + dy).clamp(0, h as i64 - 1) as usize;
                    let xx = (x as i64 + dx).clamp(0, w as i64 - 1) as usize;
                    sum += arr[[yy, xx]];
                }
            }
            sum / ((2 * r + 1) * (2 * r + 1)) as f32
        })
    }

    #[test]
    fn variants_have_distinct_ids_and_filenames() {
        let ids: std::collections::BTreeSet<&str> = VisihueVariant::ALL.iter().map(|v| v.id()).collect();
        let files: std::collections::BTreeSet<&str> =
            VisihueVariant::ALL.iter().map(|v| v.filename()).collect();
        let remotes: std::collections::BTreeSet<&str> =
            VisihueVariant::ALL.iter().map(|v| v.remote_filename()).collect();
        assert_eq!(ids.len(), 3, "each variant needs its own model id");
        assert_eq!(files.len(), 3, "each variant needs its own local onnx filename");
        assert_eq!(remotes.len(), 3, "each variant maps to one hub file");
        for v in VisihueVariant::ALL {
            assert_eq!(VisihueVariant::from_id(v.id()), Some(v));
            assert!(v.filename().ends_with(".onnx"), "{}", v.id());
        }
        assert_eq!(VisihueVariant::from_id("visihue-mini"), None);
    }

    #[test]
    fn checksums_match_published_weights() {
        let sums: std::collections::BTreeSet<&str> =
            VisihueVariant::ALL.iter().map(|v| v.checksum()).collect();
        assert_eq!(sums.len(), 3, "三档权重的 SHA256 不能相同");
        for v in VisihueVariant::ALL {
            let sum = v.checksum();
            assert_eq!(sum.len(), 64, "{} checksum 不是合法的 sha256 十六进制", v.id());
            assert!(sum.chars().all(|c| c.is_ascii_hexdigit()), "{}", v.id());
        }
        // MODEL_CARD.zh-CN.md「发布文件清单」中的前 12 位
        assert!(VisihueVariant::Fp16.checksum().starts_with("2c09fd2ded6e"));
        assert!(VisihueVariant::Int8.checksum().starts_with("e8c696de6157"));
        assert!(VisihueVariant::Fp32.checksum().starts_with("6057ad862bb2"));
    }

    #[test]
    fn sources_point_at_matching_hub_files() {
        for v in VisihueVariant::ALL {
            let sources = visihue(v).sources();
            assert_eq!(sources.len(), 3, "{}", v.id());
            assert_eq!(sources.iter().filter(|s| s.default).count(), 1);
            assert_eq!(sources[0].id, "modelscope", "国内源排第一，后端按顺序回退");
            for source in &sources {
                assert!(
                    source.url.ends_with(&format!("/{}/resolve/main/{}", HUB_REPO, v.remote_filename())),
                    "{} 指向了错误的权重: {}",
                    v.id(),
                    source.url
                );
            }
        }
    }

    #[test]
    fn param_schema_exposes_refine_edges_switch() {
        let schema = visihue(VisihueVariant::Fp16).param_schema();
        let prop = &schema["properties"]["refine_edges"];
        assert_eq!(prop["type"], "boolean");
        assert_eq!(prop["default"], true);
        assert_eq!(schema["properties"].as_object().unwrap().len(), 1);
    }

    #[test]
    fn capabilities_advertise_matting_and_edge_refinement() {
        let caps = visihue(VisihueVariant::Int8).capabilities();
        assert!(caps.matting);
        assert!(caps.edge_refinement);
        assert!(!caps.background_replace);
        assert!(!caps.uncertainty_mask);
    }

    #[test]
    fn preprocess_is_plain_rgb_over_255() {
        // 灰 128 经 (x - mean) / std 的 ImageNet 归一化会得到 ~0.08 / 0.21 / 0.43，三者不等；
        // visihue-mini 只做 /255，三个通道都必须是 128/255。
        let img = RgbaImage::from_pixel(64, 64, Rgba([128, 128, 128, 255]));
        let tensor = visihue(VisihueVariant::Fp32)
            .preprocess(DynamicImage::ImageRgba8(img))
            .expect("preprocess should succeed");
        let (shape, data) = tensor.try_extract_tensor::<f32>().unwrap();
        assert_eq!(&**shape, &[1i64, 3, 1024, 1024]);
        let plane = 1024 * 1024;
        for c in 0..3 {
            let v = data[c * plane];
            assert!((v - 128.0 / 255.0).abs() < 1e-4, "channel {} = {}", c, v);
        }
    }

    #[test]
    fn preprocess_flattens_transparency_on_white() {
        // 全透明的黑像素：直接丢 alpha 会喂给模型纯黑，铺白底后应为纯白
        let img = RgbaImage::from_pixel(4, 4, Rgba([0, 0, 0, 0]));
        let tensor = visihue(VisihueVariant::Fp32)
            .preprocess(DynamicImage::ImageRgba8(img))
            .expect("preprocess should succeed");
        let (_, data) = tensor.try_extract_tensor::<f32>().unwrap();
        assert!(data.iter().all(|&v| v > 0.999), "expected pure white, got min {}", data.iter().cloned().fold(f32::MAX, f32::min));
    }

    #[test]
    fn flatten_keeps_opaque_pixels_and_ignores_alphaless_images() {
        let opaque = DynamicImage::ImageRgba8(RgbaImage::from_pixel(3, 3, Rgba([10, 20, 30, 255])));
        assert_eq!(flatten_to_rgb8(&opaque).get_pixel(0, 0).0, [10, 20, 30]);
        let rgb = DynamicImage::ImageRgb8(image::RgbImage::from_pixel(3, 3, image::Rgb([1, 2, 3])));
        assert_eq!(flatten_to_rgb8(&rgb).get_pixel(0, 0).0, [1, 2, 3]);
    }

    #[test]
    fn pick_alpha_output_by_shape() {
        // v0.1.0 的真实布局：mask [1,2,S,S]、alpha [1,1,S,S]、class [1,2,2]
        let shapes = vec![vec![1, 2, 8, 8], vec![1, 1, 8, 8], vec![1, 2, 2]];
        assert_eq!(pick_alpha_output(&shapes), Some(1));
        // class [1,C,C] 是 3 维，不能当成 [1,h,w] 的平面
        assert_eq!(pick_alpha_output(&[vec![1, 2, 2]]), None);
    }

    #[test]
    fn pick_alpha_output_prefers_contract_position_when_ambiguous() {
        // 单类导出时 mask 与 alpha 同为 [1,1,h,w]：按契约 alpha 是第 2 个输出
        let shapes = vec![vec![1, 1, 8, 8], vec![1, 1, 8, 8], vec![1, 1, 1]];
        assert_eq!(pick_alpha_output(&shapes), Some(1));
        assert_eq!(pick_alpha_output(&[vec![1, 8, 8]]), None);
        assert_eq!(pick_alpha_output(&[vec![2, 1, 8, 8]]), None);
    }

    #[test]
    fn sigmoid_clamps_extreme_logits() {
        assert_eq!(sigmoid(0.0), 0.5);
        assert_eq!(sigmoid(100.0), 1.0);
        // 夹到 ±40 后 exp(40) ≈ 2.35e17，1 / (1 + exp(40)) 是个可表示的小正数而非精确 0
        assert_eq!(sigmoid(40.0), 1.0);
        assert!(sigmoid(-100.0) < 1e-15);
    }

    #[test]
    fn sigmoid_plane_takes_last_plane() {
        // [1, 1, 2, 2] 的 logits
        let data = [0.0f32, 100.0, -100.0, 0.0];
        let matte = sigmoid_plane(&[1, 1, 2, 2], &data).unwrap();
        assert_eq!(matte.dim(), (2, 2));
        assert_eq!(matte[[0, 0]], 0.5);
        assert_eq!(matte[[0, 1]], 1.0);
        assert!(matte[[1, 0]] < 1e-15);
        assert!(sigmoid_plane(&[4], &data).is_err());
    }

    #[test]
    fn postprocess_roundtrip_at_model_resolution() {
        let logits = ndarray::Array4::from_shape_vec((1, 1, 8, 8), vec![0.5f32; 64]).unwrap();
        let tensor = ort::value::Tensor::from_array(logits).unwrap();
        let out = visihue(VisihueVariant::Fp32)
            .postprocess(tensor, (8, 8))
            .expect("postprocess should succeed");
        assert_eq!(out.shape(), &[8, 8, 1]);
        // sigmoid(0.5) ≈ 0.6225 → 158.7 → 159
        assert_eq!(out[[0, 0, 0]], 159);
    }

    #[test]
    fn postprocess_upsamples_to_original_size() {
        let logits = ndarray::Array4::from_shape_vec((1, 1, 8, 8), vec![0.5f32; 64]).unwrap();
        let tensor = ort::value::Tensor::from_array(logits).unwrap();
        let out = visihue(VisihueVariant::Fp32)
            .postprocess(tensor, (300, 200))
            .expect("postprocess should succeed");
        assert_eq!(out.shape(), &[200, 300, 1]);
        assert!(out.iter().all(|&v| v == 159), "constant plane must stay constant after bicubic upscale");
    }

    #[test]
    fn bicubic_resize_keeps_values_in_unit_range() {
        // 强阶跃经过双三次会过冲，结果必须被夹回 [0, 1]
        let src = Array2::from_shape_fn((8, 8), |(_, x)| if x < 4 { 0.0 } else { 1.0 });
        let up = bicubic_resize(&src, 64, 64).unwrap();
        assert_eq!(up.dim(), (64, 64));
        assert!(up.iter().all(|v| (0.0..=1.0).contains(v)));
        // 源图边缘在 x=3.5，放大 8 倍后落在 x=28
        let edge = up[[32, 28]];
        assert!(edge > 0.0 && edge < 1.0, "edge must be interpolated, got {}", edge);
        assert_eq!(up[[32, 4]], 0.0, "far from the edge must stay exact");
        assert_eq!(up[[32, 60]], 1.0);
    }

    #[test]
    fn guided_radius_rule() {
        assert_eq!(guided_radius(1024), 2);
        assert_eq!(guided_radius(1536), 3);
        assert_eq!(guided_radius(2048), 4);
        assert_eq!(guided_radius(4096), 8);
        assert_eq!(guided_radius(7000), 8, "capped at 8");
    }

    #[test]
    fn box_mean_matches_naive_with_edge_replication() {
        let arr = Array2::from_shape_fn((5, 7), |(y, x)| ((y * 7 + x) % 5) as f32 * 0.25);
        for r in [1usize, 2] {
            let got = box_mean_2d(&arr, r);
            let want = naive_box_mean(&arr, r);
            let max_diff = Zip::from(&got).and(&want).fold(0.0f32, |m, &g, &w| m.max((g - w).abs()));
            assert!(max_diff < 1e-5, "r={} max diff {}", r, max_diff);
        }
    }

    #[test]
    fn box_mean_clamps_radius_and_returns_copy_for_zero() {
        // 半径超过半边长时收窄到 (3-1)/2 = 1
        let arr = Array2::from_shape_fn((3, 3), |(y, x)| (y * 3 + x) as f32);
        let got = box_mean_2d(&arr, 10);
        let want = naive_box_mean(&arr, 1);
        let max_diff = Zip::from(&got).and(&want).fold(0.0f32, |m, &g, &w| m.max((g - w).abs()));
        assert!(max_diff < 1e-5, "max diff {}", max_diff);
        // 半径 0 原样返回
        let same = box_mean_2d(&arr, 0);
        assert_eq!(same, arr);
    }

    #[test]
    fn box_mean_preserves_constant_plane_and_standard_layout() {
        let arr = Array2::from_shape_vec((4, 6), vec![0.375f32; 24]).unwrap();
        let out = box_mean_2d(&arr, 2);
        assert!(out.is_standard_layout());
        assert!(out.iter().all(|v| (v - 0.375).abs() < 1e-6));
    }

    #[test]
    fn guided_filter_leaves_solid_regions_untouched() {
        // 过渡带之外（<= 0.015 或 >= 0.985）必须保持原值，带内的值才被细化
        let rgb = RgbImage::from_pixel(32, 32, image::Rgb([120, 40, 200]));
        let mut alpha = Array2::zeros((32, 32));
        alpha[[10, 10]] = 0.99;
        alpha[[11, 11]] = 0.01;
        alpha[[12, 12]] = 0.5;
        let out = refine_alpha_with_original(&rgb, &alpha);
        assert_eq!(out[[0, 0]], 0.0);
        assert_eq!(out[[10, 10]], 0.99);
        assert_eq!(out[[11, 11]], 0.01);
        assert!(out[[12, 12]] < 0.5, "isolated band pixel is pulled toward its surroundings, got {}", out[[12, 12]]);
        assert!(out.iter().all(|v| (0.0..=1.0).contains(v)));
    }

    fn uniform_image_gray(w: u32, h: u32, value: u8) -> RgbImage {
        RgbImage::from_pixel(w, h, image::Rgb([value, value, value]))
    }

    #[test]
    fn guided_filter_on_flat_guide_reduces_to_box_blur() {
        // 引导图处处相同 → var_i = 0 → a = 0, b = mean_p；a、b 还要再盒式平均一次，
        // 所以过渡带内的结果就是 alpha 的双重盒式均值
        let rgb = uniform_image_gray(16, 16, 90);
        let alpha = Array2::from_shape_fn((16, 16), |(y, _)| if y < 8 { 0.5 } else { 0.4 });
        let out = refine_alpha_with_original(&rgb, &alpha);
        let r = guided_radius(16);
        let blurred = box_mean_2d(&box_mean_2d(&alpha, r), r);
        let band_diff = Zip::from(&out).and(&blurred).fold(0.0f32, |m, &o, &b| m.max((o - b).abs()));
        assert!(band_diff < 1e-4, "flat guide must reduce to box blur, diff {}", band_diff);
    }

    #[test]
    fn guided_filter_snaps_edge_toward_guide() {
        // 引导图左黑右白，边界 x=16；alpha 是一条错位的软坡 0.3 → 0.7（x=12..20）。
        // 细化后坡应向引导边界收拢：边界左侧的值被压低，右侧被抬高
        let (w, h) = (32u32, 32u32);
        let mut rgb = RgbImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let v = if x < 16 { 0 } else { 255 };
                rgb.put_pixel(x, y, image::Rgb([v, v, v]));
            }
        }
        let mut alpha = Array2::from_elem((32, 32), 0.3f32);
        for y in 0..32 {
            for x in 12..=20 {
                alpha[[y, x]] = 0.3 + 0.05 * (x - 12) as f32;
            }
            for x in 21..32 {
                alpha[[y, x]] = 0.7;
            }
        }
        let out = refine_alpha_with_original(&rgb, &alpha);
        // 引导图平坦处（a ≈ 0）坡的两端基本不动
        assert!((out[[5, 2]] - 0.3).abs() < 1e-3, "left plateau {}", out[[5, 2]]);
        assert!((out[[5, 29]] - 0.7).abs() < 1e-3, "right plateau {}", out[[5, 29]]);
        // 原坡在 x=15 为 0.45、x=16 为 0.5，细化后应明显分开
        assert!(out[[5, 15]] < 0.44, "x=15 should drop, got {}", out[[5, 15]]);
        assert!(out[[5, 16]] > 0.51, "x=16 should rise, got {}", out[[5, 16]]);
    }

    #[test]
    #[ignore = "需要 VISIHUE_MINI_ONNX 指向真实的 visihue-mini onnx 文件（VISIHUE_TEST_IMAGE / VISIHUE_TEST_OUT 可选）"]
    fn real_model_end_to_end() {
        let path = std::env::var("VISIHUE_MINI_ONNX").expect("VISIHUE_MINI_ONNX");
        let image_path = std::env::var("VISIHUE_TEST_IMAGE").expect("VISIHUE_TEST_IMAGE");
        let out_dir = std::env::var("VISIHUE_TEST_OUT").ok();

        let mut model = visihue(VisihueVariant::Fp32);
        model.init(PathBuf::from(&path)).expect("模型初始化失败");
        assert!(model.is_loaded());
        assert_eq!(model.input_size(), 1024, "输入边长应从 session 读出");

        let img = image::open(&image_path).expect("打开测试图片失败");
        let (w, h) = (img.width(), img.height());
        for (refine, tag) in [(false, "norefine"), (true, "refine")] {
            let started = std::time::Instant::now();
            let alpha = model
                .infer(img.clone(), serde_json::json!({ "refine_edges": refine }))
                .expect("推理失败");
            eprintln!("[{}] {}x{} 耗时 {:?}", tag, w, h, started.elapsed());
            assert_eq!(alpha.shape(), &[h as usize, w as usize, 1]);

            if let Some(dir) = &out_dir {
                std::fs::create_dir_all(dir).expect("创建输出目录失败");
                let gray = image::GrayImage::from_raw(w, h, alpha.iter().copied().collect())
                    .expect("alpha 平面尺寸不匹配");
                gray.save(format!("{}/rust_{}.png", dir, tag)).expect("保存 alpha 失败");
            }
        }
    }
}
