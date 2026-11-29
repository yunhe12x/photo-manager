# Photo Manager

基于 Rust 的本地照片筛选工具。每个目录是一份独立的拍摄计划。应用读取 EXIF 拍摄时间和相机参数，结合像素特征寻找同场景照片，并支持用本地 ONNX 模型补充视觉特征。原文件始终以只读方式打开。

## 打开拍摄目录

用 Rust 1.89 或更新版构建。基本扫描和审阅可以离线运行。

```sh
cargo build --release --locked
```

Windows PowerShell 示例，把拍摄计划记录和缓存放在本机。

```powershell
$shoot = '\\nas\share\photos\incoming'
.\target\release\photo-manager.exe review $shoot --state-dir .\.local\incoming
```

macOS 和 Linux 可传入已挂载的 SMB 共享路径。

```sh
./target/release/photo-manager review /mnt/photos/incoming --state-dir .local/incoming
```

`review` 首次运行会扫描目录并打开本地浏览器，之后会直接打开已有结果。加入 `--refresh` 可更新目录内容，加入 `--recursive` 会把子目录纳入同一计划。独立运行 `scan` 可以预建目录索引。可用 `--threshold` 调节分组严格程度，数值越高越严格，默认 `0.82`。`--window-seconds` 控制拍摄间隔对分组的影响，默认 `180` 秒。`--jobs` 调节并行读取和解码线程数。

左侧查看同场景组和单张照片。队列按拍摄顺序筛选，栈按逆拍摄顺序筛选。保留或淘汰后，原位置沿当前方向补入下一张尚未显示的待筛照片。待筛照片不足时缩减对比张数。点击已筛缩略图进入单张复查，可用 `0` 撤回决定。

待筛区可切换双图、四图或六图，画面和缩略图以相同编号对应。点击其他待筛缩略图可替换当前对比位，也可以用「设为左侧」调整位置。

「场景排位」把尚未淘汰的照片逐张插入顺序。每轮按左键或右键选出更好的照片，通过二分比较确定插入位置。完成后，缩略图按第 1 名到最后一名排列。每轮实时保存，`0` 可撤销最近一轮。排位独立于保留和淘汰决定。

「放大镜」（`M`）支持 2×、3× 和 5×。将鼠标移到任一照片上，其余画面会同时放大对应比例位置。选择「原图」可用原始像素查看细节，选择「100%」后拖动一张图会同步平移。方向键切换照片或场景，`1` 保留，`2` 淘汰，`0` 撤回。筛选决定保存到记录文件。JPEG、PNG 和 WebP 提供原图查看，TIFF 提供方向校正后的预览。

## 神经网络加速

提供与运行平台匹配的 ONNX Runtime 1.22 或更新版，以及本地 ONNX 图像特征模型。模型接受 ImageNet 通道归一化的 RGB `float32 [N,3,224,224]`，输出 `float32 [N,D]` 或 `[N,D,1,1]`。可以用 `--embedding-output` 指定图中的特征输出。模型权重应内嵌在 ONNX 文件内。

