//! UI 层：全屏覆盖层应用。状态机：Selecting（框选区域）→ Editing（标注）。

mod canvas;
pub(crate) use canvas::cap_ratio;
#[cfg(test)]
pub(crate) mod preview;
pub(crate) mod toolbar;

use std::collections::HashMap;

use eframe::egui;
use egui::{Color32, Pos2, TextureHandle, Vec2};
use lscreen_capture::Screenshot;
use lscreen_core::render::Renderer;
use lscreen_core::{Document, ElementKind, RectF, Rgba, Style, Tool, P2};

use crate::config::Config;
use crate::export;
use crate::history;
use std::sync::{Arc, Mutex};

/// 预览/标注窗（Wayland portal 截图、滚动长图收尾）里识别结果的宿主窗口
/// 本身就是裁剪后的截图，egui 浮层永远画在宿主窗口表面内——「结果窗口
/// 出不了截图框」。预览模式下结果改走独立系统窗口（egui viewport），
/// 状态经 Arc<Mutex> 与宿主共享；普通覆盖层仍用内部浮层（可全屏移动）。
struct ResultWindowState {
    title: String,
    items: Vec<String>,
    /// 用户经 Esc / 系统 ✕ 关闭，宿主读到后撤掉面板
    closed: bool,
    copied_at: Option<std::time::Instant>,
}

/// 交互框选出的区域（`record --select` 用）：覆盖层写入，主流程读取。
pub type SharedRegion = Arc<Mutex<Option<RectF>>>;

/// 图像物理像素 <-> egui 逻辑点 的换算。
#[derive(Clone, Copy)]
pub struct View {
    pub origin: Pos2,
    /// 每逻辑点对应的物理像素数
    pub scale: f32,
}

impl View {
    pub fn to_px(self, p: Pos2) -> P2 {
        P2::new(
            (p.x - self.origin.x) * self.scale,
            (p.y - self.origin.y) * self.scale,
        )
    }

    pub fn to_pt(self, p: P2) -> Pos2 {
        Pos2::new(
            self.origin.x + p.x / self.scale,
            self.origin.y + p.y / self.scale,
        )
    }

    pub fn len_pt(&self, px: f32) -> f32 {
        px / self.scale
    }

    pub fn rect_pt(&self, r: RectF) -> egui::Rect {
        egui::Rect::from_min_max(self.to_pt(r.min), self.to_pt(r.max))
    }
}

pub enum Stage {
    Selecting,
    Editing,
}

/// 启动模式：常规截图 / 纯取色器（`lscreen pick`）/ 录屏框选（`record --select`）。
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Snip,
    Pick,
    /// 框选完成后不进标注，而是把区域写入 record_region 并关窗
    Record,
}

/// 一次按下-拖拽-释放手势正在进行的操作。
pub enum DragOp {
    /// 框选选区（Selecting 阶段）
    SelectRegion {
        start: P2,
    },
    /// 正在绘制的新图元
    Draw {
        id: u64,
        start: P2,
    },
    MoveElem {
        id: u64,
        last: P2,
        /// 是否已压撤销快照。首次真实位移才 begin_change：
        /// 点选（press 即 release）不应清空重做栈
        began: bool,
    },
    ControlPoint {
        id: u64,
        idx: usize,
        /// 同 MoveElem::began
        began: bool,
    },
    MoveRegion {
        last: P2,
    },
    /// 拖拽选区角点，anchor 为固定的对角
    ResizeRegion {
        anchor: P2,
    },
    /// 拖拽选区单条边（0=左 1=上 2=右 3=下）
    ResizeEdge {
        edge: usize,
    },
}

pub struct TextEditState {
    pub id: u64,
    pub buffer: String,
    /// 新建的文本（取消时整体撤销）；false 表示编辑既有文本
    pub is_new: bool,
}

/// 一个可吸附选区的窗口矩形（图像像素坐标，已与屏幕求交）。
#[derive(Clone)]
pub struct WinRect {
    pub title: String,
    pub rect: RectF,
}

/// 覆盖层启动参数（M9 收敛 new 的参数个数）。
pub struct OverlayInit {
    pub shot: Screenshot,
    pub font: Option<Vec<u8>>,
    pub mode: Mode,
    pub config: Config,
    /// Mode::Record 专用：框选完成后的输出通道
    pub record_region: Option<SharedRegion>,
    /// 窗口吸附列表（Z 序自顶向下，图像像素坐标；空 = 降级纯手动框选）
    pub windows: Vec<WinRect>,
    /// 初始预选窗口（仅配置为「最前窗口」时由调用方算好传入）
    pub initial_region: Option<WinRect>,
    /// 标注预览模式（滚动长截图收尾）：普通窗口 + 可滚动画布 + 底部
    /// 标注工具栏，直接进 Editing、选区 = 整图
    pub preview: bool,
    /// 跨屏覆盖层（仅 Linux X11）：建窗后设 _NET_WM_FULLSCREEN_MONITORS，
    /// 让 fullscreen 窗口从单屏扩展到全部显示器，可跨屏框选
    pub span_monitors: bool,
    /// 从贴图「编辑」接力的标注窗：原贴图窗口位置（屏幕逻辑点）+ 缩放比。
    /// Some 时 OCR 成功不再开独立结果窗口，改交付「贴图 + 识别结果面板」
    /// 合体窗钉回原贴图位置，并关闭本标注窗（与覆盖层 OCR 同一交付语义，
    /// 2026-11-19 真机反馈「结果是个单独的窗口」）。
    pub pin_handoff: Option<(f32, f32, f32)>,
}

