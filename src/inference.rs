use std::path::PathBuf;

use clap::ValueEnum;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
pub enum Backend {
    #[default]
    Auto,
    Cpu,
    #[value(name = "directml")]
    DirectMl,
    Cuda,
    #[value(name = "coreml")]
    CoreMl,
    Openvino,
    OpenvinoNpu,
    Migraphx,
}

#[cfg_attr(not(feature = "onnx"), allow(dead_code))]
pub struct InferenceConfig {
    pub model: PathBuf,
    pub runtime: Option<PathBuf>,
    pub output: Option<String>,
    pub backend: Backend,
    pub device_id: i32,
}

#[cfg(feature = "onnx")]
pub use onnx::Engine;

#[cfg(feature = "onnx")]
mod onnx {
    use std::ffi::CStr;
    use std::fs;
    use std::path::{Path, PathBuf};

    use anyhow::{Context, Result, bail, ensure};
    use ort::execution_providers::{
        CUDAExecutionProvider, CoreMLExecutionProvider, DirectMLExecutionProvider,
        ExecutionProviderDispatch, MIGraphXExecutionProvider, OpenVINOExecutionProvider,
    };
    use ort::session::Session;
    use ort::session::builder::GraphOptimizationLevel;
    use ort::tensor::TensorElementType;
    use ort::value::Tensor;

    use super::{Backend, InferenceConfig};
    use crate::catalog::ModelInfo;

    const INPUT_ELEMENTS: usize = 3 * 224 * 224;
    const DYNAMIC_BATCH: usize = 8;

    pub struct Engine {
        pub info: ModelInfo,
        pub batch_size: usize,
        pub embedding_size: usize,
        session: Session,
    }

    impl Engine {
        pub fn new(config: &InferenceConfig) -> Result<Self> {
            let model = fs::read(&config.model)
                .with_context(|| format!("opening ONNX model {}", config.model.display()))?;
            let digest = blake3::hash(&model).to_hex().to_string();
            let runtime = runtime_path(config.runtime.as_deref())?;
            let (_library, version) = check_runtime(&runtime)?;
            let path = runtime
                .to_str()
                .context("ONNX runtime path must be UTF-8")?;
            ort::init_from(path)
                .commit()
                .context("initializing ONNX Runtime")?;

            let mut failures = Vec::new();
            for backend in backends(config.backend) {
                match Self::start(config, &model, &digest, &version, backend) {
                    Ok(engine) => {
                        if backend == Backend::Cpu && !failures.is_empty() {
                            eprintln!(
                                "Hardware inference unavailable, using ONNX CPU ({}).",
                                failures.join("; ")
                            );
                        }
                        return Ok(engine);
                    }
                    Err(error) => failures.push(format!("{}: {error:#}", name(backend))),
                }
            }
            bail!(
                "could not initialize ONNX inference: {}",
                failures.join("; ")
            )
        }

