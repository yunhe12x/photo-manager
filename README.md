# Photo Manager 0.2.0

[项目主页 · 试用擂台排位](https://yunhe12x.github.io/projects/photo-manager/)

在本地浏览器管理电脑或 NAS 上的照片。原片留在原来的目录，索引、预览、星级和审阅记录可以全部放在本机。基础功能无需账号、外部模型或独立数据库服务。

## 安装与首次使用

| 系统 | 安装方式 |
| --- | --- |
| Windows 10 / 11 x64 | 运行 `windows-x64-setup.exe`，默认安装到当前用户的 `%LOCALAPPDATA%\Programs\PhotoManager`，从桌面或开始菜单启动。便携版解压后双击 `photo-manager.exe`。 |
| Debian / Ubuntu x64 | 在下载目录运行 `sudo apt install ./photo-manager_0.2.0_amd64.deb`，在应用菜单打开 Photo Manager，或运行 `photo-manager`。 |
| 其他 Linux x64 | 使用有 glibc 的系统。解压 `linux-x64.tar.gz`，进入目录执行 `./photo-manager`。需能打开浏览器，建议安装 xdg-utils。 |
| macOS 11+，Apple 芯片和 Intel | 解压 `macOS-universal.zip`，把 `Photo Manager.app` 拖到「应用程序」。命令行入口是 `/Applications/Photo Manager.app/Contents/MacOS/photo-manager`。 |

本地构建未做 Windows 发布者签名或 Apple Developer ID 签名和公证。系统可能显示验证提示，使用前请核对来源和 SHA-256。程序运行时只监听本机回环地址。桌面端需要保留后台进程，结束时点「退出」。只关闭浏览器标签不会关闭服务。

1. 先在文件管理器确认可以访问原片。Windows 直接填 UNC 路径，如 `\\nas\家庭共享\photos`。Mac 和 Linux 先挂载共享，再填本机目录，如 `/Volumes/家庭共享/photos` 或 `/mnt/family/photos`。
2. 点「打开图库」。首次扫描包括所有子目录，期间可以查看进度。以后打开会载入上次的索引。新增、移走或改名后点「打开 / 更新」再点「更新索引」。
3. 在「图库」按相机、日期、文件夹或文件名搜索。可筛选星级和审阅状态。默认每份内容显示一张，也可以显示所有路径或只看有副本的文件。点击星星评分，再点当前星级清除。相同内容共享星级。
4. 点缩略图进入场景。用 `1` 保留、`2` 淘汰、`0` 撤回。保留和淘汰是逐路径记录的标记，都不会删除照片。点「擂台排位」在同场景内分出名次。
5. 点「导出记录」。从图库进入时沿用搜索词、星级和副本条件，可另选保留状态和每组前几名。从场景页进入时范围是整份图库。

## 擂台如何减少比较

每轮用方向键选出较好的照片，`0` 撤销最近一轮。每次选择都保存，可退出后续排。算法假设同一场景内的偏好稳定且传递。已知 A 胜 B、B 胜 C，就能推断 A 胜 C，即使后来淘汰了 B。桌面图库与 `--local` 扫描将字节相同的副本合并为一个参赛项，旧拍摄计划保留逐路径排位。

采用 Ford–Johnson 归并插入排序。先配对比较，再递归排序并按 Jacobsthal 分块顺序插入另一半，每次只在有可能的位置里二分查找。界面显示已经确定的比较步骤和本轮上限，推导出的结果也会计入进度。

| 不同参赛照片 | 旧逐张二分最坏次数 | 新算法最坏次数 |
| --- | ---: | ---: |
| 5 | 8 | 7 |
| 8 | 17 | 16 |
| 10 | 25 | 22 |
| 16 | 49 | 46 |

对 0 至 8 张做了穷举测试，最坏比较数达到区分所有排列的信息下界。更大的组不保证每种规模全局最优。名次完成后，第一名为 100 分，最后一名为 0 分，中间按名次线性折算。单张照片没有相对分。相对分只在组内可比，不会改写手动星级。

## 去重与恢复

先备份原片并确认 NAS 连接稳定，操作期间避免其他程序同时改动文件。图库中的「管理重复文件」会列出**整个图库**的保留路径和副本路径。优先留标为保留的文件，然后是待定、淘汰，同级优先路径层级少的，再按路径排序。相似连拍、重新压缩、改过 EXIF 的照片不会仅因画面相似被清理。

点击「隔离清单中的副本」并确认后，程序重新读取并核对 BLAKE3 和文件大小，在原片根目录下的 `.photo-manager-quarantine` 保存副本和恢复记录。隔离仍占空间。可点「恢复全部隔离文件」，不会覆盖已有路径。中断后部分操作可能已经完成，请先更新索引，保留隔离区，逐项核对。不要手动移动隔离区或更改保留文件。默认扫描跳过隔离目录。

以下为 Windows PowerShell 示例，后续命令共用这两个变量。桌面端、CLI 和 Agent 需要使用相同的根目录写法和 `--local` 才会命中同一份记录。不要混用盘符和 UNC 路径。

```powershell
$pm = "$env:LOCALAPPDATA\Programs\PhotoManager\photo-manager.exe"
$photos = '\\nas\家庭共享\photos'
& $pm start $photos
```

退出桌面端后，可按需单独执行这些命令。

```powershell
# 预览报告，不移动文件
& $pm dedupe $photos --local
# 确认清单后隔离
& $pm dedupe $photos --local --action quarantine
# 需要撤回时执行
& $pm dedupe $photos --local --action restore
```

永久清理仅通过命令行开放。**核对备份、保留文件和隔离清单后**，需要释放空间时才单独执行下方命令。它会检查隔离区中每一份副本及对应的保留文件，遇到缺失或变化即停止。已经清理的副本无法用「恢复」找回。

```powershell
& $pm dedupe $photos --local --action purge --confirm-delete
```

## 记录、备份与导出

桌面模式对每个根目录单独建库。Windows 位于 `%LOCALAPPDATA%\PhotoManager\libraries`，macOS 位于 `~/Library/Application Support/PhotoManager/libraries`，Linux 位于 `$XDG_DATA_HOME/PhotoManager/libraries` 或 `~/.local/share/PhotoManager/libraries`。图库底部显示具体位置。多个电脑分别建库，记录不会自动同步。

| 文件 | 用途 |
| --- | --- |
| `library.sqlite3` | SQLite 数据库，`assets` 按内容存星级，`files` 存路径、拍摄时间、相机、尺寸、质量指标和组标识，`snapshot` 记录扫描版本。 |
| `catalog.json` | 扫描快照，含分组、参考图、指纹、EXIF 和错误。 |
| `review.json` | 首次审阅后生成，保存决定与擂台胜负。唯一内容改名后重新扫描可迁移决定。 |
| `cache/` | 预览、特征和来源记录，可重建。 |

关闭桌面端与 Agent 再备份整个记录目录。数据库和预览无法还原原片，原片需要另行备份。对已有的旧记录，首次打开或重扫会补建 SQLite。更换同名文件后，如果保留了旧大小和修改时间，请运行 `scan --rebuild` 强制重新读取。

```powershell
& $pm scan $photos --local --recursive --jobs 4
& $pm export $photos --local --decision keep --min-stars 4 --unique --format csv --output .\selected.csv
& $pm export $photos --local --top 1 --unique --format json --output .\winners.json
& $pm export $photos --local --q 2026-05 --format paths --output .\may.txt
& $pm copy $photos --local --decision keep --unique --output .\精选原片
```

`copy` 会按相对目录结构复制原片并校验内容。目标必须是图库之外尚不存在的新目录，父目录须存在。只需清单时用 `export`，共享目录离线也可用本地记录导出。CSV 路径以 `./` 开头，JSON 和 TXT 使用相对路径。`scene_rank`、`scene_score` 在未完成排位时留空。`--duplicates` 只选有副本的文件，`--unique` 在筛选后每份内容只输出一次。

## 接入 Agent

先完成扫描。将下面的配置合并到支持 MCP stdio 的客户端。把命令和目录改为实际路径，JSON 中反斜杠需要转义。使用 macOS 或 Linux 时可改为相应可执行文件和挂载目录。无需同时启动浏览器。

```json
{
  "mcpServers": {
    "photos": {
      "command": "C:\\Users\\YOUR_NAME\\AppData\\Local\\Programs\\PhotoManager\\photo-manager.exe",
      "args": ["mcp", "\\\\nas\\家庭共享\\photos", "--local"]
    }
  }
}
```

默认只读。需要 Agent 写入评分或筛选标记时，在 `args` 最后添加 `"--allow-write"`，然后重启该 MCP 服务。没有删除、隔离、复制原片或访问任意路径的工具。客户端与模型可以接收到查询结果和所请求的预览，家庭照片请只交给信任的客户端和模型。

| 工具 | 参数与结果 |
| --- | --- |
| `search_photos` | 可传 `q`、`min_stars`、`decision`、`unique`、`duplicates`、`top`、`offset`、`limit`。默认 30 条，最多 100 条，返回文件 ID、内容指纹、状态、星级、排名与画质指标。 |
| `get_preview` | 传 `id`，返回缓存的 JPEG 预览。 |
| `rate_photo` | 需写权限，传 `id`、`content_blake3` 和 `stars`，取值 0–5。 |
| `set_decision` | 需写权限，传 `id`、`content_blake3` 和 `decision`，取值 `keep`、`reject` 或 `pending`。 |

可以让 Agent「查找 2026 年 5 月的待定照片，每份内容只看一张。先查看预览，按清晰度、表情和构图列出建议星级，等我确认后再保存」。写操作会重新读取原片比对内容指纹。Agent 更新后刷新图库页面即可看到最新结果。


## 开发构建与旧版拍摄计划

用 Rust 1.89 或更新版构建。基本扫描和审阅可以离线运行。

```sh
cargo build --release --locked
```

不使用 --local 时，默认将记录放在原目录下的 .photo-manager，也可用 --state-dir 指定已有记录目录。以下为 PowerShell 示例。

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

## 性能和格式范围

扫描并行读取，JPEG 在解码阶段降采样。同一次读取生成位置校正后的像素特征、缩略图和比较预览。NN 特征使用有界批次提取。重扫按文件大小、修改时间、模型和后端复用缓存，`--rebuild` 可强制重新读取。候选分组使用时间邻域和感知哈希索引，每张照片都需要与组的固定参考图比较。

当前支持 JPEG、PNG、WebP 和 TIFF。RAW、HEIC 和相机专有格式待支持。分组是供人工对比的建议，清晰度和过曝提示仅用于组内排序。

## 生成发行包

使用 Python 3.11+ 和 Pillow。Windows 还需要 NSIS 3，`makensis.exe` 加入 PATH 或设置 `MAKENSIS`。在对应系统上构建，文件写入 `dist/`。使用 `cargo test --locked` 测试后再打包。

```sh
python -m pip install Pillow
cargo build --release --locked
# Windows x64
python scripts/package.py windows target/release/photo-manager.exe
# Linux x64
python scripts/package.py linux target/release/photo-manager
# macOS
rustup target add aarch64-apple-darwin x86_64-apple-darwin
cargo build --locked --release --target aarch64-apple-darwin
cargo build --locked --release --target x86_64-apple-darwin
python scripts/package.py macos target/aarch64-apple-darwin/release/photo-manager target/x86_64-apple-darwin/release/photo-manager
python scripts/package.py checksums
```

仓库的 `release.yml` 支持手动运行或推送 `v*` 标签触发，在三种原生环境中分别测试并生成带 SHA-256 的 Actions 制品。公开发布及发布者签名需要另行完成。