pub struct SnipApp {
    pub shot: Screenshot,
    texture: Option<TextureHandle>,
    pub doc: Document,
    pub renderer: Renderer,
    pub mode: Mode,
    pub stage: Stage,
    pub region: RectF,
    /// Selecting 阶段的候选选区（M9）：初始 = 最前窗口/全屏（按配置），
    /// 悬停单击窗口时更新；确认后进 Editing
    pub sel_window: Option<WinRect>,
    /// 窗口矩形列表（Z 序自顶向下，图像像素坐标）。开窗前采集，
    /// 之后冻结——覆盖层自身与贴图窗口已被 capture 层排除
    pub windows: Vec<WinRect>,
    pub tool: Tool,
    pub style: Style,
    /// 文字背景开关（M13）：仅影响新建的 Text 图元；开 = 当前色圆角底 +
    /// 对比字色（创建时定死），既有图元不受影响
    pub text_bg: bool,
    pub hover: Option<u64>,
    pub selected: Option<u64>,
    pub drag: Option<DragOp>,
    pub text_edit: Option<TextEditState>,
    /// 马赛克预览缓存：图元 id → (几何指纹, 色块列表)。指纹见 `canvas::mosaic_key`。
    pub mosaic_cache: MosaicCache,
    /// 位图图元纹理缓存（M13）：Arc 指针 → GPU 纹理。core 不持 UI 资源，
    /// 缓存留在 app 层；图元删除时帧末回收
    pub image_textures: ImageTextureCache,
    /// 生成二维码弹层的文本缓冲（M13）：Some = 弹层打开
    pub qr_input: Option<String>,
    /// 自定义取色器上次变更时刻：拖动取色时节流撤销快照（同滑杆）
    pub color_drag_at: f64,
    /// 指针当前所在的图像像素坐标（取色用）
    pub cursor_px: Option<P2>,
    /// 取色历史（M13）：最近取过的色（最新在前，上限 8）。进程内存，
    /// 跨进程不共享——覆盖层即起即退，共享需落盘，不值
    pub color_hist: Vec<lscreen_core::Rgba>,
    /// 从历史色块选用的颜色（M13）：Some 时 Ctrl+R/H/K 复制它而非指针
    /// 实时像素；指针一动即失效（回到实时取色）
    pub picked: Option<lscreen_core::Rgba>,
    /// 工具栏尺寸输入的未提交值：编辑中（聚焦/拖拽）暂存，结束时一次性应用
    pub size_edit_buf: Option<(f32, f32)>,
    /// 结果面板（二维码/OCR 共用）：标题 + 结构化文本条目。
    /// OCR 条目保留引擎提供的置信度，便于 UI 展示及后续插入文本图元。
    /// 结果面板（二维码/OCR 共用）：(标题, 文本条目)
    results_panel: Option<(String, Vec<String>)>,
    /// 预览模式下结果独立窗口的共享状态（与 results_panel 同生命周期）
    result_window: Option<Arc<Mutex<ResultWindowState>>>,
    /// 后台识别任务（OCR/QR 在线程中跑，避免 UI 假死）
    scan_job: Option<std::sync::mpsc::Receiver<ScanOutcome>>,
    /// 后台上传任务（M15）：Some = 上传中，按钮转「上传中…」禁用态防连点
    upload_job: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
    /// 上传中条目的历史副本文件名（record_file 返回值，成功后回填 url）
    upload_filename: Option<String>,
    /// 图床上传（M20）确认态：Some((图床名, 合成后的 RGBA, 宽, 高))。
    /// 点图床按钮只合成选区并进入此态弹确认框，确认后才编码/发网络请求——
    /// 截图常含敏感内容，绝不静默外发。None = 无待确认。存 RGBA（而非
    /// 已编码 PNG）是为了确认后能同时用于上传和历史成品副本。
    host_confirm: Option<(String, Vec<u8>, u32, u32)>,
    toast: Option<(String, f64)>,
    /// 复制/保存出错时置 false 阻止退出
    close_requested: bool,
    /// 用户配置（默认工具/颜色/线宽、复制后是否自动退出、保存后是否开目录）
    pub config: Config,
    /// Mode::Record 专用：框选完成后的输出通道
    pub record_region: Option<SharedRegion>,
    /// 从贴图「编辑」接力：OCR 交付回原贴图位置（见 [`OverlayInit::pin_handoff`]）
    pin_handoff: Option<(f32, f32, f32)>,
    /// 标注预览模式（滚动长截图）：窗口非全屏、画布可滚动、工具栏锚窗口底部
    pub preview: bool,
    /// 预览画布缩放；0.0 = 首帧按窗口宽自适应（≤100%）
    pub preview_zoom: f32,
    /// 最近一帧画布的视图映射（文本编辑器定位用——预览模式下
    /// ctx.content_rect 与画布 rect 不再相等）
    pub last_view: View,
    /// 上一次单击（释放）的时刻与位置（逻辑点）：自维护双击判定的输入。
    /// 见 `canvas::poll_double_click`——不复用 egui 内置的 `double_clicked()`。
    pub last_click: Option<(f64, Pos2)>,
    /// 跨屏覆盖层（Linux X11）：待发的 _NET_WM_FULLSCREEN_MONITORS 剩余帧数。
    /// 大于 0 时每帧向 WM 重发（窗口 map+fullscreen 后才生效，故前几帧重试），
    /// 归零即停。None 或 0 = 不跨屏。
    span_wid: Option<u32>,
    span_retries: u8,
    /// 原生窗口句柄：交付淡出（整窗 set_opacity 1→0 再关窗）用。None =
    /// 平台/句柄不可得，关闭退回立即关窗
    native: Option<lscreen_capture::NativeWindow>,
    /// 交付淡出开始时刻：Some = 淡出中（约 120ms，期间不绘不收输入），
    /// 结束后真正关闭。消除「全屏遮罩瞬间消失」的闪动
    fade: Option<std::time::Instant>,
}

impl SnipApp {
    pub fn new(cc: &eframe::CreationContext<'_>, init: OverlayInit) -> Self {
        crate::apply_window_class(cc);
        // 跨屏覆盖层：记下 X11 window id，前几帧向 WM 重发
        // _NET_WM_FULLSCREEN_MONITORS（此刻窗口尚未 map，发了也无效）
        let span_wid = if init.span_monitors {
            crate::x11_window_id(cc)
        } else {
            None
        };
        // 先用 Renderer 解析一遍：epaint 内部同样用 ab_glyph，且解析失败是 panic!
        // 而非 Err。这里只把已确认可解析的字节交给 egui，坏字体退回内置字体。
        let font = init.font.clone();
        let mut app = Self::from_init(init);
        app.span_wid = span_wid;
        // 交付淡出用的原生句柄（mac/win 由窗口创建即可得；拿不到则关闭
        // 退回立即关窗）
        use raw_window_handle::HasWindowHandle as _;
        app.native = cc
            .window_handle()
            .ok()
            .and_then(|h| lscreen_capture::NativeWindow::from_raw(h.as_raw()));
        // 重发泵开关与 wid 成对回填：from_init 恒置 0（离屏测量构造无窗口），
        // 漏掉它 pump_span 首行就会短路，跨屏覆盖层静默退化成单屏 fullscreen
        app.span_retries = if span_wid.is_some() { 8 } else { 0 };
        if app.renderer.has_font() {
            if let Some(bytes) = font {
                crate::font::setup_egui_fonts(&cc.egui_ctx, bytes);
            }
        }
        app
    }

    /// 纯数据初始化（不含窗口类设置与字体挂载）：`new` 的数据部分。拆出
    /// 是为了离屏测试（工具栏单行宽度测量）能不经 eframe CreationContext
    /// 构造会话——其私有字段无法跨 crate 手工构造。工具栏为全图标布局、
    /// 无文字控件，测量不依赖系统字体，故字体挂载留在 `new` 即可。
    fn from_init(init: OverlayInit) -> Self {
        let OverlayInit {
            shot,
            font,
            mode,
            config,
            record_region,
            windows,
            initial_region,
            preview,
            span_monitors: _,
            pin_handoff,
        } = init;
        let renderer = Renderer::new(font);
        // 默认工具与样式来自配置（M8）
        let tool = config.tool();
        let style = config.style();
        // 初始选区（M9/M13）：Pick 模式不预选；Snip/Record 按配置
        // （最前窗口/上次选区/全屏/无）
        let sel_window = if mode == Mode::Pick {
            None
        } else {
            match config.initial_selection() {
                crate::config::InitialSelection::Window | crate::config::InitialSelection::Last => {
                    initial_region
                }
                crate::config::InitialSelection::Fullscreen => Some(WinRect {
                    title: "全屏".to_string(),
                    rect: RectF::from_points(
                        P2::new(0.0, 0.0),
                        P2::new(shot.width as f32, shot.height as f32),
                    ),
                }),
                crate::config::InitialSelection::None => None,
            }
        };
        // 预览模式直接进标注：选区 = 整图（保存/复制/OCR 都作用于全图）
        let (stage, region) = if preview {
            (
                Stage::Editing,
                RectF::from_points(
                    P2::new(0.0, 0.0),
                    P2::new(shot.width as f32, shot.height as f32),
                ),
            )
        } else {
            (Stage::Selecting, RectF::default())
        };
        Self {
            shot,
            texture: None,
            native: None,
            fade: None,
            doc: Document::default(),
            renderer,
            mode,
            stage,
            region,
            sel_window,
            windows,
            tool,
            style,
            text_bg: false,
            hover: None,
            selected: None,
            drag: None,
            text_edit: None,
            mosaic_cache: HashMap::new(),
            image_textures: HashMap::new(),
            qr_input: None,
            color_drag_at: f64::NEG_INFINITY,
            cursor_px: None,
            color_hist: Vec::new(),
            picked: None,
            size_edit_buf: None,
            results_panel: None,
            result_window: None,
            scan_job: None,
            upload_job: None,
            upload_filename: None,
            host_confirm: None,
            toast: None,
            close_requested: false,
            config,
            record_region,
            pin_handoff,
            preview,
            preview_zoom: 0.0,
            last_view: View {
                origin: Pos2::ZERO,
                scale: 1.0,
            },
            last_click: None,
            // 跨屏重发泵（span_wid/span_retries）由 `new` 按窗口句柄成对回填，
            // 这里恒置未启用（离屏测量构造无窗口可 span）
            span_wid: None,
            span_retries: 0,
        }
    }

