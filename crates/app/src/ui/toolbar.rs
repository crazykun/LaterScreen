//! 工具栏：悬浮在选区下方（放不下则上方）。
//!
//! 按钮全部为 Painter 手绘矢量图标（12px 线稿）+ hover 文案：
//! 不依赖任何字体图标/emoji 覆盖，任何系统上渲染一致；文字仅用于
//! 标号「1」与 OCR「A」两个拉丁字形（egui 内置字体必有）。

use eframe::egui;
use egui::{Color32, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind, Vec2};
use lscreen_core::{ElementKind, Rgba, Tool, P2};

use super::{egui_color, SnipApp, View};
use crate::theme::{ACCENT_FILL, SUCCESS_FILL, SUCCESS_ON_TEXT};

/// 图标按钮边长（逻辑点）
pub(crate) const BTN: f32 = 24.0;
/// 宽屏工具栏的目标宽度，用于位置夹取与单/双行布局判定；实际宽度仍受
/// 窗口可用宽度限制。两种形态的单行需求不同（离屏实测，最坏布局 =
/// 文本工具加已配置上传，见 tests::bar_width_consts_cover_measured_single_row）：
/// 覆盖层模式带尺寸编辑最坏实测 791pt（v0.15.5 加「长截图」按钮后 780
/// < 791.3）；2026-11-30 加「图床」按钮后绝对最坏布局再 +1 枚按钮
/// （BTN 24 + 间距 2 = 26），故 800 + 26 = 826。图床默认关闭时
/// hidden=1，阈值扣回 800，与加图床前完全一致。760 是旧值——v0.13
/// 加入新按钮后 760 < 765，出现「判定单行却放不下」的溢出（用户反馈
/// 「工具栏换行了」的根因之一）。
const BAR_W: f32 = 826.0;
/// 预览标注窗的单行判定阈值：无尺寸编辑一行，控件少一截（实测 662pt，
/// 含图床按钮后 662 + 26 = 688，取 706 留余量）。
const PREVIEW_BAR_W: f32 = 706.0;
/// 标注窗（滚动预览 / `annotate` 子命令 / Wayland 标注窗）的宽度下限 =
/// 预览单行实测需求（662pt）+ show() 的 8pt 可用宽折减 + 余量，取整 720。
/// 低于它工具栏折成两行（v0.13 反馈），窗宽下限由本常量保底（R10）。
pub(crate) const MIN_SINGLE_ROW_WINDOW_W: f32 = 720.0;

/// 根据窗口可用宽度决定工具栏布局行数：宽屏单行放下全部控件；窄屏分两
/// 行——第一行编辑控件自然折行，第二行固定放交付动作（保存/上传/贴图/
/// 识别/生成/退出/复制），再窄也只增加行数，**任何动作都不收进二级菜
/// 单**（2026-09-29 用户反馈：文字菜单与图标工具栏割裂、竖排展开遮挡
/// 操作）。`preview` = 标注窗形态，阈值用 [`PREVIEW_BAR_W`]（无尺寸编辑）；
/// 被配置隐藏的可选按钮按枚数从基准阈值扣掉（每枚 BTN + 间距），避免
/// 「按钮没了却仍判双行」。隐藏枚数见 [`hidden_action_buttons`]。
fn single_row(available_width: f32, preview: bool, hidden: u32) -> bool {
    let base = if preview { PREVIEW_BAR_W } else { BAR_W };
    let need = base - hidden as f32 * (BTN + 2.0);
    available_width >= need
}

/// 相对最坏布局（可选按钮全显示，含图床）被配置隐藏的图标按钮枚数，用于
/// 缩短单行判定阈值。长截图仅覆盖层出现；二维码组（识别+生成）与图床按钮
/// 两种形态都出现。预览形态最坏布局本就不含长截图，故不重复扣减。
pub(crate) fn hidden_action_buttons(app: &SnipApp) -> u32 {
    hidden_button_count(
        app.preview,
        app.config.show_scroll_button,
        app.config.show_qr_buttons,
        app.config.image_host.usable(),
    )
}

/// 纯逻辑版：便于单测钉住各可选按钮在两种形态下的隐藏枚数。
/// `show_host` = 图床按钮当前是否显示（配置开关 + 凭据齐备）。
fn hidden_button_count(preview: bool, show_scroll: bool, show_qr: bool, show_host: bool) -> u32 {
    let mut n = 0;
    if !preview && !show_scroll {
        n += 1;
    }
    if !show_qr {
        n += 2;
    }
    if !show_host {
        n += 1;
    }
    n
}

const TOOLS: &[(Tool, &str)] = &[
    (Tool::Select, "选择：移动/编辑已绘制元素"),
    (Tool::Rect, "矩形：拖拽绘制，Shift 正方形"),
    (Tool::Ellipse, "椭圆：拖拽绘制，Shift 正圆"),
    (Tool::Arrow, "箭头：拖拽绘制"),
    (Tool::Curve, "画笔：自由曲线，Shift 直线"),
    (Tool::Marker, "标号：单击放置自增序号"),
    (Tool::Text, "文本：单击输入文字"),
    (Tool::Mosaic, "马赛克：涂抹打码"),
    (Tool::Eraser, "橡皮：擦除标注恢复原图"),
];

const PALETTE: &[Rgba] = &[
    Rgba([0xe5, 0x39, 0x35, 0xff]), // 红
    Rgba([0xfb, 0x8c, 0x00, 0xff]), // 橙
    Rgba([0xfd, 0xd8, 0x35, 0xff]), // 黄
    Rgba([0x43, 0xa0, 0x47, 0xff]), // 绿
    Rgba([0x1e, 0x88, 0xe5, 0xff]), // 蓝
    Rgba([0x8e, 0x24, 0xaa, 0xff]), // 紫
    Rgba([0x00, 0x00, 0x00, 0xff]), // 黑
    Rgba([0xff, 0xff, 0xff, 0xff]), // 白
];

/// 在截图选区附近显示响应式工具栏。
/// 输入来自当前截图会话与 egui 窗口，工具栏动作直接回写会话并用于保存、复制或退出。
pub fn show(app: &mut SnipApp, ctx: &egui::Context) {
    let screen = ctx.content_rect();
    let available_width = (screen.width() - 8.0).max(140.0);
    let bar_width = BAR_W.min(available_width);
    let view = View {
        origin: screen.min,
        scale: app.shot.width as f32 / screen.width().max(1.0),
    };
    let region_pt = view.rect_pt(app.region);

    // 窄屏分两行，行数还会随折行增加；提前为工具栏预留高度，避免贴屏底被裁。
    // Record（录屏/滚动截图框选）的调整阶段恒为单行精简条，与宽屏同高
    let record_adjust = app.mode == super::Mode::Record;
    let bar_height =
        if record_adjust || single_row(available_width, app.preview, hidden_action_buttons(app)) {
            40.0
        } else if available_width < 320.0 {
            136.0
        } else {
            96.0
        };
    // 预览模式（滚动长截图标注）：工具栏常驻窗口底部居中；
    // 窗口比工具栏窄时靠左钳住，保证第一批按钮可达（右侧溢出可拉宽窗口）
    let (x, y) = if app.preview {
        (
            (screen.center().x - bar_width / 2.0).max(screen.min.x + 4.0),
            (screen.max.y - bar_height - 6.0).max(screen.min.y),
        )
    } else {
        // 默认放选区下方；空间不足放上方；再不足贴屏幕底部
        let y = if region_pt.max.y + bar_height + 12.0 < screen.max.y {
            region_pt.max.y + 8.0
        } else if region_pt.min.y - bar_height - 12.0 > screen.min.y {
            region_pt.min.y - bar_height - 8.0
        } else {
            (screen.max.y - bar_height - 8.0).max(screen.min.y)
        };
        let x = region_pt
            .min
            .x
            .max(screen.min.x + 4.0)
            .min((screen.max.x - bar_width).max(screen.min.x + 4.0));
        (x, y)
    };

    // 标注/预览窗：工具条按**自身内容宽度**在窗口底部居中。anchor 只改定位
    // 不改尺寸——Area 的 content_ui 宽 = 上一帧内容宽（state.rect），单行判定
    // 与 fixed_pos 时完全一致，不会因此换行；约束矩形默认 ctx.content_rect()
    // （本窗口），所以是相对窗口底部居中而非整屏。原来的 fixed_pos 用 BAR_W
    // 估算宽度居中，窗口窄于 BAR_W 时工具条几乎铺满窗口，内容又左对齐，视觉
    // 上贴着左边框（2026-11-19 真机反馈）
    let area = egui::Area::new(egui::Id::new("toolbar")).order(egui::Order::Foreground);
    let area = if app.preview {
        area.anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -6.0))
    } else {
        area.fixed_pos(Pos2::new(x, y))
    };
    area.show(ctx, |ui| {
        egui::Frame::popup(ui.style()).show(ui, |ui| {
            if record_adjust {
                record_bar_contents(app, ui, ctx);
            } else {
                ui.set_max_width(bar_width);
                bar_contents(app, ui, ctx);
            }
        });
    });
}

