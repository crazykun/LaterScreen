//! 贴图：置顶无边框窗口显示一张图片（Snipaste 招牌能力）。
//!
//! 独立进程形态（`lscreen pin`）：由覆盖层 spawn，选区合成 PNG 经 stdin
//! 传入，本进程读完即建窗。每个贴图一个轻量进程，关闭即释放全部内存。
//!
//! 交互：拖拽移动窗口（手动定位，见 PinApp::drag）、滚轮缩放 25%–1600%
//! （**框不动，只变框内图像大小**——框在建窗时按初始适配定死，见
//! frame_display；纯图模式无框、窗口随缩放跟随）、**边缘/角拖拽改框体
//! 尺寸**（对侧锚定、宽高独立、图像缩放不变，见 ResizeState）、
//! **Shift+滚轮调
//! 不透明度**（20%–100%）、**R/H/V 旋转 90°/水平/**
//! 垂直翻转**（纯像素置换，复制/保存的就是变换后的画面）、高倍放大
//! （实际显示 ≥8x）叠加像素网格、工具条**点击穿透**（图像区点击穿到
//! 下层窗口，工具条条带仍可交互——再点穿透按钮即恢复；Esc 与托盘菜单
//! 「贴图 → 关闭穿透」是备用出口。区域保留仅 X11 的 XShape 输入区支持，
//! Win/mac 整窗穿透后恢复只剩 Esc/托盘）、双击复制、Esc/Delete 关闭。
//!
//! 右侧「识别结果」面板（OCR 合体窗）：工具条「识别文字」按钮或
//! `--ocr-text`（覆盖层 OCR 交付单进程链路）打开。面板叠加在窗口右侧
//! 新增的空间上，图像显示区域不受挤压；开合只改窗口宽度。

use eframe::egui;
use egui::{Color32, CursorIcon, Pos2, Rect, Stroke, Vec2, ViewportCommand};

use crate::export;
use crate::history;
use std::path::PathBuf;

const MIN_ZOOM: f32 = 0.25;
/// 放开到 16x：像素网格（≥8x 叠加）对查看小图标/像素画才有意义；大图
/// 受 WM 最大窗口尺寸约束自然到不了这么高（窗口尺寸不随缩放变化，无
/// 画布平移）
/// 放大上限从 16x 收紧到 8x：8x 已到像素网格阈值，再大就是看色块
/// （用户 2026-11-28「限制下最大放大缩小比例」）
const MAX_ZOOM: f32 = 8.0;
/// 不透明度下限：再低就基本看不见，且容易误以为贴图丢了
const MIN_OPACITY: f32 = 0.2;
/// 像素网格的触发阈值：每个图像像素在屏幕上 ≥8 逻辑像素时叠加网格
const PIXEL_GRID_MIN: f32 = 8.0;
/// 边缘/角缩放手柄的命中厚度（逻辑像素，窗口四边内侧）
const HANDLE_PX: f32 = 8.0;
/// 缩放指示条/工具条的显示时长（秒）
const TOAST_SECS: f64 = 1.6;
/// 失败 toast 停留时长（秒）：失败文案常带服务端原因（如图床返回的
/// token 无效/文件过大），1.6s 根本来不及读（2026-12-02 用户反馈
/// 「上传失败的 toast 不太明显」）。
const ERROR_TOAST_SECS: f64 = 5.0;
/// 纯图悬停小窗的消失延迟：指针离开贴图与小窗后再驻留片刻——跨窗瞬间
/// 主窗当帧看不到指针，没有延迟小窗会在指针赶到前消失（2026-12-25 用户
/// 「消失太快，来不及鼠标过去点击」；600ms 又嫌太长，收到 300ms）。期
/// 间任一窗重新见到指针即续期。
const BARE_HIDE_DELAY: std::time::Duration = std::time::Duration::from_millis(300);

/// toast 级别：Info = 普通提示（短、半透明底）；Error = 失败（长、红底
/// 白字、锚顶部居中更醒目）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ToastKind {
    Info,
    Error,
}
/// 底部工具条条带高度：窗口高 = 图像显示高 + 2*PAD + BAR_H，按钮在
/// 图像外侧，不遮挡贴图内容（与截图覆盖层「工具栏在选区下方」同布局）
pub const BAR_H: f32 = 34.0;
/// 图像区四周内边距（常量，不参与缩放）：让窗口看起来是个「框」而不是
/// 紧贴图像。窗口尺寸 = 图像显示尺寸 + 2*PAD（+ 底部条带）。
pub const PAD: f32 = 10.0;
/// 右侧「识别结果」面板宽度：开面板时窗口宽在基准之上再加 PANEL_W，
/// 图像显示区域不挤压（R3）。窄到只剩面板时仍可读，300pt ≈ 21 个中文字。
pub const PANEL_W: f32 = 300.0;
/// 工具条全量图标常驻所需的窗口逻辑宽下限（含边距）。
/// 窗口逻辑宽低于它时按此值钳制下限——**穿透开关是工具条上的图标**，
/// 窗口被图片宽度拖到极窄（如 40px 小图）时若不保底，穿透按钮会被挤出
/// 条带，穿透开后无处可点恢复（2026-09-29 用户反馈的真实死锁）。
/// 窗口宽度下限 = 完整工具条宽（无上传 11 组 ≈354pt、有上传 ≈380pt、
/// 图床再 +26≈406 含边距——「识别文字」按钮加入后按 384 保底，图床按钮
/// (M21) 加入后按 410 保底），窄图也要放得下全部按钮（穿透可恢复的
/// 死锁防线），见 window_size_at/show_toolbar。
/// **仅正常模式（固定框）适用**：纯图模式窗口必须严格紧贴图像（2026-12-24
/// 用户：长图纯图模式两侧两条黑边，要求无黑边），不再用此值钳底；悬停
/// 工具条是独立小窗，宽即本值（见 show_viewport_toolbar）。
pub const MIN_TOOLBAR_W: f32 = 436.0;
/// 小图初始放大的显示区下限：宽 = 工具条最小宽对应的图像宽（窗口不再
/// 是大片空框），高 96（窗口最小高 = 此值 + 上下内边距 20）
const MIN_DISPLAY_W: f32 = MIN_TOOLBAR_W - 2.0 * PAD;
const MIN_DISPLAY_H: f32 = 96.0;
/// 放大用最近邻（滚轮放大像素格清晰），缩小用线性
fn texture_options() -> egui::TextureOptions {
    egui::TextureOptions {
        magnification: egui::TextureFilter::Nearest,
        minification: egui::TextureFilter::Linear,
        ..Default::default()
    }
}

// ---------------- 托盘 → 贴图广播控制（穿透退出/全部关闭）

/// 广播控制文件（托盘写，各贴图进程轮询）。内容 `"cmd nonce"`，nonce 用
/// unix 微秒单调递增；**文件不删、后写覆盖**——多张贴图各自记住已应用
/// 的 nonce，无「一个进程消费掉别的进程就看不到」的竞态。
fn pins_ctl_path() -> Option<std::path::PathBuf> {
    crate::config::cache_dir().map(|d| d.join("pins.ctl"))
}

fn read_ctl() -> Option<(String, u64)> {
    let text = std::fs::read_to_string(pins_ctl_path()?).ok()?;
    let mut it = text.split_whitespace();
    Some((it.next()?.to_string(), it.next()?.parse().ok()?))
}

/// 托盘调用：向全部贴图进程广播命令（unthrough / close）。
pub(crate) fn write_ctl(cmd: &str) {
    let Some(p) = pins_ctl_path() else { return };
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let us = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0);
    let _ = std::fs::write(p, format!("{cmd} {us}\n"));
}

// ---------------- 像素级变换（旋转/翻转，纯置换无插值）

/// 顺时针旋转 90°：dst(x', y') = src(y, h-1-x')…按「新坐标反推旧坐标」
/// 实现：new(x', y') = old(h-1-y', x')，其中 new_w = h。
fn rotate_cw_rgba(rgba: &[u8], w: u32, h: u32) -> (Vec<u8>, u32, u32) {
    let (w, h) = (w as usize, h as usize);
    let mut out = vec![0u8; rgba.len()];
    for y in 0..h {
        for x in 0..w {
            let src = (y * w + x) * 4;
            let (dx, dy) = (h - 1 - y, x);
            let dst = (dy * h + dx) * 4;
            out[dst..dst + 4].copy_from_slice(&rgba[src..src + 4]);
        }
    }
    (out, h as u32, w as u32)
}

/// 就地翻转：horizontal = 左右（列镜像），否则上下（行镜像）。
fn flip_rgba(rgba: &mut [u8], w: u32, h: u32, horizontal: bool) {
    let (w, h) = (w as usize, h as usize);
    if horizontal {
        for y in 0..h {
            let row = y * w;
            for x in 0..w / 2 {
                let (a, b) = ((row + x) * 4, (row + (w - 1 - x)) * 4);
                for k in 0..4 {
                    rgba.swap(a + k, b + k);
                }
            }
        }
    } else {
        for y in 0..h / 2 {
            let (a, b) = (y * w * 4, (h - 1 - y) * w * 4);
            for k in 0..w * 4 {
                rgba.swap(a + k, b + k);
            }
        }
    }
}

/// 图像显示尺寸（逻辑点） → 窗口尺寸：加四周内边距 + 底部条带、宽度钳
/// [`MIN_TOOLBAR_W`]；`panel_open` 再加面板宽，高度不足 [`PANEL_MIN_H`]
/// 时抬到保底。建窗（传初始适配后的显示尺寸）、旋转/翻转重适配、面板
/// 开合共用——正常模式窗口 = 固定框（见 frame_display），缩放不改它。
fn window_size_at(image: Vec2, panel_open: bool) -> Vec2 {
    let mut x = (image.x + 2.0 * PAD).max(MIN_TOOLBAR_W);
    // 工具条在图像下方的独立置顶小窗里（2026-12-25 统一，边框/纯图同款
    // 处理），窗口只包图像 + 四周内边距
    let mut y = image.y + 2.0 * PAD;
    if panel_open {
        x += PANEL_W;
        y = y.max(PANEL_MIN_H);
    }
    Vec2::new(x, y)
}

/// 固定框显示尺寸 → 窗口尺寸（与 [`PinApp::current_window_size`] 同一
/// 公式）：[`initial_layout`] 的 frame_display 喂这里，run_pin 建窗用。
pub fn window_size_for_frame(frame_display: Vec2, panel_open: bool) -> Vec2 {
    window_size_at(frame_display, panel_open)
}

/// 纯图模式窗口尺寸 = 图像当前显示尺寸（base × zoom），**无任何保底
/// 钳制**——窗口必须严格紧贴图像，此前宽度钳 [`MIN_TOOLBAR_W`] 会让
/// 宽差被中心锚左右平分成两条全高黑边（2026-12-24 用户：长图纯图模式
/// 「还是显示两次的黑边」，要求无黑边）。宽度因此可远小于工具条保底：
/// 悬停工具条在独立置顶小窗里，本窗口不因悬停 resize（见
/// [`Self::show_viewport_toolbar`]）。
fn bare_window_size(base: Vec2, zoom: f32) -> Vec2 {
    Vec2::new(base.x * zoom, base.y * zoom)
}

/// 系统栏预留（贴图所在屏的窗口适配用，与历史窗口默认摆放同一约定）：
/// mac 顶部菜单栏 40（标准 24 / 刘海 37 取大）、底部 Dock 80；Win/Linux
/// 底部任务栏 56（典型 48 + 边距 8）。
pub const BAR_RESERVE_TOP: f32 = if cfg!(target_os = "macos") { 40.0 } else { 0.0 };
pub const BAR_RESERVE_BOTTOM: f32 = if cfg!(target_os = "macos") {
    80.0
} else {
    56.0
};

/// 所在屏可摆放区（逻辑尺寸）：显示器矩形扣系统栏预留与左右 8 边距。
/// `monitor` = [`lscreen_capture::monitor_rect_at`] 的结果（物理像素）；
/// None（查不到所在屏）恒 None。
pub fn usable_screen(monitor: Option<lscreen_capture::MonitorRect>, scale: f32) -> Option<Vec2> {
    let (_, _, mw, mh) = monitor?;
    if scale <= 0.0 {
        return None;
    }
    let (mw, mh) = (mw as f32 / scale, mh as f32 / scale);
    Some(Vec2::new(
        (mw - 16.0).max(1.0),
        (mh - BAR_RESERVE_TOP - BAR_RESERVE_BOTTOM).max(1.0),
    ))
}

/// 初始位置钳进所在屏：窗口右/下越出可摆放区（系统栏预留内）时左移/
/// 上移，仍放不下则贴可摆放区左上角；不越界时交付位置原样保留。
/// 大图适配后窗口变小但仍可能比原位置可容纳的更大，钳一下工具条才
/// 真正可见（用户 2026-11-28）。
pub fn clamp_pos(
    pos: (f32, f32),
    win: Vec2,
    monitor: Option<lscreen_capture::MonitorRect>,
    scale: f32,
) -> (f32, f32) {
    let Some((mx, my, mw, mh)) = monitor else {
        return pos;
    };
    if scale <= 0.0 {
        return pos;
    }
    let (mx, my, mw, mh) = (
        mx as f32 / scale,
        my as f32 / scale,
        mw as f32 / scale,
        mh as f32 / scale,
    );
    let left = mx + 8.0;
    let top = my + BAR_RESERVE_TOP;
    let right = (mx + mw - 8.0).max(left);
    let bottom = (my + mh - BAR_RESERVE_BOTTOM).max(top);
    let x = if pos.0 + win.x > right {
        (right - win.x).max(left)
    } else {
        pos.0
    };
    let y = if pos.1 + win.y > bottom {
        (bottom - win.y).max(top)
    } else {
        pos.1
    };
    (x, y)
}

/// 大图适配的目标占比（可摆放区的该比例）。按「恰好铺满」适配时全屏
/// 截图贴出来仍占屏 ~92%，视觉上和又开一张全屏没区别，工具条被挤在
/// 图与 Dock 的缝里（用户 2026-11-28 反馈「还是有点大」）——留 ~1/4
/// 呼吸感，贴图、工具条与桌面同屏共存。
const FIT_SCREEN_PORTION: f32 = 0.75;

/// 逐维解 (可用区 − 窗口固定件) / 图像基准 的 zoom 上限（`area` = 目标
/// 可用尺寸）。适配目标 × [`FIT_SCREEN_PORTION`] 与 100% 兜底两处共用。
fn zoom_cap(base: Vec2, panel_open: bool, area: Vec2) -> f32 {
    let panel = if panel_open { PANEL_W } else { 0.0 };
    let tx = (area.x - 2.0 * PAD - panel).max(0.0);
    let ty = (area.y - 2.0 * PAD).max(0.0);
    let cap_x = (tx / base.x).max(0.0);
    let cap_y = (ty / base.y).max(0.0);
    cap_x.min(cap_y).max(0.05)
}

/// 所在屏适配的 zoom 上限：目标区 = 可摆放区 × [`FIT_SCREEN_PORTION`]。
/// [`initial_zoom`]（建窗）与旋转/翻转后的重适配共用。
fn fit_zoom(base: Vec2, panel_open: bool, usable: Vec2) -> f32 {
    zoom_cap(
        base,
        panel_open,
        Vec2::new(usable.x * FIT_SCREEN_PORTION, usable.y * FIT_SCREEN_PORTION),
    )
}

/// 贴图初始布局：建窗前算好，返回 (zoom, frame_display)。建窗尺寸与
/// PinApp 初始 zoom / 固定框共用同一值。
/// - **大图**：窗口（图像+框/条带/面板）超过所在屏可摆放区 → 等比缩小到
///   可摆放区的 75% 以内（[`FIT_SCREEN_PORTION`]），工具条与桌面同屏共存
///   （用户 2026-11-28：大图默认别 100%、全屏图也别铺满）；
/// - **宽扁图**：75% 目标下高度不足最低显示高 → zoom 抬到最低显示高
///   （钳 [`MAX_ZOOM`]），**框宽封顶在目标宽**——图像横向超出部分由横向
///   滚动条平移（用户 2026-11-28：太长不好看，别把宽度也撑满屏）；
/// - **小图**：图像显示尺寸不足最低宽高 → 等比放大（钳 [`MAX_ZOOM`]，再
///   钳不超过所在屏——细长横条按高放大可能横向爆宽）；
/// - 中等图恒 1.0：1:1 贴图语义不变。
///
/// `usable` = 所在屏可摆放区逻辑尺寸（已扣系统栏预留，见
/// [`usable_screen`]）；None（查不到所在屏）恒 (1.0, base)。
pub fn initial_layout(
    w: u32,
    h: u32,
    scale: f32,
    panel_open: bool,
    usable: Option<Vec2>,
) -> (f32, Vec2) {
    let base = Vec2::new(w as f32 / scale, h as f32 / scale);
    let Some(s) = usable.filter(|s| s.x > 0.0 && s.y > 0.0) else {
        return (1.0, base);
    };
    if base.x <= 0.0 || base.y <= 0.0 {
        return (1.0, base);
    }
    // 框宽封顶：目标区（75%）− 固定件 = 框内图像显示宽的上限。图像宽于
    // 它时横向溢出 → 滚动条平移（见 ui 的横向滚动条）
    let frame_w_cap =
        (s.x * FIT_SCREEN_PORTION - 2.0 * PAD - if panel_open { PANEL_W } else { 0.0 })
            .max(MIN_DISPLAY_W);
    let fit = fit_zoom(base, panel_open, s);
    let zoom = if fit < 1.0 {
        let mut z = fit;
        // 宽扁图按 75% 目标适配后高度低于最低显示高（OCR/阅读场景挤成
        // 一条缝，用户 2026-11-28）：zoom 抬到最低显示高，宽度溢出交给
        // 横向滚动条（框宽封顶在目标宽，不再撑到 100% 可摆放区）
        if base.y * z < MIN_DISPLAY_H {
            z = (MIN_DISPLAY_H / base.y).min(MAX_ZOOM);
        }
        // 超大图的适配值可能低于 MIN_ZOOM 档位下限：屏幕放得下优先
        z.max(0.05)
    } else {
        // 小图放大：显示尺寸达到最低宽高；放大后不得超屏（细长横条按高
        // 放大可能横向爆宽）
        let up = (MIN_DISPLAY_W / base.x)
            .max(MIN_DISPLAY_H / base.y)
            .clamp(1.0, MAX_ZOOM);
        up.min(fit).clamp(MIN_ZOOM, MAX_ZOOM)
    };
    let frame_display = Vec2::new(base.x * zoom.min(frame_w_cap / base.x), base.y * zoom);
    (zoom, frame_display)
}

/// 面板展开时的窗口高度下限：极矮/宽扁贴图按图像高度建窗会让面板只剩
/// 一条缝——标题行（复制全部/×）被裁出可视区，识别结果正文挤成一行读
/// 不了（用户 2026-11-28：宽扁图 OCR「太低、识别结果不好看」）。保底后
/// 图像区高于图像，图像以中心锚居中（框上下留白），面板保持可读可操作。
/// 高度按「标题行 24 + Frame 边距 20 + 分隔/间隙 12 + 正文读几行 240」
/// 取整。
const PANEL_MIN_H: f32 = 300.0;

