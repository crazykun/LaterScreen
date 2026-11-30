//! 画布：背景绘制、选区框选、图元绘制与全部鼠标交互。
//!
//! 交互层图元绘制是 core 导出渲染（tiny-skia）的镜像实现，
//! 几何参数（箭头头长、马赛克格子、笔刷半径）全部取自 Element 方法，两边不漂移。

use eframe::egui;
use egui::{
    Align2, Color32, CursorIcon, FontId, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind,
    TextureHandle, Vec2,
};
use lscreen_core::render::mosaic_cells;
use lscreen_core::{Element, ElementKind, RectF, Tool, P2};

use super::{
    egui_color, DragOp, ImageTextureCache, Mode, MosaicCache, SnipApp, Stage, TextEditState, View,
};

/// 马赛克色块缓存的几何指纹：点数 + 全部坐标 + 笔刷/格子尺寸。
/// f32 按位取整参与哈希，坐标变化（拖动、撤销）必然改变指纹。
pub fn mosaic_key(points: &[P2], brush: f32, cell: f32) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    points.len().hash(&mut h);
    for p in points {
        p.x.to_bits().hash(&mut h);
        p.y.to_bits().hash(&mut h);
    }
    brush.to_bits().hash(&mut h);
    cell.to_bits().hash(&mut h);
    h.finish()
}

const DIM: Color32 = Color32::from_black_alpha(120);
const ACCENT: Color32 = Color32::from_rgb(0xe5, 0x39, 0x35);
const UV_FULL: Rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0));
/// 命中容差（逻辑点）
const HIT_TOL_PT: f32 = 4.0;
/// 双击判定：两次**释放**之间的时间间隔上限（秒）。见 [`poll_double_click`]。
const DOUBLE_CLICK_SECS: f64 = 0.35;
/// 双击判定：两次单击落点的距离上限（逻辑点）。手指/触控板微抖仍算双击，
/// 但「双击两个不同位置」不会误触发。
const DOUBLE_CLICK_DIST_PT: f32 = 8.0;
/// 选区角点手柄半径（逻辑点）
const HANDLE_PT: f32 = 5.0;
/// 选区角点抓取半径（逻辑点）：比手柄可视尺寸大，框内外一圈都可命中
const CORNER_GRAB_PT: f32 = 12.0;
/// 选区边抓取容差（逻辑点）
const EDGE_GRAB_PT: f32 = 8.0;

pub fn show(app: &mut SnipApp, ui: &mut egui::Ui, texture: &TextureHandle) {
    show_in(app, ui, ui.max_rect(), texture);
}

/// 预览模式（滚动长截图标注）：可滚动画布。
/// ScrollArea 内容坐标 == 屏幕坐标系（egui 每帧按滚动偏移重排内容），
/// 因此 show_in 的 View 映射、命中检测、绘制无需任何平移换算。
pub fn show_scrolled(app: &mut SnipApp, ui: &mut egui::Ui, texture: &TextureHandle) {
    let fit_width = |app: &SnipApp, ui: &egui::Ui| {
        let avail = (ui.available_width() - 12.0).max(50.0);
        (avail / app.shot.width as f32).clamp(0.05, 1.0)
    };
    // 首帧按窗口宽度自适应缩放（长图主形态；不放大超过 100%）
    if app.preview_zoom <= 0.0 {
        app.preview_zoom = fit_width(app, ui);
    }

    // 缩放：Ctrl+滚轮 / 触摸板捏合（zoom_delta 已合并两者），
    // Ctrl+= / Ctrl+- 步进，Ctrl+0 回到适应窗口宽度
    let (mut factor, reset) = ui.ctx().input_mut(|i| {
        let mut f = i.zoom_delta();
        if i.consume_key(egui::Modifiers::COMMAND, egui::Key::Equals)
            || i.consume_key(egui::Modifiers::COMMAND, egui::Key::Plus)
        {
            f *= 1.25;
        }
        if i.consume_key(egui::Modifiers::COMMAND, egui::Key::Minus) {
            f /= 1.25;
        }
        (f, i.consume_key(egui::Modifiers::COMMAND, egui::Key::Num0))
    });
    if reset {
        app.preview_zoom = fit_width(app, ui);
        factor = 1.0;
    }
    let new_zoom = (app.preview_zoom * factor).clamp(0.05, 4.0);
    factor = new_zoom / app.preview_zoom; // clamp 后的实际生效倍率
    app.preview_zoom = new_zoom;

    let size = Vec2::new(app.shot.width as f32, app.shot.height as f32) * app.preview_zoom;
    // Wayland 底部停靠工具栏（toolbar::show_docked）让位：画布高度 = 剩余高
    // - 工具栏行高，图片任何缩放级别都不会被遮挡。X11/Win/mac 滚动标注窗
    // 保持原悬浮行为（可缩放宽、会折行，见 ui() 分流注释）
    let dock_reserve =
        if matches!(app.stage, super::Stage::Editing) && lscreen_capture::is_wayland() {
            super::toolbar::docked_height(
                ui.available_width(),
                super::toolbar::hidden_action_buttons(app),
            )
        } else {
            0.0
        };
    egui::ScrollArea::both()
        .id_salt("preview-canvas")
        .auto_shrink([false, false])
        .max_height((ui.available_height() - dock_reserve).max(120.0))
        .show_viewport(ui, |ui, _viewport| {
            let cursor = ui.cursor().min;
            // 缩放锚定：调整滚动偏移让指针（无指针时视口中心）下的
            // 内容点保持不动，而不是从图顶开始重新对齐
            if factor != 1.0 {
                let anchor = ui
                    .ctx()
                    .pointer_latest_pos()
                    .unwrap_or_else(|| ui.clip_rect().center());
                let rel = anchor - cursor; // 锚点相对内容原点
                ui.scroll_with_delta(rel * (1.0 - factor));
            }
            // 内容比视口窄时水平居中
            let extra = ((ui.available_width() - size.x) / 2.0).max(0.0);
            let rect = Rect::from_min_size(Pos2::new(cursor.x + extra, cursor.y), size);
            show_in(app, ui, rect, texture);
        });
}

/// 数字/文字基线校准用的 cap 高比例（cap/em）：由本进程加载的系统字体经
/// core::Renderer::digit_cap_ratio 实测（与导出层 text_ink_box 同一字体、
/// 同一度量），进程内只测一次。
pub(crate) fn cap_ratio() -> f32 {
    static R: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *R.get_or_init(|| {
        crate::font::load_system_font()
            .map(|b| lscreen_core::render::Renderer::digit_cap_ratio(&b))
            .unwrap_or(0.72)
    })
}