/// Record（录屏/滚动截图框选）调整阶段的精简条：操作提示 + 取消/确认。
/// 与完整标注工具栏分流——此阶段只做选区几何调整（拖内部移动、拖角/边
/// 改大小），标注动作全部不适用。
fn record_bar_contents(app: &mut SnipApp, ui: &mut egui::Ui, ctx: &egui::Context) {
    // 行高钉成按钮槽位高，且必须在 horizontal 之前设置：它的初始行高在
    // 创建子 Ui 时就已取 interact_size.y，闭包内再改已来不及。不钉时提示
    // Label 先按较小行高居中，BTN(24) 按钮槽位又把行高撑大，文案便偏离
    // 按钮中线（2026-11-19 真机反馈「文案和按钮不在一条线上」）
    ui.spacing_mut().interact_size.y = BTN;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.label(
            egui::RichText::new("拖动移动 · 拖角/边调整 · Enter 确认 · Esc 取消")
                .size(12.0)
                .color(ui.visuals().weak_text_color()),
        );
        ui.separator();
        // 取消：与关闭按钮同款悬停品牌红；不写共享通道直接关窗 = 取消
        let (rect, resp) = ui.allocate_exact_size(Vec2::splat(BTN), Sense::click());
        if resp.hovered() {
            ui.painter()
                .rect_filled(rect, 4.0, ACCENT_FILL.gamma_multiply(0.18));
        }
        let color = if resp.hovered() {
            ACCENT_FILL
        } else {
            ui.style().interact(&resp).fg_stroke.color
        };
        draw_close(ui.painter(), rect.shrink(6.0), color);
        if resp.on_hover_text("取消选区 (Esc)").clicked() {
            app.request_close(ctx);
        }
        // 确认：绿实心对号（复制按钮同款视觉锚点），交付选区给录屏/拼接进程
        let (rect, resp) = ui.allocate_exact_size(Vec2::splat(BTN), Sense::click());
        let fill = if resp.hovered() {
            SUCCESS_FILL.gamma_multiply(0.8)
        } else {
            SUCCESS_FILL
        };
        ui.painter().rect_filled(rect, 4.0, fill);
        draw_check(ui.painter(), rect.shrink(6.0), SUCCESS_ON_TEXT);
        if resp
            .on_hover_text("确认选区，开始录制/滚动 (Enter)")
            .clicked()
        {
            app.deliver_region(ctx);
        }
    });
}

/// Wayland 标注窗自绘标题栏高度（含 1px 底部分隔线）。
pub(crate) const TITLEBAR_H: f32 = 34.0;
/// 标题栏按钮列宽：留出更宽的命中区，避免最小化/最大化/关闭挤在一起。
const TITLEBAR_BTN_W: f32 = 36.0;
/// 预览窗底部停靠工具栏行高（与悬浮条按钮行同高 40）。画布侧同步扣减，
/// 见 canvas::show_scrolled 的 dock_reserve。
/// 停靠条单行高度；宽屏时保持紧凑工具栏。
pub(crate) const DOCKED_SINGLE_H: f32 = 40.0;
/// 停靠条双行最大高度：窄窗口时编辑控件一行、交付动作一行。
pub(crate) const DOCKED_H: f32 = 80.0;

pub(crate) fn docked_height(available_width: f32, hidden: u32) -> f32 {
    // 停靠条只在滚动标注窗（preview 形态）出现，阈值恒取预览版；
    // hidden 必须与 bar_contents 同源，否则画布预留高度与实际行数不一致
    if single_row((available_width - DOCKED_PAD_X).max(0.0), true, hidden) {
        DOCKED_SINGLE_H
    } else {
        DOCKED_H
    }
}
/// 停靠条左缘留白：首个工具图标不贴窗口边。
const DOCKED_PAD_X: f32 = 8.0;

/// Wayland 预览窗底部停靠工具栏：整行贴窗口底部独占，画布让位（show_scrolled
/// 扣减同一常量），不悬浮在图上、永不遮挡内容。仅 Wayland 启用——X11/Win/
/// mac 的滚动标注窗可经 WM 缩放宽（窄于 BAR_W 折行会裁切固定行高），保持原
/// 悬浮行为。视觉与悬浮条同源（panel_fill + 顶部 1px 分隔线），按钮排布
/// 复用 bar_contents。
pub(crate) fn show_docked(app: &mut SnipApp, ui: &mut egui::Ui, ctx: &egui::Context) {
    let dock_h = docked_height(ui.available_width(), hidden_action_buttons(app));
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), dock_h), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 0.0, ui.visuals().panel_fill);
    p.line_segment(
        [rect.left_top(), rect.right_top()],
        Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color),
    );
    // 窄窗口时 bar_contents 会变成两行；直接按当前宽度给足子区域高度，
    // 不等待上一帧测量，避免第二行首帧落到窗口边界外。宽屏单行 24pt，
    // 窄屏预留两行按钮高度 + 间距。
    let row_h = if dock_h == DOCKED_SINGLE_H {
        24.0
    } else {
        DOCKED_H - 16.0
    };
    let vpad = ((dock_h - row_h) / 2.0).max(0.0);
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(Rect::from_min_size(
                rect.left_top() + Vec2::new(DOCKED_PAD_X, vpad),
                Vec2::new(rect.width() - DOCKED_PAD_X, row_h),
            ))
            .layout(egui::Layout::left_to_right(egui::Align::Min)),
    );
    bar_contents(app, &mut child, ctx);
    // child 的实际高度仅用于布局调试，不再把双行结果压回 40pt。
}

/// Wayland 标注窗自绘标题栏：左侧品牌名，整条空白区可拖动（StartDrag 由
/// 合成器接管移动，niri/GNOME 均真机验证），右侧最小化/最大化/关闭三键，
/// 图标统一 10~12px 视觉尺寸。合成器 SSD 标题栏样式不可控（GNOME 画 GTK
/// 风格，与工具栏视觉脱节），自绘才能与 lscreen 主题一致。关闭 = 取消会话，
/// 与工具栏 ✕ 同一动作。
pub(crate) fn window_titlebar(app: &mut SnipApp, ui: &mut egui::Ui, ctx: &egui::Context) {
    let bar = ui
        .allocate_exact_size(Vec2::new(ui.available_width(), TITLEBAR_H), Sense::hover())
        .0;
    ui.painter().rect_filled(bar, 0.0, ui.visuals().panel_fill);
    ui.painter().line_segment(
        [bar.left_bottom(), bar.right_bottom()],
        Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color),
    );

    // 拖动区：按钮列之外的全部宽度
    let drag_rect = Rect::from_min_size(
        bar.left_top(),
        Vec2::new(bar.width() - TITLEBAR_BTN_W * 3.0, TITLEBAR_H),
    );
    let drag = ui.interact(
        drag_rect,
        egui::Id::new("titlebar_drag"),
        Sense::click_and_drag(),
    );
    if drag.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }
    // 品牌标题：左缘留白；文字区域落在拖动区内，点住一样能拖
    ui.painter().text(
        Pos2::new(bar.left() + 12.0, bar.center().y),
        egui::Align2::LEFT_CENTER,
        "LaterScreen",
        egui::TextStyle::Body.resolve(ui.style()),
        ui.visuals().text_color(),
    );
    // 统一入口：内含 mutter 吞 release 导致「交替失效」的补发兜底
    crate::drag::start_drag(ctx, &drag);

    // 按钮列（右缘贴边，无间距）：min / max / close。直接在条矩形上
    // interact，不走布局——后注册者优先命中，天然压住下方拖动区。
    // 字形与悬停几何与 window_chrome 同款（统一视觉盒），全应用标题栏一致
    let hover_fill = |p: &egui::Painter, resp: &egui::Response, fill: Color32| {
        if resp.hovered() {
            p.rect_filled(
                Rect::from_center_size(
                    resp.rect.center(),
                    Vec2::new(TITLEBAR_BTN_W - 4.0, TITLEBAR_H - 8.0),
                ),
                6.0,
                fill,
            );
        }
    };
    let btn = |ui: &mut egui::Ui, i: usize| {
        ui.interact(
            Rect::from_min_size(
                Pos2::new(bar.right() - TITLEBAR_BTN_W * (3.0 - i as f32), bar.top()),
                Vec2::new(TITLEBAR_BTN_W, TITLEBAR_H),
            ),
            egui::Id::new(("titlebar_btn", i)),
            Sense::click(),
        )
    };

    // 最小化：12px 横线，视觉中心略降 2px
    let resp = btn(ui, 0);
    let p = ui.painter().clone();
    hover_fill(&p, &resp, ui.visuals().widgets.hovered.bg_fill);
    let (cx, cy) = (resp.rect.center().x, resp.rect.center().y + 2.0);
    p.line_segment(
        [Pos2::new(cx - 6.0, cy), Pos2::new(cx + 6.0, cy)],
        Stroke::new(1.5, fg(ui, &resp)),
    );
    if resp.on_hover_text("最小化").clicked() {
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
    }

    // 最大化 / 还原：10px 方框
    let resp = btn(ui, 1);
    hover_fill(&p, &resp, ui.visuals().widgets.hovered.bg_fill);
    let maximized = ctx.input(|i| i.viewport().maximized) == Some(true);
    let r = Rect::from_center_size(resp.rect.center(), Vec2::splat(10.0));
    p.rect_stroke(
        r,
        0.0,
        Stroke::new(1.5, fg(ui, &resp)),
        egui::StrokeKind::Inside,
    );
    if maximized {
        p.rect_stroke(
            r.translate(Vec2::new(2.0, -2.0)),
            0.0,
            Stroke::new(1.5, fg(ui, &resp)),
            egui::StrokeKind::Inside,
        );
    }
    if resp
        .on_hover_text(if maximized { "还原" } else { "最大化" })
        .clicked()
    {
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
    }

    // 关闭 = 取消会话：悬停品牌红，与工具栏取消按钮同款视觉
    let resp = btn(ui, 2);
    hover_fill(&p, &resp, ACCENT_FILL.gamma_multiply(0.18));
    let color = if resp.hovered() {
        ACCENT_FILL
    } else {
        fg(ui, &resp)
    };
    draw_close(
        &p,
        Rect::from_center_size(resp.rect.center(), Vec2::splat(10.0)),
        color,
    );
    if resp.on_hover_text("取消并关闭 (Esc)").clicked() {
        app.request_close(ctx);
    }
}

