# LaterScreen

<div align="center">

[![CI](https://github.com/crazykun/LaterScreen/actions/workflows/ci.yml/badge.svg)](https://github.com/crazykun/LaterScreen/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/crazykun/LaterScreen)](https://github.com/crazykun/LaterScreen/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

**跨平台截图标注工具 · Rust 编写 · 单文件 ≤ 30MB · 无动态库依赖**

截图 · 标注 · 取色 · 二维码 · OCR · GIF/MP4 录屏 · 贴图 · 滚动截图

</div>

![主界面：框选 → 标注工具栏](docs/img/image.png)

<details>
<summary><b>更多界面截图</b>（历史面板 / 配置面板）</summary>

<div align="center">

| 历史面板 | 配置面板 |
|---|---|
| ![历史面板：最近截图/贴图/录屏的缩略图网格](docs/img/history.png) | ![配置面板：保存、外观、热键等分组设置](docs/img/setting.png) |

</div>

</details>

## ✨ 为什么选它

| 亮点 | 说明 |
|---|---|
| **一个文件，拷走即用** | 单文件发布，体积预算 ≤30MB；可选 OCR 模型独立下载，不捆绑进程序 |
| **三平台同体验** | Linux（X11 / **Wayland**，x64 / arm64 / armv7 / x86）、Windows 10+、macOS |
| **GUI + CLI 双形态** | 有完整标注界面，每个功能也能纯命令行调用，可写进脚本 |
| **不后台联网** | 托盘不主动联网；检查更新、显式下载 OCR 模型或所选引擎首次准备模型时才联网，OCR 图像不上传 |

## 🚀 快速上手

```bash
lscreen        # 托盘常驻（默认行为），之后按 F1 随时截图
lscreen gui    # 不常驻，直接框选 → 标注 → 复制/保存
```

## 🧰 功能一览

| 功能 | 说明 | 快捷键 |
|---|---|---|
| **截图标注** | 8 种工具：矩形 / 椭圆 / 箭头 / 画笔 / 自增标号 / 文本 / 马赛克 / 橡皮擦 | 拖动即画 |
| **元素再编辑** | 已画元素可拖拽、拉控制点，双击改文本 | — |
| **撤销重做** | 全量快照，图片本体不进栈 | `Ctrl+Z` / `Ctrl+Y` |
| **输出** | 复制到剪贴板 / 存 PNG | `Ctrl+C` / `Ctrl+S` |
| **双击交付** | 标注态下双击画布任意处（含选区外暗化区）即复制退出 | 双击左键 |
| **贴图** | Snipaste 式置顶悬浮，可多窗口并存 | `Ctrl+P` |
| **取色器** | 放大镜 + 取色历史（最近 8 色） | `Ctrl+R`/`H`/`K` 复制 RGB/HEX/CMYK |
| **二维码** | 识别屏幕上的码；工具栏也可生成并插入标注层 | — |
| **OCR** | 框选或 `-i` 读图，结果到 stdout | — |
| **录屏** | GIF / MP4(H.264)，可选麦克风与系统声 | `Ctrl+C` 停止 |
| **滚动截图** | 框选后自动滚动拼接长图（Wayland 除外） | — |
| **上传** | 交给自配命令，返回 URL 自动复制 | — |
| **历史面板** | 缩略图浮窗，管理最近的截图 / 贴图 / 录屏 | — |

<details>
<summary><b>标注细节</b>（文本背景色、二维码插入、取色历史）</summary>

- **文本可开背景色**：当前色圆角底 + 自动黑/白对比字色，解决浅色截图上白字读不清的问题。
- **工具栏可生成二维码**：输入文本插入标注层，随截图一起导出，可拖动、四角等比缩放。
- **取色历史**：放大镜旁保留最近 8 个色块，点击选用，再按 `Ctrl+R/H/K` 以其它格式复制。

</details>

<details>
<summary><b>贴图细节</b>（置顶悬浮窗口的操作）</summary>

多窗口并存，互不干扰：

| 操作 | 方式 |
|---|---|
| 缩放 | 滚轮，或键盘 `+` / `-` / `0`（工具条百分比重置 100%） |
| 不透明度 | `Shift+滚轮`，范围 20–100% |
| 旋转 / 翻转 | `R` 旋转 90°、`H` 水平翻转、`V` 垂直翻转 |
| 像素网格 | 放大到 8x 以上自动叠加，仅作参照，不进复制/保存的位图 |
| 点击穿透 | 点击穿到下层窗口，`Esc` 或托盘菜单「贴图 → 关闭穿透」恢复 |

</details>

<details>
<summary><b>托盘与历史面板</b></summary>

托盘菜单含**截图 / 取色 / 贴图 ▸ / 录屏 / 滚动截图 / 延时截图 / 历史 / 配置**。
除「配置」外七个动作都能各绑全局热键，**默认只有 F1 截图**，其余留空避免和桌面环境抢键。

「历史」是缩略图浮窗：

- 点击缩略图复制，录屏条目用默认播放器播放
- 右键可贴图 / 打开所在目录 / 删除
- 顶栏显示条数与占用体积，可一键清空
- 同一时刻只开一个面板；面板在后台时再按热键会把它唤回前台

</details>

## 💻 命令行

每个 GUI 功能都有无界面对等物，完整选项见 `lscreen <子命令> --help`：

```bash
lscreen shot   -o out.png                        # 无界面截图（--region X,Y,W,H 定点）
lscreen gui    --delay 3                         # 延时 3 秒截图（shot 同支持）
lscreen record --select --fps 10                 # 框选录 GIF（--mp4 出 MP4/H.264）
lscreen record --mp4 --audio system              # MP4 + 音轨：mic/system/both/off
lscreen scroll                                   # 滚动长截图
lscreen ocr    --region 0,0,800,600              # OCR（-i 指定图片，--lang 选语言）
lscreen qr     -i photo.png                      # 识别二维码
lscreen qr-gen "https://example.com" -o qr.png   # 生成二维码（--ecc L/M/Q/H）
lscreen pick                                     # 屏幕取色器
lscreen pin    -i img.png                        # 把图片钉到屏幕上
lscreen upload img.png                           # 上传并把 URL 复制到剪贴板
lscreen history                                  # 历史面板
lscreen config                                   # 配置面板
```

> `--region X,Y,W,H` 是**物理像素**坐标，多显示器时基于虚拟桌面原点。
>
> `upload` 需先在配置里启用上传命令，未配置时界面上不显示上传按钮；内置图床见下方「上传：内置图床 / 外部命令 hook」。

## 📦 安装

**macOS 推荐 Homebrew：**

```bash
brew install --cask crazykun/ailater/lscreen
```

其余从 [Releases](https://github.com/crazykun/LaterScreen/releases) 取：

| 平台 | 格式 | 安装方式 |
|---|---|---|
| Debian / Ubuntu / Deepin | `.deb` | `sudo apt install ./lscreen_*.deb` |
| Fedora / RHEL / openSUSE | `.rpm` | `sudo rpm -i lscreen-*.rpm` |
| 任意 Linux | `.AppImage` / `.tar.gz` | 下载即用，免安装 |
| Windows 10+ | `-setup.exe` / `.zip` | 安装器 per-user 免 UAC，zip 解压即用（不支持 Win7/8） |
| macOS | `.dmg` | 拖入 Applications（未签名，首次右键 → 打开） |

> **macOS 权限提示**：自 v0.15.0 起产物以自签名证书做密封签名（无 Apple 开发者账号、未公证），TCC 授权绑定证书身份——**升级后不再需要重新授权**「屏幕录制 / 麦克风」。仅两类一次性行为：① 首次安装（或从 v0.14.3 及更早升级，签名身份变更）需授权一次：完全退出 lscreen → 重启触发截图 → 系统弹窗允许；裸 F 键热键在 系统设置 ▸ 隐私与安全性 ▸ 辅助功能 添加 LaterScreen。② macOS 15+ 会对所有截屏应用周期性弹「继续允许」确认，属系统行为，点一次即可。若授权后仍反复弹窗且截图黑屏：系统设置删除旧条目 → 完全重启 lscreen → 重新授权。

<details>
<summary><b>从源码构建</b></summary>

需要 Rust 工具链 + C/C++ 编译器，**无需任何开发库**：

```bash
git clone https://github.com/crazykun/LaterScreen && cd LaterScreen
cargo install --path crates/app
```

开发中：

```bash
cargo build --release                 # 产物 target/release/lscreen
cargo run --release --bin=lscreen     # 构建并运行（裸命令 = 托盘驻留）
cargo test --workspace                # 单元测试，无需显示器
```

</details>

## ⚙️ 配置

零配置可用，**不生成文件**。改配置用 `lscreen config` 打开面板，保存后运行中的托盘 1 秒内自动热加载。

面板可调：保存目录、文件名模板、窗口主题（自动 / 浅色 / 夜间）、默认工具与颜色、初始选区（最前窗口 / 上次选区 / 全屏 / 无）、录制格式与音频、录制点击高亮、历史条数、OCR 引擎，以及七个全局热键。

> 「上次选区」在显示器布局变化后会自动作废回退。自动主题由 egui 跟随操作系统配色。
> 面板底部「检查更新」是**手动**的：查询 GitHub 上有没有新版本，有则在顶部提示并可直达下载页。

配置文件位置：

| 系统 | 配置文件 | 历史缓存 |
|---|---|---|
| Linux | `~/.config/lscreen/config.toml` | `~/.cache/lscreen/history/` |
| Windows | `%APPDATA%\lscreen\config.toml` | `%LOCALAPPDATA%\lscreen\history\` |
| macOS | `~/Library/Application Support/lscreen/config.toml` | `~/Library/Caches/lscreen/history/` |

历史副本刻意放**缓存目录**而非配置目录：它是可随时删掉的派生数据，直接删整个目录即可，不影响配置。

### 本地中文 OCR（可选）

打开 `lscreen config` → **OCR** →「下载 PP-OCR 模型」。约 **15.6MB** 的检测模型、识别模型与字典下载并校验后，**自动模式优先使用**，不需要 Python、Ollama、GPU 或系统 tesseract；识别在本机完成，不上传图片。

```toml
[ocr]
engine = "auto"  # auto / ppocr / ocrs；Linux 另可选 tesseract，Win/mac 可选 system
```

- 默认 `auto` 不下载 PP-OCR 模型；模型缺失时继续使用原来的系统 OCR / tesseract / ocrs 链路。ocrs 仅支持拉丁文字，原有首次使用下载行为不变。
- 显式选择 `ppocr` 并保存后，首次识别允许自动下载；也可先点下载按钮查看进度。下载与切换引擎分别生效，切换需要保存配置。
- 缓存优先使用绝对路径 `XDG_CACHE_HOME/lscreen/ppocr/v1/`，否则为 `~/.cache/lscreen/ppocr/v1/`（Windows 用 HOME 或 USERPROFILE）。损坏或不完整时可在设置中「校验 / 修复」，不会把错误静默换成另一个引擎的结果。
- 有效的显式 `LSCREEN_OCR_ENGINE=ppocr|paddle|ocrs|tesseract|system` 优先于配置；空值、`auto`、未知值或不支持的平台选项不覆盖配置。
- 面向正立屏幕印刷体；旋转文字、复杂版式、过长整页和很小的字建议分区识别。超长文本行明确提示分段，不静默截断。

模型来源、许可和离线安装见 [OCR_MODELS.md](docs/OCR_MODELS.md)，验证步骤见 [VERIFY.md](docs/VERIFY.md#本地-pp-ocrm19三平台)。

### 上传：内置图床 / 外部命令 hook

两条并列路径，产物都是「拿到图片 URL → 自动复制到剪贴板 → 记入历史」，协议不同、可只用其一：

**① 内置图床**（设置面板「图床」页配置；覆盖层/贴图工具栏出现上传图标）

```toml
[image_host]
show_button = true          # 工具栏显示上传图标（默认关）
provider = "smms"           # smms = sm.ms；custom = 自定义图床
token = "xxxx"              # sm.ms 的 API Token（本地明文，仅自己可见）
```

`custom` 可对接任意兼容 multipart 的图床：填上传 URL、文件字段名、认证头（`{token}` 占位）、返回体里 URL 的 JSON 路径（如 `data.url`）。

点上传图标 → **转贴图**（贴图常驻、可先核对内容）→ 点贴图工具栏的上传图标 → 弹确认框 → 确认才外发。截图可能含敏感内容，故每次外发都要显式确认；只走 https，token 不进日志/历史/URL。

**② 外部命令 hook**（配好 `[upload]` 后把产物交给任意外部命令：uPic / PicGo / sup / 自写脚本都行）

```toml
[upload]
command = ["/usr/local/bin/uploader", "--token", "xxx"]
```

约定只有三条：**产物路径经 stdin 传入**（不经 shell、不进 argv，无注入面）、**stdout 第一个非空行视为 URL**（自动复制并记入历史）、**非零退出把 stderr 提示给用户**。命令挂死 30 秒自动终止。

两条路径的差别只在「怎么把图片送出去」：hook 传**路径**给外部命令，内置图床直接发 **PNG 字节**（手写 multipart，不引入任何图床 SDK，保持单文件、无动态库）。

## 🪟 Wayland 支持

日常截图标注的主力功能在 Wayland 下开箱即用（KDE / GNOME / niri / sway 等主流合成器真机验证）：

| 能力 | 状态 |
|---|---|
| 截图 / 标注 / 取色 / 贴图 / 历史 | ✅ 交互式框选优先合成器原生 portal（KDE / GNOME），niri / sway 等无交互 portal 的合成器自动退 `grim`+`slurp`（需安装） |
| 剪贴板 | ✅ 双侧写入（X11 与 Wayland 应用都能粘出内容，需 `wl-clipboard`） |
| 全局热键 | ⚠️ 需合成器实现 GlobalShortcuts（KDE / GNOME 支持）；无实现时降级为托盘菜单，可用桌面快捷方式绑 `lscreen gui` 代偿 |
| 录屏 / 滚动截图 / 区域录制 | ❌ 仍需 X11 会话（启动时明确提示，不会静默失败） |

> 标注窗与贴图窗在 Wayland 下使用自绘标题栏与合成器交互式拖动，跟随浅色 / 夜间主题。

## 🖥️ 运行环境

| 平台 | 说明 |
|---|---|
| **Linux** | X11 全功能；Wayland 支持范围见上节。OCR 自动优先已下载的 PP-OCR，否则使用系统 tesseract（中文需 `tesseract-ocr-chi-sim`），并以内置纯 Rust ocrs 兜底（仅拉丁字母，首次自动下载模型）。录屏音频（仅 MP4）运行时调系统工具：需 `ffmpeg` 与 `arecord` 或 `parec` 之一，缺失时**录制开始前**就报错，不会录完才发现没声音 |
| **Windows 10+** | 走系统 API，无外部依赖。OCR 自动优先已下载的 PP-OCR，否则用 WinRT 系统引擎，支持中文。录屏音频走 WASAPI 采集 + Media Foundation AAC，麦克风 / 系统声 / 混合均可 |
| **macOS** | 走系统 API，无外部依赖。OCR 自动优先已下载的 PP-OCR，否则用 Vision，支持中文。录屏音频走 CoreAudio（麦克风）+ ScreenCaptureKit（系统声，需 macOS 13+ 与「屏幕录制」权限）+ AudioToolbox AAC；因引入 ScreenCaptureKit，产物最低系统要求 macOS 12.3 |

## 🚢 打包发布

一键打包脚本 `scripts/package.sh`，产物统一进 `dist/`（含 SHA256SUMS）：

```bash
./scripts/package.sh                            # 打包本机具备工具链的全部默认目标
./scripts/package.sh --list                     # 查看默认目标集与本机可用性
./scripts/package.sh x86_64-unknown-linux-gnu   # 指定目标
```

交叉编译需装对应 gcc / g++（openh264 是 C++ 源）；rpm 需 `apt install rpm`；AppImage 需 [appimagetool](https://github.com/AppImage/appimagetool)。全平台出包（含 macOS、Windows MSVC）走 GitHub Actions：`git tag v0.14.0 && git push origin v0.14.0`。

## 🏗️ 架构

```
crates/
  core/      图元模型、撤销栈、命中检测、tiny-skia 导出渲染、取色、二维码（无 UI 依赖）
  capture/   截屏平台层（Linux: x11rb 纯 Rust，Wayland 走 portal / slurp+grim；Win/mac: xcap 系统 API）
  app/       可执行文件：clap CLI + egui 覆盖层 + 托盘
  ocr/       OCR 引擎（系统引擎 + 内置 ocrs 兜底）
  record/    录屏编码（gifski / openh264；音频：Linux=arecord/parec+ffmpeg 子进程链，
             Win=WASAPI+Media Foundation，mac=CoreAudio+AudioToolbox，系统 API 直采）
  setup/     Windows 自绘安装器
```

交互期用 egui 实时绘制，导出用 tiny-skia 软渲染，两条路径共享同一份图元数据。设计细节与里程碑见 [docs/PLAN.md](docs/PLAN.md)。

## 📄 License

[MIT](LICENSE)