        fn start(
            config: &InferenceConfig,
            model: &[u8],
            digest: &str,
            version: &str,
            backend: Backend,
        ) -> Result<Self> {
            let threads =
                std::thread::available_parallelism().map_or(1, |value| value.get().min(4));
            let mut builder = Session::builder()?
                .with_optimization_level(GraphOptimizationLevel::Level3)?
                .with_intra_threads(threads)?;
            if backend == Backend::DirectMl {
                builder = builder
                    .with_memory_pattern(false)?
                    .with_parallel_execution(false)?
                    .with_dimension_override("batch_size", DYNAMIC_BATCH as i64)?;
            }
            if let Some(provider) = provider(backend, config.device_id) {
                builder = builder.with_execution_providers([provider.error_on_failure()])?;
            }
            let session = builder
                .commit_from_memory(model)
                .context("loading model graph")?;
            ensure!(session.inputs.len() == 1, "expected one image input");
            let input = &session.inputs[0].input_type;
            let shape = input
                .tensor_shape()
                .context("model input must be an image tensor")?;
            ensure!(
                input.tensor_type() == Some(TensorElementType::Float32)
                    && shape.len() == 4
                    && shape[1..] == [3, 224, 224],
                "expected a float32 input with shape [N,3,224,224]"
            );
            let batch_size = match shape[0] {
                -1 => DYNAMIC_BATCH,
                size @ 1..=32 => size as usize,
                _ => bail!("expected a dynamic batch axis or a batch size from 1 to 32"),
            };
            let chosen = if let Some(output) = &config.output {
                session
                    .outputs
                    .iter()
                    .find(|candidate| &candidate.name == output)
            } else {
                ["embedding", "embeddings", "pooler_output"]
                    .iter()
                    .find_map(|name| {
                        session
                            .outputs
                            .iter()
                            .find(|candidate| &candidate.name == name)
                    })
                    .or_else(|| session.outputs.first())
            }
            .context("requested embedding output was not found in the model")?;
            ensure!(
                chosen.output_type.tensor_type() == Some(TensorElementType::Float32),
                "embedding output must be float32"
            );
            let info = ModelInfo {
                content_blake3: digest.to_owned(),
                output: chosen.name.clone(),
                backend: name(backend).to_owned(),
                runtime_version: version.to_owned(),
                device_id: matches!(
                    backend,
                    Backend::DirectMl | Backend::Cuda | Backend::Migraphx
                )
                .then_some(config.device_id),
            };
            let mut engine = Self {
                info,
                session,
                batch_size,
                embedding_size: 0,
            };
            let vectors = engine
                .run(&[vec![0.0; INPUT_ELEMENTS]])
                .context("testing inference on the selected backend")?;
            engine.embedding_size = vectors[0].len();
            Ok(engine)
        }

        pub fn run(&mut self, images: &[Vec<f32>]) -> Result<Vec<Vec<f32>>> {
            ensure!(
                !images.is_empty() && images.len() <= self.batch_size,
                "invalid inference batch size"
            );
            let mut data = Vec::with_capacity(self.batch_size * INPUT_ELEMENTS);
            for image in images {
                ensure!(
                    image.len() == INPUT_ELEMENTS,
                    "invalid preprocessed image size"
                );
                data.extend_from_slice(image);
            }
            data.resize(self.batch_size * INPUT_ELEMENTS, 0.0);
            let tensor = Tensor::from_array(([self.batch_size, 3, 224, 224], data))?;
            let outputs = self.session.run(ort::inputs![tensor])?;
            let (shape, values) = outputs
                .get(&self.info.output)
                .context("model returned no embedding output")?
                .try_extract_tensor::<f32>()?;
            ensure!(
                (shape.len() == 2 || (shape.len() == 4 && shape[2..] == [1, 1]))
                    && shape[0] == self.batch_size as i64
                    && (1..=8192).contains(&shape[1]),
                "expected an output of shape [N,D] or [N,D,1,1] (D from 1 to 8192)"
            );
            let dimensions = shape[1] as usize;
            ensure!(
                self.embedding_size == 0 || dimensions == self.embedding_size,
                "model embedding size changed between batches"
            );
            values
                .chunks_exact(dimensions)
                .take(images.len())
                .map(|vector| {
                    let norm = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
                    ensure!(norm.is_finite(), "non-finite values in model embedding");
                    let scale = if norm > f32::EPSILON {
                        norm.recip()
                    } else {
                        0.0
                    };
                    Ok(vector.iter().map(|value| value * scale).collect())
                })
                .collect()
        }
    }