    /// 跨屏覆盖层的 `_NET_WM_FULLSCREEN_MONITORS` 重发泵（Linux X11）。
    ///
    /// KWin 只在窗口已 map 且处于 fullscreen 状态时才理这条 ClientMessage，
    /// 建窗阶段发会被直接丢弃（实测属性不落、窗口维持 1920 宽）。这里在前
    /// 若干帧每帧重发一次，覆盖 WM 的 map/fullscreen 延迟；成功与否无法同步
    /// 得知，故按固定次数重试后停手——WM 不支持时也就自然退回单屏 fullscreen。
    fn pump_span(&mut self, ctx: &egui::Context) {
        if self.span_retries == 0 {
            return;
        }
        if let Some(wid) = self.span_wid {
            crate::apply_fullscreen_span(wid);
        }
        self.span_retries -= 1;
        // 窗口刚起时可能没有输入事件驱动重绘，主动排下一帧把重试走完
        if self.span_retries > 0 {
            ctx.request_repaint();
        }
    }

    fn texture(&mut self, ctx: &egui::Context) -> TextureHandle {
        if self.texture.is_none() {
            // GPU 单纹理有尺寸上限（常见 8192/16384），滚动长截图可能超高——
            // 超限纹理会上传失败或被驱动静默裁剪。超限时显示用整数因子降采样
            // 兜底（画布把纹理拉伸到目标 rect，坐标映射不受影响）；
            // 保存/复制/OCR 仍走全分辨率 shot.rgba
            const MAX_TEX: usize = 8192;
            let (w, h) = (self.shot.width as usize, self.shot.height as usize);
            let factor = w.max(h).div_ceil(MAX_TEX).max(1);
            let img = if factor == 1 {
                egui::ColorImage::from_rgba_unmultiplied([w, h], &self.shot.rgba)
            } else {
                let (dw, dh) = (w.div_ceil(factor), h.div_ceil(factor));
                let mut pixels = Vec::with_capacity(dw * dh);
                for y in (0..h).step_by(factor) {
                    for x in (0..w).step_by(factor) {
                        let i = (y * w + x) * 4;
                        let p = &self.shot.rgba[i..i + 4];
                        pixels.push(egui::Color32::from_rgba_unmultiplied(
                            p[0], p[1], p[2], p[3],
                        ));
                    }
                }
                egui::ColorImage::new([dw, dh], pixels)
            };
            // 放大用最近邻（放大镜像素格清晰），常规显示用线性
            let options = egui::TextureOptions {
                magnification: egui::TextureFilter::Nearest,
                minification: egui::TextureFilter::Linear,
                ..Default::default()
            };
            self.texture = Some(ctx.load_texture("screenshot", img, options));
        }
        self.texture.clone().unwrap()
    }

    pub fn toast(&mut self, ctx: &egui::Context, msg: impl Into<String>) {
        self.toast = Some((msg.into(), ctx.input(|i| i.time) + 2.5));
    }

    /// 选区限制在图像范围内。
    pub fn clamp_region(&mut self) {
        let (w, h) = (self.shot.width as f32, self.shot.height as f32);
        self.region.min.x = self.region.min.x.clamp(0.0, w);
        self.region.min.y = self.region.min.y.clamp(0.0, h);
        self.region.max.x = self.region.max.x.clamp(0.0, w);
        self.region.max.y = self.region.max.y.clamp(0.0, h);
    }

    /// 设定选区尺寸（物理像素），左上角保持不动；右/下越界时整体回挪，
    /// 保证请求的尺寸不被裁剪——固定尺寸截图的关键语义。
    pub fn set_region_size(&mut self, w: f32, h: f32) {
        let (sw, sh) = (self.shot.width as f32, self.shot.height as f32);
        let w = w.clamp(1.0, sw);
        let h = h.clamp(1.0, sh);
        self.region.min.x = self.region.min.x.min(sw - w).max(0.0);
        self.region.min.y = self.region.min.y.min(sh - h).max(0.0);
        self.region.max.x = self.region.min.x + w;
        self.region.max.y = self.region.min.y + h;
    }

    /// 选区确认：两模式都进标注/调整阶段。Snip 在此标注后经保存/复制交付；
    /// Record（录屏/滚动截图框选）进入**可调整阶段**——拖内部移动选区、
    /// 拖角/边改大小，确认后才交付（此前画完即交付关窗，框画错只能 Esc
    /// 重画，用户反馈「截图框不能移动」）
    pub fn confirm_region(&mut self, _ctx: &egui::Context) {
        self.sel_window = None;
        if self.mode == Mode::Record {
            // 调整阶段只做选区几何操作：强制选择工具，杜绝带着配置默认的
            // 画图工具进来把标注图元画进截图底图
            self.tool = Tool::Select;
        }
        self.stage = Stage::Editing;
    }

    /// Record 模式交付选区：写共享通道（录屏/滚动截图进程取走）+ 记忆
    /// 「上次选区」+ 关窗。由精简工具栏的确认按钮 / Enter / 双击触发；
    /// Esc / 取消按钮不写通道直接关窗 = 取消。
    pub fn deliver_region(&mut self, ctx: &egui::Context) {
        if self.mode != Mode::Record {
            return;
        }
        if let Some(shared) = &self.record_region {
            *shared.lock().unwrap() = Some(self.region);
        }
        self.remember_selection();
        self.request_close(ctx);
    }

    /// 记忆本次交付选区（M13）：绝对物理像素写入 `<cache>/screen.sel`，
    /// 供「初始选区=上次选区」的下次进覆盖层时预选。预览模式（滚动长
    /// 截图/Wayland portal/annotate）region 是整图而非屏幕区域，不记忆。
    fn remember_selection(&self) {
        if self.preview {
            return;
        }
        let (ox, oy) = self.shot.origin;
        crate::selcache::remember((
            ox + self.region.min.x as i32,
            oy + self.region.min.y as i32,
            self.region.width() as u32,
            self.region.height() as u32,
        ));
    }

    fn compose(&self) -> Option<(Vec<u8>, u32, u32)> {
        export::compose(
            &self.renderer,
            &self.shot.rgba,
            self.shot.width,
            self.shot.height,
            &self.doc.elements,
            self.region,
        )
    }

    fn compose_for_export(&mut self) -> Option<(Vec<u8>, u32, u32)> {
        // 工具栏按钮可在 TextEdit 失焦回调前触发；导出边界必须主动提交，
        // 否则 compose 只会看到图元里的旧内容，静默丢掉当前输入缓冲。
        self.commit_text_edit();
        self.compose()
    }

    pub fn copy_and_exit(&mut self, ctx: &egui::Context) {
        let Some((rgba, w, h)) = self.compose_for_export() else {
            self.toast(ctx, "选区为空");
            return;
        };
        match export::copy_to_clipboard(&rgba, w, h) {
            Ok(()) => {
                // 复制也入历史（用户最常用的出图方式就是 Ctrl+C 复制退出，
                // 不记历史的话菜单永远只有录屏/贴图）
                history::record_rgba(&rgba, w, h, history::Kind::Shot, None);
                self.remember_selection();
                if self.config.copy_auto_exit {
                    self.request_close(ctx);
                } else {
                    self.toast(ctx, "已复制到剪贴板");
                }
            }
            Err(e) => self.toast(ctx, format!("复制失败: {e}")),
        }
    }

