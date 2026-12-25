//! lscreen: 跨平台截图标注工具。
//!
//! 默认行为：无参数启动 = 静默驻留后台的托盘进程（截图等动作由全局热键
//! 或托盘菜单按需唤起，子进程用完即退）。`lscreen gui` 直接进交互截图；
//! 其余子命令单次调用即起即退。

// Windows 用 GUI 子系统：双击/快捷方式/托盘 spawn 子进程都不再弹控制台黑框。
// CLI 场景由 main() 里的 attach_parent_console 兜底。
#![cfg_attr(windows, windows_subsystem = "windows")]

mod click_hl;
mod config;
mod countdown;
mod drag;
mod export;
mod font;
mod history;
mod image_host;
// mac 裸 F1–F12 热键拦截兜底层（CGEventTap + 辅助功能权限），仅 mac 编译
mod instance;
#[cfg(target_os = "macos")]
mod mac_fnkey_tap;
mod ocr_models;
mod pin;
mod record_ui;
mod selcache;
mod settings_ui;
mod theme;
mod tray;
mod ui;
mod update;
mod upload;

use clap::{Parser, Subcommand};
use std::path::PathBuf;
use ui::SharedRegion;

/// 启动性能采样（LSCREEN_TRACE=1 时输出到 stderr）：记录关键阶段单调时钟，
/// 真机定位「热键到覆盖层可见」延迟用；平时零开销（一层 env 判断）。
pub(crate) fn trace_stage(name: &str, since: std::time::Instant) {
    if std::env::var_os("LSCREEN_TRACE").is_some() {
        eprintln!("[trace] {name}: {} ms", since.elapsed().as_millis());
    }
}

/// 让任务栏/启动器把本窗口关联到 lscreen.desktop（决定显示的图标）。
///
/// 根因：egui 的 `with_app_id` 只在 Wayland 生效；X11 下 winit 不设 WM_CLASS，
/// 回落为窗口标题或 argv[0]，任务栏匹配不到 .desktop 文件就用了别的图标
/// （实测显示成了启动来源的 VS Code 图标）。这里从原始窗口句柄取出 X11
/// window id，显式把 WM_CLASS 设为 "lscreen"，与 .desktop 的 StartupWMClass 对齐。
#[cfg(target_os = "linux")]
pub(crate) fn apply_window_class(cc: &eframe::CreationContext<'_>) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    if let Ok(handle) = cc.window_handle() {
        if let RawWindowHandle::Xlib(h) = handle.as_raw() {
            let wid = h.window as u32;
            // 失败不致命：图标归属只是体验问题，不影响功能
            let _ = lscreen_capture::set_window_class(wid, "lscreen");
            // _NET_WM_ICON 直接给任务栏/alt-tab 图标，不依赖 .desktop 缓存
            if let Some(icon) = tray::window_icon() {
                let _ = lscreen_capture::set_window_icon(
                    wid,
                    icon.as_raw(),
                    icon.width(),
                    icon.height(),
                );
            }
        }
    }
}