/// 标题栏按钮图标前景色：悬停时提亮，其余取常规交互色。
fn fg(ui: &egui::Ui, resp: &egui::Response) -> Color32 {
    if resp.hovered() {
        ui.visuals().widgets.hovered.fg_stroke.color
    } else {
        ui.style().interact(resp).fg_stroke.color
    }
}

/// 通用自绘窗口标题栏（Wayland 无装饰窗口用）：winit 在 Wayland 走 libdecor
/// 兜底样式，灰底方块按钮与主题脱节、浅色窗口上尤其突兀。这里以主题令牌
/// 自绘（标题左、最小化/最大化/关闭右），拖动走合成器 StartDrag，与标注窗
/// 标题栏同一套视觉。返回 true 表示用户点了关闭——关闭语义由调用方定
/// （设置窗走未保存确认，结果窗口撤面板）。
pub(crate) fn window_chrome(ui: &mut egui::Ui, id_seed: &str, title: &str) -> bool {
    let ctx = ui.ctx().clone();
    let mut close = false;
    egui::Panel::top(egui::Id::new((id_seed, "chrome")))
        .exact_size(TITLEBAR_H)
        .frame(egui::Frame::NONE)
        .show(ui, |ui| {
            let bar = ui.max_rect();
            let p = ui.painter().clone();
            p.rect_filled(bar, 0.0, ui.visuals().panel_fill);
            p.line_segment(
                [bar.left_bottom(), bar.right_bottom()],
                Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color),
            );

            // 拖动区：按钮列之外的全部宽度
            let drag_rect = Rect::from_min_size(
                bar.left_top(),
                Vec2::new((bar.width() - TITLEBAR_BTN_W * 3.0).max(0.0), TITLEBAR_H),
            );
            let drag = ui.interact(
                drag_rect,
                egui::Id::new((id_seed, "chrome-drag")),
                Sense::click_and_drag(),
            );
            if drag.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
            }
            p.text(
                Pos2::new(bar.left() + 12.0, bar.center().y),
                egui::Align2::LEFT_CENTER,
                title,
                egui::TextStyle::Body.resolve(ui.style()),
                ui.visuals().text_color(),
            );
            // 统一入口：内含 mutter 吞 release 的补发兜底
            crate::drag::start_drag(ui.ctx(), &drag);

            // 按钮列（右缘贴边）：min / max / close，后注册优先命中拖动区。
            // 三个字形统一内接 10~12px 视觉盒、悬停高亮为居中圆角块——
            // 不随按钮矩形拉伸，三键才协调
            let hover_fill =
                |p: &egui::Painter, resp: &egui::Response, fill: Color32, _ui: &egui::Ui| {
                    if resp.hovered() {
                        p.rect_filled(
                            Rect::from_center_size(
                                resp.rect.center(),
                                Vec2::new(TITLEBAR_BTN_W - 4.0, TITLEBAR_H - 8.0),
                            ),
                            6.0,
                            fill,
                        );
                    }
                };
            let btn = |ui: &mut egui::Ui, i: usize| {
                ui.interact(
                    Rect::from_min_size(
                        Pos2::new(bar.right() - TITLEBAR_BTN_W * (3.0 - i as f32), bar.top()),
                        Vec2::new(TITLEBAR_BTN_W, TITLEBAR_H),
                    ),
                    egui::Id::new((id_seed, "chrome-btn", i)),
                    Sense::click(),
                )
            };

            // 最小化：12px 横线，视觉中心略降 2px
            let resp = btn(ui, 0);
            hover_fill(&p, &resp, ui.visuals().widgets.hovered.bg_fill, ui);
            let (cx, cy) = (resp.rect.center().x, resp.rect.center().y + 2.0);
            p.line_segment(
                [Pos2::new(cx - 6.0, cy), Pos2::new(cx + 6.0, cy)],
                Stroke::new(1.5, fg(ui, &resp)),
            );
            if resp.on_hover_text("最小化").clicked() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }

            // 最大化 / 还原：10px 方框，与横线/X 同一视觉盒
            let resp = btn(ui, 1);
            hover_fill(&p, &resp, ui.visuals().widgets.hovered.bg_fill, ui);
            let maximized = ctx.input(|i| i.viewport().maximized) == Some(true);
            let r = Rect::from_center_size(resp.rect.center(), Vec2::splat(10.0));
            p.rect_stroke(r, 0.0, Stroke::new(1.5, fg(ui, &resp)), StrokeKind::Inside);
            if maximized {
                p.rect_stroke(
                    r.translate(Vec2::new(2.0, -2.0)),
                    0.0,
                    Stroke::new(1.5, fg(ui, &resp)),
                    StrokeKind::Inside,
                );
            }
            if resp
                .on_hover_text(if maximized { "还原" } else { "最大化" })
                .clicked()
            {
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
            }

            // 关闭：10px X（与方框同盒），悬停品牌红
            let resp = btn(ui, 2);
            hover_fill(&p, &resp, ACCENT_FILL.gamma_multiply(0.18), ui);
            let color = if resp.hovered() {
                ACCENT_FILL
            } else {
                fg(ui, &resp)
            };
            draw_close(
                &p,
                Rect::from_center_size(resp.rect.center(), Vec2::splat(10.0)),
                color,
            );
            if resp.on_hover_text("关闭").clicked() {
                close = true;
            }
        });
    close
}

/// 排列编辑控件与交付动作。宽屏单行；窄屏两行——编辑控件自然折行，
/// 交付动作固定一行（动作全为图标，折行时仍可全部展示）。
fn bar_contents(app: &mut SnipApp, ui: &mut egui::Ui, ctx: &egui::Context) {
    ui.spacing_mut().item_spacing.x = 2.0;
    if single_row(
        ui.available_width(),
        app.preview,
        hidden_action_buttons(app),
    ) {
        ui.horizontal(|ui| {
            editing_controls(app, ui);
            ui.separator();
            delivery_actions(app, ui, ctx);
        });
    } else {
        ui.vertical(|ui| {
            // 窄窗口先让标注控件自然折行，第二行固定放全部交付图标，
            // 再窄的窗口也不会把完成或退出入口挤到屏幕外。
            ui.horizontal_wrapped(|ui| editing_controls(app, ui));
            ui.separator();
            ui.horizontal(|ui| delivery_actions(app, ui, ctx));
        });
    }
}

/// 绘制工具、颜色、粗细和撤销重做等编辑控件。
/// 控件只修改当前截图会话，不执行保存、上传或退出等外部副作用。
fn editing_controls(app: &mut SnipApp, ui: &mut egui::Ui) {
    // 预览模式选区固定整图，尺寸编辑不适用
    if !app.preview {
        size_edit(app, ui);
        ui.separator();
    }

    for (tool, tip) in TOOLS {
        let active = app.tool == *tool;
        let resp = icon_button(ui, active, tip, |p, r, c| draw_tool_icon(*tool, p, r, c));
        if resp.clicked() {
            app.tool = *tool;
            if *tool != Tool::Select {
                app.selected = None;
            }
        }
    }
    ui.separator();

    color_picker(app, ui);
    ui.separator();

    // 文字背景（M13）：仅文本工具显示，只影响之后新建的文字
    if app.tool == Tool::Text {
        let active = app.text_bg;
        let cur = egui_color(app.style.color);
        let resp = icon_button(
            ui,
            active,
            "文字背景：开 = 当前色圆角底 + 自动对比字色（仅对新建文字生效）",
            move |p, r, _c| draw_text_bg_icon(p, r, cur, active),
        );
        if resp.clicked() {
            app.text_bg = !app.text_bg;
        }
        ui.separator();
    }

    // 线宽 / 字号
    ui.spacing_mut().slider_width = 56.0;
    let mut width = app.style.width;
    let slider = ui
        .add(egui::Slider::new(&mut width, 1.0..=12.0).show_value(false))
        .on_hover_text("粗细：线宽与字号");
    if slider.changed() {
        app.style.width = width;
        app.style.font_size = 12.0 + width * 4.0;
        // 拖拽期间每帧都会 changed()，只在手势起点压一次快照，
        // 否则一次拖动几十个快照会把真实历史挤出撤销栈（上限 100）。
        let snapshot = !slider.dragged() || slider.drag_started();
        apply_style_to_selected(app, snapshot);
    }
    ui.separator();

    let can_undo = app.doc.can_undo();
    let can_redo = app.doc.can_redo();
    if action_button(ui, can_undo, "撤销 (Ctrl+Z)", draw_undo) {
        app.selected = None;
        app.doc.undo();
    }
    if action_button(ui, can_redo, "重做 (Ctrl+Y)", draw_redo) {
        app.selected = None;
        app.doc.redo();
    }
}