    pub fn save_and_exit(&mut self, ctx: &egui::Context) {
        let Some((rgba, w, h)) = self.compose_for_export() else {
            self.toast(ctx, "选区为空");
            return;
        };
        let path = export::save_path(&self.config, "png");
        // 自动命名走防覆盖（create_new 消除 exists 检查与写入间的 TOCTOU）
        match export::save_png_unique(&rgba, w, h, &path) {
            Ok(saved) => {
                println!("{}", saved.display());
                history::record_file(&saved, history::Kind::Shot, Some(&saved));
                self.remember_selection();
                if self.config.open_dir_after_save {
                    if let Some(dir) = saved.parent() {
                        export::open_in_file_manager(dir);
                    }
                }
                self.request_close(ctx);
            }
            Err(e) => self.toast(ctx, format!("保存失败: {e}")),
        }
    }

    /// 上传并退出（M15）：先按保存语义落盘（防覆盖 + 入历史），再把路径
    /// 交给外部上传命令（后台线程，覆盖层不陪等）。成功后复制 URL、回填
    /// 历史 url 并退出；失败 toast 留窗（文件已保存，可改用其它动作）。
    pub fn upload_and_exit(&mut self, ctx: &egui::Context) {
        if self.upload_job.is_some() {
            return;
        }
        let Some(cmd) = self.config.upload_command().map(|c| c.to_vec()) else {
            return;
        };
        let Some((rgba, w, h)) = self.compose_for_export() else {
            self.toast(ctx, "选区为空");
            return;
        };
        let path = export::save_path(&self.config, "png");
        let saved = match export::save_png_unique(&rgba, w, h, &path) {
            Ok(p) => p,
            Err(e) => {
                self.toast(ctx, format!("保存失败: {e}"));
                return;
            }
        };
        println!("{}", saved.display());
        let copy = history::record_file(&saved, history::Kind::Shot, Some(&saved));
        self.remember_selection();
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

    /// 图床上传（M20）第一步：点按钮只合成选区 RGBA 并进入确认态，**不编码
    /// PNG、不发任何网络请求、不落盘**。截图常含敏感内容，外发前必须显式确认。
    pub fn request_host_upload(&mut self, ctx: &egui::Context) {
        if self.upload_job.is_some() || self.host_confirm.is_some() {
            return; // 上传中 / 已有待确认，防连点
        }
        let Some((rgba, w, h)) = self.compose_for_export() else {
            self.toast(ctx, "选区为空");
            return;
        };
        let name = self.config.image_host.display_name().to_string();
        self.host_confirm = Some((name, rgba, w, h));
    }

    /// 取消确认：丢弃待上传的合成图，不外发、不落盘。
    pub fn cancel_host_upload(&mut self) {
        self.host_confirm = None;
    }

    /// 确认后真正上传：编码 PNG + 入历史（内存副本，不在保存目录留文件）→
    /// 后台线程发 HTTPS → 复用 [`poll_upload`] 的成功/失败链路（复制 URL
    /// + 回填历史 + 退出）。config 在确认当刻取快照，线程持独立副本。
    pub fn confirm_host_upload(&mut self, ctx: &egui::Context) {
        let Some((_name, rgba, w, h)) = self.host_confirm.take() else {
            return;
        };
        let png = match export::encode_png_bytes(&rgba, w, h) {
            Ok(b) => b,
            Err(e) => {
                self.toast(ctx, format!("编码截图失败: {e}"));
                return;
            }
        };
        let cfg = self.config.image_host.clone();
        let copy = history::record_rgba_named(&rgba, w, h, history::Kind::Shot, None);
        self.remember_selection();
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

    /// 每帧轮询后台上传结果（线程完成时主动 request_repaint 唤醒）。
    fn poll_upload(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.upload_job else { return };
        match rx.try_recv() {
            Ok(Ok(url)) => {
                self.upload_job = None;
                if let Some(name) = self.upload_filename.take() {
                    history::set_url(&name, &url);
                }
                println!("{url}");
                match export::copy_text_to_clipboard(&url) {
                    // URL 已在剪贴板，直接收工（stdout 也留了一份）
                    Ok(()) => self.request_close(ctx),
                    // 复制失败不能让 URL 无处可取：结果面板展示 + 手动复制按钮
                    Err(e) => {
                        self.toast = None;
                        self.results_panel =
                            Some((format!("上传成功（复制失败：{e}）"), vec![url]));
                    }
                }
            }
            Ok(Err(e)) => {
                self.upload_job = None;
                self.upload_filename = None;
                self.toast(ctx, format!("上传失败: {e}"));
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.upload_job = None;
                self.upload_filename = None;
                self.toast(ctx, "上传线程异常退出");
            }
        }
    }

    /// 贴图交付的落点（屏幕逻辑点）与缩放比。
    /// 从贴图「编辑」接力来的标注窗沿用**原贴图**的位置/缩放——本窗的
    /// shot.origin = (0,0)、region 从 (0,0) 起、scale = 1.0，按选区换算会
    /// 把贴图钉到屏幕左上角（2026-11-19 真机反馈「框的位置老跑」）。「贴图」
    /// 按钮与 OCR 交付两条路径共用这一处，避免只修一边。
    /// 其余情况按选区屏幕坐标换算（显示器原点 + 选区内偏移）。
    fn pin_placement(&self) -> ((f32, f32), f32) {
        if let Some((x, y, s)) = self.pin_handoff {
            return ((x, y), s);
        }
        let scale = if self.shot.scale > 0.0 {
            self.shot.scale
        } else {
            1.0
        };
        let (ox, oy) = self.shot.origin;
        (
            (
                (ox as f32 + self.region.min.x) / scale,
                (oy as f32 + self.region.min.y) / scale,
            ),
            scale,
        )
    }

    /// 贴图：把当前选区钉在屏幕上（独立进程），本窗口随即退出。
    /// 图片经 stdin 以 PNG 传入子进程，免临时文件与清理问题；
    /// 写完再退出，保证子进程读到完整数据。
    pub fn pin_and_exit(&mut self, ctx: &egui::Context) {
        let Some((rgba, w, h)) = self.compose_for_export() else {
            self.toast(ctx, "选区为空");
            return;
        };
        // 贴图自动入历史（M11 用户定稿）：贴图本来不落盘，这条是「贴图历史」
        // 的唯一来源，在 spawn 贴图进程之前记录（即便贴图失败也保留历史）
        history::record_rgba(&rgba, w, h, history::Kind::Pin, None);
        self.remember_selection();
        let img = image::RgbaImage::from_raw(w, h, rgba)
            .ok_or_else(|| "invalid image buffer".to_string());
        let mut png = Vec::new();
        let enc = img.and_then(|img| {
            img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                .map_err(|e| e.to_string())
        });
        if let Err(e) = enc {
            self.toast(ctx, format!("编码失败: {e}"));
            return;
        }
        let ((x, y), scale) = self.pin_placement();
        // 本会话做过 OCR（覆盖层内嵌面板或标注窗结果）时，把识别全文带进
        // 贴图（--ocr-text，面板自动展开）——与覆盖层 OCR 交付的单进程合体
        // 语义一致；临时文件由贴图进程读完自清理（run_pin 尾部）
        let ocr_text = self.results_panel.as_ref().map(|(_, items)| {
            let text = items.join("\n");
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!("lscreen-ocr-text-{nanos}.txt"));
            let _ = std::fs::write(&path, text);
            path
        });
        match spawn_pin(&png, x, y, scale, ocr_text.as_deref()) {
            Ok(()) => self.request_close(ctx),
            Err(e) => self.toast(ctx, format!("贴图失败: {e}")),
        }
    }

    /// 把当前选区转交滚动截图（2026-11-28 用户需求）：关闭本覆盖层，以
    /// 选区绝对坐标 spawn `lscreen scroll --region`——滚动截图会重新采集
    /// 该区域并自动滚动拼接，无须先截一张再转。
    ///
    /// 转交必须走独立进程：本覆盖层已消耗自己的事件循环额度（macOS 同
    /// 进程跑不了第二个事件循环，与 pick/record 的转交同理由）；且
    /// `--region` 路径不抢 Overlay 单例锁（交互框选路径才抢），不必等本
    /// 进程退出。spawn 在关窗前发出：滚动截图 armed 状态窗启动的几百毫
    /// 秒里覆盖层正在淡出，互不挡路。
    pub fn handoff_to_scroll(&mut self, ctx: &egui::Context) {
        if self.region.width() <= 0.0 || self.region.height() <= 0.0 {
            self.toast(ctx, "选区为空");
            return;
        }
        let (ox, oy) = self.shot.origin;
        let region = format!(
            "{},{},{},{}",
            ox + self.region.min.x as i32,
            oy + self.region.min.y as i32,
            self.region.width() as u32,
            self.region.height() as u32
        );
        let exe = match std::env::current_exe() {
            Ok(e) => e,
            Err(e) => {
                self.toast(ctx, format!("无法定位自身可执行文件: {e}"));
                return;
            }
        };
        match std::process::Command::new(exe)
            .args(["scroll", "--region", &region])
            .spawn()
        {
            // 子进程独立长跑（armed 状态窗等用户确认开始），本进程即将退
            // 出，退出后由 init 收养，无需 wait 回收
            Ok(_) => {
                self.remember_selection();
                self.request_close(ctx);
            }
            Err(e) => self.toast(ctx, format!("启动滚动截图失败: {e}")),
        }
    }

    pub fn request_close(&mut self, ctx: &egui::Context) {
        // 交付淡出：整窗 set_opacity 1→0（约 120ms）后真正关窗，避免全屏
        // 遮罩+标注瞬间消失的闪动。无原生句柄的平台退回立即关窗
        if self.fade.is_none() {
            if self.native.is_none() {
                self.close_requested = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return;
            }
            self.fade = Some(std::time::Instant::now());
            if let Some(nw) = &self.native {
                let _ = nw.set_opacity(0.0);
            }
            ctx.request_repaint();
            return;
        }
        self.close_requested = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// 提交文本编辑：写回内容与包围盒；空内容按新建/既有分别撤销或删除。
    /// 编辑器内「确定」与画布点击外部共用此出口。
    pub fn commit_text_edit(&mut self) {
        let Some(edit) = self.text_edit.take() else {
            return;
        };
        let content = edit.buffer.trim_end().to_string();
        let font_size = self.doc.get(edit.id).map(|e| e.style.font_size);
        if content.is_empty() {
            if edit.is_new {
                self.doc.cancel_change();
            } else {
                // 既有文本清空 = 删除
                self.doc.remove(edit.id);
            }
            return;
        }
        let Some(font_size) = font_size else { return };
        let (w, h) = self.renderer.measure_text(&content, font_size);
        if let Some(e) = self.doc.get_mut(edit.id) {
            if let ElementKind::Text {
                content: c, size, ..
            } = &mut e.kind
            {
                *c = content;
                *size = P2::new(w.max(10.0), h.max(font_size));
            }
        }
    }

    /// 取色：把指针处颜色（或历史色块选用的颜色）以指定格式写入剪贴板。
    /// Pick 模式下复制即完成使命，直接退出。
    pub fn copy_color(&mut self, ctx: &egui::Context, format: ColorFormat) {
        // 历史色块选用的色优先（指针未动时 Ctrl+R/H/K 复制它）
        let picked = self.picked.or_else(|| {
            let p = self.cursor_px?;
            let px = self.shot.pixel(p.x as u32, p.y as u32)?;
            Some(Rgba(px))
        });
        let Some(c) = picked else { return };
        let (label, text) = match format {
            ColorFormat::Rgb => ("RGB", lscreen_core::color::to_rgb_str(c)),
            ColorFormat::Hex => ("HEX", lscreen_core::color::to_hex(c)),
            ColorFormat::Cmyk => ("CMYK", lscreen_core::color::to_cmyk_str(c)),
        };
        match export::copy_text_to_clipboard(&text) {
            Ok(()) => {
                self.push_color_hist(c);
                if self.mode == Mode::Pick {
                    self.request_close(ctx);
                } else {
                    self.toast(ctx, format!("已复制 {label}: {text}"));
                }
            }
            Err(e) => self.toast(ctx, format!("复制失败: {e}")),
        }
    }

    /// 取色进历史（M13）：去重后最新置前，上限 8
    fn push_color_hist(&mut self, c: Rgba) {
        self.color_hist.retain(|x| *x != c);
        self.color_hist.insert(0, c);
        self.color_hist.truncate(8);
    }

    /// 全局快捷键。文本编辑中不响应（把键留给输入框）。
    /// 结果面板打开时只保留 Esc（关闭面板），防止阅读识别结果时
    /// 误触 Ctrl+C/Enter 把整个截图窗口关掉。
    fn handle_keys(&mut self, ctx: &egui::Context) {
        use egui::{Key, Modifiers};
        if self.text_edit.is_some() {
            return;
        }
        if self.host_confirm.is_some() {
            // 图床确认框打开时只留 Esc（取消上传），屏蔽复制/保存等全局
            // 快捷键，避免阅读确认提示时误触把整个截图窗口关掉。
            let esc = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
            if esc {
                self.cancel_host_upload();
            }
            return;
        }
        if self.results_panel.is_some() {
            let esc = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
            if esc {
                self.results_panel = None;
            }
            return;
        }
        let wants_keyboard = ctx.egui_wants_keyboard_input();
        let (undo, redo_y, redo_sz, save, copy, pin, del, enter, esc, rgb, hex, cmyk, space) = ctx
            .input_mut(|i| {
                (
                    i.consume_key(Modifiers::COMMAND, Key::Z),
                    i.consume_key(Modifiers::COMMAND, Key::Y),
                    i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z),
                    i.consume_key(Modifiers::COMMAND, Key::S),
                    // egui-winit 把 Ctrl+C/X/V 全局转译成 Event::Copy/Cut/Paste 并
                    // 吞掉原始按键（其 on_keyboard_input 识别后直接 return，Key::C
                    // 事件根本不进 events），consume_key 永远匹配不上。复制退出改听
                    // Event::Copy；文本框聚焦时（wants_keyboard）让位给文本复制。
                    i.consume_key(Modifiers::COMMAND, Key::C)
                        || (!wants_keyboard
                            && i.events.iter().any(|e| matches!(e, egui::Event::Copy))),
                    i.consume_key(Modifiers::COMMAND, Key::P),
                    !wants_keyboard
                        && (i.consume_key(Modifiers::NONE, Key::Delete)
                            || i.consume_key(Modifiers::NONE, Key::Backspace)),
                    !wants_keyboard && i.consume_key(Modifiers::NONE, Key::Enter),
                    !wants_keyboard && i.consume_key(Modifiers::NONE, Key::Escape),
                    i.consume_key(Modifiers::COMMAND, Key::R),
                    i.consume_key(Modifiers::COMMAND, Key::H),
                    i.consume_key(Modifiers::COMMAND, Key::K),
                    // 空格 = 复制交付，与 Enter 同语义（贴图同款习惯）
                    !wants_keyboard && i.consume_key(Modifiers::NONE, Key::Space),
                )
            });

        if rgb {
            self.copy_color(ctx, ColorFormat::Rgb);
        }
        if hex {
            self.copy_color(ctx, ColorFormat::Hex);
        }
        if cmyk {
            self.copy_color(ctx, ColorFormat::Cmyk);
        }

        if undo {
            self.selected = None;
            self.doc.undo();
        }
        if redo_y || redo_sz {
            self.selected = None;
            self.doc.redo();
        }
        if matches!(self.stage, Stage::Editing) {
            if self.mode == Mode::Record {
                // 录屏/滚动截图的选区调整阶段：Enter/空格/复制语义 = 确认交付，
                // 保存/贴图/撤销等标注动作全部不适用（精简工具栏也不展示）
                if copy || enter || space {
                    self.deliver_region(ctx);
                }
            } else {
                if save {
                    self.save_and_exit(ctx);
                }
                if pin {
                    self.pin_and_exit(ctx);
                }
                if copy || enter || space {
                    self.copy_and_exit(ctx);
                }
                if del {
                    if let Some(id) = self.selected.take() {
                        self.doc.begin_change();
                        self.doc.remove(id);
                    }
                }
            }
        } else if matches!(self.stage, Stage::Selecting) && (enter || copy || space) {
            // 初始选区已就位：Enter/Ctrl+C 一步出图——Snip 复制退出，Record 交付区域
            if let Some(sel) = self.sel_window.clone() {
                self.region = sel.rect;
                if self.mode == Mode::Record {
                    if let Some(shared) = &self.record_region {
                        *shared.lock().unwrap() = Some(self.region);
                    }
                    self.request_close(ctx);
                } else {
                    self.copy_and_exit(ctx);
                }
            }
        }
        if esc {
            if self.results_panel.is_some() {
                self.results_panel = None;
            } else if self.selected.is_some() {
                self.selected = None;
            } else {
                self.request_close(ctx);
            }
        }
    }

    /// 生成二维码并作为位图图元插入标注层（M13）：初始尺寸取选区短边 45%
    /// （钳 96–320px）并保持码图宽高比；普通模式放选区中心，预览模式
    /// （滚动长截图，选区=整图可能远大于可视区）放图像左上角 5% 边距处。
    pub fn insert_qr(&mut self, ctx: &egui::Context, text: &str) {
        let img = match lscreen_core::qr::generate(text, lscreen_core::qr::Ecc::M, 8, 4) {
            Ok(img) => img,
            Err(e) => {
                self.toast(ctx, e);
                return;
            }
        };
        let (iw, ih) = (img.width() as f32, img.height() as f32);
        let base = (self.region.width().min(self.region.height()) * 0.45).clamp(96.0, 320.0);
        let (w, h) = (base, base * ih / iw);
        let center = if self.preview {
            P2::new(
                self.shot.width as f32 * 0.05,
                self.shot.height as f32 * 0.05,
            )
        } else {
            self.region.center()
        };
        let min = P2::new(center.x - w / 2.0, center.y - h / 2.0);
        let rect = RectF::from_points(min, P2::new(min.x + w, min.y + h));
        self.doc.begin_change();
        self.doc.add(
            ElementKind::Image {
                rect,
                rgba: std::sync::Arc::new(img),
            },
            self.style,
        );
        self.selected = None;
        self.toast(ctx, "已插入二维码（可拖动，四角等比缩放）");
    }

    /// 扫描当前选区内的二维码（后台线程）。
    pub fn scan_qr(&mut self, ctx: &egui::Context) {
        if self.scan_job.is_some() {
            self.toast(ctx, "识别进行中…");
            return;
        }
        let Some((rgba, w, h)) = export::crop_rgba(
            &self.shot.rgba,
            self.shot.width,
            self.shot.height,
            self.region,
        ) else {
            self.toast(ctx, "选区为空");
            return;
        };
        // 识别也是一次「交付」：这个区域是用户关心的（M13 记忆选区）
        self.remember_selection();
        self.spawn_scan(ctx, move || {
            let found = lscreen_core::qr::detect(&rgba, w, h);
            if found.is_empty() {
                ScanOutcome::Empty("选区内未识别到二维码".into())
            } else {
                ScanOutcome::Ok(
                    "二维码识别结果".into(),
                    found.into_iter().map(|r| r.content).collect(),
                )
            }
        });
    }

    /// 识别当前选区内的文字（后台线程，tesseract 大图可达秒级）。
    pub fn scan_ocr(&mut self, ctx: &egui::Context) {
        if self.scan_job.is_some() {
            self.toast(ctx, "识别进行中…");
            return;
        }
        // 从贴图「编辑」接力来的标注窗：识别与交付都用合成后的图（含标注），
        // 与「贴图」按钮同一产物；覆盖层/滚动预览保持原图裁剪（识别精度优先）
        let composed = if self.pin_handoff.is_some() {
            self.compose_for_export()
        } else {
            export::crop_rgba(
                &self.shot.rgba,
                self.shot.width,
                self.shot.height,
                self.region,
            )
        };
        let Some((rgba, w, h)) = composed else {
            self.toast(ctx, "选区为空");
            return;
        };
        self.remember_selection();
        // 覆盖层模式（preview=false）与「贴图编辑接力」标注窗识别成功都改走
        // 「贴图 + 面板」单进程交付：贴图钉回原位（原图对照），识别全文经
        // --ocr-text 带进贴图右侧面板（不再开独立结果窗）
        let deliver = !self.preview || self.pin_handoff.is_some();
        // 落点与「贴图」按钮共用同一计算：接力窗沿用原贴图位置/缩放
        let (deliver_pos, deliver_scale) = self.pin_placement();
        self.spawn_scan(ctx, move || {
            // 已打开的标注窗也读取最新保存值；构造/探测（含 tesseract 子进程）、
            // 首次模型下载与推理全部留在 worker，不能阻塞 UI 线程。
            let cfg = crate::config::Config::load();
            let engine = lscreen_ocr::screenshot_engine(Some(&cfg.ocr.engine));
            if !engine.available() {
                return ScanOutcome::Empty(engine.describe());
            }
            match engine.recognize(&rgba, w, h) {
                Ok(out) if !out.is_empty() => {
                    let items: Vec<String> = out
                        .blocks
                        .into_iter()
                        .filter(|block| !block.text.trim().is_empty())
                        .map(|block| block.text)
                        .collect();
                    if deliver {
                        // 选区 PNG 落临时文件（唯一名防覆盖）给贴图进程
                        let nanos = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_nanos())
                            .unwrap_or(0);
                        let path =
                            std::env::temp_dir().join(format!("lscreen-ocr-pin-{nanos}.png"));
                        let png_path = crate::export::save_png(&rgba, w, h, &path).unwrap_or(path);
                        // 识别全文落临时文本文件（唯一名同上），经 --ocr-text
                        // 交贴图进程；写失败不阻断贴图——交付降级为不带文本
                        // 启动，用户可在贴图内点「识别文字」重新识别
                        let text_path = {
                            let p =
                                std::env::temp_dir().join(format!("lscreen-ocr-text-{nanos}.txt"));
                            match std::fs::write(&p, items.join("\n")) {
                                Ok(()) => Some(p),
                                Err(_) => None,
                            }
                        };
                        ScanOutcome::Deliver {
                            items,
                            png_path,
                            text_path,
                            pos: deliver_pos,
                            scale: deliver_scale,
                        }
                    } else {
                        ScanOutcome::Ok("文字识别结果".into(), items)
                    }
                }
                Ok(_) => ScanOutcome::Empty("选区内未识别到文字".into()),
                Err(e) => ScanOutcome::Empty(format!("识别失败: {e}")),
            }
        });
    }