fn show_in(app: &mut SnipApp, ui: &mut egui::Ui, rect: Rect, texture: &TextureHandle) {
    let view = View {
        origin: rect.min,
        scale: app.shot.width as f32 / rect.width().max(1.0),
    };
    app.last_view = view;
    // 手柄和选区外框使用 Outside 绘制，交互区必须同步扩大，否则可见手柄
    // 落在图片 response 外，egui 不会派发 drag_started。
    let hit_pad = CORNER_GRAB_PT.max(EDGE_GRAB_PT);
    let response = ui.allocate_rect(rect.expand(hit_pad), Sense::click_and_drag());
    let painter = ui.painter().clone();

    painter.image(texture.id(), rect, UV_FULL, Color32::WHITE);

    // 记录指针的图像像素坐标（取色快捷键用）；指针一动，历史色块的
    // 「选用」即失效（回到实时取色）
    let prev_cursor = app.cursor_px;
    app.cursor_px = response
        .hover_pos()
        .or_else(|| response.interact_pointer_pos())
        .map(|p| view.to_px(p));
    if app.cursor_px != prev_cursor {
        app.picked = None;
    }

    if app.mode == super::Mode::Pick {
        picking(app, ui, &response, &painter, view, rect, texture);
        return;
    }

    match app.stage {
        Stage::Selecting => selecting(app, ui, &response, &painter, view, rect),
        Stage::Editing => editing(app, ui, &response, &painter, view, rect, texture),
    }

    // 框选阶段显示取景放大镜（Editing 阶段指针要服务绘图工具，不显示）
    if matches!(app.stage, Stage::Selecting) {
        if let Some(p) = app.cursor_px {
            draw_magnifier(app, &painter, view, rect, p, texture, ui.ctx());
        }
    }
}

/// Pick 模式：全屏取色器。单击复制 HEX 并退出。
fn picking(
    app: &mut SnipApp,
    ui: &egui::Ui,
    response: &Response,
    painter: &egui::Painter,
    view: View,
    screen: Rect,
    texture: &TextureHandle,
) {
    ui.ctx()
        .output_mut(|o| o.cursor_icon = CursorIcon::Crosshair);
    if let Some(p) = app.cursor_px {
        draw_magnifier(app, painter, view, screen, p, texture, ui.ctx());
    }
    if response.clicked() {
        app.copy_color(ui.ctx(), super::ColorFormat::Hex);
    }
}

/// 取景放大镜：像素网格 + 十字线 + 颜色值 + 快捷键提示 + 取色历史色块。
fn draw_magnifier(
    app: &mut SnipApp,
    painter: &egui::Painter,
    view: View,
    screen: Rect,
    p: P2,
    texture: &TextureHandle,
    ctx: &egui::Context,
) {
    let Some(px) = app.shot.pixel(p.x as u32, p.y as u32) else {
        return;
    };
    let color = lscreen_core::Rgba(px);

    // 源区域：以指针为中心的 13×13 像素，放大到 156pt
    const SRC: f32 = 13.0;
    const ZOOM_SIZE: f32 = 156.0;
    let (w, h) = (app.shot.width as f32, app.shot.height as f32);
    let half = SRC / 2.0;
    let (cx, cy) = (p.x.floor() + 0.5, p.y.floor() + 0.5);
    let uv = Rect::from_min_max(
        Pos2::new((cx - half) / w, (cy - half) / h),
        Pos2::new((cx + half) / w, (cy + half) / h),
    );

    // 面板位置：跟随指针右下，越界翻转（有取色历史时底部多一行色块）
    let cursor_pt = view.to_pt(p);
    let chips_h = if app.color_hist.is_empty() { 0.0 } else { 22.0 };
    let info_h = 64.0 + chips_h;
    let panel = Vec2::new(ZOOM_SIZE, ZOOM_SIZE + info_h);
    let mut anchor = cursor_pt + Vec2::new(24.0, 24.0);
    if anchor.x + panel.x > screen.max.x - 8.0 {
        anchor.x = cursor_pt.x - 24.0 - panel.x;
    }
    if anchor.y + panel.y > screen.max.y - 8.0 {
        anchor.y = cursor_pt.y - 24.0 - panel.y;
    }
    let zoom_rect = Rect::from_min_size(anchor, Vec2::splat(ZOOM_SIZE));

    // 放大图（纹理放大过滤为最近邻，像素格清晰）
    painter.rect_filled(
        Rect::from_min_size(anchor, panel).expand(1.0),
        3.0,
        Color32::from_black_alpha(230),
    );
    painter.image(texture.id(), zoom_rect, uv, Color32::WHITE);
    // 中心十字线
    let cell = ZOOM_SIZE / SRC;
    let c = zoom_rect.center();
    let cross = Stroke::new(1.0, Color32::from_rgba_unmultiplied(0xe5, 0x39, 0x35, 180));
    painter.line_segment(
        [
            Pos2::new(zoom_rect.min.x, c.y),
            Pos2::new(zoom_rect.max.x, c.y),
        ],
        cross,
    );
    painter.line_segment(
        [
            Pos2::new(c.x, zoom_rect.min.y),
            Pos2::new(c.x, zoom_rect.max.y),
        ],
        cross,
    );
    painter.rect_stroke(
        Rect::from_center_size(c, Vec2::splat(cell)),
        0.0,
        Stroke::new(1.0, Color32::WHITE),
        StrokeKind::Outside,
    );

    // 信息区：色块 + 坐标 + RGB/HEX
    let pad = 6.0;
    let info_top = zoom_rect.max.y + pad;
    painter.rect_filled(
        Rect::from_min_size(Pos2::new(anchor.x + pad, info_top), Vec2::splat(14.0)),
        2.0,
        egui_color(color),
    );
    let text_x = anchor.x + pad + 20.0;
    painter.text(
        Pos2::new(text_x, info_top),
        Align2::LEFT_TOP,
        format!(
            "{}  ({}, {})",
            lscreen_core::color::to_hex(color),
            p.x as u32,
            p.y as u32
        ),
        FontId::monospace(12.0),
        Color32::WHITE,
    );
    painter.text(
        Pos2::new(anchor.x + pad, info_top + 18.0),
        Align2::LEFT_TOP,
        format!("RGB {}", lscreen_core::color::to_rgb_str(color)),
        FontId::monospace(12.0),
        Color32::from_white_alpha(220),
    );
    painter.text(
        Pos2::new(anchor.x + pad, info_top + 36.0),
        Align2::LEFT_TOP,
        "Ctrl+R/H/K 复制 RGB/HEX/CMYK",
        FontId::proportional(11.0),
        Color32::from_white_alpha(150),
    );

    // 取色历史（M13）：最近取过的色横排小色块。用真正的 Area 按钮（前景
    // 层）而非画师绘矩形——点击落在按钮上就不会传给底层画布，Pick 模式的
    // 「单击复制」与框选阶段的选区手势都不会被误触
    if !app.color_hist.is_empty() {
        let hist = app.color_hist.clone();
        let chips_pos = Pos2::new(anchor.x + pad, info_top + 52.0);
        egui::Area::new(egui::Id::new("color-hist"))
            .fixed_pos(chips_pos)
            .order(egui::Order::Foreground)
            .interactable(true)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    for c in hist {
                        let (r, resp) =
                            ui.allocate_exact_size(Vec2::splat(16.0), egui::Sense::click());
                        ui.painter().rect_filled(r, 2.0, egui_color(c));
                        let frame = if resp.hovered() {
                            Color32::WHITE
                        } else {
                            Color32::from_black_alpha(120)
                        };
                        ui.painter().rect_stroke(
                            r,
                            2.0,
                            Stroke::new(1.0, frame),
                            StrokeKind::Inside,
                        );
                        let hex = lscreen_core::color::to_hex(c);
                        let clicked = resp.clicked();
                        resp.on_hover_text(format!("{hex} · 点击选用"));
                        if clicked {
                            app.style.color = c;
                            app.picked = Some(c);
                        }
                    }
                });
            });
    }
}

// ---------------------------------------------------------------- Selecting

/// 悬停窗口命中：Z 序自顶向下第一个含点的窗口（拖拽中不做窗口吸附）。
fn hovered_window(app: &SnipApp) -> Option<usize> {
    if app.drag.is_some() {
        return None;
    }
    let p = app.cursor_px?;
    app.windows.iter().position(|w| w.rect.contains(p))
}