/// 绘制全部交付与退出动作（全图标，任何窗口宽度都直接展示）。
/// 上传、贴图和识别会触发各自业务流程；生成二维码弹出输入浮层；
/// 保存（下载样式）移到关闭按钮紧前面，让「保存 / 关闭 / 复制」三个
/// 结束会话的动作聚在右端。
fn delivery_actions(app: &mut SnipApp, ui: &mut egui::Ui, ctx: &egui::Context) {
    // 上传（M15）：仅在配置了 [upload].command 时显示；上传中转禁用态防连点
    if app.config.upload_command().is_some() {
        let busy = app.upload_job.is_some();
        let tip = if busy {
            "上传中…"
        } else {
            "上传：保存并交给外部命令，链接自动复制"
        };
        if action_button(ui, !busy, tip, draw_upload) {
            app.upload_and_exit(ctx);
        }
    }
    // 上传到图床（M20→M21）：仅在配置开关打开 + 凭据齐备时显示（usable()）。
    // M21 起点击 = **转贴图**，贴图窗口启动即弹出上传确认框（由贴图界面
    // 发起上传），覆盖层不直接外发。上传中与外部命令上传共用 upload_job
    // 禁用态，避免两条上传链路并发。
    if app.config.image_host.usable() {
        let busy = app.upload_job.is_some();
        let name = app.config.image_host.display_name();
        let tip = if busy {
            "上传中…".to_string()
        } else {
            format!("上传到 {name}：转贴图并弹出确认框，确认后发出")
        };
        if action_button(ui, !busy, &tip, draw_host_upload) {
            app.request_host_upload(ctx);
        }
    }
    if action_button(ui, true, "贴图：把选区钉在屏幕上 (Ctrl+P)", draw_pin) {
        app.pin_and_exit(ctx);
    }
    // 长截图（2026-11-28 用户需求）：当前选区转交滚动截图；配置可关。
    // 预览模式（滚动标注窗）本身就是滚动截图的下游，不再提供
    if !app.preview
        && app.config.show_scroll_button
        && action_button(
            ui,
            true,
            "长截图：把当前选区转给滚动截图 (自动滚动拼接)",
            draw_scroll,
        )
    {
        app.handoff_to_scroll(ctx);
    }
    // 二维码按钮组（识别 + 生成）由 show_qr_buttons 成组控制；OCR 是文字
    // 识别、不属于二维码组，隐藏二维码时仍保留。
    if app.config.show_qr_buttons && action_button(ui, true, "识别选区内的二维码", draw_qr)
    {
        app.scan_qr(ctx);
    }
    if action_button(ui, true, "识别选区内的文字 (OCR)", draw_ocr) {
        app.scan_ocr(ctx);
    }
    if app.config.show_qr_buttons {
        qr_generate_button(app, ui, ctx);
    }

    // 右端收尾一组结束动作：保存（下载样式，交付后退出）、关闭（不交付
    // 直接退出，悬停品牌红提示）、复制（绿色主操作，交付后退出）。三者
    // 挨在一起，与前面的标注/识别动作用一个间隔分组。
    ui.add_space(6.0);

    if action_button(ui, true, "保存为 PNG (Ctrl+S)", draw_save) {
        app.save_and_exit(ctx);
    }
    if close_button(ui) {
        // 关闭只发出窗口退出请求，不保存、不复制，避免与主操作混淆。
        app.request_close(ctx);
    }
    if primary_copy_button(ui) {
        // 主操作会合成当前选区、写入剪贴板并关闭截图窗口。
        app.copy_and_exit(ctx);
    }
}

/// 二维码生成入口：图标按钮 + 弹出文本输入浮层（生成结果插入标注层）。
/// 图标 = 识别二维码 + 右上角「+」，与识别动作在视觉上成对。
fn qr_generate_button(app: &mut SnipApp, ui: &mut egui::Ui, ctx: &egui::Context) {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(BTN), Sense::click());
    let vis = ui.style().interact(&response);
    if response.hovered() {
        ui.painter().rect_filled(rect, 4.0, vis.bg_fill);
    }
    draw_qr_gen(ui.painter(), rect.shrink(6.0), vis.fg_stroke.color);
    let response = response.on_hover_text("生成二维码：输入文本插入标注层（可拖动/四角等比缩放）");
    egui::Popup::menu(&response)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_min_width(230.0);
            let mut buffer = app.qr_input.clone().unwrap_or_default();
            ui.label("二维码内容");
            let edit = egui::TextEdit::singleline(&mut buffer).desired_width(f32::INFINITY);
            let response = ui.add(edit);
            let mut insert =
                response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            app.qr_input = Some(buffer);
            ui.horizontal(|ui| {
                if ui.button("插入").clicked() {
                    insert = true;
                }
                if ui.button("取消").clicked() {
                    app.qr_input = None;
                    ui.close();
                }
            });
            if insert {
                let text = app.qr_input.take().unwrap_or_default();
                let text = text.trim();
                if !text.is_empty() {
                    // 生成二维码位图并写入当前文档，后续仍可移动、缩放和撤销。
                    app.insert_qr(ctx, text);
                }
                ui.close();
            }
        });
}

/// 绘制独立的关闭按钮；返回是否请求退出，不直接修改截图会话。
/// 悬停使用品牌强调色提示这是退出动作；紧贴复制按钮组成最右的出口对，
/// 尺寸与其余图标一致（v0.11.5 曾是 32×32，用户反馈统一为 BTN）。
fn close_button(ui: &mut egui::Ui) -> bool {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(BTN), Sense::click());
    if response.hovered() {
        ui.painter()
            .rect_filled(rect, 4.0, ACCENT_FILL.gamma_multiply(0.18));
    }
    let color = if response.hovered() {
        ACCENT_FILL
    } else {
        ui.style().interact(&response).fg_stroke.color
    };
    draw_close(ui.painter(), rect.shrink(6.0), color);
    response.on_hover_text("退出 (Esc)").clicked()
}

/// 交付/完成动作：绿色实心底 + 白色对号图标——「拿到了，收工」，与其左侧的
/// 一组灰色线性图标（保存/贴图/OCR…）在权重上一眼分层。
///
/// **配色走令牌**（见 [[later-screen-ui-color-tokens]]）：这里的 `SUCCESS_FILL`
/// 是 #2e7d32（Material Green 800），不是调色板里的绿 #43a047——后者配白字只有
/// 3.30:1，不到 AA 的 4.5:1（与品牌红同因，中间调色承载白字都要压深一档）。
/// 达标值由 `theme::success_fill_carries_white_text` 单测锁住。
///
/// **为什么没有文字**：v0.11.5 去掉右侧「复制」二字（与全图标工具栏一致，
/// 语义靠 hover 文案承载）。尺寸与其余图标统一为 BTN：v0.11.5 曾放大到
/// 32×32 补足失去文字的视觉权重，用户反馈反而突兀——绿色实心底本身就是
/// 最强的视觉锚点，不再需要额外放大小怪。
fn primary_copy_button(ui: &mut egui::Ui) -> bool {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(BTN), Sense::click());
    // 悬停压深一档而非提亮：绿色不比品牌色对「提亮->对比度跌破 AA」免疫
    // （同色系 Material Green 900 方向，白字对比度 5.13 → 7.17）。压深幅度
    // 取 0.8：v0.11.5 的 0.92 只暗 8%，实心块小到 hover 无感（用户反馈），
    // 20% 的明度差才与关闭按钮的强调色悬停一个量级
    let fill = if response.hovered() {
        SUCCESS_FILL.gamma_multiply(0.8)
    } else {
        SUCCESS_FILL
    };
    ui.painter().rect_filled(rect, 4.0, fill);
    draw_check(ui.painter(), rect.shrink(6.0), SUCCESS_ON_TEXT);
    response
        .on_hover_text("复制到剪贴板并退出 (双击画布 / Ctrl+C / Enter)")
        .clicked()
}

/// 选区尺寸编辑：宽 × 高，可拖可双击输入。
/// 原先悬浮在选区左上角，会盖住选区内容，故并入工具栏最左侧。
///
/// 编辑期间（输入框聚焦或拖拽中）数值只进暂存 `size_edit_buf`，
/// 失焦/松手才一次性应用——键入 "1920" 逐字符生效会让选区先跳到
/// 1、19、192 各闪一帧。
fn size_edit(app: &mut SnipApp, ui: &mut egui::Ui) {
    let (sw, sh) = (app.shot.width as f32, app.shot.height as f32);
    let (mut w, mut h) = app
        .size_edit_buf
        .unwrap_or_else(|| (app.region.width().round(), app.region.height().round()));

    let mut editing = false;
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        // 与图标按钮（BTN）同高：压小内边距，抬高交互高度，字号用正文而非 Small
        ui.spacing_mut().interact_size.y = BTN;
        ui.spacing_mut().button_padding = Vec2::new(5.0, 2.0);
        ui.style_mut().drag_value_text_style = egui::TextStyle::Body;
        let rw = ui
            .add(
                egui::DragValue::new(&mut w)
                    .speed(1.0)
                    .range(1.0..=sw as f64),
            )
            .on_hover_text("宽（像素）：拖动或双击输入，离开生效");
        ui.label("×");
        let rh = ui
            .add(
                egui::DragValue::new(&mut h)
                    .speed(1.0)
                    .range(1.0..=sh as f64),
            )
            .on_hover_text("高（像素）：拖动或双击输入，离开生效");
        editing = rw.has_focus() || rh.has_focus() || rw.dragged() || rh.dragged();
    });

    if editing {
        app.size_edit_buf = Some((w, h));
    } else if let Some((w, h)) = app.size_edit_buf.take() {
        app.set_region_size(w, h);
    }
}