/// 非 Linux：Windows 用 exe 资源图标，mac 子进程不占 Dock（见 run_eframe），
/// 均无需窗口级处理。
#[cfg(not(target_os = "linux"))]
pub(crate) fn apply_window_class(_cc: &eframe::CreationContext<'_>) {}

/// 取出 eframe 窗口的 X11 window id（跨屏 fullscreen 用）。非 X11 返回 None。
#[cfg(target_os = "linux")]
pub(crate) fn x11_window_id(cc: &eframe::CreationContext<'_>) -> Option<u32> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = cc.window_handle().ok()?;
    match handle.as_raw() {
        RawWindowHandle::Xlib(h) => Some(h.window as u32),
        _ => None,
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn x11_window_id(_cc: &eframe::CreationContext<'_>) -> Option<u32> {
    None
}

/// 跨屏覆盖层（Linux X11）：把一个 fullscreen 窗口从单块屏扩展到全部显示器。
///
/// 根因：`with_fullscreen(true)` 只让 WM 把窗口贴到**一块**屏（winit 无跨屏
/// fullscreen API），去掉 fullscreen 改用手动 pos+size 又会被 WM 按工作区
/// 钳回单屏（实测 3840→1920×1008）。EWMH 的 `_NET_WM_FULLSCREEN_MONITORS`
/// 正是为此：给出 top/bottom/left/right 四个显示器编号，WM 让 fullscreen
/// 窗口铺满这些显示器围成的矩形。WM 不支持时无副作用，退回单屏 fullscreen。
///
/// **时序**：必须在窗口 map 且进入 fullscreen 之后发 ClientMessage，
/// CreationContext 阶段发会被 KWin 忽略——故由 SnipApp 在前几帧重发。
#[cfg(target_os = "linux")]
pub(crate) fn apply_fullscreen_span(window_id: u32) {
    // 失败不致命：设置不生效时退回单屏 fullscreen（老行为）
    let _ = lscreen_capture::set_fullscreen_span(window_id);
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn apply_fullscreen_span(_window_id: u32) {}

/// mac 覆盖层语义（建窗侧已去掉 with_fullscreen）：把已建好的无边界窗口
/// 设为「加入所有 Space + 全屏辅助 + 菜单栏之上」。CreationContext 阶段
/// 窗口已存在（与 Linux span 的时机一致）。原生 fullscreen 在 mac 会
/// 独占一个新 Space——入场必播横移切换动画（用户看到的「屏幕往右切了
/// 一屏」），覆盖层工具（Snipaste/Shottr 同类）都不走原生全屏
#[cfg(target_os = "macos")]
pub(crate) fn apply_overlay_behavior(cc: &eframe::CreationContext<'_>) {
    use raw_window_handle::HasWindowHandle;
    if let Ok(handle) = cc.window_handle() {
        if let Some(win) = lscreen_capture::NativeWindow::from_raw(handle.as_raw()) {
            let _ = win.set_overlay_behavior();
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn apply_overlay_behavior(_cc: &eframe::CreationContext<'_>) {}

#[derive(Parser)]
#[command(
    name = "lscreen",
    version,
    about = "LaterScreen - 跨平台截图标注工具（截图/标注/取色/OCR/录屏/贴图/托盘）"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// 常驻托盘（默认行为）：后台常驻，热键/菜单随时唤起各功能
    Tray {
        /// 前台运行（调试/自启动用；默认分离到后台，终端立即返回）
        #[arg(long)]
        foreground: bool,
    },
    /// 交互式截图（立即打开截图覆盖层）
    Gui {
        /// 延时秒数（0.1-60）：先弹倒计时窗，到点再截图
        #[arg(long)]
        delay: Option<f64>,
    },
    /// 屏幕取色器：放大镜取景，单击复制 HEX，Ctrl+R/H/K 复制 RGB/HEX/CMYK
    Pick,
    /// 识别二维码：从屏幕区域或图片文件
    Qr {
        /// 识别区域，格式 X,Y,W,H（物理像素）；缺省为整个主屏
        #[arg(long, value_name = "X,Y,W,H", allow_hyphen_values = true)]
        region: Option<String>,
        /// 从图片文件识别（PNG/JPEG），指定时忽略 --region
        #[arg(short, long)]
        input: Option<PathBuf>,
    },
    /// 生成二维码图片（PNG）：把文本/URL 编成码保存或打印路径
    QrGen {
        /// 二维码内容（URL/文本）
        text: String,
        /// 纠错级别 L/M/Q/H（L 7% / M 15% / Q 25% / H 30%，缺省 M）
        #[arg(long, default_value = "M")]
        ecc: String,
        /// 四周静区边距（模块数，识别推荐 ≥4，缺省 4）
        #[arg(long, default_value_t = 4)]
        margin: u32,
        /// 每模块像素，即码点大小（缺省 8）
        #[arg(long, default_value_t = 8)]
        scale: u32,
        /// 输出文件路径（PNG）；缺省输出到保存目录（时间戳命名）
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// 文字识别（OCR）：从屏幕区域或图片文件，结果输出到 stdout
    Ocr {
        /// 识别区域，格式 X,Y,W,H（物理像素）；缺省为整个主屏
        #[arg(long, value_name = "X,Y,W,H", allow_hyphen_values = true)]
        region: Option<String>,
        /// 从图片文件识别（PNG/JPEG），指定时忽略 --region
        #[arg(short, long)]
        input: Option<PathBuf>,
        /// 识别语言（可多次指定），如 --lang chi_sim --lang eng
        #[arg(long = "lang")]
        languages: Vec<String>,
    },
    /// 录制屏幕为 GIF/MP4（Ctrl+C 或时长到达后停止）
    Record {
        /// 录制区域，格式 X,Y,W,H（物理像素）；缺省为整个主屏
        #[arg(long, value_name = "X,Y,W,H", allow_hyphen_values = true)]
        region: Option<String>,
        /// 先交互框选录制区域（框完立即开始录制）
        #[arg(long)]
        select: bool,
        /// 编码为 MP4/H.264（缺省 GIF；三平台均可用，见 PLAN M4）
        #[arg(long)]
        mp4: bool,
        /// 最长录制时长（秒）
        #[arg(long, default_value_t = 30.0)]
        duration: f32,
        /// 帧率 1-30
        #[arg(long, default_value_t = 10)]
        fps: u32,
        /// 编码质量 1-100（GIF，缺省 90）；MP4 为目标码率 kbps 200-50000（缺省 4000）
        #[arg(long)]
        quality: Option<u64>,
        /// 录制音频（仅 MP4 生效；mac 系统声需 macOS 13+）：mic | system | both | off；缺省读配置
        #[arg(long, value_name = "mic|system|both|off")]
        audio: Option<String>,
        /// 输出文件路径（.gif/.mp4）；缺省输出到 ~/Pictures
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// 贴图：把图片钉在屏幕上置顶悬浮（独立进程，支持多个并存）
    #[command(hide = true)]
    Warmup,
    Pin {
        /// 图片文件路径（PNG）；缺省从 stdin 读 PNG（覆盖层 spawn 时走此通道）
        #[arg(short, long)]
        input: Option<PathBuf>,
        /// 窗口左上角屏幕坐标（逻辑点），格式 X,Y
        #[arg(long, value_name = "X,Y", allow_hyphen_values = true)]
        pos: Option<String>,
        /// 屏幕缩放比（物理像素/逻辑点），用于换算窗口初始尺寸；缺省 1.0
        #[arg(long, default_value_t = 1.0, allow_hyphen_values = true)]
        scale: f32,
        /// OCR 识别全文的 UTF-8 文本文件：传入时右侧「识别结果」面板默认
        /// 展开并显示该文本（覆盖层 OCR 交付单进程链路；文件缺失/非 UTF-8
        /// 不崩，面板展开但显示错误文案）
        #[arg(long, value_name = "PATH")]
        ocr_text: Option<PathBuf>,
        /// 来自覆盖层「上传到图床」按钮（M21）：启动后提示用户点贴图工具
        /// 栏的上传图标完成外发（贴图不自动上传，上传动作在贴图界面发起）
        #[arg(long)]
        upload_host: bool,
    },
    /// 滚动长截图：框选区域后自动滚动内容并拼接为长图（v0.8.0 起三平台；
    /// Wayland 除外）
    Scroll {
        /// 截取区域，格式 X,Y,W,H（物理像素）；缺省为交互框选
        #[arg(long, value_name = "X,Y,W,H", allow_hyphen_values = true)]
        region: Option<String>,
        /// 最大滚动步数（每步滚动一次滚轮）
        #[arg(long, default_value_t = 60)]
        steps: u32,
        /// 每步滚轮格数上限（实际按选区高度自适应，首步恒 1 格）。
        /// 一格在不同浏览器里位移不同（mac Edge 行单位实测 40px），
        /// 上限只是安全阀，实际格数由首次实测位移闭环校准
        #[arg(long, default_value_t = 8)]
        clicks: u32,
        /// 每步等待内容稳定的毫秒数
        #[arg(long, default_value_t = 200)]
        pause_ms: u64,
        /// 输出文件路径（PNG）；缺省 = 拼接后打开预览窗口（保存/复制/贴图）
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// 无界面截屏：立即截取并保存/复制
    Shot {
        /// 截取区域，格式 X,Y,W,H（物理像素）；缺省为整个主屏
        #[arg(long, value_name = "X,Y,W,H", allow_hyphen_values = true)]
        region: Option<String>,
        /// 截取当前最前（活跃）窗口
        #[arg(long, conflicts_with_all = ["region", "window_at"])]
        window: bool,
        /// 截取虚拟桌面坐标 (X,Y) 处最上面的窗口
        #[arg(
            long,
            value_name = "X,Y",
            allow_hyphen_values = true,
            conflicts_with = "region"
        )]
        window_at: Option<String>,
        /// 输出文件路径（PNG）；缺省输出到 ~/Pictures
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// 同时复制到剪贴板
        #[arg(short, long)]
        clipboard: bool,
        /// 延时秒数（0.1-60）：先弹倒计时窗，到点再截
        #[arg(long)]
        delay: Option<f64>,
    },
    /// 打开配置面板（保存后托盘进程自动热加载）
    Config,
    /// 打开截图历史面板（最近截图/贴图/录屏，缩略图网格）
    History,
    /// 上传文件：把路径经 stdin 交给配置的上传命令（config.toml [upload].command），
    /// stdout 第一个非空行作为 URL 打印并复制到剪贴板
    Upload {
        /// 要上传的文件（PNG/GIF/MP4 均可，路径类型不敏感）
        file: PathBuf,
    },
    /// 标注预览：把图片开进带完整工具栏的标注窗口（内部命令，滚动截图
    /// 拼接结果的预览走它，--help 不显示）
    #[command(hide = true)]
    Annotate {
        /// 图片文件路径（PNG）；缺省从 stdin 读 PNG
        #[arg(short, long)]
        input: Option<PathBuf>,
        /// 从贴图「编辑」接力：原贴图窗口位置（屏幕逻辑点，"x,y"）。与
        /// --from-pin-scale 同时给出时，OCR 成功交付「贴图+识别结果面板」
        /// 合体窗钉回原位，而不是开独立结果窗口
        #[arg(long)]
        from_pin_pos: Option<String>,
        /// 原贴图的屏幕缩放比（物理像素/逻辑点），同 --from-pin-pos
        #[arg(long)]
        from_pin_scale: Option<f32>,
    },
}

/// 是否附上了父控制台（从 cmd 启动）。决定致命错误走 stderr 还是弹窗。
#[cfg(windows)]
static HAS_CONSOLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(windows)]
fn win_message_box(msg: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
    let (text, title) = (wide(msg), wide("LaterScreen 启动失败"));
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// 致命错误上报。GUI 子系统下 stderr 没有接收方——双击启动失败的表现就是
/// 「转圈一下什么都没发生」，用户和开发者都无从下手（v0.5.1 的实际反馈）。
/// 有控制台（cmd 启动）时只走 stderr，保持 CLI 的管道与重定向语义；
/// 没有控制台时弹系统对话框，保证失败原因一定能被看到。
fn report_fatal(msg: &str) {
    eprintln!("{msg}");
    #[cfg(windows)]
    if !HAS_CONSOLE.load(std::sync::atomic::Ordering::Relaxed) {
        win_message_box(msg);
    }
    // Linux：托盘拉起的 GUI 子进程 stderr 被重定向到 lscreen-tray.log，致命
    // 错误用户看不到，表现为「按 F1 什么都没发生」。补桌面通知，与 Windows
    // 无控制台时弹框同一语义。终端里手动跑 CLI 时 stderr 是 tty，不打扰。
    #[cfg(target_os = "linux")]
    // SAFETY: isatty 只接收整数 fd，无指针/内存操作
    if unsafe { libc::isatty(2) } == 0 {
        export::notify_error("LaterScreen", msg);
    }
}

/// 统一跑 eframe 窗口，把 GL 环境类失败翻译成用户可自救的提示。
///
/// eframe 的 `OpenGL` / `NoGlutinConfigs` / `Glutin` 三个变体都指向同一件事：
/// 这台机器没有可用的 OpenGL 上下文（虚拟机、精简系统、只装了显卡的
/// 「显示驱动」而无 OpenGL 部分）。原始文案是 `egui_glow requires opengl
/// 2.0+.`——对开发者够用，对用户等于没说，所以这里补上出路。
///
/// 不在此处静默回退到软件渲染：glutin 的 `prefer_hardware_accelerated`
/// 默认就是「不表态」，已经允许挑软件实现；走到这个错误说明连软件 GL 都
/// 没有，切 `HardwareAcceleration::Off` 也救不回来。
fn run_eframe(
    title: &str,
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))] mut options: eframe::NativeOptions,
    app: eframe::AppCreator<'static>,
) -> Result<(), String> {
    // mac：GUI 子进程一律 Accessory（菜单栏应用）形态——不占 Dock、不进
    // Cmd+Tab（用户反馈 2026-11-20：贴图/历史各挂一个 Dock 图标，要求全隐；
    // 此前 2026-11-18 只是覆盖层不挂图标、交互窗仍挂）。与托盘常驻进程
    // （tray::run_native）同机制：经 eframe 的 event_loop_builder 钩子在
    // 事件循环创建前声明，winit 会在 applicationDidFinishLaunching 时显式
    // setActivationPolicy(Accessory)。不能「提前裸设 + 不声明钩子」——winit
    // 对未显式声明 policy 的**非 bundle 进程**会在 didFinishLaunching 强制
    // 改回 Regular（cargo run 裸跑即中招）。窗口抢焦点不受形态影响：winit
    // 默认 activateIgnoringOtherApps=YES，Accessory 照样激活、文本输入正常。
    #[cfg(target_os = "macos")]
    {
        options.event_loop_builder = Some(Box::new(|builder| {
            use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
            builder.with_activation_policy(ActivationPolicy::Accessory);
        }));
    }
    eframe::run_native(title, options, app).map_err(|e| match e {
        eframe::Error::OpenGL(_)
        | eframe::Error::NoGlutinConfigs(..)
        | eframe::Error::Glutin(_) => {
            format!("{e}\n\n{GL_HINT}")
        }
        other => other.to_string(),
    })
}

/// GL 不可用时的自救指引。Windows 单列：这是实际反馈来源，且 ANGLE 那条
/// 路子只在 Windows 存在（Qt 同款做法，放同目录即可被 EGL 探测到）。
#[cfg(windows)]
const GL_HINT: &str = "这台电脑没有可用的 OpenGL 驱动，可任选一条解决：\n\
     1. 安装/更新显卡驱动（推荐，去显卡厂商官网，Windows 更新给的版本常缺 OpenGL）\n\
     2. 虚拟机里请在设置中开启 3D 加速并装好增强工具（VMware Tools / VBox Guest Additions）\n\
     3. 放一份软件渲染的 opengl32sw.dll 到 lscreen.exe 同目录（可从 Qt 发行包取得）";

#[cfg(not(windows))]
const GL_HINT: &str = "当前环境没有可用的 OpenGL 驱动：\n\
     - 桌面会话请确认已安装显卡驱动与 mesa（Debian 系：libgl1-mesa-dri）\n\
     - 远程/无显卡环境可用软件渲染兜底：LIBGL_ALWAYS_SOFTWARE=1 lscreen";

fn main() {
    // GUI 子系统下从终端启动时附回父控制台：--help/qr/ocr 输出与报错仍可见。
    // 双击/快捷方式启动没有父控制台，此时致命错误改走 report_fatal 的弹窗。
    // （已知取舍：cmd 不等待 GUI 进程，输出会与下一个提示符交错）
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
        let attached = AttachConsole(ATTACH_PARENT_PROCESS) != 0;
        HAS_CONSOLE.store(attached, std::sync::atomic::Ordering::Relaxed);
    }

    // panic = "abort" 下 panic 依然先跑 hook。没有它，启动期 panic（字体解析、
    // 窗口/GL 上下文创建等）在 GUI 子系统下是彻底静默的死亡。
    #[cfg(windows)]
    std::panic::set_hook(Box::new(|info| {
        report_fatal(&format!("内部错误：{info}"));
    }));

    // 剪贴板守护进程（内部机制，见 export::clipd_main）：在 clap 之前拦截，
    // 不出现在 --help 中
    #[cfg(target_os = "linux")]
    if std::env::args_os()
        .nth(1)
        .is_some_and(|a| a.as_os_str() == std::ffi::OsStr::new(export::CLIPD_ARG))
    {
        if let Err(e) = export::clipd_main() {
            eprintln!("lscreen clipd: {e}");
            std::process::exit(1);
        }
        return;
    }

    let cli = Cli::parse();
    let result = match cli.cmd {
        // 无参数 = 托盘静默驻留（用户明确要求的默认形态）
        None => run_tray(false),
        Some(Cmd::Tray { foreground }) => run_tray(foreground),
        Some(Cmd::Gui { delay }) => run_gui_delayed(ui::Mode::Snip, delay),
        Some(Cmd::Pick) => run_gui(ui::Mode::Pick),
        Some(Cmd::Qr { region, input }) => run_qr(region, input),
        Some(Cmd::QrGen {
            text,
            ecc,
            margin,
            scale,
            output,
        }) => run_qr_gen(&text, &ecc, margin, scale, output),
        Some(Cmd::Ocr {
            region,
            input,
            languages,
        }) => run_ocr(region, input, languages),
        Some(Cmd::Record {
            region,
            select,
            mp4,
            duration,
            fps,
            quality,
            audio,
            output,
        }) => {
            // --select 优先：先框选再录；取消框选则静默退出（非错误）
            if select {
                match pick_region_interactive() {
                    Ok(Some(r)) => {
                        // 框选覆盖层已消耗本进程唯一的事件循环额度：macOS 的
                        // winit/NSApplication 同进程跑不了第二个 eframe 循环，
                        // 状态窗会直接拉不起来（表现=选完区一切消失）。带显式
                        // --region 转交新进程执行，保证每进程恰好一个循环
                        //（与托盘 spawn 子进程同款模式）。
                        let mut extra: Vec<String> = Vec::new();
                        if mp4 {
                            extra.push("--mp4".into());
                        }
                        extra.extend([
                            "--duration".to_string(),
                            duration.to_string(),
                            "--fps".to_string(),
                            fps.to_string(),
                        ]);
                        if let Some(q) = quality {
                            extra.extend(["--quality".to_string(), q.to_string()]);
                        }
                        if let Some(a) = audio {
                            extra.extend(["--audio".to_string(), a]);
                        }
                        if let Some(o) = output {
                            extra.extend(["--output".to_string(), o.display().to_string()]);
                        }
                        reexec_after_pick("record", &r, &extra)
                    }
                    Ok(None) => Ok(()),
                    Err(e) => {
                        // 走 report_fatal（无控制台时至少 Windows 弹窗；
                        // stderr 由托盘拉起的子进程重定向到日志，见 tray.rs）
                        report_fatal(&format!("lscreen: {e}"));
                        std::process::exit(1);
                    }
                }
            } else {
                run_record(region, mp4, duration, fps, quality, audio, output)
            }
        }
        Some(Cmd::Shot {
            region,
            window,
            window_at,
            output,
            clipboard,
            delay,
        }) => match wait_delay(delay) {
            // 倒计时中取消：静默退出（与 Esc 退出同语义）
            Ok(false) => Ok(()),
            Ok(true) => run_shot(region, window, window_at, output, clipboard),
            Err(e) => Err(e),
        },
        Some(Cmd::Scroll {
            region,
            steps,
            clicks,
            pause_ms,
            output,
        }) => {
            // 交互框选优先（与 record --select 同体验）；取消则静默退出
            match region {
                Some(r) => run_scroll(Some(r), steps, clicks, pause_ms, output),
                None => match pick_region_interactive() {
                    Ok(Some(r)) => {
                        // 同 record --select：框选覆盖层已消耗本进程的事件循环
                        // 额度，拼接/状态窗转交新进程（详见那边的注释）
                        let mut extra: Vec<String> = vec![
                            "--steps".to_string(),
                            steps.to_string(),
                            "--clicks".to_string(),
                            clicks.to_string(),
                            "--pause-ms".to_string(),
                            pause_ms.to_string(),
                        ];
                        if let Some(o) = output {
                            extra.extend(["--output".to_string(), o.display().to_string()]);
                        }
                        reexec_after_pick("scroll", &r, &extra)
                    }
                    Ok(None) => Ok(()),
                    Err(e) => {
                        // 同 record --select：错误必须可见（托盘子进程无控制台）
                        report_fatal(&format!("lscreen: {e}"));
                        std::process::exit(1);
                    }
                },
            }
        }
        Some(Cmd::Pin {
            input,
            pos,
            scale,
            ocr_text,
            upload_host,
        }) => run_pin(input, pos, scale, ocr_text, upload_host),
        Some(Cmd::Warmup) => run_warmup(),
        Some(Cmd::Config) => run_settings(),
        Some(Cmd::History) => run_history(),
        Some(Cmd::Upload { file }) => run_upload(file),
        Some(Cmd::Annotate {
            input,
            from_pin_pos,
            from_pin_scale,
        }) => run_annotate(input, from_pin_pos, from_pin_scale),
    };
    if let Err(e) = result {
        report_fatal(&format!("lscreen: {e}"));
        std::process::exit(1);
    }
}

/// 托盘入口：默认分离到后台（静默驻留），--foreground 保持前台便于调试。
/// 分离方式 = 再拉起一个自身子进程（stdin/stdout 断开，stderr 落
/// `~/.config/lscreen/lscreen-tray.log` + 环境变量防递归），父进程随即退出，
/// 终端立即返回；子进程被 init 收养，无僵尸问题。
/// 托盘自身的热键注册/重连日志必须留痕：以前 stdio 全丢 /dev/null，
/// Wayland 全局热键静默失效时只能靠 D-Bus 会话树猜，排障成本极高。
fn run_tray(foreground: bool) -> Result<(), String> {
    use std::process::Stdio;
    const CHILD_ENV: &str = "LSCREEN_TRAY_CHILD";
    if !foreground && std::env::var_os(CHILD_ENV).is_none() {
        // 派生驻留子进程前先在**本进程**抢托盘单例：已有实例时直接提示退出，
        // 不再 spawn 第二个 --foreground 子进程（否则会多出一个托盘图标 +
        // 一串热键注册失败——热键已被第一个实例占住）。
        if !instance::acquire(instance::Kind::Tray) {
            if let Some(msg) = instance::Kind::Tray.conflict_message() {
                eprintln!("{msg}");
            }
            return Ok(());
        }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        std::process::Command::new(exe)
            .args(["tray", "--foreground"])
            .env(CHILD_ENV, "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(crate::tray::child_stderr(&["tray", "--foreground"]))
            .spawn()
            .map_err(|e| format!("启动托盘进程失败: {e}"))?;
        eprintln!("LaterScreen 已驻留后台：托盘菜单或全局热键唤起（lscreen tray --foreground 可前台运行）");
        return Ok(());
    }
    // 前台形态（含被派生的子进程）：再抢一次。父进程若还在（spawn 后的
    // 短暂窗口期）锁已由它持有——本进程是同一意图的继承者，幂等放行；
    // 真正的第二个前台实例（如终端手动再敲一次）会被拦下。
    if !instance::acquire(instance::Kind::Tray) {
        if let Some(msg) = instance::Kind::Tray.conflict_message() {
            eprintln!("{msg}");
        }
        return Ok(());
    }
    tray::run()
}

/// 配置面板窗口。
fn run_settings() -> Result<(), String> {
    // 单例（v0.11.4）：连开两个配置窗会各写各的 config.toml，后保存的
    // 覆盖先保存的。已开着时本进程留下 raise 信号（活着的窗口会跳到前台）
    // 后直接退出。
    if !instance::acquire(instance::Kind::Settings) {
        if let Some(msg) = instance::Kind::Settings.conflict_message() {
            eprintln!("{msg}");
        }
        return Ok(());
    }
    let viewport = eframe::egui::ViewportBuilder::default()
        .with_app_id("lscreen")
        // Wayland 下 winit 的 libdecor 兜底装饰（灰底方块三键）与主题脱节，
        // 关掉改用自绘标题栏；X11/Win/mac 保留原生装饰
        .with_decorations(!lscreen_capture::is_wayland())
        // 左侧 tab 导航布局需要横向空间：148 导航栏 + ≥460 内容区
        .with_inner_size([720.0, 560.0])
        .with_min_inner_size([640.0, 460.0])
        .with_resizable(true);
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    run_eframe(
        "lscreen 配置",
        options,
        Box::new(|cc| Ok(Box::new(settings_ui::SettingsApp::new(cc)))),
    )
}

/// 截图历史面板（M11）：无边框置顶浮窗，缩略图网格展示最近截图/贴图/录屏。
/// 单击按类型分动作（截图/贴图=复制，录屏=打开目录并选中）；右键贴图/打开/删除。
///
/// 几何策略：
/// - **位置**：这里**不**设 `with_position`——capture 拿到的是物理像素，而
///   egui 的窗口位置语义是逻辑坐标，DPI≠100% 的机器上直接喂会把窗口甩出
///   屏幕（这正是旧版「位置乱飞」的根因）。首帧用 `ViewportCommand::
///   OuterPosition`（egui 逻辑坐标，按各屏 scale 换算）摆正，且优先恢复
///   上次记住的位置（用户拖到哪儿、下次开在哪儿）。
/// - **大小**：构建期 `with_inner_size` 直接用记忆大小——记忆值本身就是
///   egui 逻辑坐标（与 `with_inner_size` 语义一致，无 DPI 坑），建窗即
///   正确尺寸，避免「先默认大小闪一下再跳变」。
fn run_history() -> Result<(), String> {
    // 单例 toggle：快捷键/菜单连按会不断 spawn 新历史进程，这里先抢锁。
    // 已有活着的历史窗口 → 留下退出信号让它自行关闭（poll_raise 里 quit
    // 优先于 raise，不会先跳前台再关），本进程退出；窗口关闭后锁释放，
    // 下次再按重新打开——第一次按出窗、再按收窗（2026-11-23 用户要求）。
    if !history::acquire_single_instance() {
        history::request_quit();
        return Ok(());
    }
    let (_, saved_size) = history::load_saved_geometry();
    let size = saved_size
        .map(|s| history::clamp_size(s, None))
        .unwrap_or_else(|| eframe::egui::Vec2::new(280.0, 420.0));
    let viewport = eframe::egui::ViewportBuilder::default()
        .with_app_id("lscreen")
        .with_inner_size([size.x, size.y])
        .with_min_inner_size([history::MIN_W, history::MIN_H])
        .with_resizable(true)
        .with_decorations(false)
        .with_always_on_top();
    let options = eframe::NativeOptions {
        viewport,
        // 关掉 eframe 内置的窗口几何持久化：它会在建窗时用自存的旧几何
        // 覆盖 with_inner_size，与 history.pos 的记忆打架（实测：记忆 500x600
        // 被它存的 279x634 顶掉）。面板几何完全由我们自己的记忆接管——
        // 那套带桌面校验与 DPI 换算，语义更明确。
        persist_window: false,
        ..Default::default()
    };
    run_eframe(
        "lscreen 历史",
        options,
        Box::new(|cc| Ok(Box::new(history::HistoryApp::new(cc)))),
    )
}

/// 框选完成后的转交：带显式 `--region` 重启自身执行剩余工作（状态窗/
/// 录制/拼接）。原因：框选覆盖层已跑过一个 eframe 事件循环，macOS 的
/// winit（NSApplication）同进程无法再跑第二个——状态窗直接拉不起来，
/// 表现就是「选完区一切消失」。转交后每进程恰好一个事件循环，与托盘
/// spawn 子进程的既有模式一致。参数原样经 argv 转发，语义不变。
fn reexec_after_pick(sub: &str, region: &str, extra: &[String]) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg(sub).arg("--region").arg(region);
    for a in extra {
        cmd.arg(a);
    }
    match cmd.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            Ok(())
        }
        Err(e) => Err(format!("转交子进程失败（{sub}）: {e}")),
    }
}

/// 交互框选录制区域：复用截图覆盖层（Mode::Record），框完即关窗；
/// 返回绝对物理坐标的 "X,Y,W,H"；用户 Esc 取消返回 None。
fn pick_region_interactive() -> Result<Option<String>, String> {
    // 框选/录制族（pick/record --select/scroll）维持互斥（R11 未放开）：
    // 产物要干净屏幕像素，两层并存会把对方的 UI 截进图。
    if !instance::acquire(instance::Kind::Overlay) {
        return Ok(None);
    }
    // gui 覆盖层不持 Overlay 锁（R11 多开），单例锁感知不到它——另查
    // per-pid 活跃标记：它的调暗遮罩/选区框正显示在屏幕上，此刻抓屏会
    // 把它们截进框选背景，污染产物。静默让路（与上行的取消语义一致）
    if instance::any_gui_overlay() {
        return Ok(None);
    }
    // Wayland 无自绘覆盖层，portal 也只能回选区图像拿不到绝对坐标，
    // 而区域采帧/录屏本身依赖 X11——明确告知不支持，而不是走进 X11
    // 路径报一串难懂的连接错误
    #[cfg(target_os = "linux")]
    if lscreen_capture::is_wayland() {
        return Err(
            "Wayland 会话暂不支持区域录制/滚动截图（需要 X11，或等待 PipeWire 支持）".to_string(),
        );
    }
    let OverlayShot {
        shot,
        pos,
        size,
        spanning,
    } = capture_overlay()?;
    let (ox, oy) = shot.origin;
    let font = font::load_system_font();
    let config = config::Config::load();
    let (windows, initial) = overlay_window_list(&shot, ui::Mode::Record, &config);

    let viewport = eframe::egui::ViewportBuilder::default()
        .with_app_id("lscreen")
        .with_position(pos)
        .with_inner_size(size)
        .with_decorations(false)
        .with_always_on_top();
    // fullscreen 让 WM 精确贴屏；跨屏时叠加 _NET_WM_FULLSCREEN_MONITORS
    // 把这个 fullscreen 窗口从单屏扩展到全部显示器（span=true 时在建窗后设置）。
    // mac 例外：原生 fullscreen 独占新 Space（入场横移动画），改无边界贴屏 +
    // apply_overlay_behavior 的覆盖层语义
    #[cfg(not(target_os = "macos"))]
    let viewport = viewport.with_fullscreen(true);
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    let shared: SharedRegion = std::sync::Arc::new(std::sync::Mutex::new(None));
    let out = shared.clone();
    run_eframe(
        "lscreen-record",
        options,
        Box::new(move |cc| {
            apply_overlay_behavior(cc);
            Ok(Box::new(ui::SnipApp::new(
                cc,
                ui::OverlayInit {
                    shot,
                    font,
                    mode: ui::Mode::Record,
                    config,
                    record_region: Some(shared),
                    windows,
                    initial_region: initial,
                    preview: false,
                    span_monitors: spanning,
                    pin_handoff: None,
                },
            )))
        }),
    )?;
    let region = (*out.lock().unwrap()).map(|r| {
        format!(
            "{},{},{},{}",
            (ox as f32 + r.min.x) as i32,
            (oy as f32 + r.min.y) as i32,
            r.width() as u32,
            r.height() as u32
        )
    });
    Ok(region)
}

/// 覆盖层的截图来源 + 窗口几何。
/// `spanning=true` 时截图缓冲覆盖整个虚拟桌面（多屏），窗口用显式 pos+size
/// 铺满两块屏、**不设 fullscreen**（fullscreen 会被 WM 收敛到单块屏）；
/// `spanning=false` 时是原「截鼠标所在屏 + fullscreen 钉该屏」路径。
struct OverlayShot {
    shot: lscreen_capture::Screenshot,
    pos: eframe::egui::Pos2,
    size: eframe::egui::Vec2,
    spanning: bool,
}

/// 采集覆盖层截图。多显示器（仅 Linux X11，scale 恒 1，单缓冲即可覆盖整个
/// 虚拟桌面）优先走跨屏路径，可跨两块屏框选/取色/吸附窗口；不可用时
/// （单屏 / Wayland / Win/mac / 失败）回退到「截鼠标所在屏 + fullscreen」。
/// mac：截屏类功能（覆盖层/CLI 截屏）开跑前的权限预检。未授权时先弹系统
/// 授权窗——此时无全屏覆盖层遮挡，系统弹窗可见可点（覆盖层是菜单栏之上
/// 的整屏窗，先建窗会把它压在下面，用户只见黑框，2026-11-18 用户反馈）；
/// 弹窗被无视或处于已拒绝状态时直达系统设置对应面板并返回错误文案。
#[cfg(target_os = "macos")]
fn ensure_screen_capture_authorized() -> Result<(), String> {
    if lscreen_capture::screen_capture_authorized() {
        return Ok(());
    }
    lscreen_capture::request_screen_capture();
    if lscreen_capture::screen_capture_authorized() {
        return Ok(());
    }
    lscreen_capture::open_screen_capture_settings();
    Err(
        "尚未授权「屏幕录制」：已打开 系统设置 ▸ 隐私与安全性 ▸ 屏幕录制，允许后重新触发即可"
            .into(),
    )
}

/// mac：滚动截图要经 CGEventPost 注入滚轮，未授权「辅助功能」时事件被系统
/// 静默丢弃（scroll_wheel 不报错），用户框选完才发现「怎么都不动」。在滚动
/// 流程开始前预检，与屏幕录制授权同一处理路径。
#[cfg(target_os = "macos")]
fn ensure_accessibility_authorized() -> Result<(), String> {
    if lscreen_capture::accessibility_trusted() {
        return Ok(());
    }
    lscreen_capture::open_accessibility_settings();
    Err(
        "滚动截图需要「辅助功能」权限来模拟滚轮：已打开 系统设置 ▸ 隐私与安全性 ▸ 辅助功能，允许后重新触发即可"
            .into(),
    )
}

fn capture_overlay() -> Result<OverlayShot, String> {
    #[cfg(target_os = "macos")]
    ensure_screen_capture_authorized()?;
    #[cfg(target_os = "linux")]
    if let Some(span) = capture_span() {
        return Ok(span);
    }
    // 回退：截鼠标所在屏，窗口 fullscreen 钉到该屏（指针查询不可用时回退主屏）。
    let shot = match lscreen_capture::cursor_position() {
        Some((x, y)) => {
            lscreen_capture::capture_at(x, y).or_else(|_| lscreen_capture::capture_primary())
        }
        None => lscreen_capture::capture_primary(),
    }
    .map_err(|e| e.to_string())?;
    // origin 为物理像素；X11 下 winit 逻辑坐标与物理一致（scale=1），
    // 其余平台按截屏缩放比换算
    let scale = if shot.scale > 0.0 { shot.scale } else { 1.0 };
    let pos = eframe::egui::Pos2::new(shot.origin.0 as f32 / scale, shot.origin.1 as f32 / scale);
    let size = eframe::egui::Vec2::new(shot.width as f32 / scale, shot.height as f32 / scale);
    Ok(OverlayShot {
        shot,
        pos,
        size,
        spanning: false,
    })
}

/// 跨屏采集（Linux X11）：抓整个虚拟桌面为单缓冲。单显示器（union == 主屏）
/// 时返回 None 交回 fullscreen 老路径——单屏行为保持不变（已验证）。
/// 非 1 缩放（假混合 DPI）也返回 None，单缓冲映射在那种场景不可靠。
#[cfg(target_os = "linux")]
fn capture_span() -> Option<OverlayShot> {
    // 快路径（多屏）：并集/主屏判断与像素抓取都在 capture_desktop 的
    // 单连接内完成。返回 None 的语义与老路径一致——单屏（union == 主屏）
    // 或失败时交回「截鼠标所在屏 + fullscreen」老路径。
    let t = std::time::Instant::now();
    let ((mx, my, mw, mh), (px, py, pw, ph)) = lscreen_capture::desktop_layout().ok()?;
    if (mx, my, mw, mh) == (px, py, pw, ph) {
        return None; // 单屏：union 即主屏，无需跨屏
    }
    let shot = lscreen_capture::capture_desktop().ok()?;
    trace_stage("span_capture_desktop", t);
    if shot.scale != 1.0 {
        return None;
    }
    Some(OverlayShot {
        shot,
        pos: eframe::egui::Pos2::new(mx as f32, my as f32),
        size: eframe::egui::Vec2::new(mw as f32, mh as f32),
        spanning: true,
    })
}

/// 延时等待（M13）：先弹倒计时窗，到点后**等合成器回收窗口表面**再放行
/// ——X11 关窗到真正消失有 ~200ms（RecordBorder 实测），不等会把倒计时窗
/// 残影截进图。返回 Ok(false) = 用户取消（Esc/点取消/强关窗）。
fn wait_delay(delay: Option<f64>) -> Result<bool, String> {
    let Some(secs) = delay else {
        return Ok(true);
    };
    if !(0.1..=60.0).contains(&secs) {
        return Err("--delay 需在 0.1-60 秒之间".to_string());
    }
    if !countdown::run(secs) {
        return Ok(false);
    }
    std::thread::sleep(std::time::Duration::from_millis(300));
    Ok(true)
}

fn run_gui_delayed(mode: ui::Mode, delay: Option<f64>) -> Result<(), String> {
    // 截图覆盖层恢复单例：准备阶段也由 run_gui 统一抢锁，避免多个延时
    // 子进程同时倒计时后一起建窗。按 F1 的重复启动会静默让路。
    if !wait_delay(delay)? {
        return Ok(()); // 取消 = 静默退出，与覆盖层 Esc 同语义
    }
    run_gui(mode)
}

fn run_gui(mode: ui::Mode) -> Result<(), String> {
    // 普通截图覆盖层恢复单实例：覆盖层建窗前抢锁，覆盖层存活期间再次
    // 按 F1 静默让路，避免准备阶段多个进程卡住后成群弹出。Pick 下面
    // 仍额外探测 gui 标记，避免取色截入截图覆盖层。
    if mode == ui::Mode::Snip && !instance::acquire(instance::Kind::Overlay) {
        return Ok(());
    }
    // Pick 仍维持互斥：它的截图发生在开窗前（capture_overlay），与
    // gui/record/scroll 并存会把对方覆盖层的调暗 UI 截进取色图。
    if mode == ui::Mode::Pick
        && (instance::any_gui_overlay() || !instance::acquire(instance::Kind::Overlay))
    {
        return Ok(());
    }
    // Wayland：合成器禁止自绘覆盖层抓屏/框选，改走交互式 portal——由合成器
    // 弹原生框选 UI，回选中区域，再进标注窗。坐标由合成器保证，绕开多屏
    // 混合 DPI 的映射难题。Pick（取色）无对应 portal 交互，仍走原路径降级。
    #[cfg(target_os = "linux")]
    if lscreen_capture::is_wayland() && mode != ui::Mode::Pick {
        return run_gui_wayland();
    }
    // 先截屏再开窗口，避免把自己截进去。字体定位（fc-match 子进程 + 16MB
    // 字体文件读取）与截屏互不依赖，并行做——覆盖层启动的关键路径是
    // 「像素就绪 → 建窗」，字体只在首帧文本绘制前要到手即可。
    let t = std::time::Instant::now();
    let font_job = std::thread::spawn(font::load_system_font);
    let OverlayShot {
        shot,
        pos,
        size,
        spanning,
    } = capture_overlay()?;
    trace_stage("capture_overlay", t);
    let t = std::time::Instant::now();
    let config = config::Config::load();
    // 窗口列表同样必须先于覆盖层建窗采集（否则最前窗口就是自己）；
    // 失败（Wayland 等）返回空列表，覆盖层自动降级为纯手动框选
    let (windows, initial) = overlay_window_list(&shot, mode, &config);
    trace_stage("windows+config", t);
    // 字体线程 panic（IO 异常等）：按无字体降级，不阻断截图
    let font = font_job.join().unwrap_or_default();
    trace_stage("font_ready(after_join)", t);

    // fullscreen 让 WM 精确贴屏；跨屏时叠加 _NET_WM_FULLSCREEN_MONITORS
    // 把这个 fullscreen 窗口从单屏扩展到全部显示器（span=true 时在建窗后设置）。
    // mac 例外：原生 fullscreen 独占新 Space（入场横移动画），改无边界贴屏 +
    // apply_overlay_behavior 的覆盖层语义
    let viewport = eframe::egui::ViewportBuilder::default()
        .with_app_id("lscreen")
        .with_position(pos)
        .with_inner_size(size)
        .with_decorations(false)
        .with_always_on_top();
    #[cfg(not(target_os = "macos"))]
    let viewport = viewport.with_fullscreen(true);
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    // 登记活跃标记（per-pid flock，gui 多开各持一把）：pick/record
    // --select 靠它感知本覆盖层并静默让路——gui 不持 Overlay 单例锁
    // （R11 多开），而它们的产物要干净像素、不能把本层的调暗遮罩截进图
    instance::mark_gui_overlay();
    run_eframe(
        "lscreen",
        options,
        Box::new(move |cc| {
            apply_overlay_behavior(cc);
            Ok(Box::new(ui::SnipApp::new(
                cc,
                ui::OverlayInit {
                    shot,
                    font,
                    mode,
                    config,
                    record_region: None,
                    windows,
                    initial_region: initial,
                    preview: false,
                    span_monitors: spanning,
                    pin_handoff: None,
                },
            )))
        }),
    )
}

/// Wayland 截图路径：交互式框选（合成器 portal，不可用退 slurp+grim）取选区
/// → 标注窗（复用 preview 标注流程）。
///
/// 合成器/兜底负责框选 UI 与坐标，回来的就是裁好的 RGBA；直接进带完整
/// 工具栏的标注窗（与滚动截图预览、`annotate` 子命令同一套 SnipApp preview
/// 路径）。用户在框选 UI 里取消 = 静默退出（返回 Ok，不报错）。
#[cfg(target_os = "linux")]
fn run_gui_wayland() -> Result<(), String> {
    let shot = match lscreen_capture::capture_interactive() {
        Ok(Some(s)) => s,
        // 用户在框选 UI（portal / slurp）里取消：不当错误弹窗，静默结束
        // （与 X11 下 Esc 退出等价）
        Ok(None) => return Ok(()),
        // portal 与兜底都不可用：如实报错退出，不再吞成「用户取消」
        Err(e) => return Err(e.0),
    };
    if shot.width == 0 || shot.height == 0 {
        return Ok(());
    }
    let config = config::Config::load();
    // 宽度下限 = 标注窗单行工具栏实测需求（MIN_SINGLE_ROW_WINDOW_W，R10）：
    // 窄窗停靠条会折成两行（设计如此），但这里窗口宽度自己可控，不该折
    let min_vw = ui::toolbar::MIN_SINGLE_ROW_WINDOW_W;
    let (vw, vh) = (
        (shot.width as f32 * 0.6).clamp(min_vw, 960.0),
        (shot.height as f32 * 0.5).clamp(420.0, 720.0),
    );
    let viewport = eframe::egui::ViewportBuilder::default()
        .with_app_id("lscreen")
        // Wayland 下 GNOME/KDE 等会画 SSD 标题栏（GTK 风格，与 lscreen 主题
        // 脱节），改为无边框 + 窗口内自绘标题栏（ui::toolbar::window_titlebar：
        // 拖动 + 最小化/最大化/关闭）；niri 本就不画装饰，此设置对各合成器
        // 均无害
        .with_decorations(false)
        .with_inner_size([vw, vh])
        .with_min_inner_size([min_vw, 360.0])
        .with_title("lscreen 截图 - 标注");
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    run_eframe(
        "lscreen",
        options,
        Box::new(move |cc| {
            Ok(Box::new(ui::SnipApp::new(
                cc,
                ui::OverlayInit {
                    shot,
                    font: font::load_system_font(),
                    mode: ui::Mode::Snip,
                    config,
                    record_region: None,
                    windows: Vec::new(),
                    initial_region: None,
                    preview: true,
                    span_monitors: false,
                    pin_handoff: None,
                },
            )))
        }),
    )
}

/// 覆盖层的窗口吸附列表（M9）：窗口矩形换算到图像像素坐标（含与屏幕求交），
/// 以及按配置计算的初始预选矩形（仅 Window 模式需要；全屏/无在 SnipApp 内合成）。
/// 返回空列表 = 平台不支持或失败，覆盖层退化为纯手动框选。
fn overlay_window_list(
    shot: &lscreen_capture::Screenshot,
    mode: ui::Mode,
    config: &config::Config,
) -> (Vec<ui::WinRect>, Option<ui::WinRect>) {
    if mode == ui::Mode::Pick {
        return (Vec::new(), None);
    }
    let rect_of = |x: f32, y: f32, w: f32, h: f32| {
        lscreen_core::RectF::from_points(
            lscreen_core::P2::new(x, y),
            lscreen_core::P2::new(x + w, y + h),
        )
    };
    let windows: Vec<ui::WinRect> = lscreen_capture::list_windows()
        .iter()
        .filter_map(|w| {
            lscreen_capture::window_rect_in_image(w, shot).map(|(x, y, w_, h_)| ui::WinRect {
                title: w.title.clone(),
                rect: rect_of(x, y, w_, h_),
            })
        })
        .collect();
    // 最前窗口（活跃窗口优先）；其与当前屏无交或枚举失败时退回 Z 序最顶
    let frontmost = || {
        lscreen_capture::frontmost_window()
            .and_then(|fw| {
                lscreen_capture::window_rect_in_image(&fw, shot).map(|(x, y, w_, h_)| ui::WinRect {
                    title: fw.title.clone(),
                    rect: rect_of(x, y, w_, h_),
                })
            })
            .or_else(|| windows.first().cloned())
    };
    let initial = match config.initial_selection() {
        config::InitialSelection::Last => {
            // 上次选区优先；无记录/布局已变/不在本次截图内 → 回退最前窗口
            crate::selcache::recalled()
                .and_then(|abs| {
                    crate::selcache::to_image_rect(abs, shot.origin, shot.width, shot.height)
                })
                .map(|rect| ui::WinRect {
                    title: "上次选区".to_string(),
                    rect,
                })
                .or(frontmost())
        }
        config::InitialSelection::Window => frontmost(),
        _ => None,
    };
    (windows, initial)
}

/// 无头模式的图像来源：文件优先，否则截屏（可选区域裁剪）。
fn acquire_image(
    region: Option<String>,
    input: Option<PathBuf>,
) -> Result<(Vec<u8>, u32, u32), String> {
    match input {
        Some(path) => {
            let img = image::open(&path)
                .map_err(|e| format!("无法读取 {}: {e}", path.display()))?
                .into_rgba8();
            let (w, h) = (img.width(), img.height());
            Ok((img.into_raw(), w, h))
        }
        None => {
            let shot = lscreen_capture::capture_primary().map_err(|e| e.to_string())?;
            match region {
                Some(s) => {
                    let r = parse_region(&s)?;
                    export::crop_rgba(&shot.rgba, shot.width, shot.height, r)
                        .ok_or_else(|| "选区为空（region 与屏幕无交集）".to_string())
                }
                None => Ok((shot.rgba, shot.width, shot.height)),
            }
        }
    }
}

fn run_qr(region: Option<String>, input: Option<PathBuf>) -> Result<(), String> {
    let (rgba, w, h) = acquire_image(region, input)?;
    let found = lscreen_core::qr::detect(&rgba, w, h);
    if found.is_empty() {
        return Err("未识别到二维码".into());
    }
    for r in found {
        println!("{}", r.content);
    }
    Ok(())
}

/// 生成二维码 PNG（M13）。显式 -o 直接覆盖；缺省走保存目录自动命名
/// （防覆盖顺延，与 shot 一致）。
fn run_qr_gen(
    text: &str,
    ecc: &str,
    margin: u32,
    scale: u32,
    output: Option<PathBuf>,
) -> Result<(), String> {
    let ecc = lscreen_core::qr::Ecc::parse(ecc)
        .ok_or_else(|| format!("无效的 --ecc：{ecc}（可选 L/M/Q/H）"))?;
    let img = lscreen_core::qr::generate(text, ecc, scale, margin)?;
    let (w, h) = (img.width(), img.height());
    // save_png 系列吃原始 RGBA（内部做 PNG 编码），直接传位图缓冲
    let rgba = img.as_raw().clone();
    match output {
        Some(path) => {
            export::save_png(&rgba, w, h, &path)?;
            println!("{}", path.display());
        }
        None => {
            let cfg = config::Config::load();
            let path = export::save_path(&cfg, "png");
            let saved = export::save_png_unique(&rgba, w, h, &path)
                .map_err(|e| format!("保存失败: {e}"))?;
            println!("{}", saved.display());
            history::record_file(&saved, history::Kind::Shot, Some(&saved));
            if cfg.open_dir_after_save {
                if let Some(dir) = saved.parent() {
                    export::open_in_file_manager(dir);
                }
            }
        }
    }
    Ok(())
}

/// `lscreen upload <file>`（M15）：外部命令式上传。路径经 stdin 交给
/// 配置的 [upload].command（argv 数组不经 shell），stdout 第一个非空行
/// 作为 URL：打印到 stdout（脚本可管道消费）+ 按源路径回填历史条目的
/// url 字段 + 尽力复制到剪贴板。剪贴板/历史失败不影响退出码——
/// 脚本场景以 stdout 与进程状态为准。
fn run_upload(file: PathBuf) -> Result<(), String> {
    if !file.exists() {
        return Err(format!("文件不存在: {}", file.display()));
    }
    // 相对路径补全为绝对路径：上传脚本的工作目录不保证与调用方一致
    let path = if file.is_absolute() {
        file
    } else {
        std::env::current_dir()
            .map_err(|e| format!("无法定位当前目录: {e}"))?
            .join(file)
    };
    let cfg = config::Config::load();
    let cmd = cfg
        .upload_command()
        .ok_or_else(|| {
            "未配置上传命令：在 config.toml 添加\n[upload]\ncommand = [\"sup\", \"up\"]".to_string()
        })?
        .to_vec();
    let url = upload::run(&cmd, &path)?;
    println!("{url}");
    history::set_url_by_source(&path, &url);
    if let Err(e) = export::copy_text_to_clipboard(&url) {
        eprintln!("lscreen: URL 已生成但复制到剪贴板失败: {e}");
    }
    Ok(())
}

fn run_ocr(
    region: Option<String>,
    input: Option<PathBuf>,
    languages: Vec<String>,
) -> Result<(), String> {
    let cfg = config::Config::load();
    let engine = lscreen_ocr::default_engine(&languages, Some(&cfg.ocr.engine));
    if !engine.available() {
        return Err(engine.describe());
    }
    let (rgba, w, h) = acquire_image(region, input)?;
    let out = engine.recognize(&rgba, w, h).map_err(|e| e.to_string())?;
    if out.is_empty() {
        return Err("未识别到文字".into());
    }
    println!("{}", out.plain_text());
    Ok(())
}

fn run_shot(
    region: Option<String>,
    window: bool,
    window_at: Option<String>,
    output: Option<PathBuf>,
    clipboard: bool,
) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    // CLI 无界面截屏同样先预检：避免默默产出一张黑 PNG（无覆盖层遮挡时
    // request 能正常弹系统窗，见 ensure_screen_capture_authorized 文档）
    ensure_screen_capture_authorized()?;
    let renderer = lscreen_core::render::Renderer::new(None);
    let (rgba, w, h) = if window || window_at.is_some() {
        // 窗口模式：直接按窗口矩形抓虚拟桌面（capture_region 内部会钳到屏幕
        // 并集），天然支持跨显示器窗口；比「截主屏再裁剪」多屏更正确
        let win = if window {
            lscreen_capture::frontmost_window()
        } else {
            let (x, y) = parse_xy(window_at.as_deref().unwrap_or_default())?;
            lscreen_capture::window_at(x, y)
        }
        .ok_or("未找到可用窗口（可能无 EWMH 窗口管理器或会话不支持）")?;
        let shot = lscreen_capture::capture_region(win.x, win.y, win.width, win.height)
            .map_err(|e| e.to_string())?;
        export::compose(
            &renderer,
            &shot.rgba,
            shot.width,
            shot.height,
            &[],
            lscreen_core::RectF::from_points(
                lscreen_core::P2::new(0.0, 0.0),
                lscreen_core::P2::new(shot.width as f32, shot.height as f32),
            ),
        )
        .ok_or_else(|| "选区为空（窗口与屏幕无交集）".to_string())?
    } else {
        let shot = lscreen_capture::capture_primary().map_err(|e| e.to_string())?;
        let region = match region {
            Some(s) => parse_region(&s)?,
            None => lscreen_core::RectF::from_points(
                lscreen_core::P2::new(0.0, 0.0),
                lscreen_core::P2::new(shot.width as f32, shot.height as f32),
            ),
        };
        export::compose(&renderer, &shot.rgba, shot.width, shot.height, &[], region)
            .ok_or_else(|| "选区为空（region 与屏幕无交集）".to_string())?
    };

    if clipboard {
        export::copy_to_clipboard(&rgba, w, h)?;
    }
    if output.is_some() || !clipboard {
        // 自动命名走防覆盖（create_new）；显式 -o 保持覆盖惯例
        let explicit = output.is_some();
        let path = output.unwrap_or_else(|| export::default_save_path("png"));
        let saved = if explicit {
            export::save_png(&rgba, w, h, &path)?
        } else {
            export::save_png_unique(&rgba, w, h, &path)?
        };
        history::record_file(&saved, history::Kind::Shot, Some(&saved));
        println!("{}", saved.display());
    }
    Ok(())
}

/// 为录制状态窗找一个不与选区重叠的虚拟桌面角落（右下优先，逆时针）。
/// 四角都放不下（如全屏录制）时取右下并返回 overlap=true——上层提示用户
/// 状态窗已入镜。窗口尺寸不含 WM 装饰，误差几个像素可接受。
fn status_window_pos(
    sel: (f32, f32, f32, f32),
    desk: (f32, f32, f32, f32),
    win: (f32, f32),
) -> ((f32, f32), bool) {
    const MARGIN: f32 = 12.0;
    let (sx, sy, sw, sh) = sel;
    let (dx, dy, dw, dh) = desk;
    let (ww, wh) = win;
    // 状态窗可能比角落空间大（小屏）：max 保证贴边而不越出桌面
    let right = dx + dw - ww - MARGIN;
    let bottom = dy + dh - wh - MARGIN;
    let left = dx + MARGIN;
    let top = dy + MARGIN;
    let candidates = [(right, bottom), (right, top), (left, bottom), (left, top)];
    for &(cx, cy) in &candidates {
        let overlap = cx < sx + sw && cx + ww > sx && cy < sy + sh && cy + wh > sy;
        if !overlap {
            return ((cx.max(dx), cy.max(dy)), false);
        }
    }
    ((right.max(dx), bottom.max(dy)), true)
}

/// 解析音频源选择：CLI 显式值优先于配置默认（`record_audio`，默认 off）。
/// None = 不录音频。CLI 非法值报 Err（前置校验已拦，此处兜底）；配置非法
/// 值仅告警并按 off 处理（与「配置损坏仅告警」策略一致）。
fn resolve_audio_choice(
    cli: &Option<String>,
    cfg: &config::Config,
) -> Result<Option<lscreen_record::AudioSource>, String> {
    if let Some(s) = cli.as_deref() {
        return match s {
            "off" => Ok(None),
            "mic" => Ok(Some(lscreen_record::AudioSource::Mic)),
            "system" => Ok(Some(lscreen_record::AudioSource::System)),
            "both" => Ok(Some(lscreen_record::AudioSource::Both)),
            other => Err(format!(
                "无效的 --audio {other}（应为 mic/system/both/off）"
            )),
        };
    }
    match cfg.record_audio.as_str() {
        "mic" => Ok(Some(lscreen_record::AudioSource::Mic)),
        "system" => Ok(Some(lscreen_record::AudioSource::System)),
        "both" => Ok(Some(lscreen_record::AudioSource::Both)),
        "off" | "" => Ok(None),
        other => {
            eprintln!(
                "警告: 配置 record_audio 值非法 {other}（应为 mic/system/both/off），本次不录音频"
            );
            Ok(None)
        }
    }
}

fn run_record(
    region: Option<String>,
    mp4_out: bool,
    duration: f32,
    fps: u32,
    quality: Option<u64>,
    audio: Option<String>,
    output: Option<PathBuf>,
) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    // --region 直连无覆盖层，仍需预检：未授权时录制是全程黑帧
    ensure_screen_capture_authorized()?;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    // 参数校验放在截屏之前：无头环境也能快速报错
    // NaN 会穿过 clamp，而 from_secs_f32 对 NaN/超范围值 panic
    if !duration.is_finite() {
        return Err("无效的 --duration（应为有限秒数）".into());
    }
    let secs = duration.clamp(0.1, 86_400.0);
    // 提前校验而不是静默 clamp：用户给 60fps 却录出 30fps 会非常困惑
    if !(1..=30).contains(&fps) {
        return Err("无效的 --fps（应为 1-30）".into());
    }
    // 预估格式（仅用于区域取整与快速失败）：最终格式在 armed 确认后重读
    // 配置定案（状态窗齿轮可在 armed 阶段改格式/目录，对本次录制生效）
    let cfg_pre = config::Config::load();
    let mp4_guess = mp4_out || cfg_pre.record_mp4();
    // 音频参数早期校验（无头环境也能快速报错）；管线/设备可行性由
    // start_audio 快速失败兜底（如 mac 12.x 无 ScreenCaptureKit 音频）
    if let Some(a) = &audio {
        if !matches!(a.as_str(), "mic" | "system" | "both" | "off") {
            return Err(format!("无效的 --audio {a}（应为 mic/system/both/off）"));
        }
    }
    if let Some(q) = quality {
        let ok = if mp4_guess {
            (200..=50_000).contains(&q)
        } else {
            (1..=100).contains(&q)
        };
        if !ok {
            return Err("无效的 --quality（GIF 应为 1-100；MP4 为目标码率 kbps 200-50000）".into());
        }
    }

    // 录制区域：指定值或整个主屏
    let (x, y, w, h) = match region {
        Some(s) => {
            let r = parse_region(&s)?;
            (
                r.min.x as i32,
                r.min.y as i32,
                r.width() as u32,
                r.height() as u32,
            )
        }
        None => {
            let shot = lscreen_capture::capture_primary().map_err(|e| e.to_string())?;
            (shot.origin.0, shot.origin.1, shot.width, shot.height)
        }
    };
    // MP4/H.264 宏块要求偶数尺寸：区域在此取整（右/下各裁 1px），
    // 边框标出的就是实际录制的区域。record 层对帧还有一道防御性裁偶
    if mp4_guess && (w < 2 || h < 2) {
        return Err("MP4 录制区域过小（至少 2×2 像素）".into());
    }
    let (x, y, w, h) = if mp4_guess {
        (x, y, w & !1, h & !1)
    } else {
        (x, y, w, h)
    };

    // M10 录制边框 + 闪烁：armed 阶段静态红边标出选区；开始录制后红/蓝交替
    // （每 400ms 换色）提示"正在录制"。guard move 进闪烁线程，线程退出（stop）
    // 时销毁窗口——绝不留残影。平台不支持时 None，录制行为不变。
    let started = Arc::new(AtomicBool::new(false));
    let blink_stop = Arc::new(AtomicBool::new(false));
    let blink_handle = lscreen_capture::record_border(x, y, w, h).map(|border| {
        let (bs, started_c) = (blink_stop.clone(), started.clone());
        std::thread::spawn(move || {
            const RED: u32 = 0xE5_39_35;
            const BLUE: u32 = 0x21_96_F3;
            let mut red = true;
            while !bs.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(400));
                if started_c.load(Ordering::Relaxed) && !bs.load(Ordering::Relaxed) {
                    red = !red;
                    border.set_color(if red { RED } else { BLUE });
                }
            }
        })
    });

    let stop = Arc::new(AtomicBool::new(false));
    // ctrlc：交互终端里 Ctrl+C 与状态窗口 Esc 等效；非终端（托盘 spawn）下
    // 收不到 SIGINT，靠状态窗口的停止按钮/Esc 结束
    {
        let stop = stop.clone();
        let _ = ctrlc::set_handler(move || stop.store(true, Ordering::Relaxed));
    }

    let status = Arc::new(Mutex::new(record_ui::RecordStatus::default()));

    // 录制线程：独立跑采帧+编码（X11 每次截屏新建连接，跨线程安全），
    // 主线程跑状态窗口事件循环，两者互不阻塞。grab_frame 每采一帧就把
    // 时长/帧数写进共享状态，状态窗口 0.5s 刷一次即读到实时值。
    let (th_stop, th_status) = (stop.clone(), status.clone());
    let th_duration = std::time::Duration::from_secs_f32(secs);
    let th_started = started.clone();
    // 首帧 poster（M11 历史缩略图）：GIF/MP4 都无法事后解码，录制时留首帧
    let poster = Arc::new(Mutex::new(None::<(Vec<u8>, u32, u32)>));
    let th_poster = poster.clone();
    let th_audio = audio;
    let th_cfg_pre = cfg_pre;
    let recorder = std::thread::spawn(move || {
        // 音频预热（预估 MP4）：armed 等待期就起采集/编码管线（Linux 为
        // 子进程，Win/mac 为线程），把秒级起流延迟挡在录制零点之前；零点
        // 未定期间混写线程丢弃 PCM。armed 取消时 Drop 自动收尾
        let mut audio_h: Option<lscreen_record::AudioHandle> = if mp4_guess {
            match resolve_audio_choice(&th_audio, &th_cfg_pre) {
                Ok(Some(src)) => match lscreen_record::start_audio(src) {
                    Ok(h) => Some(h),
                    Err(e) => {
                        th_status.lock().unwrap().done = true;
                        return (0.0, Err(e), PathBuf::new(), false);
                    }
                },
                Ok(None) => None,
                Err(e) => {
                    th_status.lock().unwrap().done = true;
                    return (
                        0.0,
                        Err(lscreen_record::RecordError(e)),
                        PathBuf::new(),
                        false,
                    );
                }
            }
        } else {
            None
        };

        // armed：等待用户点「开始」/按 Enter；stop 先到（Esc/关窗/Ctrl+C）= 取消
        while !th_started.load(Ordering::Relaxed) && !th_stop.load(Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        if !th_started.load(Ordering::Relaxed) {
            th_status.lock().unwrap().done = true;
            return (
                0.0,
                Err(lscreen_record::RecordError("已取消".into())),
                PathBuf::new(),
                false,
            );
        }
        // 格式/路径在 armed 确认后才定案：状态窗的齿轮可打开配置面板，
        // armed 阶段改的录制格式/保存目录对本次录制生效（CLI --mp4 仍优先）
        let cfg = config::Config::load();
        let mp4_final = mp4_out || cfg.record_mp4();
        let quality = quality.unwrap_or(if mp4_final { 4000 } else { 90 });
        let bad_quality = if mp4_final {
            !(200..=50_000).contains(&quality)
        } else {
            !(1..=100).contains(&quality)
        };
        if bad_quality {
            th_status.lock().unwrap().done = true;
            return (
                0.0,
                Err(lscreen_record::RecordError(
                    "无效的 --quality（GIF 应为 1-100；MP4 为目标码率 kbps 200-50000）".into(),
                )),
                PathBuf::new(),
                false,
            );
        }
        let ext = if mp4_final { "mp4" } else { "gif" };
        let path = output.unwrap_or_else(|| export::default_save_path(ext));
        if mp4_final {
            // 扩展名提醒（不强制改写：用户可能故意用别的名字）
            if path.extension().is_some_and(|e| e != "mp4") {
                eprintln!("提示: --mp4 输出建议使用 .mp4 扩展名");
            }
        } else if path.extension().is_some_and(|e| e != "gif") {
            eprintln!("提示: GIF 输出建议使用 .gif 扩展名");
        }
        // 音频最终决策（armed 后配置已重读，齿轮可能改过音频默认/格式）：
        // - 最终 GIF：CLI 显式音频 = 参数矛盾直接报错；配置默认 = 忽略
        // - 最终 MP4：与预热源一致则沿用；变化/未预热则此刻（重）开——
        //   此刻起流的管线由补静音对齐，仅头部 ~2s 静音（Linux 起流延迟）
        let audio_h = if !mp4_final {
            if th_audio.as_deref().is_some_and(|a| a != "off") {
                th_status.lock().unwrap().done = true;
                return (
                    0.0,
                    Err(lscreen_record::RecordError(
                        "--audio 需要 MP4 格式（GIF 不含音轨）：请加 --mp4 或在配置中改用 MP4"
                            .into(),
                    )),
                    PathBuf::new(),
                    false,
                );
            }
            None
        } else {
            let want = match resolve_audio_choice(&th_audio, &cfg) {
                Ok(w) => w,
                Err(e) => {
                    th_status.lock().unwrap().done = true;
                    return (
                        0.0,
                        Err(lscreen_record::RecordError(e)),
                        PathBuf::new(),
                        false,
                    );
                }
            };
            match (audio_h.take(), want) {
                (Some(h), Some(src)) if h.source() == src => Some(h),
                (_, Some(src)) => match lscreen_record::start_audio(src) {
                    Ok(h) => Some(h),
                    Err(e) => {
                        th_status.lock().unwrap().done = true;
                        return (0.0, Err(e), PathBuf::new(), false);
                    }
                },
                (_, None) => None,
            }
        };
        let start = std::time::Instant::now();
        // 采帧闭包的公共上下文（M14 收敛）：GIF/MP4 分支原先各复制一份
        // 「截屏 → 计数 → poster → 状态上报」，点击高亮接入时收敛为单一实现，
        // 避免分支间复制漂移。两个 move 闭包各持一份实例（分支互斥）
        /// 首帧 poster 暂存槽（历史缩略图用）
        type PosterSlot = Arc<Mutex<Option<(Vec<u8>, u32, u32)>>>;
        struct GrabCtx {
            region: (i32, i32, u32, u32),
            frames: usize,
            poster: PosterSlot,
            status: Arc<Mutex<record_ui::RecordStatus>>,
            hl: click_hl::ClickHighlight,
            start: std::time::Instant,
        }
        impl GrabCtx {
            fn grab(&mut self) -> lscreen_record::Result<(Vec<u8>, u32, u32)> {
                let shot = lscreen_capture::capture_region(
                    self.region.0,
                    self.region.1,
                    self.region.2,
                    self.region.3,
                )
                .map_err(|e| lscreen_record::RecordError(e.to_string()))?;
                self.frames += 1;
                if self.frames == 1 {
                    // 首帧 poster（历史缩略图）：在高亮叠加前留档，恒为纯净帧
                    *self.poster.lock().unwrap() =
                        Some((shot.rgba.clone(), shot.width, shot.height));
                }
                let (mut rgba, w, h) = (shot.rgba, shot.width, shot.height);
                self.hl.on_frame(&mut rgba, w, h);
                let mut st = self.status.lock().unwrap();
                st.elapsed = self.start.elapsed().as_secs_f32();
                st.frames = self.frames;
                Ok((rgba, w, h))
            }
        }
        let mk_grab = || GrabCtx {
            region: (x, y, w, h),
            frames: 0,
            poster: th_poster.clone(),
            status: th_status.clone(),
            hl: click_hl::ClickHighlight::new(cfg.record_click_highlight, (x, y)),
            start,
        };
        let result = if mp4_final {
            let mut ctx = mk_grab();
            lscreen_record::record_mp4(
                move || ctx.grab(),
                &lscreen_record::Mp4Options {
                    fps,
                    bitrate_kbps: quality as u32,
                },
                th_duration,
                &th_stop,
                &path,
                audio_h,
            )
        } else {
            let mut ctx = mk_grab();
            lscreen_record::record_gif(
                move || ctx.grab(),
                &lscreen_record::GifOptions {
                    fps,
                    quality: quality as u8,
                },
                th_duration,
                &th_stop,
                &path,
            )
        };
        // 无论成败，都让状态窗口知道录制已结束（自然到时/出错/被停止）
        th_status.lock().unwrap().done = true;
        (
            start.elapsed().as_secs_f32(),
            result,
            path,
            cfg.open_dir_after_save,
        )
    });

    // 状态窗口：停止按钮/Esc 置 stop；窗口被关（含 done 自动关）后收尾。
    // 无边框 + 暗色自绘面板（record_ui）：无系统标题栏的一块小黑板，
    // 头部区域可拖动移动；位置避让选区（状态窗若压在选区上会被录进成品，M10）
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_app_id("lscreen")
        .with_inner_size([320.0, 150.0])
        .with_resizable(false)
        .with_decorations(false)
        .with_transparent(false)
        .with_always_on_top()
        .with_title("lscreen 录制");
    let mut overlap_hint = false;
    // 仅 Linux X11 用显式坐标摆放：egui/winit 的窗口位置是逻辑点，X11 下
    // 恒等于根窗口物理像素（本仓库 Screenshot.scale 亦按 1.0 处理）；
    // Win/mac 多屏 DPI 换算不可靠，维持 WM 默认摆放
    if cfg!(target_os = "linux") {
        if let Some((dx, dy, dw, dh)) = lscreen_capture::monitor_bounds() {
            let ((px, py), overlap) = status_window_pos(
                (x as f32, y as f32, w as f32, h as f32),
                (dx as f32, dy as f32, dw as f32, dh as f32),
                (320.0, 150.0),
            );
            viewport = viewport.with_position(eframe::egui::Pos2::new(px, py));
            overlap_hint = overlap;
        }
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    let app_stop = stop.clone();
    let app_start = started.clone();
    let app_status = status.clone();
    run_eframe(
        "lscreen-record-status",
        options,
        Box::new(move |cc| {
            Ok(Box::new(record_ui::RecordApp::new(
                cc,
                app_stop,
                app_start,
                app_status,
                secs,
                false,
                overlap_hint,
            )))
        }),
    )?;

    // 事件循环退出（用户停止/窗口关闭/录制完成自动关）：确保录制线程收尾
    stop.store(true, Ordering::Relaxed);
    let cancelled = !started.load(Ordering::Relaxed);
    let (_elapsed, result, path, open_dir) = recorder
        .join()
        .map_err(|_| "录制线程异常退出".to_string())?;
    // 边框闪烁线程收尾（join 保证边条窗口在进程退出前销毁）
    blink_stop.store(true, Ordering::Relaxed);
    if let Some(h) = blink_handle {
        let _ = h.join();
    }
    let frames = match result {
        Ok(f) => f,
        // armed 阶段取消（Esc/关窗/Ctrl+C）：静默退出，不是错误
        Err(_) if cancelled => return Ok(()),
        Err(e) => return Err(e.to_string()),
    };
    eprintln!("已录制 {frames} 帧");
    println!("{}", path.display());
    // 保存后自动打开所在目录（配置项，截图 GUI 保存路径同款行为）。
    // open_dir 取自 armed 后的配置快照，与本次产物目录一致
    if open_dir {
        if let Some(dir) = path.parent() {
            export::open_in_file_manager(dir);
        }
    }
    // 录屏入历史（M11）：把首帧 poster 另存 PNG 并记一条，source 指向实际
    // GIF/MP4 文件供「打开目录并选中」定位
    if let Some((rgba, w, h)) = poster.lock().unwrap().take() {
        let poster_path = poster_path(&path);
        if let Ok(saved) = export::save_png(&rgba, w, h, &poster_path) {
            history::record_file(&saved, history::Kind::Record, Some(&path));
        }
    }
    Ok(())
}

/// 录屏首帧 poster 路径：与产物同目录、同名、`_poster.png` 后缀。
fn poster_path(video: &std::path::Path) -> PathBuf {
    let stem = video
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "lscreen_poster".to_string());
    video
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join(format!("{stem}_poster.png"))
}