    fn spawn_scan(
        &mut self,
        ctx: &egui::Context,
        job: impl FnOnce() -> ScanOutcome + Send + 'static,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        self.scan_job = Some(rx);
        self.toast(ctx, "识别中…");
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(job());
            repaint.request_repaint();
        });
    }

    /// 每帧轮询后台识别结果。
    fn poll_scan(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.scan_job else { return };
        match rx.try_recv() {
            Ok(ScanOutcome::Ok(title, items)) => {
                self.scan_job = None;
                self.toast = None;
                self.results_panel = Some((title, items));
            }
            Ok(ScanOutcome::Deliver {
                items,
                png_path,
                text_path,
                pos,
                scale,
            }) => {
                self.scan_job = None;
                self.toast = None;
                // 全文先进剪贴板：粘贴到别处一步到位（贴图面板内仍可重抄）
                let text = items.join("\n");
                let _ = export::copy_text_to_clipboard(&text);
                // 单进程交付（R4）：选区原图钉回原位 + --ocr-text 带全文，
                // 识别结果显示在贴图右侧面板（贴图与结果从此同窗，不再有
                // 「结果窗摆位」问题）
                let _ = crate::spawn_pin_file(&png_path, pos, scale, text_path.as_deref());
                // 覆盖层使命完成：关窗（淡出后关闭，与各交付出口同通道）
                self.request_close(ctx);
            }
            Ok(ScanOutcome::Empty(msg)) => {
                self.scan_job = None;
                self.toast(ctx, msg);
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.scan_job = None;
                self.toast(ctx, "识别线程异常退出");
            }
        }
    }

    fn show_results(&mut self, ctx: &egui::Context) {
        /// 结果面板右下角悬浮复制按钮的尺寸（固定，因需先算位置再放控件）
        const FLOAT_BTN: egui::Vec2 = egui::vec2(88.0, 26.0);

        let Some((title, items)) = self.results_panel.clone() else {
            // 面板已撤（识别新结果前的清空、成码转二维码等）：独立窗口随之关闭
            self.result_window = None;
            return;
        };
        // 预览/标注窗的宿主就是裁剪后的截图：内部浮层永远出不了截图框。
        // 改开独立系统窗口（viewport），用户可拖到截图框外任意位置；
        // 后端不支持多 viewport 时 egui 自动降级回内嵌浮层。
        if self.preview {
            let shared = match &self.result_window {
                Some(shared) => {
                    let mut st = shared.lock().unwrap();
                    st.title = title;
                    st.items = items.clone();
                    shared.clone()
                }
                None => {
                    let shared = Arc::new(Mutex::new(ResultWindowState {
                        title,
                        items: items.clone(),
                        closed: false,
                        copied_at: None,
                    }));
                    self.result_window = Some(shared.clone());
                    shared
                }
            };
            if shared.lock().unwrap().closed {
                self.results_panel = None;
                self.result_window = None;
                return;
            }
            let viewport_id = egui::ViewportId(egui::Id::new("result-window"));
            let builder = egui::ViewportBuilder::default()
                .with_title(shared.lock().unwrap().title.clone())
                // Wayland 关掉 libdecor 兜底装饰，用主题化自绘标题栏
                .with_decorations(!lscreen_capture::is_wayland())
                .with_inner_size(egui::vec2(460.0, 340.0))
                .with_min_inner_size(egui::vec2(260.0, 160.0));
            ctx.show_viewport_deferred(viewport_id, builder, move |ui, _class| {
                let mut st = shared.lock().unwrap();
                // 系统 ✕ / Esc → 通知宿主撤面板，viewport 不再被展示即关闭；
                // 同时直接发 Close：延迟 viewport 靠宿主重绘兜底会在宿主空闲时
                // 「点了 ✕ 迟迟不关」，必须当场结束自己
                if ui.input(|i| i.viewport().close_requested())
                    || ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
                {
                    st.closed = true;
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    return;
                }
                // 自绘标题栏（仅 Wayland）：✕ = 关闭结果窗口
                if lscreen_capture::is_wayland() {
                    let title = st.title.clone();
                    if crate::ui::toolbar::window_chrome(ui, "ocr-result", &title) {
                        st.closed = true;
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                        return;
                    }
                }
                // 复制按钮放底部面板：ScrollArea 撑满剩余高度会把跟在后面的
                // 按钮挤出窗口外（用户反馈「复制按钮没了」），面板保留空间
                egui::Panel::bottom(egui::Id::new("result-copy-bar"))
                    .exact_size(44.0)
                    .frame(egui::Frame::NONE)
                    .show(ui, |ui| {
                        let copied = st
                            .copied_at
                            .is_some_and(|t| t.elapsed().as_secs_f32() < 2.0);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.add_space(10.0);
                            if copied {
                                ui.small("已复制");
                            }
                            let label = if st.items.len() > 1 {
                                "复制全部"
                            } else {
                                "复制内容"
                            };
                            if ui.button(label).clicked() {
                                let all = st.items.join("\n");
                                match export::copy_text_to_clipboard(&all) {
                                    Ok(()) => {
                                        st.copied_at = Some(std::time::Instant::now());
                                        ui.ctx().request_repaint_after(
                                            std::time::Duration::from_secs(2),
                                        );
                                    }
                                    Err(e) => {
                                        st.copied_at = None;
                                        ui.small(format!("复制失败: {e}"));
                                    }
                                }
                            }
                        });
                    });
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for (i, content) in st.items.iter().enumerate() {
                            if i > 0 {
                                ui.add_space(8.0);
                            }
                            ui.label(egui::RichText::new(truncate(content, 4000)).monospace());
                        }
                    });
            });
            return;
        }

        let mut open = true;
        // 可拖动 + 可缩放：结果框默认落在选区中央，挡住的正是刚识别的那段原文。
        // 首帧居中用 default_pos + pivot 而非 anchor——anchor 会每帧把位置写回，
        // 拖拽位移当帧即被覆盖（等于拖不动）；constrain 防止拖出屏幕外再抓不回来。
        egui::Window::new(title)
            .collapsible(false)
            .resizable(true)
            .constrain(true)
            .default_pos(ctx.input(|i| i.viewport_rect()).center())
            .pivot(egui::Align2::CENTER_CENTER)
            .default_width(460.0)
            .min_width(260.0)
            .default_height(340.0)
            .open(&mut open)
            .show(ctx, |ui| {
                let multi = items.len() > 1;
                // 撑满窗口而非收缩到内容：高度随用户拉伸走（原先固定 320 上限，
                // 长文本 OCR 结果拉大窗口也看不到更多）
                let scroll = egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for (i, content) in items.iter().enumerate() {
                            // OCR/二维码内容只展示文本，统一复制按钮放在窗口右下角。
                            ui.label(egui::RichText::new(truncate(content, 4000)).monospace());
                            // 末条留出悬浮按钮的高度，避免尾行被按钮压住
                            if i + 1 == items.len() {
                                ui.add_space(FLOAT_BTN.y + 6.0);
                            }
                        }
                    });
                // 复制按钮悬浮在文本区右下角：跟在文本后面时会被长文本推到滚动区
                // 最底部（要滚到底才点得到），钉顶栏又太抢眼。这里按帧取滚动区实际
                // 矩形定位，故窗口拖动/缩放都跟着走；画在滚动内容之后 → 叠在其上，
                // 且同层后绘者优先命中，不会被滚动区的拖拽滚动抢掉点击。
                let anchor = scroll.inner_rect.max - FLOAT_BTN - egui::vec2(8.0, 8.0);
                let label = if multi {
                    "复制全部"
                } else {
                    "复制内容"
                };
                if ui
                    .put(
                        egui::Rect::from_min_size(anchor, FLOAT_BTN),
                        egui::Button::new(label),
                    )
                    .clicked()
                {
                    // 多条结果按换行拼接，直接粘贴即为逐行
                    let all = items.join("\n");
                    match export::copy_text_to_clipboard(&all) {
                        Ok(()) => self.toast(ctx, "已复制"),
                        Err(e) => self.toast(ctx, format!("复制失败: {e}")),
                    }
                }
            });
        if !open {
            self.results_panel = None;
        }
    }

    fn show_toast(&mut self, ctx: &egui::Context) {
        let Some((msg, until)) = &self.toast else {
            return;
        };
        if ctx.input(|i| i.time) > *until {
            self.toast = None;
            return;
        }
        let msg = msg.clone();
        egui::Area::new(egui::Id::new("toast"))
            .anchor(egui::Align2::CENTER_BOTTOM, Vec2::new(0.0, -48.0))
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style())
                    .fill(Color32::from_black_alpha(200))
                    .show(ui, |ui| {
                        ui.colored_label(Color32::WHITE, msg);
                    });
            });
        ctx.request_repaint();
    }

    /// 图床上传确认框（M20）：明确写出目标图床 + 敏感内容提示。截图常含
    /// 隐私，外发第三方必须显式点「上传」；取消/Esc 都丢弃待上传合成图。
    ///
    /// 层级与位置（2026-12-01 真机反馈「点不住，按钮被工具栏压住」）：
    /// 工具栏是 `Area::order(Foreground)`，普通 `Window` 默认 `Middle` 会被
    /// 它盖住，取消/上传点不到。故确认框用 `Tooltip`（> Foreground，跨层
    /// 稳定置顶，`allow_interaction` 真、按钮可点），并锚到屏幕上中部、
    /// 关掉拖动，物理上也远离贴底的工具栏。
    fn show_host_confirm(&mut self, ctx: &egui::Context) {
        let Some((name, _, _, _)) = &self.host_confirm else {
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
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 72.0))
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_min_width(300.0);
                ui.label(format!("将把当前截图上传到 {}", name));
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new("截图可能含敏感内容，请确认后再上传。")
                        .color(ui.visuals().weak_text_color()),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        self.cancel_host_upload();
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
            self.cancel_host_upload();
        }
    }
}