/// 窗口逻辑尺寸 → 底部条带的物理像素矩形（x, y, w, h），XShape 输入区
/// 保留区用（穿透时条带仍可交互）。窗口比条带还矮（极端小图深缩小）时
/// 条带钳到窗口顶，保证穿透按钮始终可点。
fn bar_strip_physical(inner: Vec2, ppp: f32) -> (i32, i32, u32, u32) {
    let (w_px, h_px) = (
        (inner.x.max(0.0) * ppp).round() as i32,
        (inner.y.max(0.0) * ppp).round() as i32,
    );
    let bar_px = (BAR_H * ppp).round() as i32;
    let y = (h_px - bar_px).max(0);
    (
        0,
        y,
        w_px.max(0) as u32,
        bar_px.clamp(1, h_px.max(1)) as u32,
    )
}

/// 贴图工具条的用户动作。工具条与键盘快捷键共用一套语义，由 `PinApp`
/// 统一执行（保存、穿透等副作用不进 UI 层）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToolbarAction {
    Save,
    Close,
    CopyAndClose,
    ToggleTopmost,
    ToggleThrough,
    Rotate,
    FlipHorizontal,
    FlipVertical,
    ZoomOut,
    ZoomReset,
    ZoomIn,
    Upload,
    /// 上传到图床（M21）：配置可用时显示；确认后由贴图直接外发
    UploadHost,
    /// 在独立标注窗中打开当前贴图（同滚动截图预览链路）
    Edit,
    /// 纯图模式：只显示图片（隐藏边框/工具条/面板），鼠标移入浮出工具条
    ToggleBare,
    /// 识别文字：无结果时=后台识别并打开右侧面板；已有结果时=开/关面板
    ToggleOcr,
}

/// 右侧「识别结果」面板的内容状态。`None`（PinApp.ocr）= 尚未识别过。
#[derive(Clone)]
enum OcrPanel {
    /// 识别进行中（后台线程，UI 显示进行中状态）
    Running,
    /// 识别成功：全文 + 是否已自动复制过（决定提示行）
    Done { text: String, copied: bool },
    /// 失败（含「未识别到文字」）：面板内显示原因，可重试
    Failed { msg: String },
}

/// 面板内部控件发出的动作（先收集、闭包外执行，避免借用冲突）。
/// 面板专属的「复制全文」「收起面板」直接放面板标题栏（2026-12-25：
/// 曾收进工具条右端，独立工具条小窗化后与主排末两个按钮（×/✓）重叠
/// 把它们挤没——面板自己的操作归面板，主工具条保持纯图像操作）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PanelAction {
    Retry,
    CopyAll,
    Collapse,
}

/// 用户点击穿透入口后的下一步。区域穿透可直接应用；整窗穿透在本贴图窗口
/// 第一次开启前必须先展示恢复方式并等待确认。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ThroughRequest {
    Apply(bool),
    AskForFullWindowConfirmation,
}

/// 根据当前穿透状态、平台能力和用户是否已确认，决定立即切换还是先提示。
/// `region_supported` 来自原生窗口能力探测，返回结果由贴图 UI 执行。
fn through_request(
    currently_through: bool,
    region_supported: bool,
    full_window_confirmed: bool,
) -> ThroughRequest {
    if currently_through {
        ThroughRequest::Apply(false)
    } else if region_supported || full_window_confirmed {
        ThroughRequest::Apply(true)
    } else {
        ThroughRequest::AskForFullWindowConfirmation
    }
}

pub struct PinApp {
    rgba: Vec<u8>,
    w: u32,
    h: u32,
    /// zoom=1 时的窗口逻辑尺寸（物理像素 / 屏幕缩放比）
    base: Vec2,
    zoom: f32,
    /// 固定框所包裹的图像显示尺寸（= base × 建窗初始缩放）。正常模式窗口
    /// 尺寸只由它决定——缩放只改框内图像大小（用户 2026-11-28）；旋转/
    /// 翻转后按当前 zoom 重算并按所在屏重适配
    frame_display: Vec2,
    /// 所在屏可摆放区逻辑尺寸（建窗时算好传入，见 `usable_screen`）；
    /// 旋转/翻转重适配用。None = 查不到所在屏，旋转后不重适配
    usable: Option<Vec2>,
    texture: Option<egui::TextureHandle>,
    /// 底部提示条：(文案, 截止时刻, 级别)。级别决定样式与时长——失败用
    /// Error（红底白字、停留 5s、锚顶部），普通用 Info（1.6s 半透明底）
    toast: Option<(String, f64, ToastKind)>,
    /// 手动拖拽状态。不用 ViewportCommand::StartDrag：它走 WM 交互式移动
    /// （_NET_WM_MOVERESIZE），spawn 后未激活的窗口第一次按下会被 WM 拿去做
    /// 焦点转移，请求被忽略，表现为「第一次总是拖不住」。
    ///
    /// 目标 = 指针屏幕坐标 − 抓取偏移（按下时定格）。指针屏幕坐标必须取
    /// 绝对来源（X11 QueryPointer）：窗口被程序移动时静止指针不产生
    /// MotionNotify，egui 的窗口内坐标是陈旧值，而 outer_rect 随
    /// ConfigureNotify 更新——用「新窗口位置 + 旧局部坐标」拼出的指针
    /// 位置比真实值多出刚移动的 Δ，会把自己的移动误判为指针移动再移一次，
    /// 逐帧自激成「窗口乱跑」。
    drag: Option<DragState>,
    /// 边缘/角拖拽缩放进行中（见 ResizeState）；None = 未在缩放
    resize: Option<ResizeState>,
    /// 视口中心在图像逻辑坐标里的位置（0..base）：放大超出框后拖图平移
    /// /滚动条平移都改它，缩放时同一点保持在视口中心（中心锚语义）。
    /// 两维都有溢出时各维独立（用户 2026-11-28：拖图看区域，别拖窗口）
    view_center: Vec2,
    /// 屏幕缩放比（物理像素/逻辑点），QueryPointer 物理坐标换算逻辑点用
    scale: f32,
    /// 窗口左上角的屏幕逻辑点，随拖动更新。「编辑」→ 标注窗 → OCR 交付
    /// 合体窗时钉回这里（Wayland 由合成器接管拖动，这里只保留启动值）
    pos: (f32, f32),
    /// 是否置顶（工具条可切换；建窗时 with_always_on_top，初始为 true）
    topmost: bool,
    /// 原始图片文件路径（`-i` 传入时）；stdin 传入为 None。保存时据此记
    /// 历史源文件（M11），供「打开目录并选中」定位
    source: Option<PathBuf>,
    /// 原生窗口句柄：不透明度（Shift+滚轮）与点击穿透（工具条按钮）经此
    /// 下发。拿不到（非预期平台变体）时两功能整体降级为不可用并 toast
    native: Option<lscreen_capture::NativeWindow>,
    /// 当前整窗不透明度（1.0 = 不透明）。仅 UI 状态，实际生效与否取决于
    /// set_opacity 返回值（失败会回滚本值）
    opacity: f32,
    /// 点击穿透中：图像区不收指针事件（点击落到下层窗口）。支持区域
    /// 穿透的平台（X11）工具条条带保留交互，可再点穿透按钮恢复；整窗
    /// 平台恢复只剩键盘（若仍持焦点）与托盘广播。开启期间靠 300ms
    /// 心跳轮询 pins.ctl
    through: bool,
    /// 整窗穿透确认窗是否正在显示；确认前绝不调用原生整窗穿透接口。
    pending_full_through_confirmation: bool,
    /// 本贴图窗口是否已明确确认过整窗穿透的恢复方式，避免每次切换重复打断。
    full_through_confirmed: bool,
    /// 穿透期间已下发的输入区保留矩形（底部条带的物理像素 x/y/w/h）。
    /// 窗口尺寸变化（缩放/旋转）后条带位置随之变化，逐帧比对指纹决定
    /// 是否重下发 XShape 输入区；None = 未下发（未穿透或整窗穿透平台）
    through_shape: Option<(i32, i32, u32, u32)>,
    /// 已应用的 pins.ctl nonce：新 nonce = 新命令。启动时初始化为当前
    /// 文件里的 nonce（吞掉历史命令，新贴图不响应「上一轮」广播）
    ctl_seen: u64,
    last_ctl_check: f64,
    /// 建窗期置顶补发剩余次数与下次发送时刻（见 ping_window_level）
    topmost_pings: u8,
    next_topmost_ping: f64,
    /// 上传命令（M15）：启动时从配置读一次；None = 未配置，工具条不显示按钮
    upload_cmd: Option<Vec<String>>,
    /// 后台上传任务：Some = 上传中（按钮转禁用态防连点）
    upload_job: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
    /// 上传条目的历史副本文件名（record_file 返回值，成功后回填 url）
    upload_filename: Option<String>,
    /// 图床配置（M21）：启动时从配置读一次；usable() 才显示上传按钮
    image_host: crate::config::ImageHostConfig,
    /// 图床上传确认态（M21）：Some(图床名) = 待确认，确认/取消都清空。
    /// 贴图像素直接取 self.rgba/w/h，无需另存
    host_confirm: Option<String>,
    /// 启动引导（`--upload-host`，来自覆盖层上传按钮）：首帧 toast 一次
    upload_host_hint: bool,
    /// 纯图模式：只显示图片（隐藏边框/工具条/面板），鼠标移入浮出工具条。
    /// 窗口尺寸 = 图像当前显示尺寸（base × zoom），面板状态保留但不显示
    bare: bool,
    /// 纯图模式悬停工具条**小窗**是否可见。悬停（指针在贴图或小窗内）
    /// 时弹出独立置顶小窗承载单行工具条，移出即撤——本窗口从不因悬停
    /// resize（resize 即闪烁，2026-12-25 用户）。
    bare_hover_open: bool,
    /// 上一帧指针是否在工具条小窗内（immediate 视口的输入当帧才可知，
    /// 供下一帧主窗判定小窗存留——指针从图像移到小窗上时小窗不能闪没）
    toolbar_pointer: bool,
    /// 悬停保活截止时刻：指针离开贴图与小窗后小窗再驻留
    /// [`BARE_HIDE_DELAY`]，期间任一窗重新见到指针即续期
    bare_hover_deadline: std::time::Instant,
    /// 主排按钮行**实测**宽度（Area 渲染后回填；0 = 尚未量过，用估算值）。
    /// 估算 380/406 偏小会让居中锚定偏右、小窗左侧留空（2026-12-25 用户）
    toolbar_row_w: f32,
    /// 右侧「识别结果」面板是否展开。展开/收起会增减窗口宽度（R3），
    /// 面板内容见 [`PinApp::ocr`]
    panel_open: bool,
    /// 面板滑入动画进度（0..1，1=到位）。InnerSize 落地（side_w>0）后从
    /// 右缘滑到位，消除「窗口跳宽 + 面板瞬现」的闪动感
    panel_anim: f32,
    /// 面板内容状态：None = 尚未识别过（点「识别文字」开始）
    ocr: Option<OcrPanel>,
    /// 后台 OCR 任务（线程 + channel，与 upload_job 同款唤醒模式）：
    /// Some = 识别中（按钮禁用、面板显示进行中）
    ocr_job: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
}

struct DragState {
    /// 指针按下点相对窗口左上的偏移（窗口内坐标，拖动期间不变）
    grab_offset: Vec2,
    /// 上次发送的窗口目标位置（相等则不重发）
    sent: Pos2,
}

/// 边缘/角拖拽改框的状态（用户 2026-11-28）。拖拽 = **只改框体尺寸**
/// （图像缩放/zoom 不变，超出裁掉、不足留白居中）；东/南手柄锚在窗口
/// 左上（不动），西/北手柄锚在对侧边/角，窗口位置随框尺寸平移。宽高
/// 独立拉伸（无等比约束）。
struct ResizeState {
    /// 激活的方位（角 = 相邻两条同时 true）：东/南/西/北
    east: bool,
    south: bool,
    west: bool,
    north: bool,
    /// 起手时窗口左上角（屏幕逻辑点）——东/南缩放的固定锚点
    anchor: Pos2,
    /// 起手时图像显示尺寸（base × zoom）
    start_display: Vec2,
    /// 起手时窗口尺寸：对侧固定边/角坐标 = anchor + start_window；
    /// 显示尺寸 = 窗口尺寸 − 固定件（两者差值）
    start_window: Vec2,
}

/// 贴图启动载荷：run_pin 读图后一次性交给 PinApp（收拢 new 的参数个数）。
pub struct PinLaunch {
    pub rgba: Vec<u8>,
    pub w: u32,
    pub h: u32,
    /// 物理像素/逻辑点（覆盖层交付时传屏幕缩放比）
    pub scale: f32,
    /// 窗口左上角的屏幕逻辑点（`--pos`）。「编辑」接力给标注窗，OCR 交付时
    /// 把合体窗钉回同一位置；拖动窗口时同步更新
    pub pos: (f32, f32),
    /// 系统字体字节（贴图是独立进程，必须自己挂中文字体）
    pub font: Option<Vec<u8>>,
    /// 原图文件路径（`-i` 传入时）；stdin 传入为 None。保存时记历史源文件
    pub source: Option<PathBuf>,
    /// `--ocr-text` 的启动种子（覆盖层 OCR 交付链路，手动 CLI 亦可显式
    /// 传入）。`Some` 时面板默认展开；`Ok(全文)` 显示并由本进程复制进
    /// 剪贴板（两条链路「已自动复制」提示都如实），`Err(原因)`（文件不
    /// 存在/非 UTF-8）面板照常展开但显示错误文案，可点重试改走贴图内
    /// 识别（R7）。
    pub ocr_seed: Option<Result<String, String>>,
    /// 初始缩放（建窗前由 [`initial_layout`] 算好）：大图适应所在屏、
    /// 小图放大到最低宽高、中等图 1.0
    pub initial_zoom: f32,
    /// 固定框所包裹的图像显示尺寸（[`initial_layout`] 同源）：宽扁图高度
    /// 兜底时框宽封顶在目标宽、图像横向溢出交给滚动条
    pub frame_display: Vec2,
    /// 所在屏可摆放区逻辑尺寸（[`usable_screen`] 的结果）；旋转/翻转重
    /// 适配用，None = 查不到所在屏
    pub usable: Option<Vec2>,
    /// 来自覆盖层「上传到图床」按钮（M21）：贴图窗口启动即进入上传确认
    /// 态（首帧弹出确认框），确认后由贴图直接外发；上传动作在贴图界面
    /// 发起，贴图不自动传
    pub upload_host: bool,
}

impl PinApp {
    pub fn new(cc: &eframe::CreationContext<'_>, launch: PinLaunch) -> Self {
        let PinLaunch {
            rgba,
            w,
            h,
            scale,
            pos,
            font,
            source,
            ocr_seed,
            initial_zoom,
            frame_display,
            usable,
            upload_host,
        } = launch;
        crate::apply_window_class(cc);
        // 贴图是独立进程，必须自己挂中文字体，否则按钮/菜单/toast 的中文
        // 会因 egui 内置字体无 CJK 而显示为方框。先用 core Renderer 验证
        // 字节可解析（epaint 对坏字体是 panic 而非 Err）。
        if let Some(bytes) = font {
            if lscreen_core::render::Renderer::new(Some(bytes.clone())).has_font() {
                crate::font::setup_egui_fonts(&cc.egui_ctx, bytes);
            }
        }
        let img = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
        let texture = cc.egui_ctx.load_texture("pin", img, texture_options());
        let native = {
            use raw_window_handle::HasWindowHandle;
            cc.window_handle()
                .ok()
                .and_then(|h| lscreen_capture::NativeWindow::from_raw(h.as_raw()))
        };
        // 吞掉启动前残留的广播命令：新贴图不该响应「上一轮」穿透切换
        let ctl_seen = read_ctl().map(|(_, n)| n).unwrap_or(0);
        // 配置只读一次盘：M15 上传命令 + M21 图床配置同源
        let loaded = crate::config::Config::load();
        let upload_cmd = loaded.upload_command().map(|c| c.to_vec());
        let image_host = loaded.image_host.clone();
        let ocr = ocr_seed.map(|r| match r {
            // 种子全文统一由本进程复制一次：交付链路父进程已复制过（同
            // 内容幂等无害），手动 CLI `--ocr-text` 则由此补上真实复制——
            // 「已自动复制」提示两条链路都如实
            Ok(text) => {
                let copied = export::copy_text_to_clipboard(&text).is_ok();
                OcrPanel::Done { text, copied }
            }
            Err(msg) => OcrPanel::Failed { msg },
        });
        // M21：来自覆盖层上传按钮 → 启动即进确认态，首帧就把确认框
        // 弹出来（用户点「上传」就该直接看到确认框，不必再点贴图工具栏
        // 的按钮）。图床不可用时不进确认态，改由首帧 toast 提示去配置。
        // 先算再进结构体：host_confirm 的初值要读 image_host，而字段本身
        // 也要 move 进去，不能在字面量里引用已 move 的值。
        let host_confirm = if upload_host && image_host.usable() {
            Some(image_host.display_name().to_string())
        } else {
            None
        };
        Self {
            rgba,
            w,
            h,
            base: Vec2::new(w as f32 / scale, h as f32 / scale),
            // 初始缩放不钳 MIN_ZOOM：超大图的屏幕适配值可能低于档位下限，
            // 钳了就失去「适应屏幕」的意义（窗口再次溢出）。用户后续缩放
            // 仍按 MIN_ZOOM/MAX_ZOOM 档位钳制
            zoom: initial_zoom,
            // 固定框 = 建窗适配后的图像显示尺寸（与 run_pin 的建窗尺寸同
            // 一公式），此后缩放只改框内图像（用户 2026-11-28）
            frame_display,
            usable,
            texture: Some(texture),
            toast: None,
            drag: None,
            resize: None,
            view_center: Vec2::new(w as f32 / scale / 2.0, h as f32 / scale / 2.0),
            scale,
            pos,
            topmost: true,
            source,
            native,
            opacity: 1.0,
            through: false,
            pending_full_through_confirmation: false,
            full_through_confirmed: false,
            through_shape: None,
            ctl_seen,
            last_ctl_check: 0.0,
            topmost_pings: 3,
            next_topmost_ping: 0.0,
            upload_cmd,
            upload_job: None,
            upload_filename: None,
            image_host,
            host_confirm,
            upload_host_hint: upload_host,
            bare: false,
            bare_hover_open: false,
            toolbar_pointer: false,
            bare_hover_deadline: std::time::Instant::now(),
            toolbar_row_w: 0.0,
            panel_open: ocr.is_some(),
            panel_anim: 0.0,
            ocr,
            ocr_job: None,
        }
    }

    fn do_copy(&mut self, ctx: &egui::Context) {
        match export::copy_to_clipboard(&self.rgba, self.w, self.h) {
            Ok(()) => self.toast(ctx, "已复制"),
            Err(e) => self.error_toast(ctx, format!("复制失败: {e}")),
        }
    }

    fn do_save(&mut self, ctx: &egui::Context) {
        let path = export::default_save_path("png");
        // 自动命名走防覆盖（create_new 消除 TOCTOU 覆盖窗口）
        match export::save_png_unique(&self.rgba, self.w, self.h, &path) {
            Ok(p) => {
                history::record_file(&p, history::Kind::Pin, self.source.as_deref());
                self.toast(ctx, format!("已保存 {}", p.display()));
            }
            Err(e) => self.error_toast(ctx, format!("保存失败: {e}")),
        }
    }