可以使用 ONNX Model Zoo 的 MobileNetV2。下面的辅助脚本需要 Node.js，校验上游模型的 SHA‑256 后提取分类层之前的 1,280 维池化输出。上游模型为 Apache 2.0。 [上游模型和许可](https://github.com/onnx/models/blob/main/validated/vision/classification/mobilenet/README.md)

```sh
curl -fL -o mobilenetv2-12.onnx https://media.githubusercontent.com/media/onnx/models/main/validated/vision/classification/mobilenet/model/mobilenetv2-12.onnx
node scripts/prepare-model.mjs mobilenetv2-12.onnx mobilenetv2-features.onnx
```

| 平台 | `--backend` | 运行库 |
| --- | --- | --- |
| Windows | `directml` | DirectML 版的 `onnxruntime.dll` 和配套 DLL |
| macOS | `coreml` | 启用 Core ML 的运行库，可用 Apple GPU 或 Neural Engine |
| Windows / Linux | `cuda` | CUDA 版 ONNX Runtime 和匹配的 NVIDIA 依赖 |
| Windows / Linux | `openvino` / `openvino-npu` | 支持目标 Intel GPU / NPU 的 OpenVINO 运行库 |
| Linux | `migraphx` | 带 MIGraphX 的 AMD 运行库 |
| 各平台 | `cpu` | CPU 版 ONNX Runtime |

`auto` 会尝试平台支持的硬件后端，再尝试 ONNX CPU。显式指定后端时，模型加载或探测失败会返回错误。可用 `--device-id` 选择 DirectML、CUDA 或 MIGraphX 的设备序号。加速依赖运行库实际编译的执行提供程序和驱动。 [ONNX Runtime 官方平台说明](https://onnxruntime.ai/docs/execution-providers/)

Windows 可从 Microsoft 的 NuGet 包中提取对应架构的 `runtimes/<架构>/native/onnxruntime.dll` 与 `onnxruntime_providers_shared.dll`，再把 `Microsoft.AI.DirectML` 包中对应架构的 `DirectML.dll` 放在同一目录。 [Microsoft.ML.OnnxRuntime.DirectML](https://www.nuget.org/packages/Microsoft.ML.OnnxRuntime.DirectML/1.22.0) · [Microsoft.AI.DirectML](https://www.nuget.org/packages/Microsoft.AI.DirectML/1.15.4)

```powershell
.\target\release\photo-manager.exe scan $shoot --state-dir .\.local\incoming `
  --model .\mobilenetv2-features.onnx --runtime .\ort\onnxruntime.dll --backend directml
.\target\release\photo-manager.exe review $shoot --state-dir .\.local\incoming
```

也可通过 `PHOTO_MANAGER_MODEL` 和 `ORT_DYLIB_PATH` 指定默认模型和运行库。无模型时使用感知哈希、亮度布局、色彩和拍摄时间做本地聚类。`cargo build --release --locked --no-default-features` 可构建仅含视觉特征的版本。

## 记录和导出

默认记录位于拍摄目录下的 `.photo-manager`，也可以用 `--state-dir` 放到本机磁盘。JSON 为 UTF‑8，路径统一使用 `/` 连接相对路径段。导出文件适合脚本、表格和其他管理工具读取。

| 文件 | 内容 |
| --- | --- |
| `catalog.json` | `schema_version`、拍摄计划名、照片内容 BLAKE3、尺寸与元数据、分组、参考图、推荐图和扫描问题。`similarity_to_reference` 为 `0..1` 的综合分。 |
| `review.json` | `schema_version`、按相对路径索引的 `decisions`，以及按场景索引的可选 `rankings`。排位保存每次比较的胜负、双方路径和内容指纹。 |
| `cache/` | 可重建的预览和特征。复制或备份计划时，保留两份 JSON 即可保留分组与筛选记录。 |

决定值为 `keep`、`reject`、`pending`。重扫后，相对路径和内容指纹均一致的照片会带回原决定。拍摄时间优先用 EXIF，其次尝试文件名时间，最后显示文件修改时间。EXIF 中没有时区的时间保留相机记录的本地时间。接近的可信拍摄时间只会放宽视觉匹配阈值，文件修改时间不参与匹配。

从审阅界面下载 CSV 或 JSON，也可以在终端指定筛选状态。命令行可直接从本机记录导出，适合共享目录离线时使用。CSV 路径带 `./` 前缀，列为 `path,decision,group_id,content_blake3,captured_at,scene_rank`。JSON 路径与目录记录一致。排位完成后，`scene_rank` 为场景内从 1 开始的唯一名次。

```powershell
.\target\release\photo-manager.exe export $shoot --state-dir .\.local\incoming `
  --decision keep --format csv --output .\selected.csv
```

## 性能和格式范围

扫描并行读取，JPEG 在解码阶段降采样。同一次读取生成位置校正后的像素特征、缩略图和比较预览。NN 特征使用有界批次提取。重扫按文件大小、修改时间、模型和后端复用缓存，`--rebuild` 可强制重新读取。候选分组使用时间邻域和感知哈希索引，每张照片都需要与组的固定参考图比较。

当前支持 JPEG、PNG、WebP 和 TIFF。RAW、HEIC 和相机专有格式待支持。分组是供人工对比的建议，清晰度和过曝提示仅用于组内排序。