impl eframe::App for SnipApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self.close_requested {
            return;
        }
        // 交付淡出中：整窗透明度渐降，期间不绘不收输入；到时真正关窗。
        // 无原生句柄（set_opacity 不可用）时不会进入淡出，直接关闭
        if let Some(t0) = self.fade {
            let el = t0.elapsed().as_millis() as f32;
            let a = (1.0 - el / 120.0).clamp(0.0, 1.0);
            if let Some(nw) = &self.native {
                let _ = nw.set_opacity(a);
            }
            if a <= 0.0 {
                self.close_requested = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return;
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
            return;
        }
        self.pump_span(&ctx);
        self.handle_keys(&ctx);
        self.poll_scan(&ctx);
        self.poll_upload(&ctx);

        let texture = self.texture(&ctx);
        if self.preview && lscreen_capture::is_wayland() {
            // Wayland 无边框标注窗：自绘标题栏（拖动 + 最小化/最大化/关闭）
            toolbar::window_titlebar(self, ui, &ctx);
        }
        if self.preview {
            canvas::show_scrolled(self, ui, &texture);
        } else {
            canvas::show(self, ui, &texture);
        }

        if matches!(self.stage, Stage::Editing) {
            // Snip：完整标注工具栏。预览窗仅在 Wayland 停靠在窗口底部独占
            // 一行、画布让位，不浮在图上（浮条会遮图片，真机反馈）；X11/
            // Win/mac 的滚动标注窗保持原悬浮行为（窗体可经 WM 缩放宽，
            // 窄于 BAR_W 会折行，固定行高的停靠会裁切）。Record（录屏/滚动
            // 截图框选）：调整阶段的精简条（提示 + 确认/取消），见
            // toolbar::show 的模式分流
            if self.preview && lscreen_capture::is_wayland() {
                toolbar::show_docked(self, ui, &ctx);
            } else {
                toolbar::show(self, &ctx);
            }
        }
        canvas::show_text_editor(self, &ctx);
        self.show_results(&ctx);
        self.show_host_confirm(&ctx);
        self.show_toast(&ctx);
    }
}