fn selecting(
    app: &mut SnipApp,
    ui: &egui::Ui,
    response: &Response,
    painter: &egui::Painter,
    view: View,
    screen: Rect,
) {
    ui.ctx()
        .output_mut(|o| o.cursor_icon = CursorIcon::Crosshair);

    if response.drag_started() {
        // 用按下原点而非当前位置：drag_started 触发时指针已越过拖动阈值
        // （约 6px），偏移后的框选起点会和实际按下的位置差一截
        let origin = ui.input(|i| i.pointer.press_origin());
        if let Some(pos) = origin.or_else(|| response.interact_pointer_pos()) {
            app.drag = Some(DragOp::SelectRegion {
                start: view.to_px(pos),
            });
        }
    }

    let mut current: Option<RectF> = None;
    if let (Some(DragOp::SelectRegion { start }), Some(pos)) =
        (&app.drag, response.interact_pointer_pos())
    {
        current = Some(RectF::from_points(*start, view.to_px(pos)));
    }

    // 悬停窗口（自由框选拖拽期间关闭）
    let hover = hovered_window(app);
    // 悬停窗口是否与当前候选选区同位（同位不再重复高亮）
    let hover_same = hover.is_some_and(|i| {
        app.sel_window
            .as_ref()
            .is_some_and(|s| s.rect == app.windows[i].rect)
    });

    match current {
        Some(r) => {
            dim_outside(painter, view, screen, r);
            let rp = view.rect_pt(r);
            painter.rect_stroke(rp, 0.0, Stroke::new(1.5, ACCENT), StrokeKind::Outside);
            size_label(painter, rp, r);
        }
        None => match app.sel_window.as_ref() {
            Some(sel) => {
                // 初始/已选窗口：暗化四周 + 边框 + 标签
                dim_outside(painter, view, screen, sel.rect);
                let rp = view.rect_pt(sel.rect);
                painter.rect_stroke(rp, 0.0, Stroke::new(1.5, ACCENT), StrokeKind::Outside);
                size_label(painter, rp, sel.rect);
                win_label(painter, rp, screen, &sel.title);
            }
            None => {
                painter.rect_filled(screen, 0.0, DIM);
                painter.text(
                    screen.center(),
                    Align2::CENTER_CENTER,
                    "拖拽选择区域 · 移动鼠标选窗口 · 单击全屏 · Esc 退出",
                    FontId::proportional(16.0),
                    Color32::from_white_alpha(200),
                );
            }
        },
    }

    // 悬停窗口高亮（拖拽中/与候选选区同位时不画）
    if let Some(i) = hover.filter(|_| current.is_none()) {
        if !hover_same {
            let w = &app.windows[i];
            let rp = view.rect_pt(w.rect);
            painter.rect_stroke(
                rp,
                0.0,
                Stroke::new(1.5, Color32::from_rgba_unmultiplied(0xe5, 0x39, 0x35, 200)),
                StrokeKind::Outside,
            );
            win_label(painter, rp, screen, &w.title);
        }
    }

    // 轻点抖动视为单击：egui 指针位移超过拖动阈值（~6px）即算拖拽，快速
    // 点按常带这么大的抖动——手势落在 drag_stopped 且矩形小于最小选区，
    // 原先被静默吞掉，表现为「点了窗口却没选上」。视作单击重新走
    // 选窗/全屏语义
    let mut tiny_drag_ended = false;
    if response.drag_stopped() {
        if let Some(r) = current {
            if r.width() >= 4.0 && r.height() >= 4.0 {
                app.region = r;
                app.clamp_region();
                app.confirm_region(ui.ctx());
                app.drag = None;
                return;
            }
        }
        app.drag = None;
        tiny_drag_ended = true;
    }
    if response.clicked() || tiny_drag_ended {
        // 单击（未拖拽）：窗口上 = 选中该窗口；空白处 = 全屏（旧行为）。
        // 拖拽期间悬停命中是关闭的（hovered_window 对 drag 返回 None），
        // 此时 drag 已清，须重新取悬停窗口
        if let Some(i) = hovered_window(app) {
            app.region = app.windows[i].rect;
        } else {
            app.region = RectF::from_points(
                P2::new(0.0, 0.0),
                P2::new(app.shot.width as f32, app.shot.height as f32),
            );
        }
        app.clamp_region();
        app.confirm_region(ui.ctx());
    }
}

/// 窗口标签：标题（截断），画在矩形左上角上方。
fn win_label(painter: &egui::Painter, region_pt: Rect, _screen: Rect, title: &str) {
    let label = if title.is_empty() {
        "窗口".to_string()
    } else {
        truncate_str(title, 40)
    };
    let galley = painter.layout_no_wrap(label, FontId::proportional(12.0), Color32::WHITE);
    let bg = Rect::from_min_size(
        Pos2::new(region_pt.min.x, (region_pt.min.y - 20.0).max(4.0)),
        galley.size() + Vec2::new(10.0, 5.0),
    );
    painter.rect_filled(bg, 3.0, Color32::from_black_alpha(180));
    painter.galley(
        Pos2::new(bg.min.x + 5.0, bg.min.y + 2.0),
        galley,
        Color32::WHITE,
    );
}

fn truncate_str(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max).collect();
        format!("{cut}…")
    }
}

// ------------------------------------------------------------------ Editing

/// 点击型工具（单击即完成一次完整操作）：Marker 连点、Text 开编辑器。
/// 这类工具的双击是「快速连续两次操作」，不能被「双击=复制」吞掉。
fn is_click_tool(t: Tool) -> bool {
    matches!(t, Tool::Marker | Tool::Text)
}