    /// 编辑：把当前贴图内容交给独立标注窗（run_annotate，同滚动截图
    /// 预览链路），可标注/OCR/重新贴图。贴图本体保持不动——标注窗的
    /// 交付是另一份产物，不回写已存在的贴图。
    fn do_edit(&mut self, ctx: &egui::Context) {
        let Some(img) = image::RgbaImage::from_raw(self.w, self.h, self.rgba.clone()) else {
            self.error_toast(ctx, "贴图数据异常");
            return;
        };
        let mut png = Vec::new();
        if let Err(e) = img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png) {
            self.error_toast(ctx, format!("编码 PNG 失败: {e}"));
            return;
        }
        // 带上当前落点与缩放：标注窗里点 OCR 后，「贴图+识别结果面板」
        // 合体窗会钉回这里（见 ui::SnipApp::scan_ocr 的 pin_handoff 分支）
        let from_pin = Some((self.pos.0, self.pos.1, self.scale));
        match crate::spawn_annotate_stdin(&png, from_pin) {
            Ok(()) => {
                self.toast(ctx, "已进入标注窗");
                // 编辑是窗口接力：标注窗成功启动后关闭当前贴图，避免两个
                // 相同内容的窗口同时留在桌面；启动失败则保留贴图不动。
                self.do_close(ctx);
            }
            Err(e) => self.toast(ctx, e),
        }
    }

    /// 图床上传第一步（M21）：进确认态。只记图床名，贴图像素直接取
    /// self.rgba/w/h；确认前不编码、不联网、不落盘。
    fn ask_upload_host(&mut self, ctx: &egui::Context) {
        if self.upload_job.is_some() || self.host_confirm.is_some() {
            return; // 上传中 / 已有待确认，防连点
        }
        self.host_confirm = Some(self.image_host.display_name().to_string());
        // 必须主动请求重绘：按钮点击发生在 ui() 的绘制段末尾，而确认框的
        // 绘制点（show_host_confirm）在它之前——不补这一下，本帧画不到框，
        // 而贴图窗无输入事件时 eframe 不再重绘，确认框永远不出现
        // （2026-12-02 真机「点了上传没弹窗」）。
        ctx.request_repaint();
    }

    /// 确认后真正上传：编码 PNG + 入历史（内存副本，不在保存目录留文件，
    /// 与覆盖层贴图「本体不落盘」语义一致）→ 后台线程发 HTTPS → 复用
    /// [`Self::poll_upload`] 的成功/失败链路（复制 URL + 回填历史；贴图
    /// 保留不关窗，成功后仍可继续标注/复制）。
    fn confirm_host_upload(&mut self, ctx: &egui::Context) {
        let Some(_name) = self.host_confirm.take() else {
            return;
        };
        let png = match export::encode_png_bytes(&self.rgba, self.w, self.h) {
            Ok(b) => b,
            Err(e) => {
                self.error_toast(ctx, format!("编码贴图失败: {e}"));
                return;
            }
        };
        let cfg = self.image_host.clone();
        let copy = history::record_rgba_named(
            &self.rgba,
            self.w,
            self.h,
            history::Kind::Pin,
            self.source.as_deref(),
        );
        let (tx, rx) = std::sync::mpsc::channel();
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            // filename 只是图床侧展示名，固定值、不含隐私
            let r = crate::image_host::upload(&cfg, &png, "lscreen.png");
            let _ = tx.send(r);
            repaint.request_repaint();
        });
        self.upload_job = Some(rx);
        self.upload_filename = copy;
        self.toast(ctx, "上传中…");
    }

    /// 图床上传确认框：明确写出目标图床 + 敏感内容提示。层级用
    /// `Order::Tooltip`——贴图工具栏 pin-bar 是 `Foreground`，普通 Window
    /// 默认 Middle 会被盖住（2026-12-01 覆盖层真机「点不住」同款坑）。
    ///
    /// 几何：锚**窗口中心**而非顶部——贴图窗口可能很矮（最小 150pt），
    /// 顶部锚点会把按钮推到窗口外被系统裁掉；居中 + 紧凑排版（宽 240、
    /// 间距压到最小）保证最小贴图也放得下。禁拖动防拖出窗口。
    fn show_host_confirm(&mut self, ctx: &egui::Context) {
        let Some(name) = &self.host_confirm else {
            return;
        };
        let name = name.clone();
        let mut open = true;
        let mut confirm = false;
        egui::Window::new("上传到图床")
            .order(egui::Order::Tooltip)
            .collapsible(false)
            .resizable(false)
            .movable(false)
            .constrain(true)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_min_width(240.0);
                ui.label(format!("上传到 {}？", name));
                ui.label(
                    egui::RichText::new("贴图可能含敏感内容，确认后才外发。")
                        .color(ui.visuals().weak_text_color()),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        self.host_confirm = None;
                    }
                    if ui.button("上传").clicked() {
                        confirm = true;
                    }
                });
            });
        if confirm {
            self.confirm_host_upload(ctx);
        } else if !open {
            // 点窗口右上角关闭 = 取消
            self.host_confirm = None;
        }
    }

    /// 上传（M15）：先按保存语义落盘 + 入历史，再把路径交给外部上传命令
    /// （后台线程跑，贴图不关不卡）。成功复制 URL + 回填历史 url；失败 toast。
    fn do_upload(&mut self, ctx: &egui::Context) {
        if self.upload_job.is_some() {
            return;
        }
        let Some(cmd) = self.upload_cmd.clone() else {
            return;
        };
        let path = export::default_save_path("png");
        let saved = match export::save_png_unique(&self.rgba, self.w, self.h, &path) {
            Ok(p) => p,
            Err(e) => {
                self.error_toast(ctx, format!("保存失败: {e}"));
                return;
            }
        };
        let copy = history::record_file(&saved, history::Kind::Pin, self.source.as_deref());
        let (tx, rx) = std::sync::mpsc::channel();
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let r = crate::upload::run(&cmd, &saved);
            let _ = tx.send(r);
            repaint.request_repaint();
        });
        self.upload_job = Some(rx);
        self.upload_filename = copy;
        self.toast(ctx, "上传中…");
    }

    /// 每帧轮询后台上传结果（线程完成时主动 request_repaint 唤醒——
    /// 贴图窗口无输入事件时 eframe 不会再重绘，与 pins.ctl 心跳同一坑）。
    fn poll_upload(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.upload_job else { return };
        match rx.try_recv() {
            Ok(Ok(url)) => {
                self.upload_job = None;
                if let Some(name) = self.upload_filename.take() {
                    history::set_url(&name, &url);
                }
                match export::copy_text_to_clipboard(&url) {
                    Ok(()) => self.toast(ctx, "已上传，链接已复制"),
                    // URL 不丢：直接进 toast 展示（贴图无结果面板可复用）。
                    // 属半失败（上传成功但没进剪贴板）→ 走 Error 级醒目样式
                    Err(e) => self.error_toast(ctx, format!("已上传（复制失败 {e}）：{url}")),
                }
            }
            Ok(Err(e)) => {
                self.upload_job = None;
                self.upload_filename = None;
                self.error_toast(ctx, format!("上传失败: {e}"));
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.upload_job = None;
                self.upload_filename = None;
                self.error_toast(ctx, "上传线程异常退出");
            }
        }
    }

    fn do_close(&mut self, ctx: &egui::Context) {
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, ViewportCommand::Close);
    }

    /// 工具条「识别文字」按钮：无结果/上次失败 → 后台识别并展开面板；
    /// 已有结果 → 单纯开/合面板（不重复识别）；识别中 → 忽略连点（R2）。
    fn toggle_ocr(&mut self, ctx: &egui::Context) {
        // 纯图模式没有面板位：先恢复完整布局再识别/开合面板
        self.bare = false;
        match &self.ocr {
            Some(OcrPanel::Running) => {} // 识别中：防连点
            Some(OcrPanel::Done { .. }) => self.set_panel_open(ctx, !self.panel_open),
            // 尚未识别过、或上次失败/文件读取失败：重新识别并展开面板（R7 可重试）
            Some(OcrPanel::Failed { .. }) | None => self.start_ocr(ctx),
        }
    }

    /// 当前模式下的窗口尺寸。**正常模式 = 建窗时定死的框**（包裹建窗
    /// 缩放下的图像显示尺寸 + 四周内边距 + 底部条带，面板展开再加面板
    /// 宽）——滚轮/按钮缩放只改框内图像大小、框不动（用户 2026-11-28
    /// 明确要求，恢复旧 R9 固定框；框自身的尺寸只在建窗与旋转/翻转重
    /// 适配时变化，见 `frame_display`）。纯图模式无框，窗口 = 图像当前
    /// 显示尺寸（[`bare_window_size`]），随缩放跟随、严格紧贴无黑边
    /// （2026-12-24 用户：长图两侧黑边，要求去掉宽度保底钳制）。
    fn current_window_size(&self) -> Vec2 {
        if self.bare {
            // 纯图：窗口**恒**严格紧贴图像（零黑边）。悬停工具条在独立
            // 置顶小窗里（见 show_viewport_toolbar），本窗口不再随悬停
            // resize——resize 时 glow 表面重建会让整窗闪一帧（2026-12-25
            // 用户连续两版反馈「闪一下」），从根源上不 resize 就没有闪烁
            bare_window_size(self.base, self.zoom)
        } else {
            window_size_at(self.frame_display, self.panel_open)
        }
    }

    /// 纯图模式切换：只显示图片（隐藏边框/工具条/面板），鼠标移入在图像
    /// 下方浮出单行工具条带。进入时窗口收到图像当前显示尺寸（条带从收起
    /// 态开始——指针多半停在原工具条按钮上，已不在纯图窗口内），退出恢复
    /// 完整布局（2026-11-23 用户要求）。
    fn toggle_bare(&mut self, ctx: &egui::Context) {
        self.bare = !self.bare;
        self.bare_hover_open = false;
        ctx.send_viewport_cmd_to(
            egui::ViewportId::ROOT,
            ViewportCommand::InnerSize(self.current_window_size()),
        );
    }

    /// 面板开合（R3）：展开/收起只增减窗口宽度（PANEL_W），图像显示区域
    /// 尺寸不变。InnerSize 下一帧生效，面板与图像布局当帧即按新状态排布。
    fn set_panel_open(&mut self, ctx: &egui::Context, open: bool) {
        if self.panel_open == open {
            return;
        }
        self.panel_open = open;
        ctx.send_viewport_cmd_to(
            egui::ViewportId::ROOT,
            ViewportCommand::InnerSize(self.current_window_size()),
        );
    }

    /// 后台启动 OCR（不卡 UI，线程 + channel 同 upload_job/scan_ocr 模式）。
    /// 引擎构造/探测与推理全在 worker；完成经 request_repaint 唤醒本窗口
    /// （贴图无输入事件时 eframe 不会再重绘）。识别成功顺手把全文复制进
    /// 剪贴板——与覆盖层交付链路同一行为，用户预期「OCR = 结果在剪贴板」。
    fn start_ocr(&mut self, ctx: &egui::Context) {
        if self.ocr_job.is_some() {
            return;
        }
        let (rgba, w, h) = (self.rgba.clone(), self.w, self.h);
        let (tx, rx) = std::sync::mpsc::channel();
        self.ocr_job = Some(rx);
        self.ocr = Some(OcrPanel::Running);
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let out = (|| -> Result<String, String> {
                let cfg = crate::config::Config::load();
                let engine = lscreen_ocr::screenshot_engine(Some(&cfg.ocr.engine));
                if !engine.available() {
                    return Err(engine.describe());
                }
                let out = engine.recognize(&rgba, w, h).map_err(|e| e.to_string())?;
                let items: Vec<String> = out
                    .blocks
                    .into_iter()
                    .map(|b| b.text)
                    .filter(|t| !t.trim().is_empty())
                    .collect();
                if items.is_empty() {
                    return Err("图中未识别到文字".into());
                }
                Ok(items.join("\n"))
            })();
            let _ = tx.send(out);
            repaint.request_repaint();
        });
        self.set_panel_open(ctx, true);
    }

    /// 每帧轮询后台 OCR 结果；进行中每 120ms 保活一次重绘（转圈动画）。
    fn poll_ocr(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.ocr_job else { return };
        ctx.request_repaint_after(std::time::Duration::from_millis(120));
        match rx.try_recv() {
            Ok(Ok(text)) => {
                self.ocr_job = None;
                // 与交付链路一致：全文自动进剪贴板，「复制全部」可随时重抄
                let copied = export::copy_text_to_clipboard(&text).is_ok();
                self.ocr = Some(OcrPanel::Done { text, copied });
            }
            Ok(Err(msg)) => {
                self.ocr_job = None;
                self.ocr = Some(OcrPanel::Failed { msg });
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.ocr_job = None;
                self.ocr = Some(OcrPanel::Failed {
                    msg: "识别线程异常退出".into(),
                });
            }
        }
    }

    /// 处理工具条或“更多”菜单发出的穿透切换请求。输入来自当前窗口状态和
    /// 平台能力：区域穿透直接切换；整窗穿透首次只打开确认窗，不产生原生副作用。
    fn request_through_toggle(&mut self, ctx: &egui::Context) {
        match through_request(
            self.through,
            lscreen_capture::NativeWindow::input_region_supported(),
            self.full_through_confirmed,
        ) {
            ThroughRequest::Apply(through) => self.set_through(ctx, through),
            ThroughRequest::AskForFullWindowConfirmation => {
                self.pending_full_through_confirmation = true;
            }
        }
    }

    /// 显示整窗穿透确认窗。确认文案明确说明工具条也会失去点击，以及 Esc/托盘
    /// 两条恢复路径；只有用户点击确认后才调用 `set_through` 写入原生窗口状态。
    fn show_through_confirmation(&mut self, ctx: &egui::Context) {
        if !self.pending_full_through_confirmation {
            return;
        }

        let response = egui::Modal::new(egui::Id::new("pin-through-confirm")).show(ctx, |ui| {
            ui.set_min_width(380.0);
            ui.set_max_width(380.0);
            ui.strong(egui::RichText::new("开启整窗点击穿透？").size(16.0));
            ui.add_space(6.0);
            ui.label("开启后，整张贴图（包括底部工具条）都不再接收鼠标点击。");
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(
                    "恢复方式：按 Esc（窗口仍有焦点时），或从托盘选择「贴图 → 关闭穿透」。",
                )
                .weak(),
            );
            ui.add_space(14.0);
            ui.separator();
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let confirm = ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new("我已了解，开启").strong().size(13.5),
                            )
                            .fill(ui.visuals().selection.bg_fill)
                            .min_size(egui::vec2(124.0, 26.0)),
                        )
                        .clicked();
                    let cancel = ui.button("取消").clicked();
                    (confirm, cancel)
                })
                .inner
            })
        });
        let (confirm, mut cancel) = response.inner.inner;
        if response.should_close() {
            cancel = true;
        }

        if confirm {
            // 用户已经看到并确认恢复路径，后续在同一贴图窗口内可直接再次开启。
            self.pending_full_through_confirmation = false;
            self.full_through_confirmed = true;
            self.set_through(ctx, true);
        } else if cancel {
            self.pending_full_through_confirmation = false;
        }
    }

    /// 切换点击穿透。开启后**图像区**不收指针事件（点击落到下层窗口）；
    /// 支持区域穿透的平台（X11）工具条条带保留交互——再点穿透按钮即恢复，
    /// Esc（若仍持焦点）与托盘菜单「贴图 → 关闭穿透」（广播 pins.ctl，
    /// 本进程 300ms 心跳轮询）仍是备用出口。整窗穿透平台（Win/mac）
    /// 条带一并穿透，恢复只剩 Esc/托盘。
    fn set_through(&mut self, ctx: &egui::Context, through: bool) {
        if self.through == through {
            return;
        }
        let Some(n) = self.native.clone() else {
            self.toast(ctx, "当前环境不支持点击穿透");
            return;
        };
        if through && lscreen_capture::NativeWindow::input_region_supported() {
            // 先置状态再刷新：refresh_input_shape 按指纹下发，失败回滚
            self.through = true;
            if !self.refresh_input_shape(ctx) {
                self.through = false;
                return;
            }
            self.toast(
                ctx,
                "穿透已开：图片区点击穿到下层，工具条仍可操作，再点本按钮恢复",
            );
            return;
        }
        if let Err(e) = n.set_click_through(through, None) {
            self.error_toast(ctx, format!("点击穿透设置失败: {e}"));
            return;
        }
        self.through = through;
        self.through_shape = None;
        self.toast(
            ctx,
            if through {
                "穿透已开：Esc 或托盘「贴图 → 关闭穿透」恢复"
            } else {
                "已恢复交互"
            },
        );
    }

    /// 穿透期间的输入区维护（仅区域穿透平台）：把 XShape 输入区重设为
    /// 当前底部条带的物理像素矩形，图像区点击穿到下层、条带（含穿透
    /// 按钮与缩放/关闭等）保持可交互。窗口尺寸变化（缩放/旋转，条带
    /// 按钮在穿透中仍可点）后条带位置随之变化——请求的 InnerSize 下一
    /// 帧才反映到 viewport 实际值，靠逐帧/心跳帧的指纹比对追平。返回
    /// 是否成功（失败已 toast，调用方回滚穿透状态）。
    fn refresh_input_shape(&mut self, ctx: &egui::Context) -> bool {
        let Some(inner) = ctx.input(|i| i.viewport().inner_rect) else {
            return true; // 建窗初期取不到：维持现状，下一帧再试
        };
        let ppp = ctx.pixels_per_point();
        let strip = bar_strip_physical(inner.size(), ppp);
        if self.through_shape == Some(strip) {
            return true;
        }
        let Some(n) = &self.native else {
            return false;
        };
        match n.set_click_through(true, Some(strip)) {
            Ok(()) => {
                self.through_shape = Some(strip);
                true
            }
            Err(e) => {
                self.error_toast(ctx, format!("点击穿透设置失败: {e}"));
                false
            }
        }
    }

    /// 穿透期间的托盘广播轮询。窗口无输入事件后 eframe 不会再重绘，
    /// 必须主动心跳（与历史面板 raise 信号同一坑），否则轮询永不执行。
    fn poll_ctl(&mut self, ctx: &egui::Context) {
        ctx.request_repaint_after(std::time::Duration::from_millis(300));
        let now = ctx.input(|i| i.time);
        if now - self.last_ctl_check < 0.3 {
            return;
        }
        self.last_ctl_check = now;
        let Some((cmd, nonce)) = read_ctl() else {
            return;
        };
        if nonce == self.ctl_seen {
            return;
        }
        self.ctl_seen = nonce;
        match cmd.as_str() {
            "unthrough" => self.set_through(ctx, false),
            "close" => self.do_close(ctx),
            _ => {}
        }
    }

    /// Shift+滚轮调不透明度（20%–100%）。平台调用失败（拿不到句柄/系统
    /// 拒绝）回滚状态值，避免 UI 显示与实际不符。
    fn adjust_opacity(&mut self, ctx: &egui::Context, scroll: f32) {
        let old = self.opacity;
        // 一格标准滚轮 ≈ ±0.125：全量程 6–7 格，与 Snipaste 手感接近
        self.opacity = (self.opacity + scroll / 800.0).clamp(MIN_OPACITY, 1.0);
        if (self.opacity - old).abs() < f32::EPSILON {
            return;
        }
        let applied = self
            .native
            .as_ref()
            .map(|n| n.set_opacity(self.opacity).is_ok())
            .unwrap_or(false);
        if !applied {
            self.opacity = old;
            self.toast(ctx, "当前环境不支持窗口不透明度");
            return;
        }
        let pct = (self.opacity * 100.0).round() as i32;
        self.toast(ctx, format!("不透明度 {pct}%"));
    }

    /// 变换（旋转/翻转）后的公共收尾：重建纹理、按新宽高重算基准尺寸并
    /// 请求窗口尺寸更新（旋转交换宽高，窗口仍=新基准尺寸+边距，与缩放
    /// 无关，见 window_size_at）。复制/保存直接用 self.rgba——所见即所得。
    fn after_transform(&mut self, ctx: &egui::Context, rgba: Vec<u8>, w: u32, h: u32) {
        self.rgba = rgba;
        self.w = w;
        self.h = h;
        self.base = Vec2::new(w as f32 / self.scale, h as f32 / self.scale);
        // TextureHandle::set 需 &mut：clone 句柄（内部 Arc，廉价）
        if let Some(mut t) = self.texture.clone() {
            let img =
                egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &self.rgba);
            t.set(img, texture_options());
        }
        // 旋转/翻转后基准尺寸变化：框按当前 zoom 重算；超出所在屏可摆放
        // 区时缩小 zoom 重适配（大图适配后旋转 90° 必然超屏，工具条不能
        // 再次被推出屏外），缩放提示如实变化（随后被旋转 toast 覆盖）
        let fit = self
            .usable
            .filter(|s| s.x > 0.0 && s.y > 0.0)
            .map(|s| fit_zoom(self.base, self.panel_open, s));
        let cap = fit.unwrap_or(f32::MAX);
        if self.zoom > cap {
            self.zoom = cap.max(0.05);
        }
        self.frame_display = self.base * self.zoom;
        // 基准尺寸变了，视口中心回图像中心
        self.view_center = self.base / 2.0;
        ctx.send_viewport_cmd_to(
            egui::ViewportId::ROOT,
            ViewportCommand::InnerSize(self.current_window_size()),
        );
    }

    fn rotate_cw(&mut self, ctx: &egui::Context) {
        let (out, w, h) = rotate_cw_rgba(&self.rgba, self.w, self.h);
        self.after_transform(ctx, out, w, h);
        self.toast(ctx, "旋转 90°");
    }

    fn flip(&mut self, ctx: &egui::Context, horizontal: bool) {
        let (mut rgba, w, h) = (std::mem::take(&mut self.rgba), self.w, self.h);
        flip_rgba(&mut rgba, w, h, horizontal);
        self.after_transform(ctx, rgba, w, h);
        self.toast(
            ctx,
            if horizontal {
                "水平翻转"
            } else {
                "垂直翻转"
            },
        );
    }

    /// 边缘/角拖拽改框的逐帧处理（手柄见 ui 末尾；状态见 ResizeState）。
    /// 指针位置直接换算各维目标**框体尺寸**（图像缩放/zoom 不变，超出
    /// 裁掉、不足留白居中，宽高独立拉伸）；西/北锚在对侧边/角，窗口
    /// 位置随框尺寸平移（用起手窗口尺寸推对侧坐标）。
    fn handle_frame_resize(&mut self, ctx: &egui::Context) {
        let Some(r) = self.resize.as_ref() else {
            return;
        };
        if !ctx.input(|i| i.pointer.primary_down()) {
            self.resize = None;
            return;
        }
        let scale = self.scale;
        // 与移动拖拽同一双源：优先绝对指针坐标（与窗口尺寸/位置变化解耦，
        // 无自激回路），拿不到退回 egui 局部坐标且仅在指针真实移动时
        let pointer = lscreen_capture::cursor_position()
            .map(|(x, y)| Pos2::new(x as f32 / scale, y as f32 / scale))
            .or_else(|| {
                ctx.input(|i| {
                    let fresh = i.pointer.delta() != Vec2::ZERO;
                    match (fresh, i.viewport().outer_rect, i.pointer.latest_pos()) {
                        (true, Some(o), Some(c)) => Some(o.min + c.to_vec2()),
                        _ => None,
                    }
                })
            });
        let Some(p) = pointer else {
            return;
        };
        // 各维目标框体尺寸 = 指针到固定边/角的距离 − 固定件（起手窗口
        // 尺寸 − 起手框显示尺寸）；宽高独立、zoom 不变
        let chrome = r.start_window - r.start_display;
        let new_w = if r.east {
            p.x - r.anchor.x - chrome.x
        } else if r.west {
            r.anchor.x + r.start_window.x - p.x - chrome.x
        } else {
            r.start_display.x
        };
        let new_h = if r.south {
            p.y - r.anchor.y - chrome.y
        } else if r.north {
            r.anchor.y + r.start_window.y - p.y - chrome.y
        } else {
            r.start_display.y
        };
        // 下限：最低显示宽高（宽扁图不能拖到 96px 高以下——OCR/阅读场景
        // 太挤，用户 2026-11-28「最低高度没限制吗」；窗口保底宽 410 由
        // current_window_size 统一生效）
        let frame_display = Vec2::new(new_w.max(MIN_DISPLAY_W), new_h.max(MIN_DISPLAY_H));
        if (frame_display.x - self.frame_display.x).abs() < 1e-3
            && (frame_display.y - self.frame_display.y).abs() < 1e-3
        {
            return;
        }
        self.frame_display = frame_display;
        let win = self.current_window_size();
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, ViewportCommand::InnerSize(win));
        // 西/北：对侧边/角固定，窗口位置 = 固定边角 − 新窗口尺寸
        if r.west || r.north {
            let mut target = r.anchor;
            if r.west {
                target.x = r.anchor.x + r.start_window.x - win.x;
            }
            if r.north {
                target.y = r.anchor.y + r.start_window.y - win.y;
            }
            ctx.send_viewport_cmd_to(
                egui::ViewportId::ROOT,
                ViewportCommand::OuterPosition(target),
            );
            self.pos = (target.x, target.y);
        }
        // 窗口尺寸变化 → 底部条带位置变化，强制下一帧重发输入区
        self.through_shape = None;
    }

    /// 设定缩放（工具条 −/+/百分比与键盘 +/−/0 用）。**框不动**（尺寸在
    /// 建窗时定死），只有框内图像以中心为锚缩放，超出部分裁掉
    /// （用户 2026-11-28：外面框不要变大小，只变里面的图）。
    fn set_zoom(&mut self, ctx: &egui::Context, zoom: f32) {
        let z = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        if (z - self.zoom).abs() < 1e-3 {
            return;
        }
        self.zoom = z;
        // 纯图模式无框：窗口 = 图像当前显示尺寸，缩放时跟随
        if self.bare {
            ctx.send_viewport_cmd_to(
                egui::ViewportId::ROOT,
                ViewportCommand::InnerSize(self.current_window_size()),
            );
        }
        let pct = (z * 100.0).round() as i32;
        self.toast(ctx, format!("{pct}%"));
    }

    /// 档位步进（−/+ 按钮）：像主流看图软件一样吸附到干净档位，
    /// 连点不累积浮点误差
    fn step_zoom(&mut self, ctx: &egui::Context, up: bool) {
        const STEPS: [f32; 11] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0];
        let cur = self.zoom;
        let next = if up {
            STEPS.iter().copied().find(|s| *s > cur + 1e-3)
        } else {
            STEPS.iter().copied().rev().find(|s| *s < cur - 1e-3)
        };
        if let Some(n) = next {
            self.set_zoom(ctx, n);
        }
    }

    fn toggle_topmost(&mut self, ctx: &egui::Context) {
        self.topmost = !self.topmost;
        let level = if self.topmost {
            egui::viewport::WindowLevel::AlwaysOnTop
        } else {
            egui::viewport::WindowLevel::Normal
        };
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, ViewportCommand::WindowLevel(level));
        self.toast(
            ctx,
            if self.topmost {
                "已置顶"
            } else {
                "已取消置顶"
            },
        );
    }

    /// 建窗期置顶补发：`with_always_on_top` 建窗选项在部分 WM（Deepin
    /// kwin 实测）不落地——贴图从未真正持有 `_NET_WM_STATE_ABOVE`，只靠
    /// 「最新激活的普通窗口」假性置顶；一旦穿透后点击落到下层窗口（激活
    /// +raise），立刻被盖住（v0.11.2 用户反馈「点穿透就后台了」）。
    /// `ViewportCommand::WindowLevel` 在已 map 窗口上实测有效（egui-winit
    /// 与 winit X11 均无去重、每次真发 EWMH 消息，幂等），故建窗后分 3
    /// 次（0/0.3/0.9s）重发覆盖 WM 时序。补发期间主动 request_repaint：
    /// 贴图无输入事件时 eframe 不重绘，定时发送不会触发。
    fn ping_window_level(&mut self, ctx: &egui::Context) {
        if self.topmost_pings == 0 {
            return;
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(300));
        let now = ctx.input(|i| i.time);
        if now < self.next_topmost_ping {
            return;
        }
        ctx.send_viewport_cmd_to(
            egui::ViewportId::ROOT,
            ViewportCommand::WindowLevel(egui::viewport::WindowLevel::AlwaysOnTop),
        );
        self.topmost_pings -= 1;
        self.next_topmost_ping = now + 0.3;
    }

    fn toast(&mut self, ctx: &egui::Context, msg: impl Into<String>) {
        self.toast = Some((
            msg.into(),
            ctx.input(|i| i.time) + TOAST_SECS,
            ToastKind::Info,
        ));
    }

    /// 失败提示：红底白字、停留更久、锚顶部居中（2026-12-02 用户反馈
    /// 「上传失败的 toast 不太明显」——原 1.6s 半透明黑底，深色贴图上几乎
    /// 看不见、也来不及读）。
    fn error_toast(&mut self, ctx: &egui::Context, msg: impl Into<String>) {
        self.toast = Some((
            msg.into(),
            ctx.input(|i| i.time) + ERROR_TOAST_SECS,
            ToastKind::Error,
        ));
    }

    /// 滚轮缩放：与 set_zoom 同语义——框不动，只有框内图像以中心为锚
    /// 缩放，超出部分裁掉。Shift+滚轮仍是不透明度。
    fn handle_zoom(&mut self, ctx: &egui::Context) {
        // Shift+滚轮被 egui 默认归为「水平滚动」（horizontal_scroll_modifier
        // = SHIFT），值落在 delta.x——纵轴读取对 Shift 组合恒为 0，必须合成
        let (sy, sx) = ctx.input(|i| (i.smooth_scroll_delta.y, i.smooth_scroll_delta.x));
        // Shift+滚轮 = 不透明度（用户决策：独立于缩放的修饰键方案，不做
        // 可配置快捷键——贴图内交互本就无冲突面）
        let shifted = ctx.input(|i| i.modifiers.shift);
        let scroll = if shifted { sx + sy } else { sy };
        if scroll == 0.0 {
            return;
        }
        if shifted {
            self.adjust_opacity(ctx, scroll);
            return;
        }
        // 每 400pt 滚动量 ≈ e 倍缩放；向上滚为正 = 放大
        let factor = (scroll / 400.0).exp();
        let new_zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        if new_zoom == self.zoom {
            return;
        }
        let old_zoom = self.zoom;
        self.zoom = new_zoom;
        // 纯图模式无框：窗口跟随图像显示尺寸
        if self.bare {
            ctx.send_viewport_cmd_to(
                egui::ViewportId::ROOT,
                ViewportCommand::InnerSize(self.current_window_size()),
            );
        }

        let pct = (new_zoom * 100.0).round() as i32;
        let dir = if new_zoom > old_zoom { "+" } else { "" };
        self.toast(ctx, format!("{dir}{pct}%"));
    }

    /// 悬停工具条的独立置顶小窗（边框/纯图统一，2026-12-25）：宽随按钮
    /// 行实测值、高 = [`crate::ui::toolbar::BTN`] + 16，无边框透明、
    /// 置顶。immediate 视口在主窗帧内同步执行，可直接借用 `self` 渲染
    /// 并记账。小窗内按钮的 ViewportCommand 一律
    /// `send_viewport_cmd_to(ViewportId::ROOT)` 显式发主窗——
    /// `send_viewport_cmd` 发给当前视口，在小窗回调里就是小窗自己
    /// （关闭 × 曾因此「点了没反应」）。
    fn show_viewport_toolbar(&mut self, pin_ctx: &egui::Context, pos: Pos2, size: Vec2) {
        let bar = Rect::from_min_size(Pos2::ZERO, size);
        pin_ctx.show_viewport_immediate(
            egui::ViewportId(egui::Id::new("pin-toolbar")),
            egui::ViewportBuilder::default()
                .with_app_id("lscreen-pin-toolbar")
                .with_position(pos)
                .with_inner_size(size)
                .with_decorations(false)
                .with_transparent(true)
                .with_always_on_top()
                .with_resizable(false),
            |ui, _class| {
                // 指针在小窗内：供下一帧主窗联合判定小窗存留（指针从图
                // 像挪到小窗上时，主窗已经看不到指针）
                self.toolbar_pointer = ui.ctx().input(|i| i.pointer.latest_pos().is_some());
                // 焦点在小窗时 Esc 也要能关贴图
                use egui::{Key, Modifiers};
                if ui
                    .ctx()
                    .input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
                {
                    self.do_close(pin_ctx);
                }
                // 圆角底板：模仿截图覆盖层工具条的 Frame::popup 观感——
                // 加深底 + 圆角 + 细描边，四角外露出桌面（2026-12-25 用户）
                let bg = Rect::from_min_size(Pos2::new(2.0, 2.0), size - Vec2::splat(4.0));
                ui.painter().rect_filled(bg, 6.0, ui.visuals().window_fill);
                ui.painter().rect_stroke(
                    bg,
                    6.0,
                    ui.visuals().window_stroke,
                    egui::StrokeKind::Inside,
                );
                self.show_toolbar(ui.ctx(), bar);
            },
        );
    }

    /// 工具条按钮行：渲染进 `ctx` 所在视口（当前唯一调用方是工具条独立
    /// 小窗，见 [`Self::show_viewport_toolbar`]）。按钮动作统一收集进
    /// `ToolbarAction`、由本函数末尾分发，视口命令一律
    /// `send_viewport_cmd_to(ViewportId::ROOT)` 落到贴图窗口。
    ///
    /// 全图标常驻（v0.11.4）：不再按宽度收纳进「更多」——收纳曾把穿透
    /// 按钮藏进二级菜单，穿透开启后菜单锚在穿透窗口里点不开，只剩
    /// Esc/托盘两条暗道可恢复。纯图模式窗口严格紧贴图像（2026-12-24
    /// 用户要求无黑边），悬停工具条在独立小窗，任何动作依旧常驻不进
    /// 二级菜单。悬停即出文字提示（icon_button 自带 on_hover_text）。
    fn show_toolbar(&mut self, ctx: &egui::Context, bar: Rect) {
        use crate::ui::toolbar::{
            action_button, draw_check, draw_close, draw_host_upload, draw_ocr, draw_save,
            draw_upload, icon_button,
        };
        // 主排恒单行，从条带内边距 8pt 起**左对齐**——小窗本身已左对齐
        // 图像左缘（2026-12-25 用户「按钮组从图片左侧开始」），首帧小窗
        // 尺寸未跟上内容宽时右侧短暂溢出，下一帧实测行宽回填即恢复
        let pos = Pos2::new(
            bar.min.x + 8.0,
            bar.center().y - crate::ui::toolbar::BTN / 2.0,
        );
        let mut action = None;
        let (topmost, through, zoom, upload_busy) = (
            self.topmost,
            self.through,
            self.zoom,
            self.upload_job.is_some(),
        );
        let (ocr_busy, ocr_open) = (self.ocr_job.is_some(), self.panel_open);
        let bare = self.bare;
        // 主排按钮行（正常模式条带与纯图悬停条带共用同一份内容、顺序与
        // 提示语）
        let mut button_row = |ui: &mut egui::Ui| {
            ui.spacing_mut().item_spacing = Vec2::splat(2.0);
            if icon_button(ui, topmost, "置顶：保持在最上层（点击切换）", draw_topmost).clicked()
            {
                action = Some(ToolbarAction::ToggleTopmost);
            }
            // 区域穿透平台（X11）：条带保留交互，再点本按钮恢复；
            // 整窗平台首次开启前会明确提示只能用 Esc/托盘恢复。
            let tip = if lscreen_capture::NativeWindow::input_region_supported() {
                "点击穿透：图片区点击穿到下层窗口，工具条仍可操作（再点一次恢复，或 Esc/托盘菜单）"
            } else {
                "点击穿透：整窗将不再接收点击，开启前会提示恢复方式"
            };
            if icon_button(ui, through, tip, draw_through).clicked() {
                action = Some(ToolbarAction::ToggleThrough);
            }
            if action_button(ui, true, "顺时针旋转 90° (R)", draw_rotate) {
                action = Some(ToolbarAction::Rotate);
            }
            if action_button(ui, true, "水平翻转 (H)", draw_flip) {
                action = Some(ToolbarAction::FlipHorizontal);
            }
            if action_button(ui, true, "垂直翻转 (V)", draw_flip_v) {
                action = Some(ToolbarAction::FlipVertical);
            }
            if action_button(ui, true, "缩小（键盘 -）", draw_minus) {
                action = Some(ToolbarAction::ZoomOut);
            }
            // 百分比 = 缩放预览，点击重置 100%。与图标按钮同槽位、
            // 同分层底色（静置淡底/悬停亮底），整排视觉一致
            let pct = (zoom * 100.0).round() as i32;
            let (slot, resp) = ui.allocate_exact_size(
                Vec2::new(44.0, crate::ui::toolbar::BTN),
                egui::Sense::click(),
            );
            let zoom_vis = ui.style().interact(&resp);
            let zoom_bg = if resp.hovered() {
                zoom_vis.weak_bg_fill
            } else {
                ui.style().visuals.extreme_bg_color
            };
            ui.painter().rect_filled(slot, 4.0, zoom_bg);
            // 垂直居中带 cap 校准（与标号同源问题）：egui 整行居中
            // 含下伸部，数字会偏高——基线放到「槽位中心 + cap/2」
            let font_id = egui::FontId::proportional(12.0);
            let galley =
                ui.painter()
                    .layout_no_wrap(format!("{pct}%"), font_id, zoom_vis.fg_stroke.color);
            let baseline_in_row = galley
                .rows
                .first()
                .and_then(|r| r.glyphs.first().map(|g| g.pos.y))
                .unwrap_or_else(|| galley.size().y * 0.5);
            let baseline = slot.center().y + crate::ui::cap_ratio() * 12.0 * 0.5;
            ui.painter().galley(
                egui::Pos2::new(
                    slot.center().x - galley.size().x * 0.5,
                    baseline - baseline_in_row,
                ),
                galley,
                zoom_vis.fg_stroke.color,
            );
            if resp
                .on_hover_text("缩放预览，点击重置为 100%（键盘 0）")
                .clicked()
            {
                action = Some(ToolbarAction::ZoomReset);
            }
            if action_button(ui, true, "放大（键盘 +）", draw_plus) {
                action = Some(ToolbarAction::ZoomIn);
            }
            // 编辑：交给独立标注窗（保存/复制/贴图回交在这里做）
            if action_button(
                ui,
                true,
                "返回编辑：在标注窗打开本贴图（可标注/OCR）",
                draw_edit,
            ) {
                action = Some(ToolbarAction::Edit);
            }
            // 纯图模式：只显示图片，鼠标移入浮出工具条（再点恢复）
            let bare_tip = if bare {
                "显示外层：恢复边框与工具栏"
            } else {
                "隐藏外层：只显示图片（鼠标移入浮出工具栏）"
            };
            if action_button(ui, true, bare_tip, draw_bare) {
                action = Some(ToolbarAction::ToggleBare);
            }
            // 识别文字：无结果时点击=后台识别并展开右侧面板；已有
            // 结果=开/合面板；识别中=禁用防连点（R2）。面板展开时
            // 按钮高亮（选中态），语义同「面板开关」
            let ocr_tip = if ocr_busy {
                "识别中…"
            } else if self
                .ocr
                .as_ref()
                .is_some_and(|s| matches!(s, OcrPanel::Done { .. }))
            {
                "识别文字：开/合右侧结果面板（点重试按钮可重新识别）"
            } else {
                "识别文字：在贴图内识别文字，结果显示在右侧面板"
            };
            if ocr_busy {
                action_button(ui, false, ocr_tip, draw_ocr);
            } else if icon_button(ui, ocr_open, ocr_tip, draw_ocr).clicked() {
                action = Some(ToolbarAction::ToggleOcr);
            }
            if action_button(ui, true, "保存为 PNG (Ctrl+S)", draw_save) {
                action = Some(ToolbarAction::Save);
            }
            // 上传按钮仅配置了 [upload].command 时出现
            if self.upload_cmd.is_some() {
                let tip = if upload_busy {
                    "上传中…"
                } else {
                    "上传：保存并交给外部命令，链接自动复制"
                };
                if action_button(ui, !upload_busy, tip, draw_upload) {
                    action = Some(ToolbarAction::Upload);
                }
            }
            // 上传到图床（M21）：配置开关打开 + 凭据齐备时出现；点击
            // 先弹确认框，确认后由贴图直接外发（成功后贴图保留）
            if self.image_host.usable() {
                let busy = upload_busy || self.host_confirm.is_some();
                let name = self.image_host.display_name();
                let tip = if upload_busy {
                    "上传中…".to_string()
                } else {
                    format!("上传到 {name}：把贴图发出，图片 URL 自动复制")
                };
                if action_button(ui, !busy, &tip, draw_host_upload) {
                    action = Some(ToolbarAction::UploadHost);
                }
            }
            if action_button(ui, true, "关闭贴图 (Esc / Delete)", draw_close) {
                action = Some(ToolbarAction::Close);
            }
            // 最常用动作放最右：对号 = 复制并关闭（仅复制走双击/Ctrl+C）
            if action_button(
                ui,
                true,
                "复制并关闭 (空格 同款；Ctrl+C/双击 仅复制)",
                draw_check,
            ) {
                action = Some(ToolbarAction::CopyAndClose);
            }
        };
        let bar_resp = egui::Area::new(egui::Id::new("pin-bar"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos)
            .interactable(true)
            .movable(false)
            .show(ctx, |ui| {
                ui.horizontal(&mut button_row);
            });
        // 回填实测行宽：下一帧起小窗尺寸与居中锚定都用精确值（首帧为估算）
        self.toolbar_row_w = bar_resp.response.rect.width();

        // 面板专属操作（|← 收起、复制全文）不再挤在工具条右端：独立小窗
        // 宽度只包主排，右对齐坐标会落在主排末两个按钮（×/✓）上把它们
        // 盖住（2026-12-25 用户反馈）——已移回面板标题栏，见 show_ocr_panel
        match action {
            Some(ToolbarAction::Save) => self.do_save(ctx),
            Some(ToolbarAction::Close) => self.do_close(ctx),
            Some(ToolbarAction::CopyAndClose) => {
                // 对号 = 拿到图并结束：复制后直接关闭（仅复制走双击/Ctrl+C）
                self.do_copy(ctx);
                self.do_close(ctx);
            }
            Some(ToolbarAction::ToggleTopmost) => self.toggle_topmost(ctx),
            Some(ToolbarAction::ToggleThrough) => self.request_through_toggle(ctx),
            Some(ToolbarAction::Rotate) => self.rotate_cw(ctx),
            Some(ToolbarAction::FlipHorizontal) => self.flip(ctx, true),
            Some(ToolbarAction::FlipVertical) => self.flip(ctx, false),
            Some(ToolbarAction::ZoomOut) => self.step_zoom(ctx, false),
            Some(ToolbarAction::ZoomReset) => self.set_zoom(ctx, 1.0),
            Some(ToolbarAction::ZoomIn) => self.step_zoom(ctx, true),
            Some(ToolbarAction::Upload) => self.do_upload(ctx),
            Some(ToolbarAction::UploadHost) => self.ask_upload_host(ctx),
            Some(ToolbarAction::Edit) => self.do_edit(ctx),
            Some(ToolbarAction::ToggleBare) => self.toggle_bare(ctx),
            Some(ToolbarAction::ToggleOcr) => self.toggle_ocr(ctx),
            _ => {}
        }
    }

    /// 右侧「识别结果」面板（R1/R6/R7）：标题行（识别结果 + 复制全部 +
    /// 关闭×）、分隔线、可滚动可选中只读正文。面板底色与左侧分隔线由
    /// 调用方（App::ui 的根 painter，egui 0.35 无 Context::painter）先画，
    /// 这里只叠内容。`panel_rect` 由调用方按「窗口右侧 − 底部条带」切出，
    /// 宽度即 [`PANEL_W`]（WM 未服从放大时为 0，见 ui() 的 side_w 反推）。
    fn show_ocr_panel(&mut self, ui: &mut egui::Ui, panel_rect: Rect, reveal: f32) {
        use crate::ui::toolbar::action_button;
        let ctx = ui.ctx().clone();
        // 关闭方向不做淡出：panel_open 翻 false 的同一帧立即不绘内容
        if !self.panel_open || panel_rect.width() <= 0.5 || reveal <= 0.5 {
            return;
        }
        let busy = self.ocr_job.is_some();
        let state = self.ocr.clone();
        let mut act: Option<PanelAction> = None;
        // 揭示动画：标题与正文两个 Area 共用同一绝对裁剪矩形
        let clip = Rect::from_min_max(
            panel_rect.min,
            Pos2::new(panel_rect.min.x + reveal.max(1.0), panel_rect.max.y),
        );
        const PAD: f32 = 12.0;
        const BODY_GAP: f32 = 6.0;
        const HEADER_H: f32 = crate::ui::toolbar::BTN + 4.0 + 6.0 + 1.0 + 4.0;
        let body_rect = Rect::from_min_size(
            panel_rect.min + egui::vec2(PAD, PAD + HEADER_H + BODY_GAP),
            egui::vec2(
                (panel_rect.width() - 2.0 * PAD).max(80.0),
                (panel_rect.height() - 2.0 * PAD - HEADER_H - BODY_GAP).max(80.0),
            ),
        );

        // ---- 标题区：左侧标题/状态文字，右侧面板专属操作（复制全文、收起）。
        // 复制/收起曾收进底部工具条右端（2026-11-19），工具条改独立小窗后
        // 小窗宽度只包主排、右对齐会压住主排末两个按钮（×/✓）把它们挤没
        // ——面板自己的操作放回标题栏右侧（2026-12-25 用户反馈）。
        // 不开独立 layer 的 Area：Area 的 move_response 会在命中搜索里阻断
        // 下层（egui hit_test.rs「指针被覆盖即停止向下查找」），面板区域永远
        // 收不到窗口拖动——movable(false)、Label selectable(false) 都绕不开
        // （2026-11-19 三轮真机反馈「拖不动」）。改在根 Ui 内按绝对矩形建子
        // Ui（scope_builder），没有额外汇 layer，拖动自然落回根响应；回归
        // 测试见 tests::panel_overlay_does_not_block_root_drag
        ui.scope_builder(egui::UiBuilder::new().max_rect(panel_rect), |ui| {
            ui.set_clip_rect(clip);
            ui.set_max_width(panel_rect.width());
            let muted = ui.visuals().weak_text_color();
            egui::Frame::new()
                .inner_margin(egui::Margin::same(12))
                .show(ui, |ui| {
                    ui.set_min_height(crate::ui::toolbar::BTN + 4.0);
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::Label::new(egui::RichText::new("识别结果").strong().size(14.0))
                                .wrap_mode(egui::TextWrapMode::Extend)
                                // 面板里的说明性文字一律不可选：egui 的 Label
                                // 默认 selectable（style.interaction.
                                // selectable_labels = true），sense 会并入
                                // click_and_drag，把「拖动窗口」抢成「选中这
                                // 几个字」（2026-11-19 真机反馈「识别结果
                                // 已自动复制」那一行拖不动）。只有下方正文的
                                // TextEdit 保留文本选择
                                .selectable(false),
                        );
                        if let Some(OcrPanel::Done { copied: true, .. }) = &state {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new("已自动复制").small().color(muted),
                                )
                                .selectable(false),
                            );
                        }
                        // 面板专属操作右对齐（right_to_left 首个=最右）：最右
                        // 收起面板，左一个复制全文（与旧「× / 复制全部」同序）
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing = Vec2::splat(2.0);
                            if action_button(
                                ui,
                                true,
                                "收起面板（工具条「识别文字」可再展开）",
                                draw_collapse_ocr,
                            ) {
                                act = Some(PanelAction::Collapse);
                            }
                            let copy_enabled = matches!(state, Some(OcrPanel::Done { .. }));
                            if action_button(ui, copy_enabled, "复制全文到剪贴板", draw_copy_text)
                            {
                                act = Some(PanelAction::CopyAll);
                            }
                        });
                    });
                    ui.add_space(6.0);
                    ui.separator();
                });
        });

        // ---- 正文区：根 Ui 内的绝对定位子 Ui（同标题区，不用 Area）。卡片
        // 背景按 body_rect 画（必然撑满面板剩余高度），文字在卡片内滚动，
        // padding 由 TextEdit frame 提供。之前把 TextEdit 放在 Frame 布局流
        // 内，available_height 收缩到内容高度，min_size 被吞掉——所以一直
        // 撑不满（2026-11-19 反复反馈）。
        ui.scope_builder(egui::UiBuilder::new().max_rect(body_rect), |ui| {
            ui.set_clip_rect(clip);
            ui.set_min_width(body_rect.width());
            ui.set_max_width(body_rect.width());
            ui.set_min_height(body_rect.height());
            ui.set_max_height(body_rect.height());
            let fv = ui.visuals().clone();
            // 卡片底 + 描边：绝对矩形，100% 撑满
            ui.painter()
                .rect_filled(body_rect, 6.0, fv.widgets.noninteractive.bg_fill);
            ui.painter().rect_stroke(
                body_rect,
                6.0,
                fv.widgets.noninteractive.bg_stroke,
                egui::StrokeKind::Inside,
            );
            match &state {
                Some(OcrPanel::Done { text, .. }) => {
                    // 只读 = 每帧用原文重建临时副本（egui 0.35 已无
                    // TextEdit::read_only）；选中/复制完整保留，编辑不回写
                    egui::ScrollArea::vertical()
                        .id_salt("pin-ocr-scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let mut shown = text.clone();
                            ui.add(
                                egui::TextEdit::multiline(&mut shown)
                                    .desired_width(body_rect.width())
                                    // 字号与内边距都从上一版收一档：
                                    // 13pt 配 12pt padding，紧凑但不贴边
                                    .font(egui::FontId::proportional(13.0))
                                    // egui 0.35：显式 frame() 会覆盖
                                    // margin()（builder.rs 里 frame 直接用
                                    // unwrap_or_else 取默认 margin），所以
                                    // padding 必须写进 frame 本身
                                    .frame(
                                        egui::Frame::new()
                                            .fill(egui::Color32::TRANSPARENT)
                                            .inner_margin(egui::Margin::same(12)),
                                    ),
                            );
                        });
                }
                Some(OcrPanel::Running) | None if busy => {
                    ui.vertical_centered(|ui| {
                        ui.add_space(body_rect.height() * 0.22);
                        ui.spinner();
                        ui.add_space(10.0);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new("识别中…").color(fv.weak_text_color()),
                            )
                            .selectable(false),
                        );
                    });
                }
                Some(OcrPanel::Failed { msg }) => {
                    ui.vertical_centered(|ui| {
                        ui.add_space(12.0);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new("识别失败")
                                    .strong()
                                    .color(fv.error_fg_color),
                            )
                            .selectable(false),
                        );
                        ui.add_space(4.0);
                        ui.add(
                            egui::Label::new(egui::RichText::new(msg).color(fv.weak_text_color()))
                                .selectable(false),
                        );
                        ui.add_space(10.0);
                        if ui.button("重试").clicked() {
                            act = Some(PanelAction::Retry);
                        }
                    });
                }
                Some(OcrPanel::Running) | None => {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new("尚未识别").color(fv.weak_text_color()),
                        )
                        .selectable(false),
                    );
                }
            }
        });
        match act {
            Some(PanelAction::Retry) => self.start_ocr(&ctx),
            Some(PanelAction::CopyAll) => {
                if let Some(OcrPanel::Done { text, .. }) = &self.ocr {
                    match crate::export::copy_text_to_clipboard(text) {
                        Ok(()) => {
                            if let Some(OcrPanel::Done { copied, .. }) = &mut self.ocr {
                                *copied = true;
                            }
                            self.toast(&ctx, "已复制全文");
                        }
                        Err(e) => self.error_toast(&ctx, format!("复制失败: {e}")),
                    }
                }
            }
            Some(PanelAction::Collapse) => self.set_panel_open(&ctx, false),
            None => {}
        }
    }

    fn show_toast(&mut self, ctx: &egui::Context) {
        let Some((msg, until, kind)) = self.toast.clone() else {
            return;
        };
        if ctx.input(|i| i.time) > until {
            self.toast = None;
            return;
        }
        let error = kind == ToastKind::Error;
        egui::Area::new(egui::Id::new("pin-toast"))
            .order(egui::Order::Foreground)
            // 失败锚窗口顶部（醒目、远离底部条带）；普通仍贴工具条上方
            .anchor(
                if error {
                    egui::Align2::CENTER_TOP
                } else {
                    egui::Align2::CENTER_BOTTOM
                },
                if error {
                    egui::vec2(0.0, 8.0)
                } else {
                    // 信息 toast 锚窗口底缘上方（原让位底部条带，条带已
                    // 移入独立小窗，2026-12-25）
                    egui::vec2(0.0, -8.0)
                },
            )
            .movable(false)
            .show(ctx, |ui| {
                if error {
                    // 失败文案可能较长（服务端原因），允许换行并限宽，避免
                    // 超出窄贴图被裁掉
                    ui.set_max_width(300.0);
                }
                egui::Frame::popup(ui.style())
                    .fill(if error {
                        // 深红实底 + 白字：对比度 5.04:1（AA），沿用既有令牌
                        // theme::ACCENT_FILL / ACCENT_ON_TEXT（不硬编码 RGB）
                        crate::theme::ACCENT_FILL
                    } else {
                        Color32::from_black_alpha(200)
                    })
                    .show(ui, |ui| {
                        let text = egui::RichText::new(msg).color(if error {
                            crate::theme::ACCENT_ON_TEXT
                        } else {
                            Color32::WHITE
                        });
                        ui.add(
                            egui::Label::new(text)
                                // 普通提示不换行（窄贴图里 "+150%" 会被折成两行）；
                                // 失败文案允许换行，否则关键原因被裁
                                .wrap_mode(if error {
                                    egui::TextWrapMode::Wrap
                                } else {
                                    egui::TextWrapMode::Extend
                                })
                                .selectable(false),
                        );
                    });
            });
        ctx.request_repaint();
    }
}