    fn name(backend: Backend) -> &'static str {
        match backend {
            Backend::Auto => "auto",
            Backend::Cpu => "cpu",
            Backend::DirectMl => "directml",
            Backend::Cuda => "cuda",
            Backend::CoreMl => "coreml",
            Backend::Openvino => "openvino",
            Backend::OpenvinoNpu => "openvino-npu",
            Backend::Migraphx => "migraphx",
        }
    }

    fn backends(requested: Backend) -> Vec<Backend> {
        use Backend::*;
        if requested != Auto {
            return vec![requested];
        }
        if cfg!(target_os = "windows") {
            vec![DirectMl, Cuda, Openvino, Cpu]
        } else if cfg!(target_os = "macos") {
            vec![CoreMl, Cpu]
        } else {
            vec![Cuda, Openvino, Migraphx, Cpu]
        }
    }

    fn provider(backend: Backend, device: i32) -> Option<ExecutionProviderDispatch> {
        Some(match backend {
            Backend::DirectMl => DirectMLExecutionProvider::default()
                .with_device_id(device)
                .build(),
            Backend::Cuda => CUDAExecutionProvider::default()
                .with_device_id(device)
                .build(),
            Backend::CoreMl => CoreMLExecutionProvider::default().build(),
            Backend::Openvino => OpenVINOExecutionProvider::default()
                .with_device_type("GPU")
                .build(),
            Backend::OpenvinoNpu => OpenVINOExecutionProvider::default()
                .with_device_type("NPU")
                .build(),
            Backend::Migraphx => MIGraphXExecutionProvider::default()
                .with_device_id(device)
                .build(),
            Backend::Auto | Backend::Cpu => return None,
        })
    }

    fn runtime_path(explicit: Option<&Path>) -> Result<PathBuf> {
        let variable = std::env::var_os("ORT_DYLIB_PATH").map(PathBuf::from);
        if let Some(path) = explicit.or(variable.as_deref()) {
            return path
                .canonicalize()
                .with_context(|| format!("opening ONNX Runtime {}", path.display()));
        }
        let filename = if cfg!(target_os = "windows") {
            "onnxruntime.dll"
        } else if cfg!(target_os = "macos") {
            "libonnxruntime.dylib"
        } else {
            "libonnxruntime.so"
        };
        let adjacent = std::env::current_exe()?.with_file_name(filename);
        adjacent.canonicalize().with_context(|| format!(
            "provide --runtime or ORT_DYLIB_PATH pointing to ONNX Runtime ({} or newer); {} was not found",
            format_args!("1.{}", ort::MINOR_VERSION), adjacent.display()
        ))
    }

    fn check_runtime(path: &Path) -> Result<(libloading::Library, String)> {
        // Keep the native library loaded while ort initializes. On Windows resolve its companion DLLs beside it.
        #[cfg(windows)]
        let library: libloading::Library = unsafe {
            use libloading::os::windows::{
                LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, Library,
            };
            Library::load_with_flags(
                path,
                LOAD_LIBRARY_SEARCH_DEFAULT_DIRS | LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
            )
        }
        .with_context(|| format!("loading {} and its native dependencies", path.display()))?
        .into();
        #[cfg(not(windows))]
        let library = unsafe { libloading::Library::new(path) }
            .with_context(|| format!("loading {} and its native dependencies", path.display()))?;
        let version = unsafe {
            let get_base = library
                .get::<unsafe extern "system" fn() -> *const ort::sys::OrtApiBase>(
                    b"OrtGetApiBase\0",
                )?;
            let base = get_base()
                .as_ref()
                .context("ONNX Runtime returned no API")?;
            ensure!(
                !(base.GetApi)(ort::MINOR_VERSION).is_null(),
                "ONNX Runtime is incompatible, use version 1.{} or newer",
                ort::MINOR_VERSION
            );
            let version = (base.GetVersionString)();
            ensure!(!version.is_null(), "ONNX Runtime returned no version");
            CStr::from_ptr(version).to_string_lossy().into_owned()
        };
        Ok((library, version))
    }
}

#[cfg(not(feature = "onnx"))]
pub struct Engine {
    pub info: crate::catalog::ModelInfo,
    pub batch_size: usize,
    pub embedding_size: usize,
}

#[cfg(not(feature = "onnx"))]
impl Engine {
    pub fn new(_: &InferenceConfig) -> anyhow::Result<Self> {
        anyhow::bail!("ONNX inference requires the onnx Cargo feature")
    }

    pub fn run(&mut self, _: &[Vec<f32>]) -> anyhow::Result<Vec<Vec<f32>>> {
        anyhow::bail!("ONNX inference requires the onnx Cargo feature")
    }
}