fn editing(
    app: &mut SnipApp,
    ui: &egui::Ui,
    response: &Response,
    painter: &egui::Painter,
    view: View,
    screen: Rect,
    texture: &TextureHandle,
) {
    let shift = ui.input(|i| i.modifiers.shift);
    let pointer_px = response
        .hover_pos()
        .or_else(|| response.interact_pointer_pos())
        .map(|p| view.to_px(p));

    // ---- 输入 ----
    // 文本编辑是模态的：点击画布任意处=提交当前输入，其余指针交互让位
    // （否则再点一次 Text 会在编辑器底下遗留一个空文本图元）
    if app.text_edit.is_some() {
        if response.clicked() {
            app.commit_text_edit();
        }
    } else {
        // 绘制/编辑只认左键：中键留给预览平移，误触右键拖不产生图元
        if response.drag_started_by(egui::PointerButton::Primary) {
            // 命中测试用按下原点：drag_started 触发时指针已越过拖动阈值（约 6px），
            // 在角点/边上按下后快速拖动，指针可能已滑出容差圈，
            // 用当前位置测会出现「光标显示可拖、实际拖不动」
            let origin = ui.input(|i| i.pointer.press_origin());
            if let Some(pos) = origin.or_else(|| response.interact_pointer_pos()) {
                on_press(app, view, view.to_px(pos), pos, shift);
            }
        } else if response.dragged_by(egui::PointerButton::Primary) {
            if let Some(pos) = response.interact_pointer_pos() {
                on_drag(app, view.to_px(pos), shift);
            }
        }
        if response.drag_stopped_by(egui::PointerButton::Primary) {
            on_release(app);
        }
        // 双击判定要**先于**单击处理：第二击若被当成普通单击放图元，
        // 出来的图元会在复制退出的同时被撤（或留下脏快照）。
        // 见 `poll_double_click`——不用 egui 内置的 `response.double_clicked()`。
        let double = poll_double_click(app, ui, response);
        // 原地单击：egui 的 drag_started 需要越过拖动阈值（约 6px），静止点击不会触发。
        // 点击型工具（文本/标号）和 Select 的点选必须单独走一遍 press/release。
        // 双击的第二击让给 on_double_click（复制/编辑文本），避免先误放一个图元。
        let swallow_second_click = double && !is_click_tool(app.tool);
        if response.clicked() && !swallow_second_click {
            if let Some(pos) = response.interact_pointer_pos() {
                on_press(app, view, view.to_px(pos), pos, shift);
                on_release(app);
            }
        }
        if double {
            on_double_click(app, ui.ctx(), pointer_px);
        }

        // ---- 悬停状态（仅 Select 工具） ----
        app.hover = None;
        if app.tool == Tool::Select && app.drag.is_none() {
            if let Some(p) = pointer_px {
                app.hover = app.doc.hit_top(p, HIT_TOL_PT * view.scale);
            }
        }
    }
    update_cursor(app, ui, view, pointer_px);

    // ---- 预览模式平移 ----
    // 中键拖动任意处；「选择」工具左键拖空白（未命中元素、无进行中的
    // 元素拖拽）也平移。画图工具的左键拖拽仍归画图，互不抢
    if app.preview {
        let pan = response.dragged_by(egui::PointerButton::Middle)
            || (app.tool == Tool::Select
                && response.dragged_by(egui::PointerButton::Primary)
                && app.drag.is_none()
                && app.text_edit.is_none());
        if pan {
            // 正 delta = 内容随指针同向移动（scroll_with_delta 语义）
            ui.scroll_with_delta(response.drag_delta());
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        }
    }

    // ---- 绘制 ----
    dim_outside(painter, view, screen, app.region);
    let region_pt = view.rect_pt(app.region);
    // 标注图元允许在截图选区外暂存/拖动；否则 OCR 插入的文字一离开
    // region 就会消失、也无法再次命中。最终交付仍由 export::crop_rgba(region)
    // 决定，因此这里放开的是编辑可见范围，不改变保存/复制边界。
    let clipped = painter.with_clip_rect(painter.clip_rect());
    // 拆字段借用：遍历 elements（不可变）同时更新 mosaic_cache（可变），
    // 免去每帧整体 clone
    let editing_text_id = app.text_edit.as_ref().map(|t| t.id);
    for e in &app.doc.elements {
        draw_element(
            &mut app.mosaic_cache,
            &mut app.image_textures,
            &app.shot,
            editing_text_id,
            &clipped,
            view,
            e,
            texture,
        );
    }
    // 回收已删除/已撤销图元的马赛克缓存，长会话不泄漏
    if !app.mosaic_cache.is_empty() {
        app.mosaic_cache
            .retain(|id, _| app.doc.elements.iter().any(|e| e.id == *id));
    }
    // 位图纹理同款回收（按 Arc 指针为 key，元素删除即释放 GPU 纹理）
    if !app.image_textures.is_empty() {
        let live = app
            .doc
            .elements
            .iter()
            .filter_map(|e| match &e.kind {
                ElementKind::Image { rgba, .. } => Some(std::sync::Arc::as_ptr(rgba) as usize),
                _ => None,
            })
            .collect::<std::collections::HashSet<_>>();
        app.image_textures.retain(|k, _| live.contains(k));
    }
    draw_highlights(app, painter, view);

    // 预览模式默认选区是整图，但仍绘制可抓取的边/角；用户可以在长图
    // 标注前缩小交付范围，画布空白区域的拖动仍由预览平移逻辑处理。
    painter.rect_stroke(
        region_pt,
        0.0,
        Stroke::new(
            if app.preview { 1.0 } else { 1.5 },
            if app.preview {
                Color32::from_black_alpha(90)
            } else {
                ACCENT
            },
        ),
        StrokeKind::Outside,
    );
    // 8 个手柄：4 角 + 4 边中点（边中点提示整条边可拖）
    let r = app.region;
    let (cx, cy) = ((r.min.x + r.max.x) * 0.5, (r.min.y + r.max.y) * 0.5);
    let mids = [
        P2::new(r.min.x, cy),
        P2::new(cx, r.min.y),
        P2::new(r.max.x, cy),
        P2::new(cx, r.max.y),
    ];
    for c in app.region.corners().iter().chain(mids.iter()) {
        let p = view.to_pt(*c);
        painter.rect_filled(
            Rect::from_center_size(p, Vec2::splat(HANDLE_PT * 2.0)),
            1.0,
            Color32::WHITE,
        );
        painter.rect_stroke(
            Rect::from_center_size(p, Vec2::splat(HANDLE_PT * 2.0)),
            1.0,
            Stroke::new(1.0, ACCENT),
            StrokeKind::Outside,
        );
    }
}

/// 命中选区角点：返回 (角点下标, 对角点)。预览模式选区固定整图，不可调。
fn hit_corner(app: &SnipApp, view: View, pos_pt: Pos2) -> Option<(usize, P2)> {
    let corners = app.region.corners();
    for (i, c) in corners.iter().enumerate() {
        if view.to_pt(*c).distance(pos_pt) <= CORNER_GRAB_PT {
            return Some((i, corners[(i + 2) % 4]));
        }
    }
    None
}

/// 命中选区边（整条边可拖）：返回边下标（0=左 1=上 2=右 3=下）。
/// 角点优先级更高，调用方需先测角点。预览模式不可调。
fn hit_edge(app: &SnipApp, view: View, pos_pt: Pos2) -> Option<usize> {
    let r = view.rect_pt(app.region);
    let tol = EDGE_GRAB_PT;
    let in_x = pos_pt.x >= r.min.x - tol && pos_pt.x <= r.max.x + tol;
    let in_y = pos_pt.y >= r.min.y - tol && pos_pt.y <= r.max.y + tol;
    if in_y && (pos_pt.x - r.min.x).abs() <= tol {
        return Some(0);
    }
    if in_x && (pos_pt.y - r.min.y).abs() <= tol {
        return Some(1);
    }
    if in_y && (pos_pt.x - r.max.x).abs() <= tol {
        return Some(2);
    }
    if in_x && (pos_pt.y - r.max.y).abs() <= tol {
        return Some(3);
    }
    None
}