impl eframe::App for PinApp {
    /// 背景全透明（视口经 run_pin 的 `with_transparent(true)` 开了 alpha）：
    /// 纯图悬停展宽后，工具条两侧未绘制区**露出桌面**——工具条浮在桌面
    /// 上（截图覆盖层同款观感，2026-12-24 用户），而非一整块深色底板。
    /// eframe 默认 clear 是半透明深灰，不覆盖就是「底板」的来源。稳态
    /// 窗口严格贴图、全窗都有绘制，透明不外露
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        egui::Color32::TRANSPARENT.to_normalized_gamma_f32()
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        // 建窗期置顶补发（with_always_on_top 在部分 WM 不落地，见方法注释）
        self.ping_window_level(&ctx);
        // 转贴图引导（M21）：来自覆盖层上传按钮时，确认框已由 new() 直接
        // 进入确认态（首帧弹出）；这里补一句操作提示或缺配置提醒
        if self.upload_host_hint {
            self.upload_host_hint = false;
            if self.host_confirm.is_some() {
                self.toast(&ctx, "确认后上传到图床（Esc 取消）");
            } else {
                self.toast(&ctx, "未配置图床：设置里填 token 并开启按钮后可用");
            }
        }
        let full = ui.max_rect();
        // 纯图模式：只显示图片（隐藏边框/工具条/面板），鼠标移入浮出工具条
        let bare = self.bare;
        // 窗口切成三块：右侧识别面板（展开时）+ 上方图像区（含四周内边距
        // 「框」）+ 下方工具条条带。图像显示区域 = 图像区减去四周 PAD，
        // 不随面板开合与缩放变化（R3/R9）。面板宽度按窗口**实际几何**反推：
        // 请求的 InnerSize 由 WM 落地可能延迟甚至被拒（贴图常钉在屏幕边
        // 缘），按状态直接切分会让图像右缘被持续裁掉——实际没长出足够宽
        // 度就按无面板布局（图像完整），WM 补上尺寸后下一帧自动展开。
        // 无面板框宽按 frame_display（建窗适配后的显示尺寸）算——初始适
        // 配让 zoom≠1 成为常态，用未缩放基准比对会把面板误判成未展开
        //（图像占满全宽、面板本体隐藏，2026-11-28 真机复现）
        let base_w = window_size_at(self.frame_display, false).x;
        let side_w = if !bare && self.panel_open {
            let grown = full.width() - base_w;
            if grown >= PANEL_W - 1.0 {
                PANEL_W
            } else {
                0.0
            }
        } else {
            0.0
        };
        // 工具条在图像下方的独立小窗（2026-12-25 统一，边框/纯图同款），
        // 图像区占满窗口高
        let disp = self.base * self.zoom;
        let split_y = full.max.y;
        // 面板滑入动画：InnerSize 落地（side_w>0）后内容从右缘滑到位（约
        // 150ms 指数趋近），期间图像区/工具栏纹丝不动；滑出窗口外的部分由
        // OS 按窗口边界裁掉，无需手动裁剪。动画未完持续请求重绘
        let target = if side_w > 0.0 { 1.0 } else { 0.0 };
        let dt = ctx.input(|i| i.stable_dt).max(1.0 / 120.0);
        // 面板只做展开动画；关闭时立即撤掉内容和底色，避免窗口收窄前出现
        // 一帧「面板淡出/闪烁」（用户反馈 2026-11-19）。
        if !self.panel_open {
            self.panel_anim = 0.0;
        } else {
            self.panel_anim += (target - self.panel_anim) * (1.0 - (-dt / 0.12).exp());
            self.panel_anim = self.panel_anim.clamp(0.0, 1.0);
            if (target - self.panel_anim).abs() > 0.005 {
                ctx.request_repaint_after(std::time::Duration::from_millis(8));
            }
        }
        let reveal = side_w * self.panel_anim;
        // 收起方向的过渡帧对齐：panel_open 已翻 false 而 WM 尚未落地
        // InnerSize（窗口仍含面板宽度）时，图像区恒按基准宽**左锚**钳制
        // ——否则中心锚会让图像整体右移 PANEL_W/2 再弹回一帧。展开方向
        // 由上方 side_w 的实际几何反推保证（未落地就按无面板布局）
        let img_w = if bare {
            // 悬停展宽后窗口比图宽：图像仍按显示宽绘制（不拉伸）
            full.width().min(disp.x)
        } else if self.panel_open {
            full.max.x - side_w
        } else {
            full.width().min(base_w)
        };
        // 图像**左上角锚定**（纯图悬停展宽后窗口只向右/向下生长，图像在
        // 屏幕上纹丝不动——居中会让它随开合横跳，2026-12-25 用户实测
        // 「闪一下」；正常模式左侧锚定、右侧是面板位）
        let img_area = Rect::from_min_max(full.min, Pos2::new(full.min.x + img_w, split_y));
        let image_rect = if bare { img_area } else { img_area.shrink(PAD) };
        let panel_rect = Rect::from_min_max(
            Pos2::new(img_area.max.x, full.min.y),
            Pos2::new(full.max.x, split_y),
        );