/// [`wait_scroll_settled`] 的附加观测：区分「滚轮没生效」与「滚到底」
struct SettleWait {
    /// 采帧窗口内画面是否真的动过（false = 滚轮事件没落地/页面不响应）
    moved: bool,
    /// 实际采帧轮数
    polls: u32,
    /// 动画在预算内没停稳（页面有持续动画/惯性未收尾）
    timed_out: bool,
}

/// 两帧是否有可辨差异：抽样比较（每 8 像素取 1），差异 ≥ 0.05% 才算动过。
/// 阈值与旧 wait_stable 一致——亚像素 AA 抖动不应被判成「滚动」。
fn frames_differ(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return true;
    }
    let n = a.len() / 4;
    let mut diff = 0usize;
    for i in (0..n).step_by(8) {
        if a[i * 4..i * 4 + 3] != b[i * 4..i * 4 + 3] {
            diff += 1;
            if diff * 2000 >= n {
                return true;
            }
        }
    }
    false
}

/// 滚动一步后等画面落定：**先等滚动真正开始**，再等动画收尾，返回最终帧。
///
/// 旧实现是「固定 pause 后连拍两帧，认为没差就是稳定」——mac 浏览器在
/// 指针 warp 后常把**首个滚轮事件吞掉**（真机 2026-11-27 定量复现：
/// 连续注入 4 格，前 1-2 格画面纹丝不动），平滑滚动动画也可能晚于
/// `pause` 才起步。此时两帧都还是滚动前的静止画面 → 误判 NoChange，
/// 于是在页面顶部直接退化成普通截图（用户反馈「最上面滑动不了」）。
/// 现在把「起步」与「收尾」分开看：起步预算内一直没动 → `moved=false`
/// 交调用方决定重试；动过之后按连续两帧无差异收尾。
fn wait_scroll_settled(
    prev: &lscreen_capture::Screenshot,
    region: (i32, i32, u32, u32),
    start_budget: std::time::Duration,
    settle_budget: std::time::Duration,
    stop: &std::sync::atomic::AtomicBool,
) -> lscreen_capture::Result<(lscreen_capture::Screenshot, SettleWait)> {
    use std::sync::atomic::Ordering;
    let (x, y, w, h) = region;
    const POLL: std::time::Duration = std::time::Duration::from_millis(50);
    let mut sw = SettleWait {
        moved: false,
        polls: 0,
        timed_out: false,
    };
    let mut cur = lscreen_capture::capture_region(x, y, w, h)?;
    // 阶段 1：等滚动起步
    let t0 = std::time::Instant::now();
    while !frames_differ(&prev.rgba, &cur.rgba) {
        if stop.load(Ordering::Relaxed) || t0.elapsed() >= start_budget {
            return Ok((cur, sw));
        }
        std::thread::sleep(POLL);
        cur = lscreen_capture::capture_region(x, y, w, h)?;
        sw.polls += 1;
    }
    sw.moved = true;
    // 阶段 2：等动画收尾（连续两帧无差异）。判稳后还要过一道**宽限期
    // 复查**：我们的采帧（CGWindowListCreateImage）会短暂拖住窗口合成器，
    // 平滑滚动动画可能在采帧间隙停顿 ~100-300ms——两帧恰好相同被误判成
    // 稳定，动画随后自己走完，末段内容全部丢失（真机 2026-11-28：8 格
    // 只追加 14 行、页面实际到底差 35 行，短页长图恒缺尾）。复查必须
    // **不采帧地静置** GRACE 再拍：静止窗口拉长到 ~200ms 才算真稳。
    const GRACE: std::time::Duration = std::time::Duration::from_millis(150);
    let t1 = std::time::Instant::now();
    loop {
        if stop.load(Ordering::Relaxed) || t1.elapsed() >= settle_budget {
            sw.timed_out = true;
            return Ok((cur, sw));
        }
        std::thread::sleep(POLL);
        let next = lscreen_capture::capture_region(x, y, w, h)?;
        sw.polls += 1;
        if !frames_differ(&cur.rgba, &next.rgba) {
            if t1.elapsed() + GRACE >= settle_budget {
                return Ok((next, sw)); // 预算不够复查，按现状交付
            }
            std::thread::sleep(GRACE);
            let recheck = lscreen_capture::capture_region(x, y, w, h)?;
            sw.polls += 1;
            if !frames_differ(&next.rgba, &recheck.rgba) {
                return Ok((recheck, sw));
            }
            // 动画在「稳定」判定后仍在走：以复查帧为基准继续等收尾
            cur = recheck;
            continue;
        }
        cur = next;
    }
}