/// 当前色按钮 + 弹出调色板：取代常驻 8 个色块。
fn color_picker(app: &mut SnipApp, ui: &mut egui::Ui) {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(BTN), Sense::click());
    let painter = ui.painter();
    let swatch = rect.shrink(5.0);
    painter.rect_filled(swatch, 3.0, egui_color(app.style.color));
    painter.rect_stroke(
        swatch,
        3.0,
        Stroke::new(1.0, ui.visuals().widgets.inactive.fg_stroke.color),
        StrokeKind::Outside,
    );
    let resp = resp.on_hover_text("颜色");

    // CloseOnClickOutside：内嵌的自定义取色器要能连续交互，
    // 预设色块点击后用 ui.close() 显式收起
    egui::Popup::menu(&resp)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_max_width(220.0);
            // 取色器的色域方块/滑条宽度取自 slider_width（默认 100），
            // 不加宽会缩在弹层左半边，右侧留一大片空白
            ui.spacing_mut().slider_width = 205.0;
            ui.horizontal_wrapped(|ui| {
                for c in PALETTE {
                    let (rect, resp) =
                        ui.allocate_exact_size(Vec2::splat(BTN - 4.0), Sense::click());
                    let painter = ui.painter();
                    painter.rect_filled(rect.shrink(1.0), 3.0, egui_color(*c));
                    if app.style.color == *c {
                        painter.rect_stroke(
                            rect,
                            3.0,
                            Stroke::new(2.0, Color32::from_rgb(0x21, 0x96, 0xf3)),
                            StrokeKind::Outside,
                        );
                    } else {
                        painter.rect_stroke(
                            rect.shrink(1.0),
                            3.0,
                            Stroke::new(1.0, Color32::from_gray(120)),
                            StrokeKind::Inside,
                        );
                    }
                    if resp.clicked() {
                        app.style.color = *c;
                        apply_style_to_selected(app, true);
                        ui.close();
                    }
                }
            });
            ui.separator();
            // 内联完整取色器：不用 color_edit_button 的嵌套 popup——
            // 嵌套弹层会被外层 popup 的关闭逻辑连坐，点开即塌
            let mut c32 = egui_color(app.style.color);
            if egui::color_picker::color_picker_color32(
                ui,
                &mut c32,
                egui::color_picker::Alpha::Opaque,
            ) {
                app.style.color = Rgba([c32.r(), c32.g(), c32.b(), 0xff]);
                // 取色器拖动每帧触发变更，按时间窗节流快照：
                // 间隔 >0.6s 视为新一次调整，压一次撤销快照
                let now = ui.input(|i| i.time);
                let snapshot = now - app.color_drag_at > 0.6;
                app.color_drag_at = now;
                apply_style_to_selected(app, snapshot);
            }
        });
}

/// 可选中的图标按钮（工具）。
/// pub(crate)：贴图窗口（pin.rs）复用做置顶开关的选中态样式。
pub(crate) fn icon_button(
    ui: &mut egui::Ui,
    active: bool,
    tip: &str,
    draw: impl FnOnce(&egui::Painter, Rect, Color32),
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(BTN), Sense::click());
    let vis = ui.style().interact_selectable(&resp, active);
    // 槽位底色常驻分层：静置淡底 / 悬停亮底 / 选中强调底——整排读作同规格
    // 方块，不再「哪个按钮被悬停哪个就鼓一块」（用户反馈高低不一 2026-11-18）
    let bg = if active {
        vis.bg_fill
    } else if resp.hovered() {
        vis.weak_bg_fill
    } else {
        ui.style().visuals.extreme_bg_color
    };
    ui.painter().rect_filled(rect, 4.0, bg);
    draw(ui.painter(), rect.shrink(6.0), vis.fg_stroke.color);
    resp.on_hover_text(tip)
}

/// 动作图标按钮（可禁用），返回是否被点击。
/// pub(crate)：贴图窗口（pin.rs）复用同一套按钮与图标，风格一致。
pub(crate) fn action_button(
    ui: &mut egui::Ui,
    enabled: bool,
    tip: &str,
    draw: impl FnOnce(&egui::Painter, Rect, Color32),
) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(BTN), Sense::click());
    let vis = if enabled {
        ui.style().interact(&resp)
    } else {
        &ui.style().visuals.widgets.noninteractive
    };
    // 槽位底色常驻分层（同 icon_button 注释）：禁用态用最淡底
    let bg = if !enabled {
        ui.style().visuals.widgets.noninteractive.bg_fill
    } else if resp.hovered() {
        vis.weak_bg_fill
    } else {
        ui.style().visuals.extreme_bg_color
    };
    ui.painter().rect_filled(rect, 4.0, bg);
    let color = if enabled {
        vis.fg_stroke.color
    } else {
        ui.visuals().weak_text_color()
    };
    draw(ui.painter(), rect.shrink(6.0), color);
    let resp = resp.on_hover_text(tip);
    enabled && resp.clicked()
}

fn draw_tool_icon(tool: Tool, p: &egui::Painter, r: Rect, c: Color32) {
    match tool {
        Tool::Select => draw_cursor(p, r, c),
        Tool::Rect => {
            p.rect_stroke(r.shrink(0.5), 1.0, Stroke::new(1.4, c), StrokeKind::Inside);
        }
        Tool::Ellipse => {
            p.circle_stroke(r.center(), r.width() * 0.48, Stroke::new(1.4, c));
        }
        Tool::Arrow => {
            p.arrow(
                r.left_bottom(),
                r.right_top() - r.left_bottom(),
                Stroke::new(1.4, c),
            );
        }
        Tool::Curve => {
            let w = r.width();
            let pts = vec![
                r.left_bottom(),
                Pos2::new(r.min.x + w * 0.35, r.min.y + w * 0.25),
                Pos2::new(r.min.x + w * 0.65, r.min.y + w * 0.75),
                r.right_top(),
            ];
            p.add(Shape::line(pts, Stroke::new(1.4, c)));
        }
        Tool::Marker => {
            p.circle_stroke(r.center(), r.width() * 0.48, Stroke::new(1.2, c));
            // 数字基线校准（与画布标号/缩放百分比同源）：egui 整行居中
            // 含下伸部，"1" 会偏高——基线放到「圆心 + cap/2」（cap 由
            // 同一字体文件实测，进程级缓存）
            let font_id = egui::FontId::proportional(r.height() * 0.75);
            let galley = p.layout_no_wrap("1".into(), font_id, c);
            let baseline_in_row = galley
                .rows
                .first()
                .and_then(|r| r.glyphs.first().map(|g| g.pos.y))
                .unwrap_or_else(|| galley.size().y * 0.5);
            let baseline = r.center().y + crate::ui::cap_ratio() * r.height() * 0.75 * 0.5;
            p.galley(
                egui::Pos2::new(
                    r.center().x - galley.size().x * 0.5,
                    baseline - baseline_in_row,
                ),
                galley,
                c,
            );
        }
        Tool::Text => {
            let s = Stroke::new(1.4, c);
            p.line_segment([r.left_top(), r.right_top()], s);
            p.line_segment([r.center_top(), r.center_bottom()], s);
        }
        Tool::Mosaic => {
            let cell = r.width() / 3.0;
            for gy in 0..3 {
                for gx in 0..3 {
                    if (gx + gy) % 2 == 0 {
                        let min = Pos2::new(r.min.x + gx as f32 * cell, r.min.y + gy as f32 * cell);
                        p.rect_filled(Rect::from_min_size(min, Vec2::splat(cell)), 0.0, c);
                    }
                }
            }
        }
        Tool::Eraser => {
            // 正立排刷：上柄 + 中箍 + 刷毛竖线（斜置版本会被误读成箭头）
            let w = r.width();
            let o = r.min;
            p.rect_filled(
                Rect::from_min_max(
                    o + Vec2::new(w * 0.38, 0.0),
                    o + Vec2::new(w * 0.62, w * 0.28),
                ),
                0.5,
                c,
            );
            p.rect_filled(
                Rect::from_min_max(
                    o + Vec2::new(w * 0.10, w * 0.30),
                    o + Vec2::new(w * 0.90, w * 0.56),
                ),
                0.5,
                c,
            );
            let s = Stroke::new(1.3, c);
            for i in 0..4 {
                let x = o.x + w * (0.18 + i as f32 * 0.213);
                p.line_segment(
                    [Pos2::new(x, o.y + w * 0.62), Pos2::new(x, o.y + w * 1.0)],
                    s,
                );
            }
        }
        Tool::Line => {
            p.line_segment([r.left_bottom(), r.right_top()], Stroke::new(1.4, c));
        }
    }
}

/// 鼠标指针箭头（选择工具）。
fn draw_cursor(p: &egui::Painter, r: Rect, c: Color32) {
    let w = r.width();
    let o = r.min;
    let pts = vec![
        o + Vec2::new(w * 0.15, 0.0),
        o + Vec2::new(w * 0.15, w * 0.85),
        o + Vec2::new(w * 0.38, w * 0.63),
        o + Vec2::new(w * 0.55, w * 1.0),
        o + Vec2::new(w * 0.70, w * 0.92),
        o + Vec2::new(w * 0.53, w * 0.56),
        o + Vec2::new(w * 0.85, w * 0.53),
    ];
    p.add(Shape::closed_line(pts, Stroke::new(1.2, c)));
}