        // 滚轮缩放（先于绘制；窗口尺寸不随缩放变化，R9）。指针悬停右侧
        // 面板时不应用：面板正文是 ScrollArea，对本帧滚动的消费发生在布局
        // 阶段（晚于 handle_zoom 的读取且 handle_zoom 不消费输入），不门控
        // 会「正文滚动 + 图像缩放 + toast」同帧双触发
        let over_panel = self.panel_open
            && ctx
                .input(|i| i.pointer.latest_pos())
                .is_some_and(|p| panel_rect.contains(p));
        if !over_panel {
            self.handle_zoom(&ctx);
        }

        // 键盘
        use egui::{Key, Modifiers};
        // 右侧面板的只读正文可获焦点（点击选中）：焦点在文本里时 Delete/
        // 空格/Ctrl+C 必须留给文本（选中复制），不再当贴图快捷键——否则
        // 在面板里选中文字按空格会把整个贴图关掉。Esc 刻意不门控：它是
        // 贴图窗口的全局关闭键（Snipaste 惯例、单键直达），面板文本没有
        // 需要 Esc 承担的「取消」操作（失焦/重选都无损内容），且用户按
        // Esc 关贴图时若焦点恰好还在正文里，第一次按只失焦的体验更差。
        // 图床确认框（M21）打开时例外：Esc = 取消上传，绝不能顺带关掉贴图
        //（见下方 confirm_open 分支）；**绝不能在这里整帧 return**——本段
        // 位于全部绘制之前，跳帧会让贴图窗口黑屏（2026-12-02 真机复现）
        let text_focus = ctx.memory(|m| m.focused().is_some());
        // 图床确认框（M21）打开时：键盘只认「Esc = 取消上传」，其余快捷键
        // （删除/保存/复制/旋转/翻转/缩放/空格）全部忽略——确认框正挡在贴图
        // 前，误触成本高。**只抑制键位、绝不整帧 return**：本段位于全部
        // 绘制之前，跳帧会让贴图窗口黑屏（2026-12-02 真机复现）。
        let confirm_open = self.host_confirm.is_some();
        let (esc, del, copy_k, save_k, rot_k, flip_h, flip_v) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::Escape),
                if text_focus || confirm_open {
                    false
                } else {
                    i.consume_key(Modifiers::NONE, Key::Delete)
                },
                // Ctrl+C 的原始按键被 egui-winit 吞掉转成 Event::Copy（见 ui/mod.rs
                // handle_keys 同款注释），consume_key 永远匹配不上，改听事件
                !text_focus
                    && !confirm_open
                    && (i.consume_key(Modifiers::COMMAND, Key::C)
                        || i.events.iter().any(|e| matches!(e, egui::Event::Copy))),
                !text_focus && !confirm_open && i.consume_key(Modifiers::COMMAND, Key::S),
                // R/H/V 同按 text_focus 门控：consume_key 全局删除匹配事件、
                // 与控件焦点无关（对照上方 Delete 的门控），不挡的话在面板
                // 正文里打 r/h/v（含大写）会顺带旋转/翻转贴图本体
                !text_focus && !confirm_open && i.consume_key(Modifiers::NONE, Key::R),
                !text_focus && !confirm_open && i.consume_key(Modifiers::NONE, Key::H),
                !text_focus && !confirm_open && i.consume_key(Modifiers::NONE, Key::V),
            )
        });
        // 缩放键走裸事件扫描而非 consume_key：主键盘 '+' 是 Shift+= 组合
        // （US 布局），带修饰符会被 Modifiers::NONE 精确匹配拒掉；这里
        // 只要物理键按下就认，不关心修饰
        let key_hit = |k: Key| {
            ctx.input(|i| {
                i.events.iter().any(|e| match e {
                    egui::Event::Key {
                        key, pressed: true, ..
                    } => *key == k,
                    _ => false,
                })
            })
        };
        let (zin, zout, zreset, space_copy) = (
            // 缩放键与空格同样按 text_focus 门控：面板正文是可编辑态的
            // TextEdit，在正文里键入 -/+/0 不能顺带步进贴图缩放
            !text_focus && !confirm_open && (key_hit(Key::Plus) || key_hit(Key::Equals)),
            !text_focus && !confirm_open && key_hit(Key::Minus),
            !text_focus && !confirm_open && key_hit(Key::Num0),
            // 空格 = 复制（与双击/Ctrl+C 同语义，不关窗）：贴图最常用的
            // 单手动作，走裸事件扫描与缩放键同款（不区分修饰符）
            !text_focus && !confirm_open && key_hit(Key::Space),
        );
        // 确认窗显示时 Esc/Delete 只取消本次开启；穿透中则先退出穿透
        // （窗口若仍持键盘焦点；区域穿透下点条带即拿回焦点，整窗穿透
        // 失焦后只能靠托盘广播），两种情况都不直接关窗。
        // 图床确认框（M21）打开时：Esc = 取消上传，其余键位已在解构处
        // 门控忽略（见上方 confirm_open 说明）；**不整帧 return**。
        if confirm_open {
            if esc {
                self.host_confirm = None;
            }
        } else if esc || del {
            if self.pending_full_through_confirmation {
                self.pending_full_through_confirmation = false;
            } else if self.through {
                self.set_through(&ctx, false);
            } else {
                self.do_close(&ctx);
            }
            return;
        }

        // 穿透期间图像区无输入事件，主动心跳轮询托盘广播（含 close 退出）；
        // 同时按指纹维护条带输入区（窗口尺寸可能已变）
        if self.through {
            self.poll_ctl(&ctx);
            if lscreen_capture::NativeWindow::input_region_supported() {
                self.refresh_input_shape(&ctx);
            }
        }
        // 上传结果轮询（线程完成时 request_repaint 唤醒本循环）
        self.poll_upload(&ctx);
        // 图床上传确认框（M21）：Tooltip 层置顶于 pin-bar（Foreground），
        // 确认后才外发
        self.show_host_confirm(&ctx);
        // 后台 OCR 结果轮询（同上，识别中顺带保活重绘出转圈动画）
        self.poll_ocr(&ctx);

        // 整个窗口客户区都可拖动；底部工具栏的红框按钮由前景 Area 的
        // 独立 widget 消费点击，因此红框内只点击，红框外（包括工具栏两侧
        // 空白）都能拖动。面板正文/滚动控件同样优先消费自己的交互。
        //
        // 前景装饰 Area（工具条/面板/toast）一律 `.movable(false)`：egui 的
        // Area 默认 movable=true，会注册 Sense::DRAG 的 move_response 把拖动
        // 整片吞掉却不移动（窗口位置由下面的根响应统一负责），表现为「面板
        // 上怎么拖都不动」（2026-11-19 真机反馈）。关掉后 Area 只消费点击，
        // 拖动沿命中链落回根响应；OCR 正文的 TextEdit 仍持自己的 drag 用于
        // 选中文字——**文字区拖动 = 选词，面板其余位置拖动 = 移窗**。
        let drag_rect = full;
        let response = ui.allocate_rect(drag_rect, egui::Sense::click_and_drag());
        // 内边距「框」底色：与条带同色，图像浮在框上（R8）。纯图模式只铺
        // 图像区：悬停展宽后两侧**不绘**——视口透明（clear_color 全透明）
        // 直接露出桌面，工具条浮在桌面上（截图覆盖层同款，2026-12-24 用户）
        ui.painter()
            .rect_filled(img_area, 0.0, ui.visuals().panel_fill);
        // 图像按 zoom 绘制，视口中心对准 view_center（图像逻辑坐标里的
        // 一个点）：框固定（frame_display），缩放只改框内图像大小且同一
        // 内容点保持在中心（中心锚），裁剪矩形钉在 image_rect。view_center
        // 可钳范围 = 可见半宽/半高——图像不超框时钳到中心（自动居中），
        // 超框时可平移（拖图/滚动条），用户 2026-11-28：拖图看区域别拖窗口
        //（disp 已在上方 split_y 处算好：纯图模式反推悬停条带高也要用）
        // 可见半宽/半高不可能超过图像半宽/半高——但「显示尺寸 ≈ 区尺寸」
        // 的边界上 f32 舍入会给出 half > base/2 的假值（min(disp, area) 在
        // 两侧跳变），clamp 断言 min > max 直接 abort（真机 2026-11-28：
        // min = 960.00006 > max = 959.99994，滚轮穿过建窗适配比例即崩）。
        // 钳到 base/2：边界缩放自动回到中心锚，语义正确
        let half_x =
            ((disp.x.min(image_rect.width()) / 2.0) / self.zoom.max(1e-3)).min(self.base.x / 2.0);
        let half_y =
            ((disp.y.min(image_rect.height()) / 2.0) / self.zoom.max(1e-3)).min(self.base.y / 2.0);
        let span_x = (self.base.x - 2.0 * half_x).max(0.0);
        let span_y = (self.base.y - 2.0 * half_y).max(0.0);
        self.view_center = Vec2::new(
            self.view_center.x.clamp(half_x, self.base.x - half_x),
            self.view_center.y.clamp(half_y, self.base.y - half_y),
        );
        let shown = Rect::from_center_size(
            Pos2::new(
                image_rect.center().x + (self.view_center.x - self.base.x / 2.0) * self.zoom,
                image_rect.center().y + (self.view_center.y - self.base.y / 2.0) * self.zoom,
            ),
            disp,
        );
        let overflow_x = disp.x > image_rect.width() + 1.0;
        let overflow_y = disp.y > image_rect.height() + 1.0;
        let paint = ui.painter().with_clip_rect(image_rect);
        // ---- 图像区拖拽 = 平移图像（仅在图像超出可视区时接管；不超框时
        // 不分配，拖动沿命中链落回根响应移窗）。放大后拖图看区域，别拖
        // 整个窗口（用户 2026-11-28）。双击复制语义透传（与根一致）
        if overflow_x || overflow_y {
            let pan = ui
                .allocate_rect(image_rect, egui::Sense::click_and_drag())
                .on_hover_cursor(CursorIcon::Grab);
            if pan.dragged() {
                let d = ctx.input(|i| i.pointer.delta());
                // 抓取语义：图像跟手——拖右图像右移（视口中心 = 图像坐标
                // 点随指针同向移动）。此前写反（用户 2026-11-28）
                self.view_center = Vec2::new(
                    self.view_center.x + d.x / self.zoom.max(1e-3),
                    self.view_center.y + d.y / self.zoom.max(1e-3),
                );
                self.view_center = Vec2::new(
                    self.view_center.x.clamp(half_x, self.base.x - half_x),
                    self.view_center.y.clamp(half_y, self.base.y - half_y),
                );
            }
            if pan.double_clicked() {
                self.do_copy(&ctx);
            }
        }
        if let Some(tex) = &self.texture {
            paint.image(
                tex.id(),
                shown,
                egui::Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        // 像素网格：实际显示比例 ≥8x（每个图像像素 ≥8 逻辑像素）时叠加。
        // 交互层装饰，不进复制/保存的位图（那些走 self.rgba）。只画可见
        // 部分（clip 交集），大图深放大时限流线条数量
        let px_per_img = shown.width() / self.w.max(1) as f32;
        if px_per_img >= PIXEL_GRID_MIN && self.w > 0 && self.h > 0 {
            let clip = image_rect.intersect(shown);
            let step = px_per_img;
            let grid = Stroke::new(1.0, Color32::from_rgba_unmultiplied(128, 128, 128, 110));
            let mut i = (((clip.min.x - shown.min.x) / step).ceil() as usize).max(1);
            while i < self.w as usize {
                let x = shown.min.x + i as f32 * step;
                if x > clip.max.x {
                    break;
                }
                paint.line_segment([Pos2::new(x, clip.min.y), Pos2::new(x, clip.max.y)], grid);
                i += 1;
            }
            let mut j = (((clip.min.y - shown.min.y) / step).ceil() as usize).max(1);
            while j < self.h as usize {
                let y = shown.min.y + j as f32 * step;
                if y > clip.max.y {
                    break;
                }
                paint.line_segment([Pos2::new(clip.min.x, y), Pos2::new(clip.max.x, y)], grid);
                j += 1;
            }
        }
        // 图像 1px 中性细线（围实际显示区域而非整个图像区）：与相近背景
        // 略作区隔。底部条带已承担贴图辨识职责，醒目蓝框叠在图像内容上
        // 反而突兀，弃用
        paint.rect_stroke(
            shown,
            0.0,
            Stroke::new(1.0, Color32::from_black_alpha(90)),
            egui::StrokeKind::Inside,
        );
        // ---- 滚动条（横/纵各自按溢出出现）：宽扁图高度兜底后框宽封顶、
        // 放大后两维都可能超出可视区（用户 2026-11-28：横向滚动条 + 「放
        // 大后经常出不来滚动条」——补齐纵向）。覆盖式画在图像区右/下缘，
        // 拇指可拖，拖拽按视口中心在图像坐标里的可用跨度比例映射。
        // 穿透模式图像区对指针不可见，自然失效
        const SB: f32 = 10.0;
        let scroll_alpha = 70;
        // 纵向（右缘）：图像高于图像区时出现
        if span_y > 0.5 {
            let track = Rect::from_min_max(
                Pos2::new(image_rect.right() - SB - 2.0, image_rect.top() + 2.0),
                Pos2::new(image_rect.right() - 2.0, image_rect.bottom() - 2.0),
            );
            let track_h = track.height();
            let thumb_h = (track_h * (image_rect.height() / disp.y)).clamp(32.0, track_h);
            let t = ((self.view_center.y - half_y) / span_y).clamp(0.0, 1.0);
            let thumb = Rect::from_min_size(
                Pos2::new(track.left(), track.top() + t * (track_h - thumb_h)),
                Vec2::new(SB, thumb_h),
            );
            ui.painter()
                .rect_filled(track, SB / 2.0, Color32::from_black_alpha(22));
            let resp = ui
                .allocate_rect(thumb, egui::Sense::drag())
                .on_hover_cursor(CursorIcon::Grabbing);
            ui.painter().rect_filled(
                thumb,
                SB / 2.0,
                Color32::from_black_alpha(if resp.dragged() { 130 } else { scroll_alpha }),
            );
            if resp.dragged() {
                let dy = ctx.input(|i| i.pointer.delta().y);
                if dy != 0.0 {
                    let per_px = span_y / (track_h - thumb_h).max(1.0);
                    self.view_center.y =
                        (self.view_center.y + dy * per_px).clamp(half_y, self.base.y - half_y);
                }
            }
        }
        // 横向（下缘）：图像宽于图像区时出现（避让纵条）
        if span_x > 0.5 {
            let right = if span_y > 0.5 {
                image_rect.right() - SB - 2.0
            } else {
                image_rect.right() - 2.0
            };
            let track = Rect::from_min_max(
                Pos2::new(image_rect.left() + 2.0, image_rect.bottom() - SB - 2.0),
                Pos2::new(right, image_rect.bottom() - 2.0),
            );
            let track_w = track.width();
            let thumb_w = (track_w * (image_rect.width() / disp.x)).clamp(32.0, track_w);
            let t = ((self.view_center.x - half_x) / span_x).clamp(0.0, 1.0);
            let thumb = Rect::from_min_size(
                Pos2::new(track.left() + t * (track_w - thumb_w), track.top()),
                Vec2::new(thumb_w, SB),
            );
            ui.painter()
                .rect_filled(track, SB / 2.0, Color32::from_black_alpha(22));
            let resp = ui
                .allocate_rect(thumb, egui::Sense::drag())
                .on_hover_cursor(CursorIcon::Grabbing);
            ui.painter().rect_filled(
                thumb,
                SB / 2.0,
                Color32::from_black_alpha(if resp.dragged() { 130 } else { scroll_alpha }),
            );
            if resp.dragged() {
                let dx = ctx.input(|i| i.pointer.delta().x);
                if dx != 0.0 {
                    let per_px = span_x / (track_w - thumb_w).max(1.0);
                    self.view_center.x =
                        (self.view_center.x + dx * per_px).clamp(half_x, self.base.x - half_x);
                }
            }
        }
        // 右侧识别面板底 + 左分隔线（内容由 show_ocr_panel 的 Area 叠放；
        // egui 0.35 无 Context::painter，底色统一在根 ui 画）。按 panel_rect
        // 实宽判定：面板展开稳态与「收起方向过渡帧」（窗口尚未缩回基准宽，
        // 见上方 img_w 钳制）都铺底——后者铺的是空面板底色，避免窗口右侧
        // 露出一帧未绘背景；两个稳态及展开方向过渡帧该区宽度为 0 自然跳过
        if self.panel_open && panel_rect.width() > 0.5 && reveal > 0.5 {
            ui.painter()
                .rect_filled(panel_rect, 0.0, ui.visuals().panel_fill);
            ui.painter().line_segment(
                [panel_rect.left_top(), panel_rect.left_bottom()],
                Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color),
            );
        }

        if lscreen_capture::is_wayland() {
            // Wayland：协议禁止客户端自设窗口坐标（OuterPosition 是 no-op，
            // 手动拖拽完全失效），改走合成器交互式移动——StartDrag 带按下
            // serial 由合成器接管到松手；双击复制不受影响（未越过 egui 拖动
            // 阈值不会触发本分支）。统一入口内含 mutter 吞 release 的
            // 「交替失效」补发兜底，见 drag 模块注释。X11/Win/mac 保持手动
            // 拖拽：StartDrag 在 X11 有「未激活窗口第一次拖不住」的坑（见
            // drag 字段注释）。
            crate::drag::start_drag(&ctx, &response);
        } else if response.drag_started() {
            // 拖动仅从图像区/条带空隙起手（主 response）：工具条按钮行按
            // 用户要求（2026-11-19）只点击不拖动——按钮是独立 widget，天然
            // 吃掉自己的 press，从按钮起手永远不会变成窗口拖动；其余位置
            // （图像区/四周框/条带空隙）按下拖动即移动窗口
            if let (Some(outer), Some(origin)) = (
                ctx.input(|i| i.viewport().outer_rect),
                ctx.input(|i| i.pointer.press_origin()),
            ) {
                self.drag = Some(DragState {
                    grab_offset: origin.to_vec2(),
                    sent: outer.min,
                });
            }
        }
        let scale = self.scale;
        if let Some(d) = &mut self.drag {
            if response.dragged() {
                // 优先 X11 QueryPointer：绝对屏幕坐标，与窗口移动解耦，
                // 无自激回路（见 drag 字段注释）。Win/mac 拿不到时退回
                // egui 局部坐标换算，且仅在指针真实移动的帧重算，
                // 静止指针的陈旧局部坐标不参与计算
                let pointer_screen = lscreen_capture::cursor_position()
                    .map(|(x, y)| Pos2::new(x as f32 / scale, y as f32 / scale))
                    .or_else(|| {
                        ctx.input(|i| {
                            let fresh = i.pointer.delta() != Vec2::ZERO;
                            match (fresh, i.viewport().outer_rect, i.pointer.latest_pos()) {
                                (true, Some(o), Some(c)) => Some(o.min + c.to_vec2()),
                                _ => None,
                            }
                        })
                    });
                if let Some(p) = pointer_screen {
                    let target = p - d.grab_offset;
                    if target != d.sent {
                        ctx.send_viewport_cmd_to(
                            egui::ViewportId::ROOT,
                            ViewportCommand::OuterPosition(target),
                        );
                        d.sent = target;
                        // 记录实时落点：「编辑」接力时把合体窗钉回当前位置
                        self.pos = (target.x, target.y);
                        // 移动可能伴随 WM 的 ConfigureNotify 重置输入形状，
                        // 强制下一帧按最新 client 几何重发底部条带
                        self.through_shape = None;
                    }
                }
            }
            if response.drag_stopped() {
                self.drag = None;
                self.through_shape = None;
            }
        }
        if response.double_clicked() {
            self.do_copy(&ctx);
        }

        // 工具条小窗（2026-12-25 统一）：边框/纯图同款处理——都在图像
        // **下方**的独立置顶小窗里，本窗口任何模式都不再画条带、不因工
        // 具条 resize（resize 时 glow 表面重建会闪一帧）。差异只在可见
        // 性：边框模式**常显**；纯图模式悬停显示 + [`BARE_HIDE_DELAY`]
        // 延迟消失。小窗**左缘对齐图像左缘**（按钮组从图片左侧起排，
        // 2026-12-25 用户）、贴屏幕边时钳回屏内。hover 进出要及时刷新
        // ——egui 无输入事件不主动重绘，120ms 心跳兜底
        if !bare {
            self.bare_hover_open = true;
        } else {
            let in_pin = ctx
                .input(|i| i.pointer.latest_pos())
                .is_some_and(|p| full.contains(p));
            // 保活延迟：指针离开后小窗再驻留片刻——跨窗瞬间（图像→小
            // 窗）主窗当帧看不到指针，没有延迟小窗会在指针赶到前消失
            //（2026-12-25 用户「消失太快来不及点」）。期间任一窗重新见
            // 到指针即续期
            let now = std::time::Instant::now();
            if in_pin || self.toolbar_pointer {
                self.bare_hover_open = true;
                self.bare_hover_deadline = now + BARE_HIDE_DELAY;
            } else if self.bare_hover_open && now >= self.bare_hover_deadline {
                self.bare_hover_open = false;
                self.toolbar_pointer = false;
            }
        }
        if self.bare_hover_open {
            if let Some(outer) = ctx.input(|i| i.viewport().outer_rect) {
                // 小窗随按钮行**实测**宽（首帧未量过用 MIN_TOOLBAR_W 保
                // 底），左右各 8 内边距
                let row_w = if self.toolbar_row_w > 1.0 {
                    self.toolbar_row_w
                } else {
                    MIN_TOOLBAR_W
                };
                let bar_size = Vec2::new(row_w + 16.0, crate::ui::toolbar::BTN + 16.0);
                let mon = lscreen_capture::monitor_rect_at(
                    (outer.center().x * self.scale) as i32,
                    (outer.center().y * self.scale) as i32,
                );
                // 按钮组从图像左侧开始（2026-12-25 用户）：小窗左缘对齐
                // 图像左缘，不居中——宽图时居中会落进图像中部、窄图时
                // 居中又左侧留空；左对齐后按钮组始终自图像左侧起排
                let (tx, ty) = clamp_pos((outer.min.x, outer.max.y), bar_size, mon, self.scale);
                self.show_viewport_toolbar(&ctx, Pos2::new(tx, ty), bar_size);
            }
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(120));
        self.show_ocr_panel(ui, panel_rect, reveal);
        self.show_through_confirmation(&ctx);
        self.show_toast(&ctx);

        if copy_k {
            self.do_copy(&ctx);
        }
        // 空格 = 复制并关闭：贴图一键交付（与绿色对号同语义）；
        // Ctrl+C/双击保持仅复制，不关窗
        if space_copy {
            self.do_copy(&ctx);
            self.do_close(&ctx);
        }
        if save_k {
            self.do_save(&ctx);
        }
        if rot_k {
            self.rotate_cw(&ctx);
        }
        if flip_h {
            self.flip(&ctx, true);
        }
        if flip_v {
            self.flip(&ctx, false);
        }
        if zin {
            self.step_zoom(&ctx, true);
        }
        if zout {
            self.step_zoom(&ctx, false);
        }
        if zreset {
            self.set_zoom(&ctx, 1.0);
        }

        // ---- 边缘/角拖拽改框（用户 2026-11-28）：8 个手柄区覆盖四边与
        // 四角，最后分配 = 命中在顶、优先于移动。拖拽 = 只改框体尺寸
        // （图像缩放不变，超出裁掉、不足留白居中），宽高独立。西/北手柄
        // 锚在对侧边，窗口位置随框尺寸平移——Wayland 禁止客户端自设坐标
        // （OuterPosition no-op），只保留东/南/东南。穿透中窗口对指针不
        // 可见，手柄自然收不到事件；纯图模式无框，不提供手柄。
        if !self.through && !self.bare {
            let h = HANDLE_PX;
            let (fmin, fmax) = (full.min, full.max);
            let mid_w = full.width() - 2.0 * h;
            let mid_h = full.height() - 2.0 * h;
            let corner = |cx: f32, cy: f32| Rect::from_min_size(Pos2::new(cx, cy), Vec2::new(h, h));
            // (矩形, 光标, [东, 南, 西, 北])
            let mut zones = vec![
                (
                    Rect::from_min_size(Pos2::new(fmin.x + h, fmin.y), Vec2::new(mid_w, h)),
                    CursorIcon::ResizeNorth,
                    [false, false, false, true],
                ),
                (
                    Rect::from_min_size(Pos2::new(fmax.x - h, fmin.y + h), Vec2::new(h, mid_h)),
                    CursorIcon::ResizeEast,
                    [true, false, false, false],
                ),
                (
                    Rect::from_min_size(Pos2::new(fmin.x + h, fmax.y - h), Vec2::new(mid_w, h)),
                    CursorIcon::ResizeSouth,
                    [false, true, false, false],
                ),
                (
                    Rect::from_min_size(Pos2::new(fmin.x, fmin.y + h), Vec2::new(h, mid_h)),
                    CursorIcon::ResizeWest,
                    [false, false, true, false],
                ),
            ];
            if !lscreen_capture::is_wayland() {
                zones.push((
                    corner(fmin.x, fmin.y),
                    CursorIcon::ResizeNorthWest,
                    [false, false, true, true],
                ));
                zones.push((
                    corner(fmax.x - h, fmin.y),
                    CursorIcon::ResizeNorthEast,
                    [true, false, false, true],
                ));
                zones.push((
                    corner(fmin.x, fmax.y - h),
                    CursorIcon::ResizeSouthWest,
                    [false, true, true, false],
                ));
                zones.push((
                    corner(fmax.x - h, fmax.y - h),
                    CursorIcon::ResizeSouthEast,
                    [true, true, false, false],
                ));
            }
            for (rect, icon, edges) in zones {
                let resp = ui
                    .allocate_rect(rect, egui::Sense::drag())
                    .on_hover_cursor(icon);
                if resp.drag_started() {
                    if let Some(outer) = ctx.input(|i| i.viewport().outer_rect) {
                        self.resize = Some(ResizeState {
                            east: edges[0],
                            south: edges[1],
                            west: edges[2],
                            north: edges[3],
                            anchor: outer.min,
                            start_display: self.frame_display,
                            start_window: outer.size(),
                        });
                        break;
                    }
                }
            }
            if self.resize.is_some() {
                self.handle_frame_resize(&ctx);
            }
        }
    }
}