/// 起拍前等画面稳定：先等基准 `pause`，然后每 80ms 比对一次抽样差异，
/// 无差异即认为（用户手动定位后的）残余惯性/滚动动画已收尾。`budget` 是
/// 等待上限——超时返回当前帧：页面有持续动画（视频/动图）时不能无限等，
/// 拼接器自身的 Mismatch 保护会兜底。v0.8.0 的固定 pause 在 mac/Win
/// 浏览器平滑滚动（惯性动画 ~300-500ms）下截图是动画中间态，尾部块匹配
/// 错位 → 长图重影/断段（mac 真机点验 2026-09-19）
///
/// 只用于**起拍前**；每一步滚动后的采帧走 [`wait_scroll_settled`]（它额外
/// 处理「滚动还没起步」）。
fn wait_stable(
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    pause: std::time::Duration,
    budget: std::time::Duration,
    stop: &std::sync::atomic::AtomicBool,
) -> lscreen_capture::Result<lscreen_capture::Screenshot> {
    use std::sync::atomic::Ordering;
    std::thread::sleep(pause);
    let mut prev = lscreen_capture::capture_region(x, y, w, h)?;
    let start = std::time::Instant::now();
    loop {
        if stop.load(Ordering::Relaxed) || start.elapsed() >= budget {
            return Ok(prev);
        }
        std::thread::sleep(std::time::Duration::from_millis(80));
        let cur = lscreen_capture::capture_region(x, y, w, h)?;
        if !frames_differ(&prev.rgba, &cur.rgba) {
            return Ok(cur);
        }
        prev = cur;
    }
}