fn draw_undo(p: &egui::Painter, r: Rect, c: Color32) {
    let s = Stroke::new(1.4, c);
    let w = r.width();
    // 底部弧线简化为折线 + 左向箭头
    p.line_segment(
        [
            Pos2::new(r.min.x, r.min.y + w * 0.35),
            Pos2::new(r.max.x - w * 0.2, r.min.y + w * 0.35),
        ],
        s,
    );
    p.line_segment(
        [
            Pos2::new(r.max.x - w * 0.2, r.min.y + w * 0.35),
            Pos2::new(r.max.x - w * 0.2, r.max.y - w * 0.1),
        ],
        s,
    );
    // 箭头头部（指向左）
    let tip = Pos2::new(r.min.x, r.min.y + w * 0.35);
    p.line_segment([tip, tip + Vec2::new(w * 0.28, -w * 0.25)], s);
    p.line_segment([tip, tip + Vec2::new(w * 0.28, w * 0.25)], s);
}

fn draw_redo(p: &egui::Painter, r: Rect, c: Color32) {
    let s = Stroke::new(1.4, c);
    let w = r.width();
    p.line_segment(
        [
            Pos2::new(r.max.x, r.min.y + w * 0.35),
            Pos2::new(r.min.x + w * 0.2, r.min.y + w * 0.35),
        ],
        s,
    );
    p.line_segment(
        [
            Pos2::new(r.min.x + w * 0.2, r.min.y + w * 0.35),
            Pos2::new(r.min.x + w * 0.2, r.max.y - w * 0.1),
        ],
        s,
    );
    let tip = Pos2::new(r.max.x, r.min.y + w * 0.35);
    p.line_segment([tip, tip + Vec2::new(-w * 0.28, -w * 0.25)], s);
    p.line_segment([tip, tip + Vec2::new(-w * 0.28, w * 0.25)], s);
}

/// 保存图标：下载样式——向下箭头 + 底部横线（比软盘更直白，主流画法）。
pub(crate) fn draw_save(p: &egui::Painter, r: Rect, c: Color32) {
    let s = Stroke::new(1.5, c);
    let w = r.width();
    let cx = r.center().x;
    // 竖干 + 两翼箭头
    p.line_segment(
        [
            Pos2::new(cx, r.min.y + w * 0.10),
            Pos2::new(cx, r.min.y + w * 0.58),
        ],
        s,
    );
    for dx in [-w * 0.22, w * 0.22] {
        p.line_segment(
            [
                Pos2::new(cx + dx, r.min.y + w * 0.36),
                Pos2::new(cx, r.min.y + w * 0.58),
            ],
            s,
        );
    }
    // 底部托盘横线
    p.line_segment(
        [
            Pos2::new(r.min.x + w * 0.10, r.min.y + w * 0.88),
            Pos2::new(r.min.x + w * 0.90, r.min.y + w * 0.88),
        ],
        s,
    );
}

/// 对号图标：颜色跟随调用方（`c`）——贴图条把它画在弹层底色上（普通前景
/// 色），截图覆盖层的主复制按钮把它画在交付绿实心底上（传 `SUCCESS_ON_TEXT`
/// 白；v0.11.5 起底是绿不是强调色，白勾 5.13:1）。此前绿色对号画在强调色底
/// 上只有 1.79:1（v0.11.4 修复），两者在色弱下也不可辨。
pub(crate) fn draw_check(p: &egui::Painter, r: Rect, c: Color32) {
    // 与其他线稿图标同视觉重量，且与 draw_close 等大（用户反馈两者不一致
    // 2026-11-18）：墨水盒 y 跨 0.10..0.90、x 跨 0.08..0.92，描边 1.5
    let s = Stroke::new(1.5, c);
    let (w, h) = (r.width(), r.height());
    p.add(Shape::line(
        vec![
            Pos2::new(r.min.x + w * 0.08, r.min.y + h * 0.52),
            Pos2::new(r.min.x + w * 0.42, r.max.y - h * 0.10),
            Pos2::new(r.max.x - w * 0.08, r.min.y + h * 0.10),
        ],
        s,
    ));
}

/// 图钉（地图钉样式）：圆头 + 两侧汇聚线到针尖。
pub(crate) fn draw_pin(p: &egui::Painter, r: Rect, c: Color32) {
    let s = Stroke::new(1.4, c);
    let w = r.width();
    let head = Pos2::new(r.center().x, r.min.y + w * 0.36);
    let rad = w * 0.32;
    p.circle_stroke(head, rad, s);
    let tip = Pos2::new(r.center().x, r.max.y);
    p.line_segment([Pos2::new(head.x - rad, head.y + rad * 0.45), tip], s);
    p.line_segment([Pos2::new(head.x + rad, head.y + rad * 0.45), tip], s);
}

/// 上传到图床（M20）：下载/保存图标绕中心旋转 180°——下行箭头变上行、
/// 底部托盘线变顶部横线，与 `draw_save` 严格对仗（用户指定「下载按钮
/// 旋转 180°」）。`r` 为正方形画布，`y(t)` 把 `draw_save` 的
/// `r.min.y + w*t` 镜像成 `r.max.y - w*t`。
pub(crate) fn draw_host_upload(p: &egui::Painter, r: Rect, c: Color32) {
    let s = Stroke::new(1.5, c);
    let w = r.width();
    let cx = r.center().x;
    let y = |t: f32| r.max.y - w * t;
    // 竖干（原 0.10..0.58 镜像后箭头尖端朝上）
    p.line_segment([Pos2::new(cx, y(0.10)), Pos2::new(cx, y(0.58))], s);
    for dx in [-w * 0.22, w * 0.22] {
        p.line_segment([Pos2::new(cx + dx, y(0.36)), Pos2::new(cx, y(0.58))], s);
    }
    // 顶部托盘横线（原底部 0.88 镜像到 0.12）
    p.line_segment(
        [
            Pos2::new(r.min.x + w * 0.10, y(0.88)),
            Pos2::new(r.min.x + w * 0.90, y(0.88)),
        ],
        s,
    );
}

/// 上传（M15）：云朵 + 上行箭头——「发出去」语义，与保存（下行入托盘）对仗。
/// 云底用三段折线拼碗形，避免圆弧 API 的跨版本差异。
pub(crate) fn draw_upload(p: &egui::Painter, r: Rect, c: Color32) {
    let s = Stroke::new(1.4, c);
    let w = r.width();
    let cx = r.center().x;
    // 上行箭头：竖干 + 两翼
    p.line_segment(
        [
            Pos2::new(cx, r.min.y + w * 0.16),
            Pos2::new(cx, r.min.y + w * 0.52),
        ],
        s,
    );
    for dx in [-w * 0.2, w * 0.2] {
        p.line_segment(
            [
                Pos2::new(cx + dx, r.min.y + w * 0.34),
                Pos2::new(cx, r.min.y + w * 0.52),
            ],
            s,
        );
    }
    // 云碗：左沿—左肩—中凹—右肩—右沿，五点折线。肩部起伏给足，
    // 缩到 16px 也保得住「云」的轮廓而不是一条平线
    let bowl = [
        Pos2::new(r.min.x + w * 0.08, r.min.y + w * 0.76),
        Pos2::new(r.min.x + w * 0.22, r.min.y + w * 0.58),
        Pos2::new(r.min.x + w * 0.44, r.min.y + w * 0.70),
        Pos2::new(r.min.x + w * 0.66, r.min.y + w * 0.54),
        Pos2::new(r.max.x - w * 0.08, r.min.y + w * 0.76),
    ];
    p.add(Shape::line(bowl.to_vec(), s));
}

fn draw_qr(p: &egui::Painter, r: Rect, c: Color32) {
    let w = r.width();
    let sq = w * 0.4;
    let corner = |min: Pos2| {
        p.rect_stroke(
            Rect::from_min_size(min, Vec2::splat(sq)),
            0.0,
            Stroke::new(1.2, c),
            StrokeKind::Inside,
        );
    };
    corner(r.min);
    corner(Pos2::new(r.max.x - sq, r.min.y));
    corner(Pos2::new(r.min.x, r.max.y - sq));
    p.rect_filled(
        Rect::from_min_size(r.max - Vec2::splat(sq * 0.9), Vec2::splat(sq * 0.6)),
        0.0,
        c,
    );
}

/// 生成二维码图标（M13）：识别图标 + 右上角「+」——生成语义与识别区分。
fn draw_qr_gen(p: &egui::Painter, r: Rect, c: Color32) {
    draw_qr(p, r, c);
    let (cx, cy) = (r.max.x, r.min.y);
    let s = 2.5;
    let plus = Stroke::new(1.2, c);
    p.line_segment([Pos2::new(cx - s, cy), Pos2::new(cx + s, cy)], plus);
    p.line_segment([Pos2::new(cx, cy - s), Pos2::new(cx, cy + s)], plus);
}