/// 后台识别任务的结果。
enum ScanOutcome {
    /// (面板标题, 文本条目)
    Ok(String, Vec<String>),
    /// 覆盖层模式 OCR 成功：改走「贴图 + 面板」单进程交付并关闭覆盖层
    /// （识别结果直接显示在贴图右侧面板，不再开独立结果窗，2026-11-18）。
    /// png_path = 选区裁剪 PNG（贴图进程读）；text_path = 识别全文临时
    /// 文本文件（--ocr-text 交贴图进程，None = 写失败、贴图不带文本）；
    /// pos/scale = 贴图摆放（选区左上角的屏幕逻辑点与缩放比，原图钉回原位）
    Deliver {
        items: Vec<String>,
        png_path: std::path::PathBuf,
        text_path: Option<std::path::PathBuf>,
        pos: (f32, f32),
        scale: f32,
    },
    /// 无结果或失败，toast 提示
    Empty(String),
}

/// 取色输出格式。
#[derive(Clone, Copy)]
pub enum ColorFormat {
    Rgb,
    Hex,
    Cmyk,
}

/// 一个马赛克预览色块：(x, y, 边长, 均值色)。
pub type MosaicCell = (f32, f32, f32, Rgba);
/// 马赛克预览缓存：图元 id → (几何指纹, 色块列表)。指纹见 `canvas::mosaic_key`。
pub type MosaicCache = HashMap<u64, (u64, Vec<MosaicCell>)>;
/// 位图图元纹理缓存 key：Arc 指针
pub type ImageTextureCache = HashMap<usize, TextureHandle>;