/// 滚动长截图（M4）：框选区域 → 自动滚动 → 帧间拼接 → 长图 PNG。
/// 指针被移到区域中心驱动窗口滚动（XTest 滚轮事件落在指针下的窗口），
/// 结束后恢复原位置。停止条件：连续两帧无变化（滚到底）/内容匹配失败
/// （悬浮头等）/步数用尽/用户停止。
fn run_scroll(
    region: Option<String>,
    steps: u32,
    clicks: u32,
    pause_ms: u64,
    output: Option<PathBuf>,
) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    ensure_screen_capture_authorized()?;
    #[cfg(target_os = "macos")]
    ensure_accessibility_authorized()?;
    if !(1..=1000).contains(&steps) {
        return Err("无效的 --steps（应为 1-1000）".into());
    }
    if !(1..=9).contains(&clicks) {
        return Err("无效的 --clicks（应为 1-9）".into());
    }
    if !(50..=2000).contains(&pause_ms) {
        return Err("无效的 --pause-ms（应为 50-2000）".into());
    }
    let (x, y, w, h) = match region {
        Some(s) => {
            let r = parse_region(&s)?;
            (
                r.min.x as i32,
                r.min.y as i32,
                r.width() as u32,
                r.height() as u32,
            )
        }
        None => {
            // 无区域时已被上游交互框选填充；防御性兜底：主屏
            let shot = lscreen_capture::capture_primary().map_err(|e| e.to_string())?;
            (shot.origin.0, shot.origin.1, shot.width, shot.height)
        }
    };

    // 选区边框：静态红边标出正在滚动截取的区域（与录屏同款 override-redirect
    // 边条，画在选区外侧 2px 绝不污染采帧）。guard 存活整个滚动+拼接过程，
    // run_scroll 返回（拼接完成、预览已 spawn）时 Drop 销毁。平台不支持则 None。
    let _border = lscreen_capture::record_border(x, y, w, h);

    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop = stop.clone();
        let _ = ctrlc::set_handler(move || stop.store(true, Ordering::Relaxed));
    }
    let status = Arc::new(Mutex::new(record_ui::RecordStatus::default()));
    let explicit_out = output.is_some();
    let path = output.unwrap_or_else(|| export::default_save_path("png"));

    // 拼接线程：滚动 + 采帧 + 匹配；状态窗口显示进度
    let (th_stop, th_status, th_path) = (stop.clone(), status.clone(), path.clone());
    let started = Arc::new(AtomicBool::new(false));
    let th_started = started.clone();
    // 到底检测（尾部补拍用）+ 末帧槽（补拍重叠验证的基准帧）
    let bottom_hit = Arc::new(AtomicBool::new(false));
    let th_bottom = bottom_hit.clone();
    let last_shot = Arc::new(Mutex::new(None::<lscreen_capture::Screenshot>));
    let th_last = last_shot.clone();
    let pause = std::time::Duration::from_millis(pause_ms);
    let stitcher = std::thread::spawn(
        move || -> std::result::Result<lscreen_record::scroll::ScrollStitcher, String> {
            // armed：等用户点「开始滚动」/按 Enter。用户需要时间把目标窗口
            // 摆好、定位到内容顶部（真机反馈：框选完立即自动滚太突兀）；
            // stop 先到（Esc/关窗/Ctrl+C）= 取消，静默退出
            while !th_started.load(Ordering::Relaxed) && !th_stop.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            if !th_started.load(Ordering::Relaxed) {
                th_status.lock().unwrap().done = true;
                return Err("已取消".into());
            }
            // 指针移到区域中心驱动滚动，结束恢复原位（尽量不打扰用户）。
            // 主体收进闭包：任何错误路径都必须走到收尾（恢复指针 + 置 done
            // 让状态窗口自动关），提前 return 会让窗口挂死等用户手关
            let dbg = std::env::var_os("LSCREEN_SCROLL_DEBUG").is_some();
            let orig_pos = lscreen_capture::cursor_position();
            let result = (|| {
                // 起拍前先等画面静止：用户在 armed 期间定位内容（这正是该
                // 阶段的用途），但手动滚动的惯性滑动可持续 ~2s——带着残余
                // 动量采首帧时，第一步的实际位移 = 惯性剩余 + 合成滚轮位移，
                // 轻松超过可匹配预算 → 首步 Mismatch（真机 2026-09-19：滚完
                // 立刻点「开始滚动」必现）。页面有持续动画时等不到静止：
                // 预算到点照常开拍（拼接器 Mismatch 保护兜底）。
                let first = wait_stable(
                    x,
                    y,
                    w,
                    h,
                    pause,
                    std::time::Duration::from_millis(2500),
                    &th_stop,
                )
                .map_err(|e| e.to_string())?;
                let mut st = lscreen_record::scroll::ScrollStitcher::new(
                    &first.rgba,
                    first.width,
                    first.height,
                )
                .map_err(|e| e.to_string())?;
                {
                    let mut s = th_status.lock().unwrap();
                    s.height = st.height();
                    s.frames = 0;
                }
                let _ = lscreen_capture::warp_pointer(x + w as i32 / 2, y + h as i32 / 2);
                // 给 WM 一点时间完成指针移动与焦点切换
                std::thread::sleep(std::time::Duration::from_millis(150));
                if dbg {
                    match lscreen_capture::cursor_position() {
                        Some((cx, cy)) => eprintln!(
                            "lscreen scroll[debug]: region=({x},{y},{w},{h}) warp=({}, {}) cursor=({cx},{cy})",
                            x + w as i32 / 2,
                            y + h as i32 / 2
                        ),
                        None => eprintln!("lscreen scroll[debug]: region=({x},{y},{w},{h}) cursor 查询不可用"),
                    }
                }

                let mut no_change = 0u32;
                let mut scrolled = false;
                // 归因观测：页面动过 / 发生过 Mismatch
                let mut page_moved = false;
                let mut mismatched = false;
                // 闭环校准：不同浏览器对「一格」的解释差很多（mac 真机定量
                // 2026-11-27：Edge 行单位 40px/格；早期像素单位被当行解释
                // 达 ~408px/格）。首步只滚 1 格实测位移，之后按「预算一半」
                // 自适应格数；--clicks 语义为上限。固定格数在矮选区下单步
                // 就把尾块整块滚出画面（首步 Mismatch，真机 2026-09-19）。
                let mut notches = 1i32;
                let mut est_shift = 0f32; // 实测每格位移（物理px），EWMA
                                          // 起步预算：指针 warp 后首个滚轮事件常被系统吞掉
                                          // （真机 2026-11-27：连续 4 格前 1-2 格画面不动），
                                          // 再加浏览器平滑滚动的起步延迟
                let start_budget = (pause + std::time::Duration::from_millis(300))
                    .min(std::time::Duration::from_millis(800));
                // 每步稳定等待预算：pause×4（上限 1.2s）
                let step_budget = (pause * 4).min(std::time::Duration::from_millis(1200));
                // 拼接器参考帧：上一个被喂进去的帧（首个 = 起拍帧）
                let mut last_frame = first;
                for step in 1..=steps {
                    if th_stop.load(Ordering::Relaxed) {
                        break;
                    }
                    lscreen_capture::scroll_wheel(-notches).map_err(|e| e.to_string())?;
                    // 先等滚动真起步，再等动画收尾：固定 pause 后连拍两帧的
                    // 旧做法会把「事件被吞/动画未起步」误判成 NoChange，
                    // 在页面顶部直接退化成普通截图（真机反馈「最上面滑不动」）
                    let (frame, sw) = wait_scroll_settled(
                        &last_frame,
                        (x, y, w, h),
                        start_budget,
                        step_budget,
                        &th_stop,
                    )
                    .map_err(|e| e.to_string())?;
                    if !sw.moved {
                        // 画面纹丝不动：滚轮没生效。还没拼上任何内容时多给
                        // 几次机会（首个事件被吞是常态），已拼过则视为到底
                        no_change += 1;
                        let patience = if scrolled { 2 } else { 4 };
                        if dbg {
                            eprintln!(
                                "lscreen scroll[debug]: step {step} notches={notches} 未动（no_change={no_change}/{patience}）"
                            );
                        }
                        if no_change >= patience {
                            if scrolled {
                                th_bottom.store(true, Ordering::Relaxed);
                            }
                            break;
                        }
                        continue; // 画面没变，不喂拼接器
                    }
                    let outcome = st
                        .push(&frame.rgba, frame.width, frame.height)
                        .map_err(|e| e.to_string())?;
                    last_frame = frame.clone();
                    *th_last.lock().unwrap() = Some(frame);
                    {
                        let mut s = th_status.lock().unwrap();
                        s.frames = step as usize;
                        s.height = st.height();
                    }
                    if dbg {
                        eprintln!(
                            "lscreen scroll[debug]: step {step} notches={notches} wait(polls={}, timeout={}) {outcome:?} height={}",
                            sw.polls,
                            sw.timed_out,
                            st.height()
                        );
                    }
                    page_moved = true;
                    match outcome {
                        lscreen_record::scroll::ScrollOutcome::Appended(n) => {
                            no_change = 0;
                            scrolled = true;
                            // Appended(n) ≈ 本步实际位移：校准下一步格数，
                            // 目标位移 = 可匹配预算的一半（留平滑滚动余量）
                            if n > 0 {
                                let measured = n as f32 / notches as f32;
                                est_shift = if est_shift > 0.0 {
                                    est_shift * 0.6 + measured * 0.4
                                } else {
                                    measured
                                };
                                let target = st.max_shift() as f32 * 0.5;
                                notches =
                                    ((target / est_shift).round() as i32).clamp(1, clicks as i32);
                            }
                        }
                        lscreen_record::scroll::ScrollOutcome::NoChange => {
                            no_change += 1;
                            // 连续两帧无新增 = 已滚到底（或窗口不滚动）
                            if no_change >= 2 {
                                break;
                            }
                        }
                        // 内容突变（悬浮表头/动画/弹窗）：保留已有结果停止
                        lscreen_record::scroll::ScrollOutcome::Mismatch => {
                            if !scrolled {
                                mismatched = true;
                            }
                            break;
                        }
                    }
                }
                if !scrolled {
                    // 未拼上任何内容的常见成因表现不同，分别给可行动的归因
                    // （都退化成「普通区域截图」交给预览）：
                    // - 画面全程静止：滚轮没生效（指针落点下无可滚内容/已在
                    //   底部/窗口不响应合成滚轮）
                    // - 画面在滚但无进展：尾块（选区底部 1/6）压在固定内容上
                    //   恒 NoChange，或首步位移超预算 Mismatch
                    // 退化成「普通区域截图」是有意设计：不是致命错误——那样
                    // 状态窗一关什么都不剩，用户以为崩了。st 里已有框选区域
                    // 的第一帧，交给预览用户至少拿到刚框的那块图。
                    if mismatched {
                        eprintln!("lscreen: 内容匹配失败——单步滚动位移超过选区可匹配范围（选区太矮），或悬浮元素/内容突变入镜；把选区框高一些再试；按普通区域截图处理");
                    } else if page_moved {
                        eprintln!("lscreen: 画面在滚动但拼接无进展——选区底部压着固定/悬浮内容（输入条/工具栏/页脚），把选区底部移到会滚动的内容上再试；按普通区域截图处理");
                    } else {
                        eprintln!("lscreen: 未检测到滚动（画面无变化：指针落点下无可滚内容或已在底部），按普通区域截图处理");
                    }
                }
                Ok(st)
            })();
            if let Some((px, py)) = orig_pos {
                let _ = lscreen_capture::warp_pointer(px, py);
            }
            // 无论成败都让状态窗口自动关（对齐 run_record 的收尾语义）
            th_status.lock().unwrap().done = true;
            result
        },
    );

    // 状态窗口：停止按钮/Esc/关窗置 stop；拼接线程 done 后自动关。
    // 位置必须显式给：winit 在 mac 对未指定位置的窗口一律 center()
    // （winit 0.30 window_delegate.rs），置顶状态窗恰好盖住屏幕中心——
    // 交互框选的区域中心常在同一点，拼接线程把指针 warp 到选区中心后，
    // 合成滚轮事件按「指针下最顶层窗口」全被状态窗吃掉，内容不动 →
    // 拼接全程 NoChange → 退化为普通截图（真机点验 2026-09-19）。
    // 摆到选区外（平台无此需求则 None = 沿用默认位置）。
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_app_id("lscreen")
        .with_inner_size([320.0, 150.0])
        .with_resizable(false)
        .with_always_on_top()
        .with_title("lscreen 滚动截图");
    if let Some((px, py)) =
        lscreen_capture::status_window_origin(x, y, w as i32, h as i32, 320.0, 150.0)
    {
        viewport = viewport.with_position(eframe::egui::pos2(px, py));
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    let app_stop = stop.clone();
    let app_status = status.clone();
    let app_start = started.clone();
    run_eframe(
        "lscreen-scroll-status",
        options,
        Box::new(move |cc| {
            Ok(Box::new(record_ui::RecordApp::new(
                cc,
                app_stop,
                app_start,
                app_status,
                steps as f32,
                true,
                false,
            )))
        }),
    )?;

    // 事件循环退出（用户停止/窗口关闭）：收尾拼接线程
    stop.store(true, Ordering::Relaxed);
    let cancelled = !started.load(Ordering::Relaxed);
    let result = stitcher
        .join()
        .map_err(|_| "拼接线程异常退出".to_string())?;
    // armed 阶段取消（Esc/关窗/Ctrl+C）：静默退出，不是错误
    let st = match result {
        Ok(s) => s,
        Err(_) if cancelled => return Ok(()),
        Err(e) => return Err(e),
    };
    let (mut img, mut ih) = (st.image().to_vec(), st.height());
    let iw = st.width();
    // 尾部补拍：页面到底后，选区（钉在视口内固定位置）看不到视口底部
    // 之下、但仍在窗口内容区里的最后一段页面——选区高度 < 浏览器视口时
    // 这段恒缺（真机 2026-11-28：选区 475px、视口 816px，长图恒短 ~341px）。
    // 窗口内容区延伸到窗口底缘，补拍选区下缘→窗口底缘的屏幕条即是页面
    // 尾段：几何上必然与已拼内容首尾相接（页面静止于 maxScroll），先重叠
    // 验证再追加，任何异常（窗口识别错/页面被手动滚动）都会验证失败并
    // 安全跳过。边框条画在选区外扩 2px 处、会入镜，先拆掉。
    if bottom_hit.load(Ordering::Relaxed) {
        let dbg = std::env::var_os("LSCREEN_SCROLL_DEBUG").is_some();
        drop(_border);
        let warp_pt = (x + w as i32 / 2, y + h as i32 / 2);
        let target = lscreen_capture::list_windows().into_iter().find(|wd| {
            warp_pt.0 >= wd.x
                && warp_pt.0 < wd.x + wd.width as i32
                && warp_pt.1 >= wd.y
                && warp_pt.1 < wd.y + wd.height as i32
        });
        if let Some(wd) = target {
            let extra = (wd.y + wd.height as i32) - (y + h as i32);
            // OV：补拍条顶部与末帧底部重叠验证的行数（同屏同刻内容，页面
            // 静止时应逐像素一致）
            let ov = (h / 2).min(48) as usize;
            if dbg {
                eprintln!(
                    "lscreen scroll[debug]: 尾部补拍 extra={extra} ov={ov} 窗口=({},{},{},{})",
                    wd.x, wd.y, wd.width, wd.height
                );
            }
            if extra >= 8 {
                match lscreen_capture::capture_region(
                    x,
                    y + h as i32 - ov as i32,
                    w,
                    extra as u32 + ov as u32,
                ) {
                    Ok(strip) => {
                        let ok = last_shot.lock().unwrap().as_ref().is_some_and(|lf| {
                            strip.height as usize >= ov
                                && lf.height as usize >= ov
                                && !frames_differ(
                                    &lf.rgba
                                        [(((lf.height as usize) - ov) * lf.width as usize * 4)..],
                                    &strip.rgba[..ov * strip.width as usize * 4],
                                )
                        });
                        if ok {
                            let add_rows = strip.height as usize - ov;
                            img.extend_from_slice(&strip.rgba[ov * strip.width as usize * 4..]);
                            ih += add_rows as u32;
                            if dbg {
                                eprintln!("lscreen scroll[debug]: 尾部补拍追加 {add_rows} 行");
                            }
                        } else if dbg {
                            eprintln!("lscreen scroll[debug]: 尾部补拍重叠验证未过，跳过");
                        }
                    }
                    Err(e) if dbg => eprintln!("lscreen scroll[debug]: 尾部补拍采帧失败：{e}"),
                    Err(_) => {}
                }
            }
        } else if dbg {
            eprintln!("lscreen scroll[debug]: 尾部补拍未找到指针下窗口，跳过");
        }
    }
    // GPU 单纹理高度上限普遍 8192/16384：超限截断保预览可用（纹理被驱动
    // 静默裁剪更糟），不静默——stderr 明示
    const MAX_H: u32 = 8192;
    if ih > MAX_H {
        img.truncate((iw * MAX_H) as usize * 4);
        ih = MAX_H;
        eprintln!("lscreen: 长图超过 {MAX_H}px，已截断（建议分多次滚动截图）");
    }

    match explicit_out {
        // 显式 -o：脚本用法，直接落盘（保持旧行为）
        true => {
            let saved = export::save_png(&img, iw, ih, &th_path)?;
            eprintln!("已拼接长图 {iw}×{ih}");
            println!("{}", saved.display());
            history::record_file(&saved, history::Kind::Shot, Some(&saved));
            // 保存后自动打开所在目录（与截图/录屏保存同款配置行为）
            if config::Config::load().open_dir_after_save {
                if let Some(dir) = saved.parent() {
                    export::open_in_file_manager(dir);
                }
            }
            Ok(())
        }
        // 默认：打开标注预览窗口（复用截图标注会话：全工具标注 +
        // 保存/复制/贴图/OCR/二维码，Esc 退出）。预览放独立进程：本进程
        // 已跑过状态窗的事件循环，macOS 同进程跑不了第二个循环（同
        // pick_region_interactive 的转交理由）；PNG 经 stdin 传递，不落
        // 临时文件（与托盘贴图同款通道）
        false => {
            let full = image::RgbaImage::from_raw(iw, ih, img)
                .ok_or_else(|| "拼接结果尺寸不一致".to_string())?;
            let mut png = Vec::new();
            full.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                .map_err(|e| format!("编码预览 PNG 失败: {e}"))?;
            spawn_annotate_stdin(&png, None)
        }
    }
}