fn on_press(app: &mut SnipApp, view: View, p: P2, pos_pt: Pos2, shift: bool) {
    // 1. 选区角点优先，其次选区边
    if let Some((_, anchor)) = hit_corner(app, view, pos_pt) {
        app.drag = Some(DragOp::ResizeRegion { anchor });
        return;
    }
    if let Some(edge) = hit_edge(app, view, pos_pt) {
        app.drag = Some(DragOp::ResizeEdge { edge });
        return;
    }
    let inside = app.region.contains(p);

    if app.tool == Tool::Select {
        // 2. 已选中图元的控制点
        if let Some(id) = app.selected {
            if let Some(e) = app.doc.get(id) {
                for (idx, cp) in e.control_points().iter().enumerate() {
                    if view.to_pt(*cp).distance(pos_pt) <= HANDLE_PT * 1.8 {
                        // 快照推迟到首次真实位移（on_drag）：按下即松手的
                        // 点选不应触发 begin_change 清空重做栈
                        app.drag = Some(DragOp::ControlPoint {
                            id,
                            idx,
                            began: false,
                        });
                        return;
                    }
                }
            }
        }
        // 3. 命中图元 → 选中并准备移动（快照同样推迟到首次位移）
        if let Some(id) = app.doc.hit_top(p, HIT_TOL_PT * view.scale) {
            app.selected = Some(id);
            app.drag = Some(DragOp::MoveElem {
                id,
                last: p,
                began: false,
            });
            return;
        }
        app.selected = None;
        // 4. 选区内空白 → 移动选区。预览模式选区固定整图（不可移），此时
        // 空白左键拖拽要留给平移长图（见 editing 的预览平移分支）——
        // 若在此设 MoveRegion，app.drag 非空会挡掉平移条件，长图拖不动。
        if inside && !app.preview {
            app.drag = Some(DragOp::MoveRegion { last: p });
        }
        return;
    }

    if !inside {
        return;
    }
    // 5. 绘图工具：新建图元
    let style = app.style;
    app.doc.begin_change();
    let kind = match app.tool {
        Tool::Rect => ElementKind::Rect {
            rect: RectF::from_points(p, p),
        },
        Tool::Ellipse => ElementKind::Ellipse {
            rect: RectF::from_points(p, p),
        },
        Tool::Arrow => ElementKind::Arrow { from: p, to: p },
        Tool::Line => ElementKind::Line { from: p, to: p },
        // 曲线工具 + Shift = 直线
        Tool::Curve => {
            if shift {
                ElementKind::Line { from: p, to: p }
            } else {
                ElementKind::Curve { points: vec![p] }
            }
        }
        Tool::Marker => ElementKind::Marker {
            center: p,
            number: app.doc.next_marker_number(),
        },
        Tool::Mosaic => ElementKind::Mosaic { points: vec![p] },
        Tool::Eraser => ElementKind::Eraser { points: vec![p] },
        Tool::Text => {
            // 文字背景（M13）：开 = 当前色做圆角底、字色取对比色（黑/白），
            // 都在创建时定死——渲染路径只画「底 + 字」，不再算对比
            let mut text_style = style;
            let bg = if app.text_bg {
                let c = text_style.color;
                text_style.color = lscreen_core::color::contrast_text_color(c);
                Some(c)
            } else {
                None
            };
            let id = app.doc.add(
                ElementKind::Text {
                    pos: p,
                    content: String::new(),
                    size: P2::new(0.0, 0.0),
                    bg,
                },
                text_style,
            );
            app.text_edit = Some(TextEditState {
                id,
                buffer: String::new(),
                is_new: true,
            });
            return;
        }
        Tool::Select => unreachable!(),
    };
    let id = app.doc.add(kind, style);
    app.drag = Some(DragOp::Draw { id, start: p });
}

fn on_drag(app: &mut SnipApp, p: P2, shift: bool) {
    let Some(op) = &mut app.drag else { return };
    match op {
        DragOp::Draw { id, start, .. } => {
            let (id, start) = (*id, *start);
            let Some(e) = app.doc.get_mut(id) else { return };
            match &mut e.kind {
                ElementKind::Rect { rect } | ElementKind::Ellipse { rect } => {
                    // Shift：正方形 / 正圆
                    let p2 = if shift { constrain_square(start, p) } else { p };
                    *rect = RectF::from_points(start, p2);
                }
                ElementKind::Arrow { to, .. } | ElementKind::Line { to, .. } => *to = p,
                ElementKind::Curve { points }
                | ElementKind::Mosaic { points }
                | ElementKind::Eraser { points } => {
                    if points.last().is_none_or(|l| l.dist(p) > 1.5) {
                        points.push(p);
                    }
                }
                ElementKind::Marker { center, .. } => *center = p,
                // 位图图元不经 Draw 手势创建（工具栏生成插入），无拖拽绘制态
                ElementKind::Text { .. } | ElementKind::Image { .. } => {}
            }
        }
        DragOp::MoveElem { id, last, began } => {
            let (dx, dy) = (p.x - last.x, p.y - last.y);
            *last = p;
            if dx == 0.0 && dy == 0.0 {
                return;
            }
            // 首次真实位移才压快照（begin_change 会清空重做栈）
            if !*began {
                *began = true;
                app.doc.begin_change();
            }
            let id = *id;
            if let Some(e) = app.doc.get_mut(id) {
                e.translate(dx, dy);
            }
        }
        DragOp::ControlPoint { id, idx, began } => {
            if !*began {
                *began = true;
                app.doc.begin_change();
            }
            let (id, idx) = (*id, *idx);
            if let Some(e) = app.doc.get_mut(id) {
                e.set_control_point(idx, p);
            }
        }
        DragOp::MoveRegion { last } => {
            // 先把位移夹到边界内再整体平移：直接 translate + clamp min/max
            // 会在拖出屏幕时压扁选区，且拖回来尺寸不恢复。
            let (dx, dy) = (p.x - last.x, p.y - last.y);
            *last = p;
            let (w, h) = (app.shot.width as f32, app.shot.height as f32);
            // 上界优先，避免 min > max 的 clamp panic（见 render.rs 箭头头长）
            let dx = dx.max(-app.region.min.x.max(0.0)).min(w - app.region.max.x);
            let dy = dy.max(-app.region.min.y.max(0.0)).min(h - app.region.max.y);
            app.region = app.region.translate(dx, dy);
            app.clamp_region();
        }
        DragOp::ResizeRegion { anchor } => {
            app.region = RectF::from_points(*anchor, p);
            app.clamp_region();
        }
        DragOp::ResizeEdge { edge } => {
            let r = &mut app.region;
            match edge {
                0 => r.min.x = p.x.min(r.max.x - 1.0),
                1 => r.min.y = p.y.min(r.max.y - 1.0),
                2 => r.max.x = p.x.max(r.min.x + 1.0),
                _ => r.max.y = p.y.max(r.min.y + 1.0),
            }
            app.clamp_region();
        }
        DragOp::SelectRegion { .. } => {}
    }
}

fn on_release(app: &mut SnipApp) {
    if let Some(op) = app.drag.take() {
        match op {
            DragOp::Draw { id, .. } => {
                // 拖拽出的退化图形（没有实际尺寸）直接回滚
                let degenerate = app.doc.get(id).is_some_and(|e| {
                    let b = e.bounds();
                    match &e.kind {
                        ElementKind::Rect { .. }
                        | ElementKind::Ellipse { .. }
                        | ElementKind::Arrow { .. }
                        | ElementKind::Line { .. } => b.width() + b.height() < 3.0,
                        // 自由笔迹是拖拽工具；静止单击（包括双击的第一击）不应留下
                        // 点状图元，也不应占用一个撤销步骤。
                        ElementKind::Curve { points }
                        | ElementKind::Mosaic { points }
                        | ElementKind::Eraser { points } => points.len() < 2,
                        _ => false,
                    }
                });
                if degenerate {
                    app.doc.cancel_change();
                }
            }
            // 快照在首次位移才压（见 on_drag），点选不再产生空撤销步；
            // 这里兜底「拖出去又拖回原位」的净零修改，弹出等同现状的快照
            DragOp::MoveElem { .. } | DragOp::ControlPoint { .. } => {
                app.doc.end_change_if_noop();
            }
            _ => {}
        }
    }
}