/// 长截图（转滚动截图）图标：竖长页面 + 横向一屏的「十字形空心外轮廓」
/// ——两矩形求并集，内部不画交叠线，一屏接一屏拼成长图（2026-11-30 用户
/// 手绘稿 + 「弄个空心的」）。按像素对齐相邻图标：描边 1.4（与贴图/撤销
/// 同档）、墨水覆盖率 ~38%（保存 22% / 二维码 41% 区间）、外轮廓撑到
/// 画布 99×96%。此前两框各自描边会挤出「回」字墨块（覆盖率 51%），
/// 放大反而更糊，故改为单一闭合轮廓。
pub(crate) fn draw_scroll(p: &egui::Painter, r: Rect, c: Color32) {
    let w = r.width();
    let h = r.height();
    let cx = r.center().x;

    // 竖长页面宽 0.50w、上下撑到 0.07..0.93h；横向一屏宽 0.90w、
    // 高 0.26h，中心偏上 0.44h。两者并集 = 12 顶点的十字闭合轮廓。
    let xl = cx - w * 0.25;
    let xr = cx + w * 0.25;
    let xl_band = cx - w * 0.45;
    let xr_band = cx + w * 0.45;
    let top = r.min.y + h * 0.07;
    let bottom = r.min.y + h * 0.93;
    let band_top = r.min.y + h * (0.44 - 0.13);
    let band_bottom = r.min.y + h * (0.44 + 0.13);

    let pts = vec![
        Pos2::new(xl, top),
        Pos2::new(xr, top),
        Pos2::new(xr, band_top),
        Pos2::new(xr_band, band_top),
        Pos2::new(xr_band, band_bottom),
        Pos2::new(xr, band_bottom),
        Pos2::new(xr, bottom),
        Pos2::new(xl, bottom),
        Pos2::new(xl, band_bottom),
        Pos2::new(xl_band, band_bottom),
        Pos2::new(xl_band, band_top),
        Pos2::new(xl, band_top),
    ];
    p.add(Shape::closed_line(pts, Stroke::new(1.4, c)));
}

pub(crate) fn draw_ocr(p: &egui::Painter, r: Rect, c: Color32) {
    // 字号收小 + 光学下移：原 0.9 倍高锚在 0.38h，A 的墨水顶出按钮框
    // （用户反馈「顶着上面、显大」2026-11-18）；下划线保持在底部
    p.text(
        Pos2::new(r.center().x, r.center().y + r.height() * 0.06),
        egui::Align2::CENTER_CENTER,
        "A",
        egui::FontId::proportional(r.height() * 0.72),
        c,
    );
    p.line_segment(
        [
            Pos2::new(r.min.x, r.max.y - 1.0),
            Pos2::new(r.max.x, r.max.y - 1.0),
        ],
        Stroke::new(1.3, c),
    );
}

/// 文字背景图标（M13）：开 = 当前色填充块 + 对比色 A；关 = 空心块。
/// 预览语义与真实渲染一致（底色块上自动对比字色）。
fn draw_text_bg_icon(p: &egui::Painter, r: Rect, fill: Color32, active: bool) {
    if active {
        p.rect_filled(r, 2.0, fill);
    } else {
        p.rect_stroke(r, 2.0, Stroke::new(1.2, fill), StrokeKind::Inside);
    }
    let glyph = if active {
        let luma = 0.299 * fill.r() as f32 + 0.587 * fill.g() as f32 + 0.114 * fill.b() as f32;
        if luma < 128.0 {
            Color32::WHITE
        } else {
            Color32::from_rgb(0x11, 0x11, 0x11)
        }
    } else {
        fill
    };
    p.text(
        r.center(),
        egui::Align2::CENTER_CENTER,
        "A",
        egui::FontId::proportional(r.height() * 0.75),
        glyph,
    );
}

pub(crate) fn draw_close(p: &egui::Painter, r: Rect, c: Color32) {
    let s = Stroke::new(1.5, c);
    let r = r.shrink(1.0);
    p.line_segment([r.left_top(), r.right_bottom()], s);
    p.line_segment([r.right_top(), r.left_bottom()], s);
}

// ---- 设置面板导航图标：与工具栏同一套线稿约定（比例坐标，任意尺寸可画） ----

/// 通用：两条滑轨各带一颗滑块。
pub(crate) fn draw_sliders(p: &egui::Painter, r: Rect, c: Color32) {
    let stroke = Stroke::new(1.4, c);
    for (i, y_ratio) in [0.3f32, 0.7].into_iter().enumerate() {
        let y = r.min.y + r.height() * y_ratio;
        p.line_segment([Pos2::new(r.min.x, y), Pos2::new(r.max.x, y)], stroke);
        let kx = if i == 0 {
            r.min.x + r.width() * 0.62
        } else {
            r.min.x + r.width() * 0.3
        };
        p.circle_filled(Pos2::new(kx, y), r.width() * 0.14, c);
    }
}

/// 截图：取景框（四角括号 + 中心对焦点）。
pub(crate) fn draw_viewfinder(p: &egui::Painter, r: Rect, c: Color32) {
    let stroke = Stroke::new(1.4, c);
    let len = r.width() * 0.32;
    let corners = [
        (
            r.min,
            Pos2::new(r.min.x + len, r.min.y),
            Pos2::new(r.min.x, r.min.y + len),
        ),
        (
            Pos2::new(r.max.x, r.min.y),
            Pos2::new(r.max.x - len, r.min.y),
            Pos2::new(r.max.x, r.min.y + len),
        ),
        (
            Pos2::new(r.min.x, r.max.y),
            Pos2::new(r.min.x, r.max.y - len),
            Pos2::new(r.min.x + len, r.max.y),
        ),
        (
            r.max,
            Pos2::new(r.max.x - len, r.max.y),
            Pos2::new(r.max.x, r.max.y - len),
        ),
    ];
    for (corner, h, v) in corners {
        p.line_segment([corner, h], stroke);
        p.line_segment([corner, v], stroke);
    }
    p.circle_filled(r.center(), r.width() * 0.09, c);
}

/// 录屏：机身 + 右侧镜头楔形。
pub(crate) fn draw_video(p: &egui::Painter, r: Rect, c: Color32) {
    let stroke = Stroke::new(1.4, c);
    let body = Rect::from_min_size(
        Pos2::new(r.min.x, r.min.y + r.height() * 0.22),
        Vec2::new(r.width() * 0.6, r.height() * 0.56),
    );
    p.rect_stroke(body, 2.0, stroke, StrokeKind::Inside);
    let (cy, spread) = (r.center().y, r.height() * 0.16);
    let tip = Pos2::new(r.max.x, cy);
    p.line_segment([Pos2::new(body.max.x, cy - spread), tip], stroke);
    p.line_segment([tip, Pos2::new(body.max.x, cy + spread)], stroke);
}

/// 热键：键盘（按键点 + 空格条）。
pub(crate) fn draw_keyboard(p: &egui::Painter, r: Rect, c: Color32) {
    let stroke = Stroke::new(1.3, c);
    let body = Rect::from_min_size(
        Pos2::new(r.min.x, r.min.y + r.height() * 0.18),
        Vec2::new(r.width(), r.height() * 0.64),
    );
    p.rect_stroke(body, 2.0, stroke, StrokeKind::Inside);
    let key_y = body.min.y + body.height() * 0.32;
    for i in 0..3u32 {
        let kx = body.min.x + body.width() * (0.22 + 0.28 * i as f32);
        p.line_segment(
            [Pos2::new(kx - 1.2, key_y), Pos2::new(kx + 1.2, key_y)],
            stroke,
        );
    }
    let bar_y = body.max.y - body.height() * 0.3;
    p.line_segment(
        [
            Pos2::new(body.min.x + body.width() * 0.25, bar_y),
            Pos2::new(body.max.x - body.width() * 0.25, bar_y),
        ],
        stroke,
    );
}

/// 关于：信息圈（i）。
pub(crate) fn draw_info(p: &egui::Painter, r: Rect, c: Color32) {
    let stroke = Stroke::new(1.4, c);
    p.circle_stroke(r.center(), r.width() * 0.5 - 0.7, stroke);
    let cx = r.center().x;
    p.circle_filled(
        Pos2::new(cx, r.min.y + r.height() * 0.32),
        r.width() * 0.07,
        c,
    );
    p.line_segment(
        [
            Pos2::new(cx, r.min.y + r.height() * 0.48),
            Pos2::new(cx, r.max.y - r.height() * 0.26),
        ],
        Stroke::new(1.6, c),
    );
}

/// 修改样式时同步应用到当前选中的图元。
///
/// `snapshot=false` 用于连续手势（滑杆拖动）的中间帧：只改数据不压撤销快照。
fn apply_style_to_selected(app: &mut SnipApp, snapshot: bool) {
    let Some(id) = app.selected else { return };
    if snapshot {
        app.doc.begin_change();
    }
    let style = app.style;
    // font_size 随粗细变化，文本的包围盒必须跟着重测，
    // 否则命中检测与选中框停留在旧字号上。
    let resized = match app.doc.get(id).map(|e| &e.kind) {
        Some(ElementKind::Text { content, .. }) if !content.is_empty() => {
            let (w, h) = app.renderer.measure_text(content, style.font_size);
            Some(P2::new(w.max(10.0), h.max(style.font_size)))
        }
        _ => None,
    };
    if let Some(e) = app.doc.get_mut(id) {
        e.style = style;
        if let (ElementKind::Text { size, .. }, Some(new_size)) = (&mut e.kind, resized) {
            *size = new_size;
        }
    }
    app.mosaic_cache.remove(&id);
}

#[cfg(test)]
mod tests {
    use super::single_row;
    use super::*;
    use crate::ui::{Mode, OverlayInit};

    /// 单行判定阈值必须高出实测需求的余量：阈值本身就要容得下单行（再留
    /// 一点呼吸空间），字体回退/取整的细微差异也兜住。
    const MEASURE_SLACK: f32 = 4.0;