/// 把拼接结果 PNG 经 stdin 交给独立的标注预览进程（见 run_annotate）。
/// 子进程先读完 stdin 再开窗，write_all 阻塞到对端读走为止，无死锁。
/// `from_pin` = 从贴图「编辑」接力时的原贴图位置（屏幕逻辑点）与缩放比：
/// 标注窗 OCR 成功后按它把「贴图 + 结果面板」合体窗钉回原位；滚动拼接
/// 预览传 None（OCR 仍走独立结果窗口）。
pub(crate) fn spawn_annotate_stdin(
    png: &[u8],
    from_pin: Option<(f32, f32, f32)>,
) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = Command::new(exe);
    cmd.arg("annotate");
    if let Some((x, y, scale)) = from_pin {
        cmd.arg("--from-pin-pos").arg(format!("{x},{y}"));
        cmd.arg("--from-pin-scale").arg(scale.to_string());
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| format!("启动预览进程失败: {e}"))?;
    child
        .stdin
        .take()
        .ok_or_else(|| "无法写入预览进程".to_string())?
        .write_all(png)
        .map_err(|e| format!("写入预览进程失败: {e}"))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// 把 PNG 文件交给独立贴图进程（OCR 识别成功后的贴图交付，见 ui::scan_ocr）：
/// 原图钉回选区原位，识别全文经 `ocr_text`（临时文本文件，见
/// `--ocr-text`）一并带入——贴图右侧面板默认展开显示结果，单进程交付。
/// pin 多开是刻意语义（M9），单例不拦。
pub(crate) fn spawn_pin_file(
    path: &std::path::Path,
    pos: (f32, f32),
    scale: f32,
    ocr_text: Option<&std::path::Path>,
) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut args = vec![
        "pin".to_string(),
        "-i".to_string(),
        path.to_string_lossy().to_string(),
        "--pos".to_string(),
        format!("{},{}", pos.0, pos.1),
        "--scale".to_string(),
        format!("{scale}"),
    ];
    if let Some(t) = ocr_text {
        args.push("--ocr-text".to_string());
        args.push(t.to_string_lossy().to_string());
    }
    let mut child = std::process::Command::new(exe)
        .args(&args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("启动贴图进程失败: {e}"))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// 标注预览窗口：把已有图片开进带完整工具栏的标注窗（保存/复制/贴图/