/// 判定本帧是否为「双击」，并顺带维护上一次单击的时间戳与位置。
///
/// **为什么不复用 egui 的 `Response::double_clicked()`**：它的判定挂在
/// `InputState` 的 `last_click_time` 上，而那个时间戳只在「释放被判为 click」时更新——
/// click 本身又受 `max_click_duration`（按下超过 0.8s 就不算 click）与
/// `max_click_dist`（按下期间移动超过 6px）夹逼——任一条件不满足，第二击就
/// 拿不到 `double_clicked` 事件（用户主诉「Deepin 上双击不管用」）。
///
/// 这里自己记：每次「本 widget 释放」就打一次时间戳，双击 = 距上次单击
/// < [`DOUBLE_CLICK_SECS`] 且落点距离 < [`DOUBLE_CLICK_DIST_PT`]。只看两次
/// **释放**之间的关系，与按下时长、按下期间的抖动都无关。
///
/// 副作用：写入 `app.last_click`（下一次判定的输入）。
fn poll_double_click(app: &mut SnipApp, ui: &egui::Ui, response: &Response) -> bool {
    let Some(pos) = response.interact_pointer_pos() else {
        return false;
    };
    if !response.clicked_by(egui::PointerButton::Primary) {
        return false;
    }
    let time = ui.input(|i| i.time);
    let prev = app.last_click.replace((time, pos));
    let Some((last_time, last_pos)) = prev else {
        return false;
    };
    time - last_time < DOUBLE_CLICK_SECS && last_pos.distance(pos) <= DOUBLE_CLICK_DIST_PT
}

/// 双击在画布上的最终业务动作。
/// 选择工具 + 没有已选图元 + 没命中图元时即为复制退出；**选区内外都算**。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DoubleClickAction {
    None,
    Copy,
}

/// 根据双击上下文决定是否复制退出。
/// 输入来自当前工具、选中态、指针命中与是否在选区内，返回值供画布事件处理使用。
///
/// **不要求双击落在选区内**（v0.11.5，用户主诉「双击外面空白区域不行」）：
/// 选区外的暗化区同样属于画布，双击它就该交付——尤其框选窗口时选区紧贴
/// 内容、边界外只有几十像素可点。
///
/// **选区外与工具无关**（v0.11.7，用户主诉「切到矩形等绘图工具后双击
/// 没反应」）：暗化区不是任何工具的绘制目标（on_press 对选区外直接
/// return），保留第二击没有意义；选区**内**仍按原语义让位——选择工具
/// 空白处交付，绘图/点击型工具留给连续绘制或文本编辑。
fn double_click_action(
    tool: Tool,
    has_selected: bool,
    hit_element: bool,
    inside_region: bool,
) -> DoubleClickAction {
    // 选区内：仅「选择工具 + 无选中 + 未命中图元」交付，其余让位原语义
    let blank_select_inside = tool == Tool::Select && !has_selected && !hit_element;
    if !inside_region || blank_select_inside {
        DoubleClickAction::Copy
    } else {
        DoubleClickAction::None
    }
}

/// 处理画布双击：优先进入文本编辑；双击空白任意处（选区内/外）= 复制并
/// 退出——区域外双击常用于「就用当前选区出图」（QQ/PixPin 惯例）。
/// 指针坐标来自当前画布响应；方法可能开启文档快照或触发复制并关闭窗口。
fn on_double_click(app: &mut SnipApp, ctx: &egui::Context, pointer_px: Option<P2>) {
    let Some(p) = pointer_px else { return };
    if app.text_edit.is_some() {
        return;
    }
    // 选区外不挑工具（见 double_click_action）；选区内时非选择工具的双击
    // 保留给连续绘制或放置，不能意外完成截图。
    let inside = app.region.contains(p);
    if !inside && app.tool != Tool::Select {
        app.copy_and_exit(ctx);
        return;
    }
    if app.tool != Tool::Select {
        return;
    }

    // 直接按双击坐标重新命中，避免使用上一帧 hover 导致“点图元却复制退出”。
    // Record 调整阶段（录屏/滚动截图框选）：双击 = 确认交付选区，与 Snip
    // 的「双击画布复制退出」同款手势习惯
    if app.mode == Mode::Record {
        app.deliver_region(ctx);
        return;
    }
    let hit = app.doc.hit_top(p, HIT_TOL_PT * app.last_view.scale);
    if let Some(id) = hit {
        // 选择工具双击文本仍进入编辑；双击其他图元只保留选中态，不执行复制。
        if let Some(Element {
            kind: ElementKind::Text { content, .. },
            ..
        }) = app.doc.get(id)
        {
            let buffer = content.clone();
            app.doc.begin_change();
            app.text_edit = Some(TextEditState {
                id,
                buffer,
                is_new: false,
            });
        }
        return;
    }
    if double_click_action(app.tool, app.selected.is_some(), hit.is_some(), inside)
        == DoubleClickAction::Copy
    {
        app.copy_and_exit(ctx);
    }
}

fn constrain_square(start: P2, p: P2) -> P2 {
    let (dx, dy) = (p.x - start.x, p.y - start.y);
    let side = dx.abs().max(dy.abs());
    P2::new(start.x + side * dx.signum(), start.y + side * dy.signum())
}

fn update_cursor(app: &SnipApp, ui: &egui::Ui, view: View, pointer_px: Option<P2>) {
    let Some(p) = pointer_px else { return };
    let pos_pt = view.to_pt(p);
    let icon = if let Some((i, _)) = hit_corner(app, view, pos_pt) {
        // 0=左上 1=右上 2=右下 3=左下：主对角线用 NwSe，副对角线用 NeSw
        if i % 2 == 0 {
            CursorIcon::ResizeNwSe
        } else {
            CursorIcon::ResizeNeSw
        }
    } else if let Some(edge) = hit_edge(app, view, pos_pt) {
        if edge % 2 == 0 {
            CursorIcon::ResizeHorizontal
        } else {
            CursorIcon::ResizeVertical
        }
    } else if app.tool == Tool::Select {
        if app.hover.is_some() {
            CursorIcon::Move
        } else if app.region.contains(p) {
            CursorIcon::Grab
        } else {
            CursorIcon::Default
        }
    } else if app.tool == Tool::Text {
        CursorIcon::Text
    } else if app.region.contains(p) {
        CursorIcon::Crosshair
    } else {
        CursorIcon::Default
    };
    ui.ctx().output_mut(|o| o.cursor_icon = icon);
}

// ------------------------------------------------------------------- 绘制

fn dim_outside(painter: &egui::Painter, view: View, screen: Rect, region: RectF) {
    let r = view.rect_pt(region);
    let top = Rect::from_min_max(screen.min, Pos2::new(screen.max.x, r.min.y));
    let bottom = Rect::from_min_max(Pos2::new(screen.min.x, r.max.y), screen.max);
    let left = Rect::from_min_max(
        Pos2::new(screen.min.x, r.min.y),
        Pos2::new(r.min.x, r.max.y),
    );
    let right = Rect::from_min_max(
        Pos2::new(r.max.x, r.min.y),
        Pos2::new(screen.max.x, r.max.y),
    );
    for part in [top, bottom, left, right] {
        if part.width() > 0.0 && part.height() > 0.0 {
            painter.rect_filled(part, 0.0, DIM);
        }
    }
}

/// 首次框选拖拽期间的只读尺寸提示（此时还没有稳定选区可编辑）。
fn size_label(painter: &egui::Painter, region_pt: Rect, region: RectF) {
    let text = format!("{} × {}", region.width().round(), region.height().round());
    let pos = Pos2::new(region_pt.min.x, (region_pt.min.y - 22.0).max(4.0));
    let galley = painter.layout_no_wrap(text, FontId::proportional(13.0), Color32::WHITE);
    let bg = Rect::from_min_size(pos, galley.size() + Vec2::new(10.0, 6.0));
    painter.rect_filled(bg, 3.0, Color32::from_black_alpha(180));
    painter.galley(pos + Vec2::new(5.0, 3.0), galley, Color32::WHITE);
}