/// 拉起独立的贴图进程：stdin 写入 PNG 后即返回（不 wait——
/// 贴图进程独立存活，父进程退出后被 init 收养）。ocr_text 传入时贴图
/// 打开右侧识别结果面板（内容为该文件全文，贴图进程读完自清理）。
pub(crate) fn spawn_pin(
    png: &[u8],
    x: f32,
    y: f32,
    scale: f32,
    ocr_text: Option<&std::path::Path>,
) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = Command::new(exe);
    cmd.args([
        "pin",
        "--pos",
        &format!("{x},{y}"),
        "--scale",
        &scale.to_string(),
    ]);
    if let Some(t) = ocr_text {
        cmd.arg("--ocr-text").arg(t);
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("启动贴图进程失败: {e}"))?;
    // 写完再退出：子进程读 stdin 到 EOF 才建窗，这里阻塞写不会死锁
    // （管道 64KB，子进程在读；PNG 编码在内存中已完成）
    child
        .stdin
        .take()
        .ok_or_else(|| "无法写入贴图进程".to_string())?
        .write_all(png)
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max).collect();
        format!("{cut}…")
    }
}

pub fn egui_color(c: Rgba) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), c.a())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app_with(shot: Screenshot, handoff: Option<(f32, f32, f32)>) -> SnipApp {
        SnipApp::from_init(OverlayInit {
            shot,
            font: None,
            mode: Mode::Snip,
            config: crate::config::Config::default(),
            record_region: None,
            windows: Vec::new(),
            initial_region: None,
            preview: true,
            span_monitors: false,
            pin_handoff: handoff,
        })
    }

    /// 从贴图「编辑」接力的标注窗：「贴图」按钮与 OCR 交付都必须回到原贴图
    /// 位置（2026-11-19 真机反馈「框的位置老跑」——只修 OCR 那条不够）。
    /// 本窗 shot.origin = (0,0)、region 从 (0,0) 起，按选区换算必为 (0,0)
    #[test]
    fn pin_handoff_reuses_original_pin_placement() {
        let shot = Screenshot {
            rgba: vec![0; 2 * 2 * 4],
            width: 2,
            height: 2,
            origin: (0, 0),
            scale: 1.0,
            is_primary: true,
        };
        let app = app_with(shot, Some((420.0, 260.0, 2.0)));
        assert_eq!(app.pin_placement(), ((420.0, 260.0), 2.0));
    }

    /// 非接力场景仍按选区屏幕坐标换算：(显示器原点 + 选区内偏移) / scale
    #[test]
    fn pin_placement_from_selection() {
        let shot = Screenshot {
            rgba: vec![0; 8 * 8 * 4],
            width: 8,
            height: 8,
            origin: (100, 50),
            scale: 2.0,
            is_primary: true,
        };
        let mut app = app_with(shot, None);
        app.region = RectF::from_points(P2::new(20.0, 10.0), P2::new(60.0, 40.0));
        assert_eq!(app.pin_placement(), ((60.0, 30.0), 2.0));
    }
}