/// OCR/二维码）。滚动截图拼接结果的内部预览入口——独立进程跑，因为拼接
/// 进程已消耗过自己的事件循环额度（macOS 限制），见 run_scroll。
fn run_annotate(
    input: Option<PathBuf>,
    from_pin_pos: Option<String>,
    from_pin_scale: Option<f32>,
) -> Result<(), String> {
    // 从贴图「编辑」接力：位置与缩放必须成对给出，否则不是接力场景
    let from_pin = match (from_pin_pos, from_pin_scale) {
        (Some(pos), Some(scale)) => {
            let p = parse_pos(&pos)?;
            if !scale.is_finite() || scale <= 0.0 {
                return Err("无效的 --from-pin-scale（应为正数）".into());
            }
            Some((p.x, p.y, scale))
        }
        _ => None,
    };
    // 标注窗**不持 Overlay 锁**（2026-11-19 起）：它的产物是「已有图片 +
    // 标注」，不像 pick/record/scroll 那样以干净屏幕像素为前提，无需与截图
    // 覆盖层互斥。之前持锁导致「标注窗开着时按 F1 毫无反应」——F1 的 gui
    // 抢同一把锁失败便静默退出。现在两者分离，标注窗可与截图覆盖层并存，
    // 多个标注窗之间也不互斥（与 pin 多开一致）。
    // stdin 场景（滚动拼接转交）仍必须先读完再建窗——父进程 write_all
    // 阻塞在对端，提前退出会把父进程卡死。
    let img = match input {
        Some(path) => image::open(&path)
            .map_err(|e| format!("无法读取 {}: {e}", path.display()))?
            .into_rgba8(),
        None => {
            let mut buf = Vec::new();
            std::io::Read::read_to_end(&mut std::io::stdin(), &mut buf)
                .map_err(|e| format!("读取 stdin 失败: {e}"))?;
            image::load_from_memory(&buf)
                .map_err(|e| format!("stdin 不是有效图片: {e}"))?
                .into_rgba8()
        }
    };
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return Err("空图片".into());
    }
    let rgba = img.into_raw();
    // 窗口尺寸与原先进程内预览同款：缩到 60%/50% 并夹到可用范围；宽度
    // 下限 = 单行工具栏实测需求（toolbar::MIN_SINGLE_ROW_WINDOW_W，R10
    // 实测兜底，宁宽勿换行——v0.13 的 640/800 双值已容不下现按钮集合）
    let min_vw = ui::toolbar::MIN_SINGLE_ROW_WINDOW_W;
    let (vw, vh) = (
        (w as f32 * 0.6).clamp(min_vw, 960.0),
        (h as f32 * 0.5).clamp(420.0, 720.0),
    );
    let viewport = eframe::egui::ViewportBuilder::default()
        .with_app_id("lscreen")
        .with_decorations(!lscreen_capture::is_wayland())
        .with_inner_size([vw, vh])
        .with_min_inner_size([min_vw, 360.0])
        .with_title("lscreen 滚动截图 - 标注");
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    let config = config::Config::load();
    run_eframe(
        "lscreen-annotate",
        options,
        Box::new(move |cc| {
            let shot = lscreen_capture::Screenshot {
                rgba,
                width: w,
                height: h,
                origin: (0, 0),
                scale: 1.0,
                is_primary: true,
            };
            Ok(Box::new(ui::SnipApp::new(
                cc,
                ui::OverlayInit {
                    shot,
                    font: font::load_system_font(),
                    mode: ui::Mode::Snip,
                    config,
                    record_region: None,
                    windows: Vec::new(),
                    initial_region: None,
                    preview: true,
                    span_monitors: false,
                    pin_handoff: from_pin,
                },
            )))
        }),
    )
}

/// 贴图入口：读图（文件或 stdin）→ 置顶无边框窗口。`ocr_text` 传入时
/// 右侧「识别结果」面板默认展开（覆盖层 OCR 交付单进程链路，R4）；交付
/// 链路命名的临时全文文件在窗口退出后清理（手动 CLI 的其他输入文件不动）。
/// 冷启动预热（登录后托盘自动空跑一次）：完整走一遍 eframe 建窗 +
/// AppKit/GL 初始化 + 字体解析，进程随即退出。框架的内存页会留在系统
/// 页缓存里——用户**第一次真正按 F1** 时不再冷读盘，覆盖层出现时间从
/// 「2-4 秒（开机后首次）」降到与热启动持平（约 0.6-0.7s，实测 M6）。
/// 无窗口可见（1×1 伪窗口 + 首帧即退出）。
struct WarmupApp {
    done: bool,
}

impl eframe::App for WarmupApp {
    fn ui(&mut self, ui: &mut eframe::egui::Ui, _frame: &mut eframe::Frame) {
        if !self.done {
            self.done = true;
            // 触发一次真实绘制路径后即请求关闭
            ui.ctx()
                .send_viewport_cmd(eframe::egui::ViewportCommand::Close);
        }
    }
}

fn run_warmup() -> Result<(), String> {
    let t = std::time::Instant::now();
    // 截屏链路预热（首次 F1 的剩余大头）：TCC 预检 + xcap 显示器枚举 +
    // 首次真实采集 + CGWindowList 窗口枚举（覆盖层窗口吸附用）。这些
    // 系统调用首次触发的冷开销不在二进制/字体页缓存里，1×1 窗口预热
    // 覆盖不到——托盘启动时在后台做掉，首次 F1 直接走热路径
    let _ = lscreen_capture::monitor_rect_at(1, 1);
    let _ = lscreen_capture::capture_primary();
    let _ = lscreen_capture::list_windows();
    // 字体解析同样预热（fc-list 子进程 + 16MB 字体读取）
    let _ = crate::font::load_system_font();
    let _ = crate::font::load_system_font();
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_position(eframe::egui::Pos2::new(-2000.0, -2000.0))
            .with_inner_size(eframe::egui::vec2(1.0, 1.0))
            .with_decorations(false)
            .with_always_on_top(),
        ..Default::default()
    };
    let result = eframe::run_native(
        "lscreen-warmup",
        options,
        Box::new(|cc| {
            if let Some(bytes) = crate::font::load_system_font() {
                crate::font::setup_egui_fonts(&cc.egui_ctx, bytes);
            }
            Ok(Box::new(WarmupApp { done: false }) as Box<dyn eframe::App>)
        }),
    );
    crate::trace_stage("warmup", t);
    result.map_err(|e| e.to_string())
}

fn run_pin(
    input: Option<PathBuf>,
    pos: Option<String>,
    scale: f32,
    ocr_text: Option<PathBuf>,
    upload_host: bool,
) -> Result<(), String> {
    // 参数校验前置：避免交互式调用在 stdin 上阻塞等待 EOF
    if !scale.is_finite() || scale <= 0.0 {
        return Err("无效的 --scale（应为正数）".into());
    }
    let pos = match pos {
        Some(s) => parse_pos(&s)?,
        None => eframe::egui::Pos2::new(80.0, 80.0),
    };
    if input.is_none() && is_stdin_tty() {
        return Err("缺少图片：用 -i 指定 PNG 文件，或经管道传入（覆盖层自动走此通道）".into());
    }
    // OCR 种子文本（R7）：文件不存在/非 UTF-8 都不崩——种子转成 Err 文案，
    // 面板照常展开显示错误，用户可点重试改走贴图内识别
    let ocr_seed = ocr_text.as_ref().map(|p| match std::fs::read_to_string(p) {
        Ok(t) => Ok(t),
        Err(e) => Err(format!("无法读取识别文本 {}: {e}", p.display())),
    });
    // 种子已消费：之后任何出口（建窗失败、run_eframe 出错等）都清理交付
    // 链路的临时全文（temp_dir/lscreen-ocr-text-*.txt，识别全文可能敏感，
    // 不留共享临时目录残留）。手动 CLI 传入的其他路径是用户自己的输入
    // 文件，不删。闭包包住主体以便统一出口
    let result = (|| -> Result<(), String> {
        // 源文件路径（-i 传入时）：保存时记历史 source，供「打开目录并选中」
        let source = input.clone();
        let img = match input {
            Some(path) => image::open(&path)
                .map_err(|e| format!("无法读取 {}: {e}", path.display()))?
                .into_rgba8(),
            None => {
                // stdin 由父进程写完才退出，读到的就是完整 PNG
                let mut buf = Vec::new();
                std::io::Read::read_to_end(&mut std::io::stdin(), &mut buf)
                    .map_err(|e| format!("读取 stdin 失败: {e}"))?;
                image::load_from_memory(&buf)
                    .map_err(|e| format!("stdin 不是有效图片: {e}（贴图仅支持 PNG）"))?
                    .into_rgba8()
            }
        };
        let (w, h) = (img.width(), img.height());
        let rgba = img.into_raw();
        if w == 0 || h == 0 {
            return Err("空图片".into());
        }
        let panel_open = ocr_seed.is_some();
        // 初始适配（2026-11-28）：大图缩小到窗口 ≤ 所在屏可摆放区（工具条
        // 可见），小图放大到最低宽高，中等图 1:1。所在屏按贴图位置定位
        //（多屏下适配所在屏而非主屏）；查不到所在屏则恒 1.0。
        let monitor =
            lscreen_capture::monitor_rect_at((pos.x * scale) as i32, (pos.y * scale) as i32);
        let (z0, frame_display) =
            pin::initial_layout(w, h, scale, panel_open, pin::usable_screen(monitor, scale));
        let win = pin::window_size_for_frame(frame_display, panel_open);
        let pos = pin::clamp_pos((pos.x, pos.y), win, monitor, scale);
        let pos = eframe::egui::Pos2::new(pos.0, pos.1);
        if std::env::var_os("LSCREEN_PIN_DEBUG").is_some() {
            eprintln!(
                "lscreen pin[debug]: monitor={monitor:?} usable={:?} z0={z0} win={win:?} pos={pos:?}",
                pin::usable_screen(monitor, scale)
            );
        }
        let viewport = eframe::egui::ViewportBuilder::default()
            .with_app_id("lscreen")
            .with_position(pos)
            // 窗口尺寸 = 图像显示尺寸（初始缩放）+ 四周内边距 + 底部条带；
            // 面板展开时宽度再加面板
            .with_inner_size(win)
            .with_decorations(false)
            // 视口透明 + PinApp::clear_color 全透明：稳态窗口严格贴图、
            // 全窗都有绘制，透明不外露；仅 InnerSize 落地前的过渡帧
            // （WM 尺寸与请求有出入时）露桌面而非深色底板
            .with_transparent(true)
            .with_always_on_top()
            .with_resizable(false);
        let options = eframe::NativeOptions {
            viewport,
            ..Default::default()
        };
        run_eframe(
            "lscreen-pin",
            options,
            Box::new(move |cc| {
                let launch = pin::PinLaunch {
                    rgba,
                    w,
                    h,
                    scale,
                    pos: (pos.x, pos.y),
                    font: font::load_system_font(),
                    source,
                    ocr_seed,
                    initial_zoom: z0,
                    frame_display,
                    usable: pin::usable_screen(monitor, scale),
                    upload_host,
                };
                Ok(Box::new(pin::PinApp::new(cc, launch)))
            }),
        )
    })();
    if let Some(p) = ocr_text {
        let tmp = std::env::temp_dir();
        if p.starts_with(&tmp)
            && p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("lscreen-ocr-text-"))
        {
            let _ = std::fs::remove_file(p);
        }
    }
    result
}