/// 交互层图元绘制。参数为 SnipApp 的字段拆借：遍历 elements（不可变）
/// 的同时可更新 mosaic_cache / image_textures（可变），见 editing() 调用点。
#[allow(clippy::too_many_arguments)]
fn draw_element(
    mosaic_cache: &mut MosaicCache,
    image_textures: &mut ImageTextureCache,
    shot: &lscreen_capture::Screenshot,
    editing_text_id: Option<u64>,
    painter: &egui::Painter,
    view: View,
    e: &Element,
    texture: &TextureHandle,
) {
    let color = egui_color(e.style.color);
    let stroke = Stroke::new(view.len_pt(e.style.width), color);

    match &e.kind {
        ElementKind::Rect { rect } => {
            painter.rect_stroke(view.rect_pt(*rect), 0.0, stroke, StrokeKind::Middle);
        }
        ElementKind::Ellipse { rect } => {
            let r = view.rect_pt(*rect);
            painter.add(egui::epaint::EllipseShape {
                center: r.center(),
                radius: r.size() / 2.0,
                fill: Color32::TRANSPARENT,
                stroke,
                angle: 0.0,
            });
        }
        ElementKind::Line { from, to } => {
            painter.line_segment([view.to_pt(*from), view.to_pt(*to)], stroke);
        }
        ElementKind::Arrow { from, to } => {
            draw_arrow(painter, view, *from, *to, e.style.width, color, stroke);
        }
        ElementKind::Curve { points } => {
            let pts: Vec<Pos2> = points.iter().map(|p| view.to_pt(*p)).collect();
            if pts.len() == 1 {
                painter.circle_filled(pts[0], stroke.width / 2.0, color);
            } else {
                painter.add(Shape::line(pts, stroke));
            }
        }
        ElementKind::Marker { center, number } => {
            let c = view.to_pt(*center);
            painter.circle_filled(c, view.len_pt(e.marker_radius()), color);
            // 数字基线校准居中：把基线放在「圆心 + cap/2」（数字墨水盒中点）。
            // cap 由同一字体文件经 core::Renderer::digit_cap_ratio 实测；
            // egui 无墨水度量，但 Glyph::pos.y 暴露行内基线位置，按基线摆放
            // 即可。导出层走 text_ink_box 逐字形墨水居中，两路同源一致
            // （v0.15.0 的 CENTER_CENTER 整行居中会让数字偏高，用户反馈
            // 2026-11-18）。
            let size_pt = view.len_pt(e.style.font_size);
            let galley = painter.layout_no_wrap(
                number.to_string(),
                FontId::proportional(size_pt),
                Color32::WHITE,
            );
            let baseline_in_row = galley
                .rows
                .first()
                .and_then(|r| r.glyphs.first().map(|g| g.pos.y))
                .unwrap_or_else(|| galley.size().y * 0.5);
            let baseline_target = c.y + cap_ratio() * size_pt * 0.5;
            painter.galley(
                egui::Pos2::new(
                    c.x - galley.size().x * 0.5,
                    baseline_target - baseline_in_row,
                ),
                galley,
                Color32::WHITE,
            );
        }
        ElementKind::Text {
            pos, content, bg, ..
        } => {
            // 编辑中的文本由编辑窗口呈现，避免重影
            if editing_text_id == Some(e.id) {
                return;
            }
            // 背景圆角矩形先铺（半径常量与导出层共用，物理像素换算一致）
            if let Some(bg) = bg {
                painter.rect_filled(
                    view.rect_pt(e.text_bg_rect()),
                    view.len_pt(lscreen_core::model::TEXT_BG_RADIUS),
                    egui_color(*bg),
                );
            }
            painter.text(
                view.to_pt(*pos),
                Align2::LEFT_TOP,
                content,
                FontId::proportional(view.len_pt(e.style.font_size)),
                color,
            );
        }
        ElementKind::Mosaic { points } => {
            // 缓存指纹必须含几何：移动马赛克只改坐标不改点数，
            // 只比点数会让预览留在原位而导出用新坐标，形成「预览遮住了、导出没遮」。
            let key = mosaic_key(points, e.mosaic_brush(), e.mosaic_cell());
            let (n_cached, cells) = mosaic_cache.entry(e.id).or_insert_with(|| (0, Vec::new()));
            if *n_cached != key {
                *cells = mosaic_cells(
                    &shot.rgba,
                    shot.width,
                    shot.height,
                    points,
                    e.mosaic_brush(),
                    e.mosaic_cell(),
                );
                *n_cached = key;
            }
            for (x, y, size, c) in cells.iter() {
                let min = view.to_pt(P2::new(*x, *y));
                let cell = Rect::from_min_size(min, Vec2::splat(view.len_pt(*size)));
                painter.rect_filled(cell, 0.0, egui_color(*c));
            }
        }
        ElementKind::Image { rect, rgba } => {
            // 纹理按 Arc 指针缓存（图元移动/缩放不重建；内容恒定——
            // 生成型位图不可变）。NEAREST 采样与导出层 nearest_scale_into
            // 同规则，码点像素锐利
            let key = std::sync::Arc::as_ptr(rgba) as usize;
            let tex = image_textures.entry(key).or_insert_with(|| {
                let color_image = egui::ColorImage::from_rgba_unmultiplied(
                    [rgba.width() as usize, rgba.height() as usize],
                    rgba.as_raw(),
                );
                painter.ctx().load_texture(
                    format!("elem-image-{key}"),
                    color_image,
                    egui::TextureOptions::NEAREST,
                )
            });
            painter.image(
                tex.id(),
                view.rect_pt(*rect),
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        ElementKind::Eraser { points } => {
            // 用原图纹理沿笔迹盖章，近似导出层的「原图回贴」
            let brush_pt = view.len_pt(e.eraser_brush());
            let (w, h) = (shot.width as f32, shot.height as f32);
            let stamp = |p: P2| {
                let center = view.to_pt(p);
                let rect = Rect::from_center_size(center, Vec2::splat(brush_pt * 2.0));
                let uv = Rect::from_min_max(
                    Pos2::new((p.x - e.eraser_brush()) / w, (p.y - e.eraser_brush()) / h),
                    Pos2::new((p.x + e.eraser_brush()) / w, (p.y + e.eraser_brush()) / h),
                );
                painter.image(texture.id(), rect, uv, Color32::WHITE);
            };
            match points.as_slice() {
                [] => {}
                [p] => stamp(*p),
                pts => {
                    let step = e.eraser_brush() * 0.6;
                    for seg in pts.windows(2) {
                        let (a, b) = (seg[0], seg[1]);
                        let n = (a.dist(b) / step).ceil().max(1.0) as i32;
                        for i in 0..=n {
                            let t = i as f32 / n as f32;
                            stamp(P2::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t));
                        }
                    }
                }
            }
        }
    }
}

fn draw_arrow(
    painter: &egui::Painter,
    view: View,
    from: P2,
    to: P2,
    width_px: f32,
    color: Color32,
    stroke: Stroke,
) {
    let len = from.dist(to);
    if len < 1.0 {
        return;
    }
    // 与 core render.rs 保持一致：max/min 而非 clamp，短箭头时避免 min>max panic
    let head = (width_px * 4.5).max(10.0).min(len * 0.5);
    let (ux, uy) = ((to.x - from.x) / len, (to.y - from.y) / len);
    let base = P2::new(to.x - ux * head, to.y - uy * head);
    let (px, py) = (-uy, ux);
    let half = head * 0.5;
    painter.line_segment([view.to_pt(from), view.to_pt(base)], stroke);
    painter.add(Shape::convex_polygon(
        vec![
            view.to_pt(to),
            view.to_pt(P2::new(base.x + px * half, base.y + py * half)),
            view.to_pt(P2::new(base.x - px * half, base.y - py * half)),
        ],
        color,
        Stroke::NONE,
    ));
}

fn draw_highlights(app: &SnipApp, painter: &egui::Painter, view: View) {
    if app.tool != Tool::Select {
        return;
    }
    if let Some(id) = app.hover.filter(|h| Some(*h) != app.selected) {
        if let Some(e) = app.doc.get(id) {
            painter.rect_stroke(
                view.rect_pt(e.bounds()).expand(4.0),
                2.0,
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(0xe5, 0x39, 0x35, 140)),
                StrokeKind::Outside,
            );
        }
    }
    if let Some(e) = app.selected.and_then(|id| app.doc.get(id)) {
        painter.rect_stroke(
            view.rect_pt(e.bounds()).expand(4.0),
            2.0,
            Stroke::new(1.5, ACCENT),
            StrokeKind::Outside,
        );
        for cp in e.control_points() {
            let p = view.to_pt(cp);
            painter.circle_filled(p, HANDLE_PT, Color32::WHITE);
            painter.circle_stroke(p, HANDLE_PT, Stroke::new(1.5, ACCENT));
        }
    }
}