    /// 宽屏单行、窄屏两行折行；任何宽度下都没有动作被收进二级菜单
    /// （布局函数已是「全图标常驻」，这里锁住行数切换阈值不被误改）。
    /// 两种形态阈值不同：预览窗无尺寸编辑，620pt 在覆盖层是两行、在
    /// 预览窗仍是单行。
    #[test]
    fn row_layout_switches_at_bar_width() {
        // 基准 BAR_W=826（覆盖层全按钮，含图床）、PREVIEW_BAR_W=706
        // （预览全按钮）；每隐藏一枚按钮从阈值扣 26（BTN 24 + 间距 2）。
        // hidden=0 = 所有可选按钮全显示（含图床开启）
        assert!(single_row(1200.0, false, 0), "宽屏应单行");
        assert!(!single_row(620.0, false, 0), "中窄窗口应折行两行");
        assert!(!single_row(260.0, false, 0), "极窄窗口应折行两行");
        assert!(single_row(720.0, true, 0), "预览窗 720pt 应单行");
        assert!(!single_row(620.0, true, 0), "预览窗 620pt 应折行两行");
        // hidden=1（默认：图床关）→ 826−26=800：790 双行、810 单行，
        // 与加图床功能前的阈值完全一致
        assert!(!single_row(790.0, false, 1), "默认配置 790pt 应双行");
        assert!(single_row(810.0, false, 1), "默认配置 810pt 应单行");
        // hidden=3（图床 + 二维码组关）→ 826−78=748：740 双行、750 单行
        assert!(!single_row(740.0, false, 3), "隐藏 3 枚时 740pt 仍双行");
        assert!(single_row(750.0, false, 3), "隐藏 3 枚后 750pt 应单行");
        // hidden=4（覆盖层全关）→ 826−104=722：730 单行
        assert!(single_row(730.0, false, 4), "隐藏 4 枚后 730pt 应单行");
        // 预览 hidden=1（图床关）→ 706−26=680：670 双行、690 单行
        assert!(!single_row(670.0, true, 1), "预览窗默认 670pt 应双行");
        assert!(single_row(690.0, true, 1), "预览窗默认 690pt 应单行");
    }

    /// 隐藏枚数：长截图仅覆盖层计 1、二维码组两种形态各计 2、图床两种
    /// 形态各计 1。默认配置（图床关、长截图/二维码开）覆盖层=1、预览=1。
    #[test]
    fn hidden_button_count_matches_optional_buttons() {
        // 全显示（含图床）= 0 枚
        assert_eq!(hidden_button_count(false, true, true, true), 0);
        assert_eq!(hidden_button_count(true, true, true, true), 0);
        // 默认：图床关 = 1 枚（两种形态都少这一枚）
        assert_eq!(hidden_button_count(false, true, true, false), 1);
        assert_eq!(hidden_button_count(true, true, true, false), 1);
        // 覆盖层关长截图（图床仍开）= 1 枚；预览长截图本就不出现，仍 0
        assert_eq!(hidden_button_count(false, false, true, true), 1);
        assert_eq!(hidden_button_count(true, false, true, true), 0);
        // 关二维码组（图床开）= 2 枚
        assert_eq!(hidden_button_count(false, true, false, true), 2);
        assert_eq!(hidden_button_count(true, true, false, true), 2);
        // 全关：覆盖层 长截图1+二维码2+图床1=4、预览 二维码2+图床1=3
        assert_eq!(hidden_button_count(false, false, false, false), 4);
        assert_eq!(hidden_button_count(true, false, false, false), 3);
    }

    /// 离屏 egui 布局一次标注工具栏，返回 Frame::popup 外框实测宽度。
    /// `tool`/`upload`/`host` 用于凑绝对最坏布局（文本工具多一枚「文字
    /// 背景」图标、配置了上传命令多一枚上传按钮、图床开关+凭据齐备多一枚
    /// 图床按钮）。会话经 [`SnipApp::from_init`] 构造（eframe
    /// CreationContext 私有字段无法跨 crate 手工造）。
    fn measure_bar(preview: bool, tool: Tool, upload: bool, host: bool) -> f32 {
        let mut config = crate::config::Config::load();
        // 最坏布局 = 可选按钮全显示；钉住各开关，避免本机 config.toml
        // 关掉按钮后实测偏窄、把阈值测得过小（测试不受磁盘配置污染）。
        config.show_scroll_button = true;
        config.show_qr_buttons = true;
        if upload {
            config.upload.command = vec!["upload-cmd".to_string()];
        }
        if host {
            config.image_host.show_button = true;
            config.image_host.token = "test-token".into();
        }
        let shot = lscreen_capture::Screenshot {
            rgba: vec![0u8; 4 * 4],
            width: 2,
            height: 2,
            origin: (0, 0),
            scale: 1.0,
            is_primary: true,
        };
        let mut app = SnipApp::from_init(OverlayInit {
            shot,
            font: None,
            mode: Mode::Snip,
            config,
            record_region: None,
            windows: Vec::new(),
            initial_region: None,
            preview,
            span_monitors: false,
            pin_handoff: None,
        });
        app.tool = tool;
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                Pos2::ZERO,
                Vec2::new(4000.0, 120.0), // 足宽：强制走单行分支并给足横向空间
            )),
            ..Default::default()
        };
        // run_ui 的闭包无返回值，宽度经 Cell 带出
        let bar_w = std::cell::Cell::new(0.0f32);
        let sink = &bar_w;
        let _ = ctx.run_ui(input, |ui| {
            let w = egui::Frame::popup(ui.style())
                .show(ui, |ui| bar_contents(&mut app, ui, &ctx))
                .response
                .rect
                .width();
            sink.set(w);
        });
        bar_w.get()
    }

    /// 框选精简条的提示文案必须与按钮槽位同一中线（2026-11-19 真机反馈
    /// 「文案和按钮不在一条线上」）。horizontal 的初始行高取 interact_size.y，
    /// 不钉成 BTN 时 Label 先按较小行高居中，按钮槽位再把行高撑大 → 文案偏。
    #[test]
    fn record_bar_hint_shares_button_centerline() {
        let ctx = egui::Context::default();
        for pin_row_height in [false, true] {
            let hint_y = std::cell::Cell::new(0.0f32);
            let btn_y = std::cell::Cell::new(0.0f32);
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(900.0, 60.0))),
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    if pin_row_height {
                        // 与生产代码一致：必须在 horizontal 之前设置
                        ui.spacing_mut().interact_size.y = BTN;
                    }
                    ui.horizontal(|ui| {
                        let hint = ui.label(
                            egui::RichText::new("拖动移动 · 拖角/边调整 · Enter 确认 · Esc 取消")
                                .size(12.0),
                        );
                        let (rect, _) = ui.allocate_exact_size(Vec2::splat(BTN), Sense::click());
                        hint_y.set(hint.rect.center().y);
                        btn_y.set(rect.center().y);
                    });
                });
            });
            let dy = (hint_y.get() - btn_y.get()).abs();
            if pin_row_height {
                assert!(dy < 0.5, "钉行高后文案与按钮应同中线，实测偏差 {dy}pt");
            } else {
                println!("未钉行高时的中线偏差 {dy}pt");
                assert!(
                    dy > 0.5,
                    "未钉行高时应复现偏差（否则根因不在行高），实测 {dy}pt"
                );
            }
        }
    }

    /// R10：单行判定阈值与标注窗宽度下限必须容得下**实测**的单行需求——
    /// 否则出现「判定说单行、控件实际放不下」的溢出/折行（v0.13 用户反馈
    /// 「工具栏换行了」的根因：阈值 760 < 加新按钮后的实测 765）。最坏
    /// 布局 = 文本工具（多文字背景图标）+ 已配置上传命令。打印实测值供
    /// 后续加按钮时同步调常量。
    #[test]
    fn bar_width_consts_cover_measured_single_row() {
        // 绝对最坏布局：文本工具 + 上传已配 + 图床已显示
        let worst_preview = measure_bar(true, Tool::Text, true, true);
        let worst_overlay = measure_bar(false, Tool::Text, true, true);
        println!("实测单行外框宽：preview={worst_preview:.1}pt overlay={worst_overlay:.1}pt");
        // 覆盖层/预览的判定阈值 ≥ 各自实测需求 + 余量：available==阈值
        // 判单行时必须真放得下
        assert!(
            BAR_W >= worst_overlay + MEASURE_SLACK,
            "覆盖层单行阈值 {BAR_W} 容不下实测 {worst_overlay:.1}pt（余量 {MEASURE_SLACK}）——加按钮后请同步上调"
        );
        assert!(
            PREVIEW_BAR_W >= worst_preview + MEASURE_SLACK,
            "预览单行阈值 {PREVIEW_BAR_W} 容不下实测 {worst_preview:.1}pt（余量 {MEASURE_SLACK}）——加按钮后请同步上调"
        );
        // 标注窗宽度下限：扣掉 show() 的 8pt 可用宽折减后仍容得下预览单行
        // 需求（annotate/Wayland 标注窗按此保底，宁宽勿换行）
        assert!(
            MIN_SINGLE_ROW_WINDOW_W - 8.0 >= worst_preview + MEASURE_SLACK,
            "标注窗宽度下限 {MIN_SINGLE_ROW_WINDOW_W}（扣 show() 的 8pt）容不下实测 \
             {worst_preview:.1}pt——布局常量变了请同步上调"
        );
    }
}