/// stdin 是否为交互终端（tty）：是则没有管道数据可读，直接报错而非阻塞。
/// 标准库 IsTerminal 三平台可用——cfg(unix) + libc 版本会让 Windows
/// 恒返回 false，控制台直接敲 `lscreen pin` 就挂在等 stdin EOF 上。
fn is_stdin_tty() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal()
}

fn parse_pos(s: &str) -> Result<eframe::egui::Pos2, String> {
    let parts: Vec<f32> = s
        .split(',')
        .map(|v| v.trim().parse::<f32>())
        .collect::<Result<_, _>>()
        .map_err(|_| format!("无效的坐标: {s}（应为 X,Y）"))?;
    if parts.len() != 2 || !parts.iter().all(|v| v.is_finite()) {
        return Err(format!("无效的坐标: {s}（应为 X,Y）"));
    }
    Ok(eframe::egui::Pos2::new(parts[0], parts[1]))
}

/// 解析 "X,Y" 整数坐标（虚拟桌面物理像素，`shot --window-at` 用）。
fn parse_xy(s: &str) -> Result<(i32, i32), String> {
    let parts: Vec<i32> = s
        .split(',')
        .map(|v| v.trim().parse::<i32>())
        .collect::<Result<_, _>>()
        .map_err(|_| format!("无效的坐标: {s}（应为 X,Y）"))?;
    if parts.len() != 2 {
        return Err(format!("无效的坐标: {s}（应为 X,Y）"));
    }
    Ok((parts[0], parts[1]))
}

fn parse_region(s: &str) -> Result<lscreen_core::RectF, String> {
    let parts: Vec<f32> = s
        .split(',')
        .map(|v| v.trim().parse::<f32>())
        .collect::<Result<_, _>>()
        .map_err(|_| format!("无效的区域参数: {s}（应为 X,Y,W,H）"))?;
    // NaN 能通过 `<= 0.0` 判定（任何比较都为假），必须显式挡掉
    if parts.len() != 4
        || !parts.iter().all(|v| v.is_finite())
        || parts[2] <= 0.0
        || parts[3] <= 0.0
    {
        return Err(format!("无效的区域参数: {s}（应为 X,Y,W,H）"));
    }
    Ok(lscreen_core::RectF::from_points(
        lscreen_core::P2::new(parts[0], parts[1]),
        lscreen_core::P2::new(parts[0] + parts[2], parts[1] + parts[3]),
    ))
}

#[cfg(test)]
mod tests {
    use super::{parse_pos, parse_xy, status_window_pos};

    #[test]
    fn pos_parsing() {
        let p = parse_pos("100,200").unwrap();
        assert_eq!((p.x, p.y), (100.0, 200.0));
        // 负坐标（显示器在主屏左侧）
        let p = parse_pos("-1920,0").unwrap();
        assert_eq!((p.x, p.y), (-1920.0, 0.0));
        assert!(parse_pos("abc").is_err());
        assert!(parse_pos("1,2,3").is_err());
        assert!(parse_pos("nan,2").is_err());
    }

    #[test]
    fn xy_parsing() {
        assert_eq!(parse_xy("100,200").unwrap(), (100, 200));
        assert_eq!(parse_xy(" -1920 , 0 ").unwrap(), (-1920, 0));
        assert!(parse_xy("100").is_err());
        assert!(parse_xy("1,2,3").is_err());
        assert!(parse_xy("a,b").is_err());
    }

    #[test]
    fn status_pos_avoids_selection() {
        let desk = (0.0, 0.0, 1920.0, 1080.0);
        let win = (320.0, 150.0);
        // 选区在屏幕中央：右下角可用
        let ((x, y), overlap) = status_window_pos((760.0, 440.0, 400.0, 200.0), desk, win);
        assert!(!overlap);
        assert_eq!((x, y), (1920.0 - 320.0 - 12.0, 1080.0 - 150.0 - 12.0));
        // 右下被选区占住（选区贴右下角）：退到右上
        let ((x, y), overlap) = status_window_pos((1600.0, 900.0, 320.0, 180.0), desk, win);
        assert!(!overlap);
        assert_eq!((x, y), (1920.0 - 320.0 - 12.0, 12.0));
        // 全屏录制：四角都重叠，取右下并标记
        let ((x, y), overlap) = status_window_pos((0.0, 0.0, 1920.0, 1080.0), desk, win);
        assert!(overlap);
        assert_eq!((x, y), (1920.0 - 320.0 - 12.0, 1080.0 - 150.0 - 12.0));
    }

    #[test]
    fn status_pos_negative_desktop() {
        // 显示器在主屏左侧（虚拟桌面原点为负）
        let desk = (-1920.0, 0.0, 3840.0, 1080.0);
        let win = (320.0, 150.0);
        // 全屏主屏录制（1920,0 起）：右侧副屏角落可用
        let ((x, y), overlap) = status_window_pos((1920.0, 0.0, 1920.0, 1080.0), desk, win);
        assert!(!overlap);
        assert_eq!(
            (x, y),
            (-1920.0 + 3840.0 - 320.0 - 12.0, 1080.0 - 150.0 - 12.0)
        );
        // 两屏全被选区盖住：右下 + overlap
        let (_, overlap) = status_window_pos((-1920.0, 0.0, 3840.0, 1080.0), desk, win);
        assert!(overlap);
    }

    /// 真机两帧探针（M17 风格，ignored）：诊断滚动截图 Mismatch 的真机成因
    /// （位移过大 / 亚像素重渲染 / 平坦内容歧义 / 事件未生效）。
    ///   LSCREEN_TEST_E2E=1 LSCREEN_TEST_SCROLL_REGION=1023,246,970,411 \
    ///   cargo test -p lscreen -- --ignored --nocapture scroll_two_frame_probe
    /// 流程：warp 指针到区域中心 → 先向上滚 3 格脱离页底 → 等稳定采首帧 →
    /// 合成 1 格向下滚轮 → 等稳定采第二帧 → 打印采样差异、行级最优匹配
    /// （SAD/px，与拼接器同参签名）与拼接器结果，两帧存
    /// /tmp/scroll-probe-{1,2}.png。
    #[test]
    #[ignore = "真机：需要桌面会话 + 屏幕录制/辅助功能权限（LSCREEN_TEST_E2E=1）"]
    fn scroll_two_frame_probe() {
        if std::env::var("LSCREEN_TEST_E2E").as_deref() != Ok("1") {
            eprintln!("跳过：需 LSCREEN_TEST_E2E=1");
            return;
        }
        let spec = std::env::var("LSCREEN_TEST_SCROLL_REGION")
            .expect("需要 LSCREEN_TEST_SCROLL_REGION=x,y,w,h（物理像素）");
        let v: Vec<i32> = spec.split(',').map(|s| s.trim().parse().unwrap()).collect();
        assert_eq!(v.len(), 4, "region 格式 X,Y,W,H");
        let (x, y) = (v[0], v[1]);
        let (w, h) = (v[2] as u32, v[3] as u32);

        lscreen_capture::warp_pointer(x + w as i32 / 2, y + h as i32 / 2).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
        // 先向上滚 3 格脱离页底（在页底向下滚没有位移可观测）
        lscreen_capture::scroll_wheel(3).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(600));
        let f1 = lscreen_capture::capture_region(x, y, w, h).unwrap();
        lscreen_capture::scroll_wheel(-1).unwrap();
        // 与 run_scroll 的 wait_stable 同策略：300ms 后每 80ms 轮询至静止；
        // 预算 1.5s——页面有持续动画（流式输出/视频）时不能死等
        let f2 = settle_frame(x, y, w, h);

        let samples = f1.rgba.len() / 4;
        let d = sampled_diff(&f1, &f2);
        println!(
            "f1↔f2 采样差异 {d}（{:.3}%，样本 {samples}）",
            d as f64 * 100.0 / samples as f64
        );
        for frac in [0.25, 0.5, 0.75] {
            let row = (h as f64 * frac) as usize;
            let (hit, sad) = best_row(&f1, &f2, row);
            println!(
                "f1 行{row:4} → f2 行{hit:4}（SAD/px={sad}）位移 {}px",
                hit as i64 - row as i64
            );
        }
        let (hit, sad) = best_row(&f1, &f2, f1.height as usize - 1);
        println!(
            "锚行（f1 末行{anchor}）→ f2 行{hit:4}（SAD/px={sad}）",
            anchor = f1.height as usize - 1
        );

        let mut st =
            lscreen_record::scroll::ScrollStitcher::new(&f1.rgba, f1.width, f1.height).unwrap();
        let outcome = st.push(&f2.rgba, f2.width, f2.height).unwrap();
        println!("stitcher: {outcome:?} height={}", st.height());

        // ---- 阶段 1b：连续 3 步 1 格滚动拼接（验证匹配稳定性/累积高度）----
        let h_step = st.height();
        for s in 1..=3 {
            lscreen_capture::scroll_wheel(-1).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(300));
            let fr = settle_frame(x, y, w, h);
            let o = st.push(&fr.rgba, fr.width, fr.height).unwrap();
            println!("连续步 {s}: {o:?} height={}", st.height());
        }
        println!(
            "连续 3 步净增 {}px（1 格实测位移 ~168px 时应 ≈504）",
            st.height() - h_step
        );

        // ---- 阶段二：页底伪影（用户真机失败场景：视图在页底继续向下滚）----
        // 连续 -9 格直到两次相邻稳定帧无位移（真正钉在页底）→ 等 1.5s 让
        // 悬浮滚动条完全渐隐 → 采基准帧 → 页底继续向下滚 2 格（无真实位
        // 移，只剩回弹/滚动条伪影）→ wait_stable 同款采帧 → 量化伪影幅度，
        // 并看拼接器是否被伪影骗成 Mismatch、1s 后的帧是否恢复 NoChange。
        let mut last = lscreen_capture::capture_region(x, y, w, h).unwrap();
        for _ in 0..4 {
            lscreen_capture::scroll_wheel(-9).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(700));
            let cur = lscreen_capture::capture_region(x, y, w, h).unwrap();
            let moved = sampled_diff(&last, &cur) * 100 < (cur.rgba.len() / 4) as usize;
            println!(
                "页底逼近: 与上帧差异 {:.3}%",
                sampled_diff(&last, &cur) as f64 * 100.0 / samples as f64
            );
            if !moved {
                break;
            }
            last = cur;
        }
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let g1 = lscreen_capture::capture_region(x, y, w, h).unwrap();
        lscreen_capture::scroll_wheel(-2).unwrap();
        let g2 = settle_frame(x, y, w, h);
        let mut st2 =
            lscreen_record::scroll::ScrollStitcher::new(&g1.rgba, g1.width, g1.height).unwrap();
        println!(
            "页底: g1↔g2 采样差异 {}（{:.3}%）stitcher(g1→g2)={:?}",
            sampled_diff(&g1, &g2),
            sampled_diff(&g1, &g2) as f64 * 100.0 / samples as f64,
            st2.push(&g2.rgba, g2.width, g2.height).unwrap()
        );
        std::thread::sleep(std::time::Duration::from_millis(1000));
        let g3 = lscreen_capture::capture_region(x, y, w, h).unwrap();
        println!(
            "页底: 1s后 g1↔g3 采样差异 {}（{:.3}%）stitcher(g1→g3)={:?}",
            sampled_diff(&g1, &g3),
            sampled_diff(&g1, &g3) as f64 * 100.0 / samples as f64,
            st2.push(&g3.rgba, g3.width, g3.height).unwrap()
        );
        crate::export::save_png(
            &g1.rgba,
            g1.width,
            g1.height,
            std::path::Path::new("/tmp/scroll-probe-bottom-1.png"),
        )
        .unwrap();
        crate::export::save_png(
            &g2.rgba,
            g2.width,
            g2.height,
            std::path::Path::new("/tmp/scroll-probe-bottom-2.png"),
        )
        .unwrap();
        println!("页底两帧已存 /tmp/scroll-probe-bottom-1.png、-2.png");
        crate::export::save_png(
            &f1.rgba,
            f1.width,
            f1.height,
            std::path::Path::new("/tmp/scroll-probe-1.png"),
        )
        .unwrap();
        crate::export::save_png(
            &f2.rgba,
            f2.width,
            f2.height,
            std::path::Path::new("/tmp/scroll-probe-2.png"),
        )
        .unwrap();
        println!("两帧已存 /tmp/scroll-probe-1.png、/tmp/scroll-probe-2.png");
    }

    fn sampled_diff(a: &lscreen_capture::Screenshot, b: &lscreen_capture::Screenshot) -> usize {
        let n = a.rgba.len().min(b.rgba.len()) / 4;
        (0..n)
            .step_by(8)
            .filter(|&i| a.rgba[i * 4..i * 4 + 3] != b.rgba[i * 4..i * 4 + 3])
            .count()
    }

    /// wait_stable 同款采帧：300ms 后每 80ms 轮询至相邻帧几乎无差异。
    /// 预算 1.5s——页面有持续动画（流式输出/视频）时到点返回当前帧，
    /// 不死等（与产品 wait_stable 的预算语义一致）
    fn settle_frame(x: i32, y: i32, w: u32, h: u32) -> lscreen_capture::Screenshot {
        std::thread::sleep(std::time::Duration::from_millis(300));
        let mut prev = lscreen_capture::capture_region(x, y, w, h).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1500);
        loop {
            std::thread::sleep(std::time::Duration::from_millis(80));
            let cur = lscreen_capture::capture_region(x, y, w, h).unwrap();
            let settled = sampled_diff(&prev, &cur) * 2000 < (prev.rgba.len() / 4) as usize;
            if settled || std::time::Instant::now() >= deadline {
                return cur;
            }
            prev = cur;
        }
    }

    /// 行签名（与拼接器同参：4px 列跨步亮度），在 f2 全帧找与 f1 第 row 行
    /// SAD/px 最小的行——位移与「匹配质量」一次看清
    fn best_row(
        f1: &lscreen_capture::Screenshot,
        f2: &lscreen_capture::Screenshot,
        row: usize,
    ) -> (usize, u32) {
        let sig = |f: &lscreen_capture::Screenshot, r: usize| -> Vec<u8> {
            let w = f.width as usize;
            (0..w)
                .step_by(4)
                .map(|xx| {
                    let px = &f.rgba[(r * w + xx) * 4..(r * w + xx) * 4 + 3];
                    ((px[0] as u32 * 3 + px[1] as u32 * 6 + px[2] as u32) / 10) as u8
                })
                .collect()
        };
        let a = sig(f1, row);
        let mut best = (0usize, u32::MAX);
        for r in 0..f2.height as usize {
            let b = sig(f2, r);
            let sad: u32 = a
                .iter()
                .zip(&b)
                .map(|(p, q)| (*p as i32 - *q as i32).unsigned_abs())
                .sum();
            let per = sad / a.len().max(1) as u32;
            if per < best.1 {
                best = (r, per);
            }
        }
        best
    }
}