/// 图标统一线宽：与参考风格（细线圆头）一致，所有贴图条图标共用。
const ICON_W: f32 = 1.5;

/// 置顶图标：顶部横线 + 向上箭头（推到最上层）。激活态由 icon_button 高亮。
/// 以中心等比放大墨水盒：个别手调图标偏小时整体放大，比例坐标不变
fn grow(r: Rect, k: f32) -> Rect {
    Rect::from_center_size(r.center(), r.size() * k)
}

/// 收起结果面板：下载图标（↓ + 底横线）顺时针旋转 90° = 左竖线 + 左箭头
/// 「|←」——把右侧面板推回左边界收起（用户 2026-11-19 指定形状）。
fn draw_collapse_ocr(p: &egui::Painter, r: Rect, c: Color32) {
    let s = Stroke::new(ICON_W, c);
    let w = r.width();
    let at = |fx: f32, fy: f32| Pos2::new(r.min.x + w * fx, r.min.y + w * fy);
    // 左竖线（旋转后的「托盘」边界）
    p.line_segment([at(0.10, 0.14), at(0.10, 0.86)], s);
    // 向左的水平箭头：杆从右侧延伸到箭头尖端
    let tip = at(0.34, 0.50);
    p.line_segment([at(0.90, 0.50), tip], s);
    // 箭头两翼：从尖端向右上/右下张开（指向左）
    p.line_segment([tip, at(0.54, 0.30)], s);
    p.line_segment([tip, at(0.54, 0.70)], s);
}