// -------------------------------------------------------------- 文本编辑器

pub fn show_text_editor(app: &mut SnipApp, ctx: &egui::Context) {
    let Some(edit) = &mut app.text_edit else {
        return;
    };
    let Some(elem) = app.doc.get(edit.id) else {
        app.text_edit = None;
        return;
    };
    let (pos, style) = match &elem.kind {
        ElementKind::Text { pos, .. } => (*pos, elem.style),
        _ => {
            app.text_edit = None;
            return;
        }
    };
    // 预览模式画布 rect ≠ ctx.content_rect，用画布帧缓存的 last_view
    let view = app.last_view;
    let anchor = view.to_pt(pos);
    let font_pt = view.len_pt(style.font_size);

    let mut commit = false;
    let mut cancel = false;
    egui::Area::new(egui::Id::new("text-editor"))
        .fixed_pos(anchor)
        .show(ctx, |ui| {
            // 编辑态与提交后渲染对齐（WYSIWYG）：popup 与 TextEdit 边距全
            // 部显式置 0，编辑文字的排版起点 = 提交渲染起点（pos），提交后
            // 文字不跳位。此前编辑框自带 menu_margin+TextEdit margin（约
            // 10px），提交后文字上跳——用户感知为「绘制靠上」（2026-11-18）
            egui::Frame::popup(ui.style())
                .inner_margin(egui::Margin::same(0))
                .show(ui, |ui| {
                    let te = egui::TextEdit::multiline(&mut edit.buffer)
                        .font(FontId::proportional(font_pt))
                        .text_color(egui_color(style.color))
                        .margin(egui::Margin::same(0))
                        .desired_rows(1)
                        .desired_width(320.0)
                        .hint_text("输入文本…");
                    let r = ui.add(te);
                    // 只在未持有焦点时请求：egui 的 request_focus 会无条件
                    // interrupt_ime，每帧调用等于每帧销毁 IME 上下文，
                    // 中文输入法（fcitx5 等）的组合窗口刚弹出就被杀，无法输入中文
                    if !r.has_focus() {
                        r.request_focus();
                    }
                    ui.horizontal(|ui| {
                        if ui.button("确定 (Ctrl+Enter)").clicked()
                            || ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter))
                        {
                            commit = true;
                        }
                        if ui.button("取消").clicked()
                            || ui.input(|i| i.key_pressed(egui::Key::Escape))
                        {
                            cancel = true;
                        }
                    });
                });
        });

    if commit {
        app.commit_text_edit();
    } else if cancel {
        app.text_edit = None;
        app.doc.cancel_change();
    }
}

#[cfg(test)]
mod tests {
    use super::{double_click_action, DoubleClickAction, DOUBLE_CLICK_DIST_PT, DOUBLE_CLICK_SECS};
    use lscreen_core::Tool;

    /// 选择工具 + 无选中 + 未命中图元 = 复制退出；选区**内外**都算（v0.11.5：
    /// 用户主诉「双击选区外没反应」，而选区边界外的暗化区同样属于画布，
    /// 靠边界瞄准没必要）。其他工具或有选中/命中图元时让位给各自的语义。
    ///
    /// v0.11.7：选区**外**升级为与工具无关——暗化区不是任何工具的绘制
    /// 目标，保留第二击没有意义；选区内维持原语义不变。
    #[test]
    fn double_click_copy_requires_select_tool_no_selection_and_blank_hit() {
        // 删除的参数是 inside_region 的前身：以前只有传 true 才 Copy，
        // v0.11.5 起选区外的暗化区也算画布，v0.11.7 起不再挑工具
        // 选择工具 + 选区内空白：复制
        assert_eq!(
            double_click_action(Tool::Select, false, false, true),
            DoubleClickAction::Copy
        );
        // 选区内：绘图工具/有选中/命中图元均让位原语义
        assert_eq!(
            double_click_action(Tool::Rect, false, false, true),
            DoubleClickAction::None
        );
        assert_eq!(
            double_click_action(Tool::Select, true, false, true),
            DoubleClickAction::None
        );
        assert_eq!(
            double_click_action(Tool::Select, false, true, true),
            DoubleClickAction::None
        );
        // 选区外：任何工具、有选中、命中图元都复制——「就用当前选区出图」
        for tool in [
            Tool::Select,
            Tool::Rect,
            Tool::Ellipse,
            Tool::Arrow,
            Tool::Line,
            Tool::Curve,
            Tool::Marker,
            Tool::Text,
            Tool::Mosaic,
            Tool::Eraser,
        ] {
            assert_eq!(
                double_click_action(tool, false, false, false),
                DoubleClickAction::Copy
            );
        }
        assert_eq!(
            double_click_action(Tool::Rect, true, false, false),
            DoubleClickAction::Copy
        );
        assert_eq!(
            double_click_action(Tool::Rect, false, true, false),
            DoubleClickAction::Copy
        );
    }

    /// 自维护双击判定的阈值：两次释放间隔 0.35s 内 / 落点 8pt 内才算同一处双击。
    /// 锁住常量（两者都是 const，用 const block 断言避免编译期常量告警）——
    /// 它们是从 egui 内置 `double_clicked` 迁移过来的替代方案，放宽到 0.5s
    /// 会把「两次普通单击」也吃成双击。
    #[test]
    fn double_click_thresholds_are_human_paced() {
        const {
            assert!(
                DOUBLE_CLICK_SECS <= 0.4,
                "双击窗口太宽：两次独立单击会被误判成双击"
            );
            assert!(DOUBLE_CLICK_SECS >= 0.25, "双击窗口太窄：慢节奏双击会漏");
            assert!(
                DOUBLE_CLICK_DIST_PT >= 6.0 && DOUBLE_CLICK_DIST_PT <= 16.0,
                "位移容差超出手抖范围"
            );
        }
    }
}