/// 复制全文：两张错位叠放的圆角纸页（前页完整、后页只露右/下边）。
/// 放在 OCR 面板标题栏「复制全文」图标位（2026-12-25 由工具条文字按钮
/// 改回面板内图标按钮）。
fn draw_copy_text(p: &egui::Painter, r: Rect, c: Color32) {
    let s = Stroke::new(ICON_W, c);
    let w = r.width();
    let at = |fx: f32, fy: f32| Pos2::new(r.min.x + w * fx, r.min.y + w * fy);
    // 后页：只画未被前页遮住的边（上边全长、右边全长、左边上段、
    // 底边右段）——整框画会被前页压住的左下角透出来
    p.line_segment([at(0.34, 0.10), at(0.90, 0.10)], s);
    p.line_segment([at(0.90, 0.10), at(0.90, 0.70)], s);
    p.line_segment([at(0.90, 0.70), at(0.66, 0.70)], s);
    p.line_segment([at(0.34, 0.10), at(0.34, 0.30)], s);
    // 前页：完整圆角纸页
    let front = Rect::from_min_max(at(0.10, 0.30), at(0.66, 0.90));
    p.rect_stroke(front, 2.5, s, egui::StrokeKind::Inside);
}

fn draw_topmost(p: &egui::Painter, r: Rect, c: Color32) {
    let s = Stroke::new(ICON_W, c);
    let w = r.width();
    p.line_segment([r.left_top(), r.right_top()], s);
    let cx = r.center().x;
    let tip = Pos2::new(cx, r.min.y + w * 0.22);
    p.line_segment([Pos2::new(cx, r.max.y), tip], s);
    p.line_segment([tip, Pos2::new(cx - w * 0.28, r.min.y + w * 0.52)], s);
    p.line_segment([tip, Pos2::new(cx + w * 0.28, r.min.y + w * 0.52)], s);
}

/// 穿透图标：同心圆靶 + 一根从左下刺入圆心的针（2026-10 用户手绘稿
/// 直接矢量化）。针穿过外/中/内三环止于靶心 = 点击落到贴图下层的
/// 窗口；素线无箭头（手稿如此），三环本身已足以读成「命中靶心」而
/// 非禁止斜杠。激活态由 icon_button 高亮。
fn draw_through(p: &egui::Painter, r: Rect, c: Color32) {
    let s = Stroke::new(ICON_W, c);
    let w = r.width();
    let at = |fx: f32, fy: f32| Pos2::new(r.min.x + w * fx, r.min.y + w * fy);
    // 圆心偏右上，给左下针尾留出画外起笔的空间（比例照手绘稿）
    let center = at(0.57, 0.46);
    // 三环靶：外/中/内半径比 ≈ 1 : 0.56 : 0.29，照手绘稿量得
    for rad in [0.41, 0.23, 0.12] {
        p.circle_stroke(center, w * rad, s);
    }
    // 针：左下角起笔，穿三环止于圆心
    p.line_segment([at(0.02, 0.98), center], s);
}

/// 旋转图标：小方块画面 + 一道掠过右上角的贝塞尔弧，末端箭头指向
/// 顺时针切线方向（与 R 键一致）。
fn draw_rotate(p: &egui::Painter, r: Rect, c: Color32) {
    // 旋转图标原稿偏小（用户反馈 2026-11-18）：墨水盒以中心放大 1.2 倍
    let r = grow(r, 1.2);
    let s = Stroke::new(ICON_W, c);
    let w = r.width();
    let at = |fx: f32, fy: f32| Pos2::new(r.min.x + w * fx, r.min.y + w * fy);
    // 画面方块（左下，约占图标一半）
    p.rect_stroke(
        Rect::from_min_max(at(0.14, 0.38), at(0.62, 0.88)),
        1.0,
        s,
        egui::StrokeKind::Inside,
    );
    // 弧：从方块顶边中部上方掠过右上角，落到右侧
    let tip = at(0.86, 0.46);
    p.add(egui::Shape::QuadraticBezier(
        egui::epaint::QuadraticBezierShape::from_points_stroke(
            [at(0.34, 0.28), at(0.72, 0.08), tip],
            false,
            Color32::TRANSPARENT,
            s,
        ),
    ));
    // 箭头两翼：从终点沿切线反方向向后张开（顺时针 = 指向右下）
    p.line_segment([tip, tip + Vec2::new(-w * 0.16, -w * 0.10)], s);
    p.line_segment([tip, tip + Vec2::new(-w * 0.02, -w * 0.20)], s);
}

/// 水平翻转图标：圆角矩形 + 中央竖直虚线（镜像轴，左右两半互为镜像）。
fn draw_flip(p: &egui::Painter, r: Rect, c: Color32) {
    dashed_mirror_axis(p, r, c, true);
}

/// 垂直翻转图标：同款镜像轴改为水平虚线（上下两半互为镜像）。
/// 与水平版共用虚线节奏，只换轴向，视觉上明确「一对翻转」。
fn draw_flip_v(p: &egui::Painter, r: Rect, c: Color32) {
    dashed_mirror_axis(p, r, c, false);
}

fn dashed_mirror_axis(p: &egui::Painter, r: Rect, c: Color32, vertical: bool) {
    let s = Stroke::new(ICON_W, c);
    let w = r.width();
    p.rect_stroke(r.shrink(0.5), 2.0, s, egui::StrokeKind::Inside);
    let (cx, cy) = (r.center().x, r.center().y);
    for (a, b) in [(0.14, 0.38), (0.46, 0.54), (0.62, 0.86)] {
        let seg = if vertical {
            [
                Pos2::new(cx, r.min.y + w * a),
                Pos2::new(cx, r.min.y + w * b),
            ]
        } else {
            [
                Pos2::new(r.min.x + w * a, cy),
                Pos2::new(r.min.x + w * b, cy),
            ]
        };
        p.line_segment(seg, s);
    }
}

/// 编辑图标：圆角方框内的一支铅笔，作为贴图编辑 Logo。
/// 纯图模式（眼睛）：只显示图片，鼠标移入浮出工具条。
fn draw_bare(p: &egui::Painter, r: Rect, c: Color32) {
    let s = Stroke::new(ICON_W, c);
    let cy = r.center().y;
    let w = r.width();
    // 杏仁形眼睛轮廓：上下两条抛物线（各 8 段折线近似）+ 瞳孔
    let n = 8;
    let pt = |i: usize, sign: f32| {
        let t = i as f32 / n as f32;
        let x = r.min.x + w * t;
        let h = (t * std::f32::consts::PI).sin();
        Pos2::new(x, cy + sign * h * w * 0.26)
    };
    for i in 0..n {
        p.line_segment([pt(i, -1.0), pt(i + 1, -1.0)], s);
        p.line_segment([pt(i, 1.0), pt(i + 1, 1.0)], s);
    }
    p.circle_filled(r.center(), w * 0.11, c);
}

fn draw_edit(p: &egui::Painter, r: Rect, c: Color32) {
    // 编辑图标原稿偏小（用户反馈 2026-11-18）：同 rotate 放大墨水盒
    let r = grow(r, 1.18);
    let w = r.width();
    let at = |fx: f32, fy: f32| Pos2::new(r.min.x + w * fx, r.min.y + w * fy);
    // 外框扩大到绘图区边缘，内部留出清晰安全区。
    let frame = r.shrink(0.5);
    p.rect_stroke(frame, 3.0, Stroke::new(1.0, c), egui::StrokeKind::Inside);

    let pencil_stroke = Stroke::new(2.4, c);
    let tip = at(0.28, 0.70);
    let top = at(0.72, 0.30);
    let dx = top.x - tip.x;
    let dy = top.y - tip.y;
    let len = (dx * dx + dy * dy).sqrt().max(1.0);
    let axis = Vec2::new(dx, dy) / len;
    let normal = Vec2::new(-axis.y, axis.x);
    let half = w * 0.105;
    // 铅笔主体：粗平行线 + 闭合笔尖，明显区别于方框。
    p.line_segment([tip + normal * half, top + normal * half], pencil_stroke);
    p.line_segment([tip - normal * half, top - normal * half], pencil_stroke);
    p.line_segment([tip + normal * half, tip - normal * half], pencil_stroke);
    p.line_segment([top + normal * half, top - normal * half], pencil_stroke);
    // 笔尖内的短线与笔帽，强化铅笔轮廓。
    let lead = tip + axis * (w * 0.12);
    p.line_segment([tip, lead], pencil_stroke);
    let cap = top - axis * (w * 0.10);
    p.line_segment([cap + normal * half, cap - normal * half], pencil_stroke);
}

fn draw_minus(p: &egui::Painter, r: Rect, c: Color32) {
    draw_glass(p, r, c, false);
}

/// 放大图标：放大镜 + 圆内加号。
fn draw_plus(p: &egui::Painter, r: Rect, c: Color32) {
    draw_glass(p, r, c, true);
}

/// 放大镜：圆在左上、柄伸向右下角，圆内嵌 ± 号。
fn draw_glass(p: &egui::Painter, r: Rect, c: Color32, plus: bool) {
    let s = Stroke::new(ICON_W, c);
    let w = r.width();
    let center = Pos2::new(r.min.x + w * 0.42, r.min.y + w * 0.42);
    let rad = w * 0.32;
    p.circle_stroke(center, rad, s);
    // 柄：从圆周 45° 到右下角
    let k = std::f32::consts::FRAC_1_SQRT_2;
    p.line_segment(
        [
            Pos2::new(center.x + rad * k, center.y + rad * k),
            Pos2::new(r.min.x + w * 0.96, r.min.y + w * 0.96),
        ],
        s,
    );
    let d = w * 0.16;
    p.line_segment(
        [
            Pos2::new(center.x - d, center.y),
            Pos2::new(center.x + d, center.y),
        ],
        s,
    );
    if plus {
        p.line_segment(
            [
                Pos2::new(center.x, center.y - d),
                Pos2::new(center.x, center.y + d),
            ],
            s,
        );
    }
}

// ---------------------------------------------------------------- 测试

#[cfg(test)]
mod tests {
    use super::*;

    /// 生成 w×h 的 RGBA：每像素 = (x, y, 0, 255)，便于断言坐标置换
    fn xy_image(w: u32, h: u32) -> Vec<u8> {
        let mut v = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                v[i] = x as u8;
                v[i + 1] = y as u8;
                v[i + 2] = 0;
                v[i + 3] = 255;
            }
        }
        v
    }

    /// 面板覆盖层不得阻断根响应的窗口拖动（2026-11-19 三轮真机反馈「面板上
    /// 拖不动」）。根因：egui 的命中搜索在指针被某 widget 覆盖时停止向下层
    /// 查找（hit_test.rs 的 included_layers 早退），独立 layer 的 Area 即使
    /// movable(false) 也会把根响应排除在候选之外——本测试的 Area 版本实测
    /// 失败，改 scope_builder（根 Ui 内的绝对定位子 Ui）后通过。生产代码见
    /// show_ocr_panel；工具条 Area 刻意保留独立 layer，否则按钮上的拖动会
    /// 穿透给根响应（hit_test.rs 的 click/drag 双命中分支），违背「按钮只
    /// 点击不拖动」。
    #[test]
    fn panel_overlay_does_not_block_root_drag() {
        use std::cell::Cell;
        let full = Rect::from_min_size(Pos2::ZERO, Vec2::new(600.0, 400.0));
        let panel = Rect::from_min_size(Pos2::new(400.0, 0.0), Vec2::new(200.0, 400.0));

        // 对照组（无面板）必须先成立，否则是输入模拟本身有问题
        for with_panel in [false, true] {
            let ctx = egui::Context::default();
            let dragged = Cell::new(false);
            let frame = |events: Vec<egui::Event>| {
                let input = egui::RawInput {
                    screen_rect: Some(full),
                    events,
                    ..Default::default()
                };
                let _ = ctx.run_ui(input, |ui| {
                    let root = ui.allocate_rect(full, egui::Sense::click_and_drag());
                    if with_panel {
                        ui.scope_builder(egui::UiBuilder::new().max_rect(panel), |ui| {
                            ui.add(egui::Label::new("识别结果").selectable(false));
                        });
                    }
                    dragged.set(root.dragged());
                });
            };
            frame(vec![]);
            frame(vec![egui::Event::PointerButton {
                pos: Pos2::new(500.0, 100.0),
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }]);
            frame(vec![egui::Event::PointerMoved(Pos2::new(530.0, 140.0))]);
            assert!(dragged.get(), "with_panel={with_panel}：拖动应落到根响应");
        }
    }

    #[test]
    fn rotate_cw_maps_coordinates() {
        // 3 宽 × 2 高。顺时针 90°：out(x', y') = old(y', h-1-x')
        // （物理验证：old 左上 → new 右上、old 左下 → new 左上）
        let src = xy_image(3, 2);
        let (out, nw, nh) = rotate_cw_rgba(&src, 3, 2);
        assert_eq!((nw, nh), (2, 3));
        let p = |x: usize, y: usize| {
            let i = (y * 2 + x) * 4;
            (out[i], out[i + 1])
        };
        assert_eq!(p(0, 0), (0, 1)); // new 左上 ← old 左下
        assert_eq!(p(1, 0), (0, 0)); // new 右上 ← old 左上
        assert_eq!(p(0, 2), (2, 1)); // new 左下 ← old 右下
        assert_eq!(p(1, 2), (2, 0)); // new 右下 ← old 右上
                                     // 旋转 4 次回到原样
        let (a, w, h) = rotate_cw_rgba(&src, 3, 2);
        let (b, w, h) = rotate_cw_rgba(&a, w, h);
        let (c, w, h) = rotate_cw_rgba(&b, w, h);
        let (d, w, h) = rotate_cw_rgba(&c, w, h);
        assert_eq!((w, h), (3, 2));
        assert_eq!(d, src);
    }

    #[test]
    fn bar_strip_physical_matches_window_geometry() {
        // ppp=1：条带贴窗口底，宽同窗口
        assert_eq!(
            bar_strip_physical(Vec2::new(300.0, 234.0), 1.0),
            (0, 200, 300, 34)
        );
        // ppp=2：物理坐标全量翻倍
        assert_eq!(
            bar_strip_physical(Vec2::new(300.0, 234.0), 2.0),
            (0, 400, 600, 68)
        );
        // 窗口比条带矮（极端小图深缩小）：条带钳到窗口顶且不超高
        assert_eq!(bar_strip_physical(Vec2::new(10.0, 5.0), 1.0), (0, 0, 10, 5));
        // 取整：窗口高 33.4 → 33px，条带钳到 33px（不超出窗口）
        assert_eq!(bar_strip_physical(Vec2::new(0.4, 33.4), 1.0), (0, 0, 0, 33));
    }

    #[test]
    fn window_width_never_shrinks_below_toolbar_floor() {
        // 大图：原样 + 四周内边距（R8：窗口 = 图像 + 2*PAD；工具条在独立
        // 小窗，不占窗口高，2026-12-25 统一）
        assert_eq!(
            window_size_for_frame(Vec2::new(800.0, 600.0), false),
            Vec2::new(820.0, 620.0)
        );
        // 40px 小图：窗口宽钳到工具条保底宽——穿透按钮必须始终在条带上
        assert_eq!(
            window_size_for_frame(Vec2::new(40.0, 40.0), false),
            Vec2::new(MIN_TOOLBAR_W, 40.0 + 2.0 * PAD)
        );
        // 深缩放同理：0.25x 的 800px 图也保底
        assert_eq!(
            window_size_at(Vec2::new(200.0, 150.0), false),
            Vec2::new(MIN_TOOLBAR_W.max(220.0), 150.0 + 2.0 * PAD)
        );
    }

    #[test]
    fn bare_window_size_hugs_display_without_toolbar_floor() {
        // 纯图模式窗口 = 图像当前显示尺寸（base × zoom），严格紧贴、无
        // MIN_TOOLBAR_W 保底——2026-12-24 用户：长图纯图模式「还是显示
        // 两次的黑边」（旧逻辑窗口宽被钳到 436，宽差被中心锚左右平分成
        // 两条全高黑边），要求纯图无黑边
        // 报障场景：900×5000 @2x 竖长图 → base 450×2500，1512×982 屏按
        // 75% 适配（cap_y 驱动）后显示宽仅百余 pt，远低于工具条保底
        let usable = usable_screen(Some((0, 0, 1512, 982)), 1.0).unwrap();
        let (z, _) = initial_layout(900, 5000, 2.0, false, Some(usable));
        let win = bare_window_size(Vec2::new(450.0, 2500.0), z);
        assert!(
            win.x < MIN_TOOLBAR_W,
            "长图显示宽不得被钳到保底：win={win:?}"
        );
        assert!(
            (win.x - 450.0 * z).abs() < 1e-4 && (win.y - 2500.0 * z).abs() < 1e-4,
            "纯图窗口必须严格 = base×zoom：win={win:?} z={z}"
        );
        // 高度仍贴所在屏 75% 适配目标（初始 zoom 语义不变，只是窗口跟随）
        assert!(win.y <= usable.y * FIT_SCREEN_PORTION + 1e-3, "win={win:?}");
        // 极小图同理：40×40 纯图窗口就是 40×40（悬停工具条由换行收纳，
        // 不再钳大窗口迁就工具条）
        assert_eq!(
            bare_window_size(Vec2::new(40.0, 40.0), 1.0),
            Vec2::new(40.0, 40.0)
        );
        // 对照组：宽图（显示宽 ≥ 保底、原本就无黑边）公式不变
        assert_eq!(
            bare_window_size(Vec2::new(2800.0, 600.0), 0.5),
            Vec2::new(1400.0, 300.0)
        );
    }

    #[test]
    fn initial_zoom_fits_big_image_to_screen() {
        // 2800×1600 图在 1600×900 可摆放区（scale=1）：目标 = 可摆放区×0.75
        // → fit = min((1200−20)/2800, (675−54)/1600) = min(0.421, 0.388)
        let (z, frame_display) =
            initial_layout(2800, 1600, 1.0, false, Some(Vec2::new(1600.0, 900.0)));
        let expected = ((1600.0 * FIT_SCREEN_PORTION - 2.0 * PAD) / 2800.0)
            .min((900.0 * FIT_SCREEN_PORTION - 2.0 * PAD) / 1600.0);
        assert!((z - expected).abs() < 1e-4, "z={z} expected≈{expected}");
        // 适配后窗口必须 ≤ 目标区（可摆放区×0.75，留呼吸感不铺满）
        let win = window_size_for_frame(frame_display, false);
        let tx = 1600.0 * FIT_SCREEN_PORTION;
        let ty = 900.0 * FIT_SCREEN_PORTION;
        assert!(win.x <= tx + 1e-3 && win.y <= ty + 1e-3, "win={win:?}");
        // 面板展开时宽度预算计入 PANEL_W：同样的大图 fit 更小
        let (zp, _) = initial_layout(2800, 1600, 1.0, true, Some(Vec2::new(1600.0, 900.0)));
        assert!(zp < z, "panel_open 应使 fit 更小：{zp} vs {z}");
    }

    #[test]
    fn initial_zoom_upscales_small_image_to_minimums() {
        // 80×80 小图在 1600×900：不超屏（fit = min(14.75, 7.76) ≥ 1）
        // → 放大到显示宽 390（zoom = 390/80 = 4.875）
        let (z, frame_display) = initial_layout(80, 80, 1.0, false, Some(Vec2::new(1600.0, 900.0)));
        assert!((z - MIN_DISPLAY_W / 80.0).abs() < 1e-4, "z={z}");
        let win = window_size_for_frame(frame_display, false);
        assert_eq!(win.x, MIN_TOOLBAR_W);
        // 放大后的窗口高 ≥ 图像最小显示高 + 上下内边距
        assert!(win.y >= MIN_DISPLAY_H + 2.0 * PAD - 1e-3, "win={win:?}");
        // 极端细长横条（400×5）：按高放大（96/5=19.2 → 钳 MAX_ZOOM=16）会
        // 横向爆宽 6420 → 再钳屏幕：z = (1200−20)/400 = 2.95
        let (z2, _) = initial_layout(400, 5, 1.0, false, Some(Vec2::new(1600.0, 900.0)));
        assert!(
            (z2 - (1600.0 * FIT_SCREEN_PORTION - 2.0 * PAD) / 400.0).abs() < 1e-4,
            "z2={z2}"
        );
        let win2 = window_size_for_frame(Vec2::new(400.0, 5.0) * z2, false);
        let tx = 1600.0 * FIT_SCREEN_PORTION;
        let ty = 900.0 * FIT_SCREEN_PORTION;
        assert!(win2.x <= tx + 1e-3 && win2.y <= ty + 1e-3, "win={win2:?}");
        assert!(z2 < MAX_ZOOM, "横向爆宽必须被屏幕钳回：z2={z2}");
    }

    #[test]
    fn initial_zoom_medium_image_stays_100() {
        // 800×600 在 1600×900：目标区 fit = min(1.475, 1.035) ≥ 1、放大档 = 1
        // → 恒 1.0（1:1 语义）
        let (z, fd) = initial_layout(800, 600, 1.0, false, Some(Vec2::new(1600.0, 900.0)));
        assert_eq!(z, 1.0);
        assert_eq!(fd, Vec2::new(800.0, 600.0), "中等图框紧贴图像");
        // 查不到所在屏 → 恒 (1.0, base)
        let (z0, fd0) = initial_layout(2800, 1600, 1.0, false, None);
        assert_eq!((z0, fd0), (1.0, Vec2::new(2800.0, 1600.0)));
        let (z1, fd1) = initial_layout(80, 80, 1.0, false, None);
        assert_eq!((z1, fd1), (1.0, Vec2::new(80.0, 80.0)));
    }

    #[test]
    fn usable_screen_and_clamp_pos_keep_toolbar_on_screen() {
        let mon: lscreen_capture::MonitorRect = (0, 0, 1920, 1080);
        let s = 1.0f32;
        let usable = usable_screen(Some(mon), s).unwrap();
        assert_eq!(
            usable,
            Vec2::new(1920.0 - 16.0, 1080.0 - BAR_RESERVE_TOP - BAR_RESERVE_BOTTOM)
        );
        // 大图适配后贴右下角：位置钳进可摆放区（右 8 / 下 Dock 预留）
        let win = Vec2::new(600.0, 400.0);
        let (x, y) = clamp_pos((1500.0, 900.0), win, Some(mon), s);
        assert_eq!(x, 1920.0 - 8.0 - 600.0);
        assert_eq!(y, 1080.0 - BAR_RESERVE_BOTTOM - 400.0);
        // 不越界的位置原样保留
        assert_eq!(clamp_pos((100.0, 100.0), win, Some(mon), s), (100.0, 100.0));
        // 极端大窗钳回可摆放区左上：x = 右缘(1912)−1900 = 12（≥8 内），
        // y = 顶预留 40
        let (x, y) = clamp_pos((900.0, 900.0), Vec2::new(1900.0, 1050.0), Some(mon), s);
        assert_eq!(x, 12.0);
        assert_eq!(y, BAR_RESERVE_TOP);
        // 查不到所在屏原样返回
        assert_eq!(clamp_pos((50.0, 60.0), win, None, s), (50.0, 60.0));
        assert_eq!(usable_screen(None, s), None);
    }

    #[test]
    fn ocr_panel_widens_window_without_changing_height() {
        // R3：面板开合只在基准之上加/减 PANEL_W（叠加在 R8 基准之上）；
        // 正常高度图像的面板开合高度不变（320+20=340 ≥ PANEL_MIN_H，
        // 不触发高度保底）
        let closed = window_size_at(Vec2::new(300.0, 320.0), false);
        let open = window_size_at(Vec2::new(300.0, 320.0), true);
        assert_eq!(open.x, closed.x + PANEL_W);
        assert_eq!(open.y, closed.y);
        // 宽扁贴图开面板：高度抬到 PANEL_MIN_H 保底（识别结果可读，
        // 用户 2026-11-28：宽扁图 OCR「太低、识别结果不好看」）
        let flat_closed = window_size_at(Vec2::new(300.0, 60.0), false);
        let flat_open = window_size_at(Vec2::new(300.0, 60.0), true);
        assert_eq!(flat_closed.y, 60.0 + 2.0 * PAD);
        assert_eq!(flat_open.y, PANEL_MIN_H);
        // 极矮贴图（几像素高的横条）开面板：高度抬到 PANEL_MIN_H 保底，
        // 否则面板标题行（复制全部/×）被裁出可视区
        let tiny_closed = window_size_at(Vec2::new(300.0, 4.0), false);
        let tiny_open = window_size_at(Vec2::new(300.0, 4.0), true);
        assert_eq!(tiny_closed.y, 4.0 + 2.0 * PAD);
        assert_eq!(tiny_open.y, PANEL_MIN_H);
    }

    #[test]
    fn initial_zoom_rescues_min_display_height_for_wide_short_image() {
        // 1600×60 宽扁图在 1600×900：75% 目标 fit = min(0.7375, 10.35)
        // = 0.7375 → 显示高 44px < 96 最低显示高 → zoom 抬到 96/60 = 1.6
        // （钳 MAX_ZOOM），框宽封顶在目标宽 = 1200−20 = 1180 → 图像横向
        // 溢出 1580−1180 = 400px 交给横向滚动条
        let (z, frame_display) =
            initial_layout(1600, 60, 1.0, false, Some(Vec2::new(1600.0, 900.0)));
        assert!(
            (z - (MIN_DISPLAY_H / 60.0).min(MAX_ZOOM)).abs() < 1e-4,
            "z={z}"
        );
        let target_w = 1600.0 * FIT_SCREEN_PORTION - 2.0 * PAD;
        assert!(
            (frame_display.x - target_w).abs() < 1e-3,
            "fd={frame_display:?}"
        );
        assert!(
            frame_display.y >= MIN_DISPLAY_H - 1e-3,
            "fd={frame_display:?}"
        );
        // 图像横向溢出 → 滚动条出现（溢出量 = 显示宽 − 框宽）
        let overflow = 1600.0 * z - frame_display.x;
        assert!(overflow > 100.0, "应有可观的横向滚动量：{overflow}");
        // 窗口宽度不超所在屏可摆放区（远小于此前「放宽到 100%」的宽度）
        let win = window_size_for_frame(frame_display, false);
        assert!(win.x <= 1600.0 * FIT_SCREEN_PORTION + 1e-3, "win={win:?}");
        // 宽度到顶仍不足时接受（等比缩放对极端比例无解）：超高细条反之
        let (z2, _) = initial_layout(500, 10, 1.0, false, Some(Vec2::new(1600.0, 900.0)));
        assert!(z2 > 0.0 && z2 <= MAX_ZOOM, "z2={z2}");
    }

    #[test]
    fn full_window_through_requires_confirmation_but_region_through_does_not() {
        assert_eq!(
            through_request(false, false, false),
            ThroughRequest::AskForFullWindowConfirmation
        );
        assert_eq!(
            through_request(false, true, false),
            ThroughRequest::Apply(true)
        );
        assert_eq!(
            through_request(false, false, true),
            ThroughRequest::Apply(true)
        );
        assert_eq!(
            through_request(true, false, false),
            ThroughRequest::Apply(false)
        );
    }

    #[test]
    fn flip_h_and_v_are_involutions() {
        let src = xy_image(3, 2);
        // 水平翻转：x 镜像
        let mut a = src.clone();
        flip_rgba(&mut a, 3, 2, true);
        let px = |v: &[u8], x: usize, y: usize| {
            let i = (y * 3 + x) * 4;
            (v[i], v[i + 1])
        };
        assert_eq!(px(&a, 0, 0), (2, 0));
        assert_eq!(px(&a, 2, 1), (0, 1));
        let mut b = a.clone();
        flip_rgba(&mut b, 3, 2, true);
        assert_eq!(b, src);
        // 垂直翻转：y 镜像
        let mut c = src.clone();
        flip_rgba(&mut c, 3, 2, false);
        assert_eq!(px(&c, 1, 0), (1, 1));
        let mut d = c.clone();
        flip_rgba(&mut d, 3, 2, false);
        assert_eq!(d, src);
    }

    /// 离屏渲染贴图条全部图标为一张 PNG，供人工核对造型（无窗口依赖，
    /// egui tessellate + 软件三角形光栅化，光栅化实现在 ui::preview）。CI 不跑：
    /// `cargo test -p lscreen icon_preview -- --ignored --nocapture`
    #[test]
    #[ignore = "生成 /tmp/lscreen_icon_preview.png 供人工核对图标造型"]
    fn icon_preview() {
        use crate::ui::toolbar::{
            action_button, draw_check, draw_close, draw_save, draw_upload, icon_button,
        };

        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(4.0); // 4x 渲染，缩略图也看得清线稿
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(360.0, 40.0))),
            ..Default::default()
        };
        let out = ctx.run_ui(input, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::splat(2.0);
                    icon_button(ui, false, "", draw_topmost);
                    icon_button(ui, true, "", draw_through);
                    action_button(ui, true, "", draw_rotate);
                    action_button(ui, true, "", draw_flip);
                    action_button(ui, true, "", draw_flip_v);
                    action_button(ui, true, "", draw_flip_v);
                    action_button(ui, true, "", draw_minus);
                    // 百分比按钮原样占位；其文字走字体图集纹理，光栅化
                    // 只画无纹理几何，文字留空不影响核对
                    ui.add(
                        egui::Button::new(egui::RichText::new("100%").strong().size(12.0))
                            .min_size(Vec2::new(40.0, 24.0)),
                    );
                    action_button(ui, true, "", draw_plus);
                    action_button(ui, true, "", draw_save);
                    action_button(ui, true, "", draw_upload);
                    action_button(ui, true, "", draw_close);
                    action_button(ui, true, "", draw_check);
                });
            });
        });
        let size = Vec2::new(360.0, 40.0);
        let (w, h) =
            crate::ui::preview::rasterize_png(&ctx, out, size, "/tmp/lscreen_icon_preview.png");
        println!("已生成 /tmp/lscreen_icon_preview.png（{w}x{h}）");
    }
}
