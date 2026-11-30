//! 截图历史（M11）：`~/.cache/lscreen/history/` 下存全尺寸 PNG 副本 +
//! `index.toml` 索引。托盘「历史」菜单项打开一个无边框自绘面板窗（Snipaste
//! 同款思路：原生菜单画不了缩略图，用自绘窗口展示缩略图网格）。
//!
//! 设计取舍：
//! - 存副本而非只记路径：历史要「再贴图 / 复制」必须能读到原图，而源文件
//!   可能被用户移动或删除；自包含副本保证历史永远可点开。
//! - 副本统一 PNG：录屏（GIF/MP4）本身无法进剪贴板/贴图，录制时另存一张首帧
//!   PNG（poster）作为副本，原文件路径存 `source` 供「打开目录并选中」定位。
//! - 索引用 TOML（项目已有 toml 依赖），避免为一份小索引引入 serde_json。
//! - 上限 `history_max`（默认 10，钳 1-50），追加后裁最旧；副本文件名按
//!   unix 毫秒时间戳，天然排序且无需计数器。

use std::collections::HashMap;
use std::fs::File;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui;
use egui::{Pos2, Rect, Vec2};
use serde::{Deserialize, Serialize};

use crate::export;

/// 历史条目来源类型，决定面板里单击的默认动作：
/// 截图/贴图 = 复制，录屏 = 打开目录并选中。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Shot,
    Pin,
    Record,
}

/// 一条历史记录。
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Item {
    /// 全尺寸 PNG 副本文件名（位于 history 目录内，不含路径）。
    pub filename: String,
    /// unix 秒时间戳，用于排序与显示。
    pub timestamp: u64,
    pub kind: Kind,
    /// 副本图像宽高（像素）。
    pub width: u32,
    pub height: u32,
    /// 源文件路径（录屏=实际 GIF/MP4 文件；截图/贴图=原保存路径）。
    /// 空 = 无独立源文件，「打开目录」指向副本自身。
    pub source: String,
    /// 上传后回填的 URL（M15）：空 = 未上传过。旧索引无此字段按空读入；
    /// 旧二进制读新索引按「未知字段忽略」跳过，双向兼容。
    #[serde(default)]
    pub url: String,
}

#[derive(Clone, Default, Debug, Serialize, Deserialize)]
struct Index {
    #[serde(default)]
    items: Vec<Item>,
}

/// 历史副本目录：缓存目录下的 `history/`（见 `config::cache_dir` 的理由）。
fn history_dir() -> PathBuf {
    // 测试注入：指向独立临时目录，避免动到开发者本机真实历史
    #[cfg(test)]
    if let Some(d) = TEST_DIR.lock().unwrap().clone() {
        return d;
    }
    crate::config::cache_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("history")
}

fn index_path() -> PathBuf {
    history_dir().join("index.toml")
}

/// 索引跨进程写互斥的锁文件（与单例锁分开：单例锁生命周期=面板进程，
/// 索引锁按操作短持有）。
fn index_lock_path() -> PathBuf {
    history_dir().join("index.lock")
}

// ---------------- 跨进程文件锁（flock / LockFileEx）
//
// 语义：句柄存活期间持锁，drop/进程退出即释放——崩溃由内核回收，不会留
// stale 锁，比「PID 文件 + 存活探测」可靠（后者会被 PID 复用误判成存活，
// 把用户锁死在「面板永远打不开」上）。

/// 独占文件锁句柄。
struct FileLock(File);

impl FileLock {
    /// 打开（不存在则创建）并尝试**非阻塞**独占锁定。
    /// `Ok(Some(_))` = 拿到；`Ok(None)` = 被别的进程/句柄持有；`Err` = IO 失败。
    fn try_lock(path: &std::path::Path) -> std::io::Result<Option<FileLock>> {
        let f = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(path)?;
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let r = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if r != 0 {
                let e = std::io::Error::last_os_error();
                return if e.kind() == std::io::ErrorKind::WouldBlock {
                    Ok(None)
                } else {
                    Err(e)
                };
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::{
                LockFileEx, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY,
            };
            let mut ov: windows_sys::Win32::System::IO::OVERLAPPED = unsafe { std::mem::zeroed() };
            let r = unsafe {
                LockFileEx(
                    f.as_raw_handle(),
                    LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                    0,
                    u32::MAX,
                    u32::MAX,
                    &mut ov,
                )
            };
            if r == 0 {
                let e = std::io::Error::last_os_error();
                // ERROR_LOCK_VIOLATION = 已被锁定（等价 flock 的 EWOULDBLOCK）
                return if e.raw_os_error() == Some(33) {
                    Ok(None)
                } else {
                    Err(e)
                };
            }
        }
        Ok(Some(FileLock(f)))
    }

    /// 通过持锁句柄写 PID（同句柄读写不受自身锁影响；仅供人工诊断）。
    fn write_pid(&mut self, pid: u32) -> std::io::Result<()> {
        use std::io::{Seek, Write};
        let f = &mut self.0;
        f.rewind()?;
        f.set_len(0)?;
        f.write_all(format!("{pid}\n").as_bytes())?;
        f.flush()
    }
}

/// 拿索引写锁（短等待重试，避免面板删除与 CLI 落盘交叠时直接放弃）。
/// 返回 None = 1s 内拿不到/IO 失败——继续无锁执行，保留旧的尽力而为
/// 语义（锁是防丢条目的优化，不是硬前置条件）。
fn lock_index() -> Option<FileLock> {
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        match FileLock::try_lock(&index_lock_path()) {
            Ok(Some(l)) => return Some(l),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            _ => return None,
        }
    }
}

/// 缓存目录下的运行期小文件（单例锁 / 唤起信号）。锁与信号都是纯运行期
/// 状态，和历史副本一样属于「可随时删掉」的东西，放 cache 而非 config。
fn runtime_path(name: &str) -> PathBuf {
    // 测试注入：与 history_dir() 同款。生产写锁前有 create_dir_all 兜底，
    // 但测试直接 fs::write(lock_path())——不注入就会写真实 cache 目录：
    // 全新 CI runner 上该目录不存在而 NotFound，本机上则会动到正在运行的
    // 面板的锁文件。
    #[cfg(test)]
    if let Some(d) = TEST_DIR.lock().unwrap().clone() {
        return d.join(name);
    }
    crate::config::cache_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(name)
}

/// 单例锁：内容为持锁进程 PID。
fn lock_path() -> PathBuf {
    runtime_path("history.lock")
}

/// 「把已开的面板提到前台」的信号文件。第二个进程发现单例已被占用时创建它，
/// 运行中的面板轮询到就把自己 Focus 出来并删掉它。
///
/// 用文件而不是 D-Bus/socket：面板本就靠轮询 `index.toml` mtime 刷新列表，
/// 复用同一条轮询即可，不必为一个「跳到前台」的信号引入 IPC 依赖。
fn raise_path() -> PathBuf {
    runtime_path("history.raise")
}

/// 「退出面板」信号文件。托盘退出时创建它，运行中的面板轮询到就关自己——
/// 面板是托盘 spawn 的独立进程，托盘退出不会自动带走它（用户困惑「退出了
/// 托盘历史还在」）。复用面板已有的轮询，不引入额外 IPC。
fn quit_path() -> PathBuf {
    runtime_path("history.quit")
}

/// 上次面板几何（位置+大小，egui 逻辑坐标）的持久化文件：面板被拖到哪儿、
/// 拉成多大，下次就原样打开。用户对「弹窗每次都跳回默认角/默认大小」的
/// 感知就是「位置乱」——记忆让第二次及以后的开窗完全可预期。
fn pos_path() -> PathBuf {
    runtime_path("history.pos")
}

/// 面板窗口最小尺寸（与 `run_history` 的 `with_min_inner_size` 保持一致，
/// 恢复记忆大小时钳住下限）。
pub const MIN_W: f32 = 240.0;
pub const MIN_H: f32 = 200.0;

/// 记忆大小的宽松上限：拿不到桌面信息时的兜底，正常屏幕远小于此。
const MAX_SIDE: f32 = 4096.0;

/// 读回上次面板几何，格式 "x,y,w,h"（v0.8.1 及更早只有 "x,y"，视为无
/// 大小记忆，大小回退默认值）。容错解析，任何坏数据都当无记忆处理。
pub fn load_saved_geometry() -> (Option<Pos2>, Option<Vec2>) {
    let Ok(text) = std::fs::read_to_string(pos_path()) else {
        return (None, None);
    };
    let mut it = text.trim().split(',');
    // 逐段解析有限 f32；不足两段 = 连位置都没有，整条记忆作废
    let mut next = || {
        it.next()
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
    };
    let (Some(x), Some(y)) = (next(), next()) else {
        return (None, None);
    };
    let pos = Some(Pos2::new(x, y));
    let size = match (next(), next()) {
        (Some(w), Some(h)) if w >= MIN_W && h >= MIN_H => Some(Vec2::new(w, h)),
        _ => None,
    };
    (pos, size)
}

/// 持久化面板几何。写失败静默：丢一次记忆只是回退默认摆放，不值得报错。
fn save_geometry(pos: Pos2, size: Vec2) {
    let p = pos_path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(
        p,
        format!("{:.1},{:.1},{:.1},{:.1}\n", pos.x, pos.y, size.x, size.y),
    );
}

/// 把记忆大小钳到合法范围：下限 = 最小窗口尺寸，上限 = 桌面（窗口比整个
/// 桌面还大没有意义；改分辨率后旧记忆可能超了）。桌面拿不到时用宽松上限。
pub fn clamp_size(size: Vec2, desktop: Option<Rect>) -> Vec2 {
    let (max_w, max_h) = match desktop {
        Some(d) => (d.width().max(MIN_W), d.height().max(MIN_H)),
        None => (MAX_SIDE, MAX_SIDE),
    };
    Vec2::new(size.x.clamp(MIN_W, max_w), size.y.clamp(MIN_H, max_h))
}

/// 物理（capture 系）像素 → egui 逻辑坐标的换算比例。
/// Windows 的 xcap 返回物理像素，而 `ViewportCommand::OuterPosition` 吃
/// egui 逻辑坐标——不换算的话 DPI≠100% 的机器上位置整体偏移 scale 倍，
/// 窗口直接飞出屏幕（旧版三平台位置乱的根因）。macOS 的
/// `CGDisplayBounds` 本身就是逻辑点，不能除。
fn logical_scale(ctx: &egui::Context) -> f32 {
    if cfg!(target_os = "macos") {
        1.0
    } else {
        ctx.input(|i| i.viewport().native_pixels_per_point)
            .unwrap_or(1.0)
            .max(0.1)
    }
}

/// 虚拟桌面（全部显示器并集）的 egui 逻辑矩形，供校验记忆位置仍可见。
fn desktop_rect(ctx: &egui::Context) -> Option<Rect> {
    let s = logical_scale(ctx);
    let (x, y, w, h) = lscreen_capture::monitor_bounds()?;
    Some(Rect::from_min_size(
        Pos2::new(x as f32 / s, y as f32 / s),
        Vec2::new(w as f32 / s, h as f32 / s),
    ))
}

/// 窗口与桌面是否仍有交集（各向外放 40pt 容差，保住可抓拖的标题区）。
/// 记忆位置悬在桌面外（拔了副屏/改了分辨率）时宁可不恢复，免得窗口
/// 「打开即消失」。
fn placement_visible(pos: Pos2, size: Vec2, desktop: Rect) -> bool {
    let win = Rect::from_min_size(pos, size);
    let d = desktop.expand(40.0);
    win.min.x < d.max.x && win.max.x > d.min.x && win.min.y < d.max.y && win.max.y > d.min.y
}

/// 首次打开（无有效记忆）的默认摆放：贴主屏角、避开系统栏。
/// - macOS：右上角、菜单栏下方（标准 24pt / 刘海 37pt，取 40 覆盖两者）
/// - Windows/Linux：右下角、任务栏/dock 上方（典型栏高 48 + 边距 8）
///
/// 全程 egui 逻辑坐标（`logical_scale` 换算），DPI 无关。
fn default_pos(ctx: &egui::Context, panel: Vec2) -> Option<Pos2> {
    let s = logical_scale(ctx);
    let (dx, dy, dw, dh) = lscreen_capture::primary_monitor_bounds()?;
    let (dx, dy, dw, dh) = (dx as f32 / s, dy as f32 / s, dw as f32 / s, dh as f32 / s);
    let x = dx + dw - panel.x - 8.0;
    let y = if cfg!(target_os = "macos") {
        dy + 40.0
    } else {
        dy + dh - panel.y - 56.0
    };
    Some(Pos2::new(x.max(dx), y.max(dy)))
}

/// 请求关闭正在运行的历史面板（托盘退出时调用）。留下信号文件，面板轮询到
/// 即自行关闭。无面板运行时该文件由下一次 `acquire_single_instance` 清掉，
/// 不会误关新面板。
pub fn request_quit() {
    let p = quit_path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&p, b"1");
}

/// 打开历史面板前先抢单例锁。已有活着的面板则**留下唤起信号**并返回 false，
/// 调用方应立即退出——那个面板会自己跳到前台（连按热键不再像「没反应」）。
/// 若调用方要的是 toggle（再按一次收起），可紧接着调用 [`request_quit`]：
/// 面板轮询时 quit 优先于 raise，会直接关闭而不先跳前台（见 run_history）。
///
/// 实现为 flock/LockFileEx 句柄锁（存全局，进程退出自动释放）：崩溃不会
/// 留 stale 锁，也不受 PID 复用误判影响。锁文件内的 PID 仅供人工诊断。
pub fn acquire_single_instance() -> bool {
    let lock = lock_path();
    if let Some(dir) = lock.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut slot = INSTANCE_LOCK.lock().unwrap();
    if slot.is_some() {
        return true; // 本进程已持锁（理论不可达：单例入口只走一次）
    }
    // flock 冲突可能是瞬时假冲突：多线程 fd 高速更替下，「close 旧句柄后
    // 立刻重开同一路径」偶尔 EWOULDBLOCK，此刻系统里并没有真实持有者
    //（测试环境可稳定复现）。与 lock_index 同款短重试：真持有者会一直
    // 持续到超时（走唤起信号路径，语义不变），假冲突微秒级消散、重试即
    // 拿到——也顺带修复了「快速关面板再立刻打开打不开」的真实场景。
    let deadline = Instant::now() + Duration::from_millis(150);
    loop {
        match FileLock::try_lock(&lock) {
            Ok(Some(mut l)) => {
                let _ = l.write_pid(std::process::id());
                // 顺手清掉上次会话残留的唤起与退出信号，免得新面板刚开就自我
                // Focus 或立刻自关。
                let _ = std::fs::remove_file(raise_path());
                let _ = std::fs::remove_file(quit_path());
                *slot = Some(l);
                return true;
            }
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Ok(None) => {
                // 活着的持有者：留唤起信号让它上前台
                let _ = std::fs::write(raise_path(), b"1");
                return false;
            }
            Err(_) => return false, // IO 异常：宁可放过也不锁死用户
        }
    }
}

/// 释放单例锁（窗口正常关闭时调用）：丢弃句柄即解锁。刻意不删锁文件——
/// 「解锁后删除」与「下一个实例 create+lock」之间存在经典竞态（两个进程
/// 各持不同 inode 的锁），留一个零字节文件无害。
pub fn release_single_instance() {
    drop(INSTANCE_LOCK.lock().unwrap().take());
    // 连带清掉可能刚落下、已经没人消费的唤起信号
    let _ = std::fs::remove_file(raise_path());
}

/// 本进程持有的单例锁句柄（进程存活期间常驻）。
static INSTANCE_LOCK: std::sync::Mutex<Option<FileLock>> = std::sync::Mutex::new(None);

/// 轮询唤起信号：有则消费掉（删文件）并返回 true。
fn take_raise_request() -> bool {
    let p = raise_path();
    if p.exists() {
        let _ = std::fs::remove_file(&p);
        return true;
    }
    false
}

/// 轮询退出信号：有则消费掉（删文件）并返回 true。
fn take_quit_request() -> bool {
    let p = quit_path();
    if p.exists() {
        let _ = std::fs::remove_file(&p);
        return true;
    }
    false
}

fn now() -> (u64, u64) {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    (d.as_millis() as u64, d.as_secs())
}

fn load_index() -> Index {
    let path = index_path();
    match std::fs::read_to_string(&path) {
        Ok(text) => toml::from_str(&text).unwrap_or_default(),
        Err(_) => Index::default(),
    }
}

/// 索引落盘走「同目录临时文件 + rename 原子替换」：GUI 保存与 CLI 落盘
/// 并发时，正在轮询 mtime 的历史面板只会看到旧版或新版完整 TOML，绝不会
/// 读到半截内容（直接 write 是 truncate-再写，读者可能撞上空/残文件）。
/// rename 在同一文件系统上原子（POSIX 语义；Windows 侧 std 底层用
/// MOVEFILE_REPLACE_EXISTING，同样替换目标）。临时文件名带 PID：两个进程
/// 同时写索引也不会互踩对方的临时文件。rename 失败（极端如目录只读）时
/// 退回直接写，保留原先的尽力而为语义。
fn save_index(index: &Index) {
    let path = index_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(text) = toml::to_string_pretty(index) {
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        let renamed = std::fs::write(&tmp, &text).and_then(|_| std::fs::rename(&tmp, &path));
        if renamed.is_err() {
            let _ = std::fs::remove_file(&tmp);
            let _ = std::fs::write(&path, text);
        }
    }
}

/// 读回全部历史条目，按时间倒序（最新在前）。
pub fn list() -> Vec<Item> {
    let mut items = load_index().items;
    items.sort_by_key(|a| std::cmp::Reverse(a.timestamp));
    items
}

/// 某条记录对应的副本文件路径（history 目录内）。
pub fn file_path(item: &Item) -> PathBuf {
    history_dir().join(&item.filename)
}

/// 历史索引 `index.toml` 的 mtime：面板轮询据此检测新截图、刷新列表。
pub fn index_mtime() -> Option<std::time::SystemTime> {
    index_path().metadata().ok().and_then(|m| m.modified().ok())
}

/// 记录一张已编码为 RGBA 的图片到历史，返回新建条目的副本文件名（供成功
/// 后回填 url，如 M20 图床上传）。`source` 为可选源文件路径
/// （录屏传实际视频文件，其余传 None 即用副本自身）。
pub fn record_rgba_named(
    rgba: &[u8],
    w: u32,
    h: u32,
    kind: Kind,
    source: Option<&std::path::Path>,
) -> Option<String> {
    let img = image::RgbaImage::from_raw(w, h, rgba.to_vec())?;
    let mut png = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    record_png(
        &png,
        kind,
        source,
        w,
        h,
        crate::config::Config::load().history_max(),
    )
}

/// `record_rgba_named` 的忽略返回值版（历史行为不变，调用方不关心副本名）。
pub fn record_rgba(rgba: &[u8], w: u32, h: u32, kind: Kind, source: Option<&std::path::Path>) {
    let _ = record_rgba_named(rgba, w, h, kind, source);
}

/// 记录一个已落盘的图片文件（PNG）到历史：解码 → 复制为 PNG 副本。
/// `source` 为源文件路径（录屏传实际 GIF/MP4 文件）；MP4 无法解码，
/// 调用方应传录制时另存的首帧 poster PNG。
/// 返回新建条目的副本文件名（失败 None）——上传流程拿它回填 `url`。
pub fn record_file(
    path: &std::path::Path,
    kind: Kind,
    source: Option<&std::path::Path>,
) -> Option<String> {
    let Ok(img) = image::open(path) else {
        return None;
    };
    let img = img.into_rgba8();
    let (w, h) = (img.width(), img.height());
    let mut png = Vec::new();
    if img
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .is_err()
    {
        return None;
    }
    record_png(
        &png,
        kind,
        source,
        w,
        h,
        crate::config::Config::load().history_max(),
    )
}

/// 追加一条历史记录并裁到 `history_max` 上限。png 为副本字节。
/// max 由公开入口从配置读取后传入：内部函数不碰用户配置，
/// 测试也因此不依赖宿主机的 config.toml（否则本机改过上限会漂移）。
/// 返回新建条目的副本文件名（失败 None）。
fn record_png(
    png: &[u8],
    kind: Kind,
    source: Option<&std::path::Path>,
    w: u32,
    h: u32,
    max: usize,
) -> Option<String> {
    let dir = history_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return None;
    }
    let (millis, secs) = now();
    // 同毫秒撞名时追加序号，绝不清掉旧副本（同秒两次保存的既有语义）
    let mut filename = format!("{millis}.png");
    let mut n = 1u32;
    while dir.join(&filename).exists() {
        filename = format!("{millis}_{n}.png");
        n += 1;
    }
    if std::fs::write(dir.join(&filename), png).is_err() {
        return None;
    }

    // 跨进程写锁：GUI 落盘与面板删除并发时，无锁的 load→push→save 会
    // 后写覆盖先写，丢掉先写者的条目（副本变孤儿、永不清理）
    let _guard = lock_index();
    let mut index = load_index();
    index.items.push(Item {
        filename: filename.clone(),
        timestamp: secs,
        kind,
        width: w,
        height: h,
        source: source.map(|p| p.display().to_string()).unwrap_or_default(),
        url: String::new(),
    });
    trim(&mut index, max);
    save_index(&index);
    Some(filename)
}

/// 回填上传 URL 到指定副本文件名的条目（上传成功后调用，GUI 流程用——
/// record_file 的返回值即此参数）。与面板删除共用同一把跨进程写锁。
pub fn set_url(copy_filename: &str, url: &str) {
    let _guard = lock_index();
    let mut index = load_index();
    if let Some(item) = index.items.iter_mut().find(|i| i.filename == copy_filename) {
        item.url = url.to_string();
        save_index(&index);
    }
}

/// 按源文件路径回填上传 URL（CLI `lscreen upload <file>` 用：上传的文件
/// 不在本进程产生，只能靠 source 匹配）。同一文件多次入历史则全部回填。
pub fn set_url_by_source(source: &std::path::Path, url: &str) {
    let s = source.display().to_string();
    let _guard = lock_index();
    let mut index = load_index();
    let mut hit = false;
    for item in index.items.iter_mut().filter(|i| i.source == s) {
        item.url = url.to_string();
        hit = true;
    }
    if hit {
        save_index(&index);
    }
}

/// 历史副本占用的总字节数（用于面板顶栏显示「历史 · 12 张 · 3.4 MB」，
/// 让「该清了」这件事在 UI 上可见，而不是等用户自己去翻磁盘）。
pub fn total_bytes() -> u64 {
    let dir = history_dir();
    load_index()
        .items
        .iter()
        .filter_map(|i| dir.join(&i.filename).metadata().ok())
        .map(|m| m.len())
        .sum()
}

/// 清空全部历史：删掉所有副本文件与索引。返回删掉的条目数。
/// 只删索引里登记过的文件，不 `rm -rf` 整个目录——避免误删同目录下的
/// 其它东西（例如未来可能加的缩略图缓存）。
pub fn clear_all() -> usize {
    let dir = history_dir();
    // 与 record_png 同一把索引写锁（load→清→save 也是 read-modify-write）
    let _guard = lock_index();
    let index = load_index();
    let n = index.items.len();
    for item in &index.items {
        let _ = std::fs::remove_file(dir.join(&item.filename));
    }
    save_index(&Index::default());
    n
}

/// 裁到 history_max：按时间戳倒序保留前 N，删除被裁条目的副本文件。
/// max 由调用方传入（生产路径来自配置；测试直接给数，不依赖宿主机的
/// 用户配置——否则开发者本机改过 history_max 会导致测试结果漂移）。
fn trim(index: &mut Index, max: usize) {
    if index.items.len() <= max {
        return;
    }
    index.items.sort_by_key(|a| std::cmp::Reverse(a.timestamp));
    let removed = index.items.split_off(max);
    let dir = history_dir();
    for item in removed {
        let _ = std::fs::remove_file(dir.join(&item.filename));
    }
}

// ---------------------------------------------------------------- 历史面板窗

/// 缩略图边长上限（长边缩到 256，等比缩放）。
const THUMB: u32 = 256;
/// 列表里缩略图的固定高度（逻辑点）：图片按此高成等比缩放，行高一致，
/// 与右侧时间/类型标签对齐。图片是主角，保持较高的固定高度。
const THUMB_H: f32 = 120.0;
/// 右栏宽度上限（类型/时间/分辨率各一行）。实际取「图片实际宽度」与
/// 此上限的较小值：横版图填满行宽时右栏收到上限，竖版窄图时右栏跟着
/// 收窄——图片永远是行内最大元素，文字只是配角。
const META_W: f32 = 76.0;
/// 行与行之间的垂直间距：强调色悬停框会外扩 2px，无间距时会压到相邻行。
const ROW_GAP: f32 = 12.0;

/// 历史面板（Snipaste 式自绘弹窗）：无边框浮窗 + 缩略图列表，悬停 Tooltip +
/// 右键菜单（贴图/打开目录/删除），单击按类型复制或定位；鼠标可拖拽滚动。
pub struct HistoryApp {
    items: Vec<Item>,
    /// 文件名 → 纹理缓存（缩略图，首次显示时加载）
    thumbs: HashMap<String, egui::TextureHandle>,
    /// 已关闭（点右上角 X）：下一帧发 Close
    close: bool,
    /// 复制成功后复制面板随配置关闭（history_close_after_copy）
    close_after_copy: bool,
    /// 操作反馈 toast：“已复制 / 复制失败 …”
    toast: Option<(String, f64)>,
    /// 上次读到索引 mtime（每小时/每次变更才重载）
    last_mtime: Option<std::time::SystemTime>,
    /// 副本总体积（顶栏显示，随索引变更刷新）
    bytes: u64,
    /// 「清空」已按一次，等二次确认（再点一次才真删；移开鼠标即取消）
    confirm_clear: bool,
    /// 上次轮询唤起信号的时刻（限流，别每帧都去戳文件系统）
    last_raise_poll: Instant,
    /// 上次会话记住的面板位置（egui 逻辑坐标），首帧优先恢复
    saved_pos: Option<Pos2>,
    /// 上次会话记住的面板大小（构建期 with_inner_size 已生效，这里留作
    /// place_once 的桌面校验/修正）
    saved_size: Option<Vec2>,
    /// 首帧定位是否已发（OuterPosition 只发一次；WM 初值不算数）
    placed: bool,
    /// 发出定位命令的时刻：OuterPosition 异步生效，1s 内不落盘，防止把
    /// WM 的临时初值当作用户位置写进记忆
    placed_at: Instant,
    /// 最近一次落盘的几何（位置或大小 >0.5pt 变化才写，避免每 300ms 空写）
    last_saved: Option<(Pos2, Vec2)>,
    /// 当前配置文件 mtime，用于热加载主题。
    last_config_mtime: Option<std::time::SystemTime>,
}

impl HistoryApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        crate::apply_window_class(cc);
        let cfg = crate::config::Config::load();
        crate::theme::apply(&cc.egui_ctx, cfg.theme);
        // 独立进程必须自己挂中文字体，否则按钮/toast 中文显示为方框。
        // 与 pin.rs 同一套校验再安装。
        if let Some(bytes) = crate::font::load_system_font() {
            if lscreen_core::render::Renderer::new(Some(bytes.clone())).has_font() {
                crate::font::setup_egui_fonts(&cc.egui_ctx, bytes);
            }
        }
        let (pos, size) = load_saved_geometry();
        Self {
            items: list(),
            thumbs: HashMap::new(),
            close: false,
            close_after_copy: cfg.history_close_after_copy,
            toast: None,
            last_mtime: index_mtime(),
            bytes: total_bytes(),
            confirm_clear: false,
            last_raise_poll: Instant::now(),
            // 记忆几何：大小已在 main.rs 构建期生效（with_inner_size），
            // 这里取位置+大小供 place_once 做桌面校验与修正
            saved_pos: pos,
            saved_size: size,
            placed: false,
            placed_at: Instant::now(),
            last_saved: None,
            last_config_mtime: crate::config::config_path()
                .and_then(|p| std::fs::metadata(p).ok()?.modified().ok()),
        }
    }

    /// 首帧把窗口摆到正确位置，只执行一次：
    /// 1. 有上次记住的位置且仍落在桌面内 → 原位恢复（用户拖到哪儿、下次
    ///    开在哪儿）；
    /// 2. 否则按平台默认贴主屏角（避开菜单栏/任务栏/dock）。
    ///
    /// 用运行时 `ViewportCommand::OuterPosition`（egui 逻辑坐标）而非构建期
    /// `with_position`：后者吃逻辑坐标，而 capture 只能给物理像素，DPI≠100%
    /// 的机器上必然错位；运行时命令按 egui 自己的 scale 换算，三平台自洽。
    /// 大小则在构建期 `with_inner_size` 恢复（记忆值本身就是 egui 逻辑坐标，
    /// 无 DPI 坑）；这里再按真实桌面钳一次——构建期拿不到显示器信息，只能
    /// 宽松钳，分辨率变更后的旧记忆可能仍超桌面。
    fn place_once(&mut self, ctx: &egui::Context) {
        if self.placed {
            return;
        }
        self.placed = true;
        self.placed_at = Instant::now();
        let desktop = desktop_rect(ctx);
        let size = ctx
            .input(|i| i.viewport().outer_rect)
            .map(|r| r.size())
            .unwrap_or_else(|| Vec2::new(280.0, 420.0));
        // 记忆大小超桌面：按桌面钳正（构建期已设的窗口会随之调整）
        if let Some(saved) = self.saved_size {
            let clamped = clamp_size(saved, desktop);
            if clamped != saved && (clamped - size).length() > 0.5 {
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(clamped));
            }
        }
        // 可见性校验用恢复后的实际大小（saved_size 优先），而不是默认大小
        let effective = self.saved_size.map_or(size, |s| clamp_size(s, desktop));
        let target = self
            .saved_pos
            .filter(|&p| desktop.is_none_or(|d| placement_visible(p, effective, d)))
            .or_else(|| default_pos(ctx, effective));
        if let Some(pos) = target {
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
        }
    }

    /// 心跳里顺带落盘当前窗口几何（300ms 节流 + 变化阈值，拖动/缩放结束后
    /// 很快稳定在最终值）。最小化时 egui 保持旧 outer_rect，不会写坏记忆。
    fn persist_geometry(&mut self, ctx: &egui::Context) {
        if !self.placed || self.placed_at.elapsed() < Duration::from_secs(1) {
            return;
        }
        if let Some(outer) = ctx.input(|i| i.viewport().outer_rect) {
            let changed = self.last_saved.is_none_or(|(p, s)| {
                p.distance(outer.min) > 0.5 || (s - outer.size()).length() > 0.5
            });
            if changed {
                self.last_saved = Some((outer.min, outer.size()));
                save_geometry(outer.min, outer.size());
            }
        }
    }

    /// 索引 mtime 变化才重载列表（新截图/贴图落盘后面板自动出现新项）。
    fn refresh_if_changed(&mut self) {
        let m = index_mtime();
        if m != self.last_mtime {
            self.last_mtime = m;
            self.items = list();
            self.thumbs.clear();
            self.bytes = total_bytes();
        }
    }

    fn refresh_config_if_changed(&mut self, ctx: &egui::Context) {
        let mtime =
            crate::config::config_path().and_then(|p| std::fs::metadata(p).ok()?.modified().ok());
        if mtime != self.last_config_mtime {
            self.last_config_mtime = mtime;
            let cfg = crate::config::Config::load();
            self.close_after_copy = cfg.history_close_after_copy;
            crate::theme::apply(ctx, cfg.theme);
        }
    }

    /// 轮询唤起信号：热键再次按下时第二个进程会留下信号文件，这里读到就把
    /// 窗口提到前台（取消最小化 + 显示 + Focus）。
    ///
    /// 必须自己 `request_repaint_after` 保持心跳：窗口在后台时没有输入事件，
    /// eframe 不会主动重绘，光靠事件驱动永远轮询不到信号——这正是「按了热键
    /// 像没反应」的根因。300ms 一次对用户是即时的，开销也只是一次 stat。
    fn poll_raise(&mut self, ctx: &egui::Context) {
        const POLL: Duration = Duration::from_millis(300);
        if self.last_raise_poll.elapsed() >= POLL {
            self.last_raise_poll = Instant::now();
            self.refresh_config_if_changed(ctx);
            // 退出信号优先：托盘退出时留下，面板轮询到即自关（Drop 会清锁）
            if take_quit_request() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return;
            }
            if take_raise_request() {
                // 顺序有讲究：先取消最小化并确保可见，Focus 才有窗口可聚焦
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
            // 同一条心跳顺带记忆窗口几何（节流见 persist_geometry 注释）
            self.persist_geometry(ctx);
        }
        ctx.request_repaint_after(POLL);
    }

    /// 体积人类可读（顶栏用，只到 MB 量级够了）。
    fn human_size(bytes: u64) -> String {
        const MB: f64 = 1024.0 * 1024.0;
        const KB: f64 = 1024.0;
        if bytes as f64 >= MB {
            format!("{:.1} MB", bytes as f64 / MB)
        } else {
            format!("{:.0} KB", (bytes as f64 / KB).max(1.0))
        }
    }

    /// 缩略图纹理（懒加载 + 缓存）。
    fn thumb(&mut self, ctx: &egui::Context, item: &Item) -> egui::TextureHandle {
        if let Some(t) = self.thumbs.get(&item.filename) {
            return t.clone();
        }
        let path = file_path(item);
        let color = match image::open(&path).ok() {
            Some(img) => {
                let img = image::imageops::thumbnail(&img, THUMB, THUMB);
                let (w, h) = (img.width() as usize, img.height() as usize);
                egui::ColorImage::from_rgba_unmultiplied([w, h], img.as_raw())
            }
            None => egui::ColorImage::from_rgba_unmultiplied([1, 1], &[0x44, 0x44, 0x44, 0xff]),
        };
        let tex = ctx.load_texture(&item.filename, color, Default::default());
        self.thumbs.insert(item.filename.clone(), tex.clone());
        tex
    }

    /// 复制副本到剪贴板：成功/失败都有可见反馈（toast），返回是否成功供
    /// `history_close_after_copy` 决定是否关面板。
    fn copy_item(&mut self, ctx: &egui::Context, item: &Item) -> bool {
        let ok = match image::open(file_path(item)) {
            Ok(img) => {
                let img = img.into_rgba8();
                let (w, h) = (img.width(), img.height());
                export::copy_to_clipboard(img.as_raw(), w, h).is_ok()
            }
            Err(_) => false,
        };
        if ok {
            self.toast(ctx, "已复制到剪贴板");
        } else {
            self.toast(ctx, "复制失败：副本文件无法读取或剪贴板不可用");
        }
        ok
    }

    /// 打开源文件所在目录并选中（右键「打开目录」用）。
    /// 尽力而为：打开失败也弹提示，不让用户点了毫无反馈。
    fn open_item(&mut self, ctx: &egui::Context, item: &Item) {
        let target = resolve_source(item).unwrap_or_else(|| file_path(item));
        if target.exists() {
            export::open_and_select(&target);
            self.toast(ctx, format!("已打开所在目录: {}", short_dir(&target)));
        } else {
            // 文件已不存在：打开其父目录（若还在）
            let dir = target.parent().map(PathBuf::from);
            if let Some(dir) = dir.filter(|d| d.is_dir()) {
                export::open_in_file_manager(&dir);
                self.toast(ctx, format!("文件不存在，已打开目录: {}", short_dir(&dir)));
            } else {
                self.toast(ctx, "文件不存在，且父目录也已删除");
            }
        }
    }

    /// 录屏单击：用系统默认程序播放实际视频（GIF/MP4），而不是打开缩略图副本。
    /// 视频路径来自 `source`（录制时记的实际产物）；`source` 为空或文件已删
    /// （M11 之前的旧条目）时退化为打开目录，至少给用户一个去处。
    fn play_item(&mut self, ctx: &egui::Context, item: &Item) {
        if let Some(path) = resolve_source(item) {
            export::open_with_default(&path);
            self.toast(ctx, format!("已在默认播放器打开: {}", short_dir(&path)));
            return;
        }
        // 视频已被移动/删除：明确说清原因再退化。之前只说「文件不存在」，
        // 用户看到的是打开了缩略图目录，会误以为「录屏点击又坏了」
        if item.source.is_empty() {
            self.toast(ctx, "该条无视频记录（旧版历史），已打开副本目录");
            let copy = file_path(item);
            if let Some(dir) = copy.parent().filter(|d| d.is_dir()) {
                export::open_in_file_manager(dir);
            }
            return;
        }
        let src = PathBuf::from(&item.source);
        match src.parent().filter(|d| d.is_dir()) {
            Some(dir) => {
                export::open_in_file_manager(dir);
                self.toast(
                    ctx,
                    format!("视频已删除，已打开原目录: {}", short_dir(&src)),
                );
            }
            None => self.toast(ctx, "视频已删除，原目录也不存在了"),
        }
    }

    fn pin_item(&self, item: &Item) {
        // spawn 独立贴图进程（与托盘同款：用完即退，脱离本窗口生命周期）
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let _ = std::process::Command::new(exe)
            .args(["pin", "-i"])
            .arg(file_path(item))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }

    fn toast(&mut self, ctx: &egui::Context, msg: impl Into<String>) {
        self.toast = Some((msg.into(), ctx.input(|i| i.time) + 2.5));
    }

    /// 面板底部居中反馈条（复制/定位结果），同 pin.rs 的 toast。
    /// 用 `constrain_to(panel_rect)` 钉在面板矩形内（Area 默认锚点是全屏
    /// content_rect，不约束会跑到屏幕底部）。
    fn show_toast(&mut self, ctx: &egui::Context, panel_rect: Rect) {
        let Some((msg, until)) = self.toast.clone() else {
            return;
        };
        if ctx.input(|i| i.time) > until {
            self.toast = None;
            return;
        }
        egui::Area::new(egui::Id::new("history-toast"))
            .order(egui::Order::Foreground)
            .constrain_to(panel_rect)
            // 底部居中：pivot 定 area 的锚点（默认是左上角），fixed_pos 用面板底中点
            .pivot(egui::Align2::CENTER_BOTTOM)
            .fixed_pos(Pos2::new(panel_rect.center().x, panel_rect.max.y - 8.0))
            .show(ctx, |ui| {
                // 与配置面板同一套 Toast 观感：底色跟随主题（历史面板通常压在
                // 截图内容之上，半透明黑在浅色下同样突兀），文字用主文字令牌
                egui::Frame::popup(ui.style())
                    .fill(crate::theme::toast_fill(ui.visuals()))
                    .stroke(egui::Stroke::new(
                        1.0,
                        crate::theme::accent_line(ui.visuals()),
                    ))
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(msg).color(ui.visuals().text_color()),
                            )
                            .wrap_mode(egui::TextWrapMode::Extend),
                        );
                    });
            });
        ctx.request_repaint();
    }
}

impl Drop for HistoryApp {
    fn drop(&mut self) {
        // 正常关闭时释放单例锁，让下一次快捷键能立刻重开；只剩 PID 比对，
        // 误读不到别的实例刚写入的锁。
        release_single_instance();
    }
}

impl eframe::App for HistoryApp {
    /// 同 settings_ui：默认清屏色是恒定黑，浅色主题下透明面板后露黑底。
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        visuals.panel_fill.to_normalized_gamma_f32()
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.place_once(&ctx);
        self.refresh_if_changed();
        self.poll_raise(&ctx);

        // 顶栏：标题 + 计数（左）· 关闭（右，Painter 手绘 X——✕ 字符在 egui 内置
        // 字体里无字形会渲染成方框，和 CJK 缺失同源）。整条可拖动（无系统标题栏）。
        egui::Panel::top(egui::Id::new("history-top"))
            .exact_size(30.0)
            .frame(
                egui::Frame::NONE
                    .fill(ui.visuals().panel_fill)
                    .inner_margin(egui::Margin::symmetric(10, 0)),
            )
            .show(ui, |ui| {
                let avail = ui.available_width();
                let btn = Rect::from_center_size(
                    Pos2::new(ui.max_rect().right() - 12.0, ui.max_rect().center().y),
                    Vec2::splat(24.0),
                );
                let btn_resp =
                    ui.interact(btn, egui::Id::new("history-close"), egui::Sense::click());
                let hovered = btn_resp.hovered();
                let p = ui.painter();
                p.rect_filled(
                    btn,
                    6.0,
                    if hovered {
                        ui.visuals().widgets.hovered.weak_bg_fill
                    } else {
                        egui::Color32::TRANSPARENT
                    },
                );
                // 手绘 X：两条对角线
                let c = if hovered {
                    ui.visuals().text_color()
                } else {
                    ui.visuals().weak_text_color()
                };
                let (x0, x1) = (
                    btn.center() - Vec2::splat(4.0),
                    btn.center() + Vec2::splat(4.0),
                );
                p.line_segment([x0, x1], egui::Stroke::new(1.6, c));
                p.line_segment(
                    [Pos2::new(x0.x, x1.y), Pos2::new(x1.x, x0.y)],
                    egui::Stroke::new(1.6, c),
                );
                if btn_resp.clicked() {
                    self.close = true;
                }
                // 标题 + 计数 + 体积（左对齐，避开右侧按钮）。体积可见 = 用户知道
                // 该清了，不用自己去翻磁盘
                p.text(
                    Pos2::new(ui.min_rect().left(), ui.max_rect().center().y),
                    egui::Align2::LEFT_CENTER,
                    format!(
                        "历史 · {} 张 · {}",
                        self.items.len(),
                        Self::human_size(self.bytes)
                    ),
                    egui::FontId::proportional(14.0),
                    ui.visuals().text_color(),
                );
                // 「清空」按钮（X 左侧）：首点进入待确认态、二次点才真删；
                // 鼠标移开自动取消，避免误触清光历史
                let clear_w = 52.0;
                let clear = Rect::from_center_size(
                    Pos2::new(btn.left() - 6.0 - clear_w / 2.0, btn.center().y),
                    Vec2::new(clear_w, 22.0),
                );
                let clear_resp =
                    ui.interact(clear, egui::Id::new("history-clear"), egui::Sense::click());
                if !clear_resp.hovered() {
                    self.confirm_clear = false;
                }
                let (label, fg, bg) = if self.confirm_clear {
                    // 待确认态：强调实心底白字（两主题通用）——底色取品牌色深档，
                    // 白字 5.4:1，见 theme::ACCENT_FILL 的同源约定
                    (
                        "确认?",
                        egui::Color32::WHITE,
                        egui::Color32::from_rgb(0xc0, 0x39, 0x2b),
                    )
                } else if clear_resp.hovered() {
                    (
                        "清空",
                        ui.visuals().text_color(),
                        ui.visuals().widgets.hovered.weak_bg_fill,
                    )
                } else {
                    (
                        "清空",
                        ui.visuals().weak_text_color(),
                        egui::Color32::TRANSPARENT,
                    )
                };
                let p = ui.painter();
                p.rect_filled(clear, 6.0, bg);
                p.text(
                    clear.center(),
                    egui::Align2::CENTER_CENTER,
                    label,
                    egui::FontId::proportional(12.0),
                    fg,
                );
                if clear_resp.clicked() {
                    if self.confirm_clear {
                        let n = clear_all();
                        self.confirm_clear = false;
                        self.items.clear();
                        self.thumbs.clear();
                        self.bytes = 0;
                        self.last_mtime = index_mtime();
                        self.toast(&ctx, format!("已清空 {n} 条历史"));
                    } else {
                        self.confirm_clear = true;
                    }
                }
                clear_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                // 其余区域拖动 = 移窗。统一入口只在拖拽判定帧或收到区内新
                // 按下时发一次 StartDrag（逐帧重发会让 WM 交互式移动反复被
                // 重启，窗口停不下来，见 record_ui 同款坑）
                let drag_area = Rect::from_min_size(
                    ui.min_rect().left_top(),
                    // 右侧让出「清空」(52) + 间距(6) + X(28)
                    Vec2::new((avail - 86.0).max(0.0), 30.0),
                );
                let drag_resp = ui.interact(
                    drag_area,
                    egui::Id::new("history-drag"),
                    egui::Sense::drag(),
                );
                crate::drag::start_drag(&ctx, &drag_resp);
                drag_resp.on_hover_cursor(egui::CursorIcon::Grab);
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(ui.visuals().panel_fill)
                    .inner_margin(egui::Margin::symmetric(10, 6)),
            )
            .show(ui, |ui| {
                // 鼠标拖拽滚动：egui 默认 drag 只在触摸屏生效，这里显式开启——
                // 列表只有滚轮滚非常难用。默认源（滚动条+滚轮）或上 DragScroll::Always。
                // auto_shrink(false)：默认 ScrollArea 会收缩到内容宽度，内容行比面板
                // 窄时滚动条就落在面板中间；关掉收缩让它撑满面板，滚动条贴到右缘。
                use egui::containers::scroll_area::ScrollSource;
                egui::ScrollArea::vertical()
                    .auto_shrink(false)
                    .scroll_source(ScrollSource::default() | ScrollSource::DRAG)
                    .on_drag_cursor(egui::CursorIcon::Grabbing)
                    .show(ui, |ui| {
                        // 滚动内容强制占满整行宽度：行内 horizontal 仅按子项宽度布局，
                        // 若不设宽度，内容（从而滚动条）会收缩到最宽一行的宽度。
                        ui.set_width(ui.available_width());
                        // take 出 items：循环体要可变借用 self（thumb 缓存）与读列表，
                        // 二者都用 self 会借用冲突，先取出再放回
                        let mut items = std::mem::take(&mut self.items);
                        if items.is_empty() {
                            ui.centered_and_justified(|ui| {
                                ui.label("暂无历史：保存截图或贴图后会出现在这里");
                            });
                        }
                        let mut remove: Option<String> = None;
                        for item in &items {
                            // 每行一张满宽卡片：左缩略图（固定高）+ 右元数据三行
                            // （类型/时间/分辨率，各自一行，右侧不再挤得满满的）。
                            let thumb = self.thumb(&ctx, item);

                            // 缩略图尺寸：固定高 THUMB_H，宽按图高比缩放；横版图放大到
                            // 占满行内剩余全部宽度，竖版图按高比自然更窄。上限 =
                            // 行宽 - 右栏 - 分隔符，避免把右栏挤出面板。
                            let img_size = thumb.size_vec2();
                            let mut size =
                                Vec2::new(img_size.x * (THUMB_H / img_size.y.max(1.0)), THUMB_H);
                            let max_w = (ui.available_width() - META_W - 8.0).max(48.0);
                            if size.x > max_w {
                                size *= max_w / size.x;
                            }
                            // 右栏宽度随图片实际宽度收敛：不超上限，也不宽过图片
                            // （竖版窄图下文字保持配角，不会占掉半边）。
                            let meta_w = META_W.min(size.x.max(48.0));

                            let mut img_rect = Rect::ZERO;
                            ui.horizontal(|ui| {
                                let img_resp = ui.add(egui::Image::from_texture(
                                    egui::load::SizedTexture::new(&thumb, size),
                                ));
                                img_rect = img_resp.rect;
                                // 右栏 → 类型 / 时间 / 分辨率三行居中
                                ui.allocate_ui_with_layout(
                                    egui::vec2(meta_w, img_rect.height()),
                                    egui::Layout::top_down(egui::Align::LEFT),
                                    |ui| {
                                        ui.vertical_centered(|ui| {
                                            // 录屏且源视频已丢失：标签打叉 + 变灰，
                                            // 让用户点之前就知道这条播不了
                                            let lost = item.kind == Kind::Record
                                                && resolve_source(item).is_none();
                                            let (text, color) = match item.kind {
                                                Kind::Record if lost => {
                                                    ("录屏 ✕", ui.visuals().weak_text_color())
                                                }
                                                Kind::Record => ("录屏", ui.visuals().text_color()),
                                                Kind::Pin => ("贴图", ui.visuals().text_color()),
                                                Kind::Shot => ("截图", ui.visuals().text_color()),
                                            };
                                            ui.label(
                                                egui::RichText::new(text)
                                                    .size(13.0)
                                                    .strong()
                                                    .color(color),
                                            );
                                            ui.add_space(2.0);
                                            ui.label(
                                                egui::RichText::new(fmt_time(item.timestamp))
                                                    .size(11.0)
                                                    .weak(),
                                            );
                                            ui.label(
                                                egui::RichText::new(format!(
                                                    "{}×{}",
                                                    item.width, item.height
                                                ))
                                                .size(10.0)
                                                .weak(),
                                            );
                                        });
                                    },
                                );
                            });

                            // 整行卡片矩形（缩略图左缘到面板右缘）——用于悬停底色 + 强调色框
                            let row_rect = Rect::from_min_size(
                                img_rect.min,
                                Vec2::new(
                                    (ui.max_rect().right() - img_rect.min.x).max(0.0),
                                    img_rect.height(),
                                ),
                            );
                            // 行文字区 hover-only：只负责悬停强调色框，不抢占滚动区拖拽层，
                            // 在文字/空白处按住拖动即滚动列表（缩略图上的点击除外）。
                            let hover = ui
                                .interact(
                                    row_rect,
                                    egui::Id::new(("history-row", &item.filename)),
                                    egui::Sense::hover(),
                                )
                                .hovered();
                            if hover {
                                ui.painter().rect_filled(
                                    row_rect.expand(2.0),
                                    7.0,
                                    egui::Color32::from_rgba_unmultiplied(0xe5, 0x39, 0x35, 18),
                                );
                                // 描边走主题化的品牌色：品牌色本尊在浅色面板上
                                // 只有 3.85:1，细边框看不清（见 theme::accent_line）
                                ui.painter().rect_stroke(
                                    row_rect.expand(2.0),
                                    7.0,
                                    egui::Stroke::new(1.5, crate::theme::accent_line(ui.visuals())),
                                    egui::StrokeKind::Outside,
                                );
                            }

                            // 点击区 = 缩略图（左键复制/播放，右键弹出菜单）。整行用
                            // Sense::click 会抢占滚动区拖拽层，行上就无法拖拽滚动。
                            let click_resp = ui
                                .interact(
                                    img_rect,
                                    egui::Id::new(("history-item", &item.filename)),
                                    egui::Sense::click(),
                                )
                                .on_hover_cursor(egui::CursorIcon::PointingHand);

                            if click_resp.clicked() {
                                // 单击：录屏 = 播放视频；截图/贴图 = 复制
                                match item.kind {
                                    Kind::Record => self.play_item(&ctx, item),
                                    Kind::Shot | Kind::Pin => {
                                        if self.copy_item(&ctx, item) && self.close_after_copy {
                                            self.close = true;
                                        }
                                    }
                                }
                            }
                            // 右键菜单挂在缩略图：贴图 / 打开目录 / 复制链接 / 删除
                            click_resp.context_menu(|ui| {
                                if ui.button("贴图").clicked() {
                                    self.pin_item(item);
                                    ui.close();
                                }
                                if ui.button("打开目录").clicked() {
                                    self.open_item(&ctx, item);
                                    ui.close();
                                }
                                // 上传过的条目可再取链接（M15）
                                if !item.url.is_empty() && ui.button("复制链接").clicked() {
                                    match export::copy_text_to_clipboard(&item.url) {
                                        Ok(()) => self.toast(&ctx, "链接已复制"),
                                        Err(e) => self.toast(&ctx, format!("复制失败: {e}")),
                                    }
                                    ui.close();
                                }
                                if ui.button("删除").clicked() {
                                    remove = Some(item.filename.clone());
                                    ui.close();
                                }
                            });

                            // 行间隔：给强调色悬停框外扩留出空间，不压到相邻行。
                            ui.add_space(ROW_GAP);
                        }
                        if let Some(name) = remove {
                            if let Some(idx) = items.iter().position(|i| i.filename == name) {
                                let item = items.remove(idx);
                                let _ = std::fs::remove_file(file_path(&item));
                                self.thumbs.remove(&name);
                                // 同步索引（与 record_png 同一把跨进程写锁）
                                let _guard = lock_index();
                                let mut index = load_index();
                                index.items.retain(|i| i.filename != name);
                                save_index(&index);
                            }
                        }
                        self.items = items;
                    });
            });

        // toast 钉在窗口底部中央；用顶层 ui.max_rect()（含顶栏），约束只落到本窗
        let panel_rect = ui.max_rect();
        self.show_toast(&ctx, panel_rect);

        // Esc 或点「✕」关闭。关窗前兜底落盘一次几何：最后一次拖动/缩放若
        // 距上个心跳不足 300ms，心跳还没来得及记下就退出了。（定位稳定期
        // 内不存——那 1s 里 outer_rect 可能还是 WM 初值。）
        if self.close || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            if self.placed && self.placed_at.elapsed() >= Duration::from_secs(1) {
                if let Some(outer) = ctx.input(|i| i.viewport().outer_rect) {
                    save_geometry(outer.min, outer.size());
                }
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

/// 路径的简短显示：只取父目录名 + 文件名（面板窄，完整路径会被截断）。
/// 取不到父目录时退化为整个路径。
fn short_dir(p: &std::path::Path) -> String {
    if let (Some(dir), Some(name)) = (p.parent(), p.file_name()) {
        if let Some(dir_name) = dir.file_name() {
            return format!("{}/{}", dir_name.to_string_lossy(), name.to_string_lossy());
        }
    }
    p.display().to_string()
}

/// 条目已记录的源文件（截图/贴图=原保存路径，录屏=实际 GIF/MP4），
/// 只在存在且未失效时返回。
fn resolve_source(item: &Item) -> Option<PathBuf> {
    if item.source.is_empty() {
        return None;
    }
    let p = PathBuf::from(&item.source);
    p.exists().then_some(p)
}

/// unix 秒 → 本地 "MM-DD HH:MM"。
/// 复用 export::local_civil：非 unix 平台也有 civil-from-days 兜底，
/// 不会退化成 "1753900000s" 这样的原始秒数。
fn fmt_time(secs: u64) -> String {
    let (_, mo, d, h, mi, _) = export::local_civil(secs as i64);
    format!("{mo:02}-{d:02} {h:02}:{mi:02}")
}

// ---------------------------------------------------------------- 测试

/// 测试注入的历史目录：guard 存续期间 `history_dir()` 指向独立临时目录。
/// 目录覆盖本身用一把锁、测试串行化用另一把——两者必须分开，否则
/// guard 若持有目录锁，`history_dir()` 里的读取会自我死锁。
#[cfg(test)]
static TEST_DIR: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
#[cfg(test)]
static TEST_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
struct TestDir {
    /// 串行化所有用到目录注入的测试（并行测试会互踩同一个全局槽）
    _serial: std::sync::MutexGuard<'static, ()>,
    dir: PathBuf,
}

#[cfg(test)]
impl TestDir {
    fn new(tag: &str) -> Self {
        // 中毒也要接着用：一个测试 panic 不应级联炸掉所有共用注入槽的测试
        let serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("lscreen-hist-test-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        *TEST_DIR.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir.clone());
        Self {
            _serial: serial,
            dir,
        }
    }
}

#[cfg(test)]
impl Drop for TestDir {
    fn drop(&mut self) {
        *TEST_DIR.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2×2 的可辨识 RGBA（每像素值 = x + y*10 + i）。
    fn rgba_3x2() -> Vec<u8> {
        let mut v = Vec::new();
        for y in 0..2u8 {
            for x in 0..3u8 {
                v.extend_from_slice(&[x * 40, y * 80, 0x11, 0xff]);
            }
        }
        v
    }

    /// 编码好的最小 PNG 字节（供 record_png 直用）。
    fn tiny_png() -> Vec<u8> {
        let mut png = Vec::new();
        image::RgbaImage::from_raw(3, 2, rgba_3x2())
            .unwrap()
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        png
    }

    fn item(filename: &str, timestamp: u64) -> Item {
        Item {
            filename: filename.to_string(),
            timestamp,
            kind: Kind::Shot,
            width: 1,
            height: 1,
            source: String::new(),
            url: String::new(),
        }
    }

    // ---- 记录 / 读取 ----

    #[test]
    fn record_rgba_roundtrip() {
        let _t = TestDir::new("record-rgba");
        record_rgba(&rgba_3x2(), 3, 2, Kind::Shot, None);
        let items = list();
        assert_eq!(items.len(), 1);
        let it = &items[0];
        assert_eq!((it.width, it.height), (3, 2));
        assert_eq!(it.kind, Kind::Shot);
        assert!(it.source.is_empty());
        let copy = file_path(it);
        assert!(copy.starts_with(history_dir()));
        let head = std::fs::read(&copy).unwrap();
        assert_eq!(&head[..8], b"\x89PNG\r\n\x1a\n");
    }

    /// url 回填（M15）：旧索引无 url 字段按空读入；set_url 按副本名、
    /// set_url_by_source 按源路径回填；不匹配的键是无操作。
    #[test]
    fn url_backfill() {
        let _t = TestDir::new("url-backfill");
        // 旧版本写的索引（条目无 url 字段）
        std::fs::write(
            index_path(),
            "[[items]]\nfilename = \"1.png\"\ntimestamp = 1\nkind = \"shot\"\nwidth = 1\nheight = 1\nsource = \"/tmp/a.png\"\n",
        )
        .unwrap();
        assert!(list()[0].url.is_empty());
        // record_png 返回副本名，新条目 url 为空
        let name = record_png(
            &tiny_png(),
            Kind::Shot,
            Some(std::path::Path::new("/tmp/b.png")),
            3,
            2,
            10,
        )
        .unwrap();
        assert_eq!(list().len(), 2);
        // 按副本名回填（只动目标条目；list 按时间戳倒序，新条目在前）
        set_url(&name, "https://cdn/b.png");
        let items = list();
        assert_eq!(items[0].url, "https://cdn/b.png");
        assert_eq!(items[1].url, "");
        // 按源路径回填：同源条目全部命中
        set_url_by_source(std::path::Path::new("/tmp/b.png"), "https://cdn/b2.png");
        assert_eq!(list()[0].url, "https://cdn/b2.png");
        // 不存在的键：无操作不报错
        set_url("nope.png", "https://x");
        set_url_by_source(std::path::Path::new("/tmp/nope"), "https://x");
        assert_eq!(list()[0].url, "https://cdn/b2.png");
    }

    #[test]
    fn record_file_keeps_source() {
        let _t = TestDir::new("record-file");
        let src = _t.dir.join("src.png");
        image::RgbaImage::from_raw(3, 2, rgba_3x2())
            .unwrap()
            .save_with_format(&src, image::ImageFormat::Png)
            .unwrap();
        record_file(&src, Kind::Pin, Some(&src));
        let items = list();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, Kind::Pin);
        assert_eq!(items[0].source, src.display().to_string());
    }

    #[test]
    fn record_png_dedups_same_millis() {
        let _t = TestDir::new("dedup");
        let png = tiny_png();
        // 直接经 record_png（显式 max，不读宿主机配置）连记两条：
        // 核心承诺是「已存在的副本文件绝不被覆盖」
        record_png(&png, Kind::Shot, None, 3, 2, 10);
        let first = list()[0].filename.clone();
        let before = std::fs::read(history_dir().join(&first)).unwrap();
        record_png(&png, Kind::Shot, None, 3, 2, 10);
        // 旧副本仍在且内容未被改动
        assert_eq!(std::fs::read(history_dir().join(&first)).unwrap(), before);
        assert_eq!(list().len(), 2);
    }

    #[test]
    fn list_sorted_newest_first() {
        let _t = TestDir::new("sort");
        let mut index = Index::default();
        for (name, ts) in [("a.png", 30u64), ("b.png", 10), ("c.png", 20)] {
            index.items.push(item(name, ts));
        }
        save_index(&index);
        let names: Vec<String> = list().iter().map(|i| i.filename.clone()).collect();
        assert_eq!(names, ["a.png", "c.png", "b.png"]);
    }

    #[test]
    fn corrupt_index_degrades_to_empty() {
        let _t = TestDir::new("corrupt");
        std::fs::write(index_path(), "not a toml {{{").unwrap();
        assert!(list().is_empty());
    }

    #[test]
    fn index_mtime_appears_after_save() {
        let _t = TestDir::new("mtime");
        assert!(index_mtime().is_none());
        save_index(&Index::default());
        assert!(index_mtime().is_some());
    }

    #[test]
    fn save_index_is_atomic_replace() {
        let _t = TestDir::new("atomic");
        let mut index = Index::default();
        index.items.push(item("x.png", 1));
        save_index(&index);
        // 原子写不留临时残留
        let leftovers = std::fs::read_dir(history_dir())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(leftovers, 0);
        // 写出的内容可完整读回
        let back = load_index();
        assert_eq!(back.items.len(), 1);
        assert_eq!(back.items[0].filename, "x.png");
    }

    // ---- 裁剪 / 清空 / 体积 ----

    #[test]
    fn trim_removes_oldest_and_files() {
        let _t = TestDir::new("trim");
        let dir = history_dir();
        let mut index = Index::default();
        for i in 0..5u64 {
            let name = format!("{i}.png");
            std::fs::write(dir.join(&name), b"x").unwrap();
            index.items.push(item(&name, 100 + i));
        }
        trim(&mut index, 3);
        assert_eq!(index.items.len(), 3);
        // 保留时间戳最新的 3 条，且已按倒序排好
        let ts: Vec<u64> = index.items.iter().map(|i| i.timestamp).collect();
        assert_eq!(ts, [104, 103, 102]);
        // 被裁条目的副本文件连带删除
        assert!(!dir.join("0.png").exists());
        assert!(!dir.join("1.png").exists());
        assert!(dir.join("4.png").exists());
    }

    #[test]
    fn trim_noop_when_within_max() {
        let mut index = Index::default();
        index.items.push(item("a.png", 1));
        trim(&mut index, 10);
        assert_eq!(index.items.len(), 1);
    }

    #[test]
    fn clear_all_removes_registered_files_only() {
        let _t = TestDir::new("clear");
        let png = tiny_png();
        record_png(&png, Kind::Shot, None, 3, 2, 10);
        record_png(&png, Kind::Pin, None, 3, 2, 10);
        let outsider = history_dir().join("keep-me.png");
        std::fs::write(&outsider, b"not registered").unwrap();

        let n = clear_all();
        assert_eq!(n, 2);
        assert!(list().is_empty());
        assert_eq!(total_bytes(), 0);
        // 索引外的文件不删（clear_all 只删登记过的）
        assert!(outsider.exists());
    }

    #[test]
    fn total_bytes_ignores_missing_and_unregistered() {
        let _t = TestDir::new("bytes");
        record_rgba(&rgba_3x2(), 3, 2, Kind::Shot, None);
        std::fs::write(history_dir().join("unregistered.png"), vec![0u8; 777]).unwrap();
        let items = list();
        let expected: u64 = items
            .iter()
            .filter_map(|i| file_path(i).metadata().ok())
            .map(|m| m.len())
            .sum();
        assert!(expected > 0);
        assert_eq!(total_bytes(), expected);
    }

    // ---- 单例锁 / 信号 ----
    // 语义已从「PID 文件 + 存活探测」换成 flock/LockFileEx 句柄锁：
    // 用同一进程内另开的锁句柄（flock 对不同 fd 互相冲突）模拟"另一个
    // 活着的持锁进程"，不再需要真拉子进程。

    #[test]
    fn lock_taken_over_when_no_live_holder() {
        // 锁文件里只有残留内容（无活句柄持有）：任意垃圾 PID 都能接管
        let _t = TestDir::new("lock-stale");
        std::fs::write(lock_path(), format!("{}\n", u32::MAX - 10)).unwrap();
        assert!(acquire_single_instance());
        release_single_instance();
        // 诊断 PID 已更新为本进程。必须在释放后读：Windows 的 LockFileEx 是
        // 强制字节范围锁（锁了全文件），持锁期间别的句柄读同区域会
        // ERROR_LOCK_VIOLATION(33)；unix flock 是建议锁无此限制
        assert_eq!(
            std::fs::read_to_string(lock_path()).unwrap().trim(),
            std::process::id().to_string()
        );
        // 锁文件保留（避免"解锁后删除"的经典 inode 竞态），但可再次接管
        assert!(lock_path().exists());
        assert!(acquire_single_instance());
        release_single_instance();
    }

    #[test]
    fn lock_conflict_leaves_raise_signal() {
        let _t = TestDir::new("lock-conflict");
        // 另一个"进程"持有锁句柄
        let holder = FileLock::try_lock(&lock_path()).unwrap();
        assert!(holder.is_some());
        let holder = holder.unwrap();
        // 第二实例：失败并留下唤起信号
        assert!(!acquire_single_instance());
        assert!(raise_path().exists());
        // 信号被消费一次即失效
        assert!(take_raise_request());
        assert!(!take_raise_request());
        drop(holder); // 持锁者退出：锁自动释放、可被接管
        assert!(acquire_single_instance());
        release_single_instance();
    }

    #[test]
    fn lock_reentry_in_same_process_is_true() {
        // 同进程重复 acquire：全局句柄仍持有，直接返回 true（幂等）
        let _t = TestDir::new("lock-reentry");
        assert!(acquire_single_instance());
        assert!(acquire_single_instance());
        release_single_instance();
        assert!(acquire_single_instance());
        release_single_instance();
    }

    #[test]
    fn release_without_acquire_is_noop() {
        let _t = TestDir::new("lock-noop");
        std::fs::write(lock_path(), "12345\n").unwrap();
        // 未持锁就 release：不动别人的锁内容，也不影响他人接管
        release_single_instance();
        assert!(lock_path().exists());
        assert!(acquire_single_instance());
        release_single_instance();
    }

    #[test]
    fn acquire_clears_stale_signals() {
        // 新面板接锁时清掉残留的 raise/quit：否则刚开面板就会自 Focus / 自关
        let _t = TestDir::new("lock-clear-signals");
        std::fs::write(raise_path(), b"1").unwrap();
        std::fs::write(quit_path(), b"1").unwrap();
        assert!(acquire_single_instance());
        assert!(!raise_path().exists());
        assert!(!quit_path().exists());
        release_single_instance();
    }

    #[test]
    fn quit_signal_consumed_once() {
        let _t = TestDir::new("quit-signal");
        assert!(!take_quit_request());
        assert!(!take_raise_request());
        std::fs::write(quit_path(), b"1").unwrap();
        assert!(take_quit_request());
        assert!(!take_quit_request());
    }

    // ---- 纯函数 ----

    #[test]
    fn human_size_boundaries() {
        assert_eq!(HistoryApp::human_size(0), "1 KB");
        assert_eq!(HistoryApp::human_size(512), "1 KB");
        assert_eq!(HistoryApp::human_size(2048), "2 KB");
        assert_eq!(HistoryApp::human_size(3 * 1024 * 1024), "3.0 MB");
        assert_eq!(HistoryApp::human_size(1024 * 1024), "1.0 MB");
    }

    #[test]
    fn short_dir_variants() {
        assert_eq!(
            short_dir(std::path::Path::new("/home/u/pics/a.png")),
            "pics/a.png"
        );
        // 无父目录名（相对路径）：退化为完整显示
        assert_eq!(short_dir(std::path::Path::new("a.png")), "a.png");
        assert_eq!(short_dir(std::path::Path::new("/a.png")), "/a.png");
    }

    #[test]
    fn resolve_source_requires_existing() {
        let it = item("x.png", 1);
        assert!(resolve_source(&it).is_none()); // 空 source
        let mut it = it;
        it.source = "/definitely/not/here.png".to_string();
        assert!(resolve_source(&it).is_none()); // 不存在
        let _t = TestDir::new("resolve");
        let p = _t.dir.join("exists.png");
        std::fs::write(&p, b"x").unwrap();
        it.source = p.display().to_string();
        assert_eq!(resolve_source(&it), Some(p));
    }

    #[test]
    fn fmt_time_shape() {
        // 本地时区不定，但格式必须是 "MM-DD HH:MM"。三平台统一：unix 走
        // localtime_r，非 unix 落 UTC 兜底，两者都产出同一形状的日期串
        let s = fmt_time(1_753_900_000);
        assert_eq!(s.len(), 11);
        let parts: Vec<&str> = s.split(['-', ' ', ':']).collect();
        assert_eq!(parts.len(), 4);
        assert!(parts
            .iter()
            .all(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_digit())));
        let (mo, d, h, mi): (u32, u32, u32, u32) = (
            parts[0].parse().unwrap(),
            parts[1].parse().unwrap(),
            parts[2].parse().unwrap(),
            parts[3].parse().unwrap(),
        );
        assert!((1..=12).contains(&mo) && (1..=31).contains(&d));
        assert!(h < 24 && mi < 60);
    }

    // ---- 面板几何记忆（位置+大小） ----

    #[test]
    fn geometry_roundtrip() {
        let _t = TestDir::new("geo-roundtrip");
        assert_eq!(load_saved_geometry(), (None, None)); // 无文件
        save_geometry(Pos2::new(123.4, 567.8), Vec2::new(320.0, 500.0));
        let (pos, size) = load_saved_geometry();
        let pos = pos.unwrap();
        let size = size.unwrap();
        assert!((pos.x - 123.4).abs() < 0.1 && (pos.y - 567.8).abs() < 0.1);
        assert!((size.x - 320.0).abs() < 0.1 && (size.y - 500.0).abs() < 0.1);
        // 覆盖写：后一次为准
        save_geometry(Pos2::new(1.0, 2.0), Vec2::new(280.0, 420.0));
        let (pos, size) = load_saved_geometry();
        assert!((pos.unwrap().x - 1.0).abs() < 0.1);
        assert_eq!(size, Some(Vec2::new(280.0, 420.0)));
    }

    #[test]
    fn geometry_legacy_pos_only() {
        // v0.8.1 旧格式 "x,y"：位置可恢复，大小无记忆（回退默认值）
        let _t = TestDir::new("geo-legacy");
        std::fs::write(pos_path(), "-1920.0,-100.0\n").unwrap();
        assert_eq!(
            load_saved_geometry(),
            (Some(Pos2::new(-1920.0, -100.0)), None)
        );
    }

    #[test]
    fn geometry_rejects_garbage() {
        let _t = TestDir::new("geo-garbage");
        for bad in [
            "",
            "abc",
            "1",
            "1,",
            ",2",
            "x,y",
            "1e999,2",
            "-",
            "1,2,x,y",
            "1,2,100,100", // 尺寸小于窗口最小值：大小记忆作废
        ] {
            std::fs::write(pos_path(), bad).unwrap();
            let (pos, size) = load_saved_geometry();
            let ok = pos.is_none() && size.is_none();
            let size_dropped = pos.is_some() && size.is_none();
            assert!(
                ok || size_dropped,
                "应当拒绝或降级: {bad:?} -> ({pos:?}, {size:?})"
            );
        }
    }

    #[test]
    fn clamp_size_bounds() {
        let desktop = Rect::from_min_size(Pos2::ZERO, Vec2::new(1920.0, 1080.0));
        // 超桌面：钳到桌面大小
        let s = clamp_size(Vec2::new(3000.0, 2000.0), Some(desktop));
        assert_eq!(s, Vec2::new(1920.0, 1080.0));
        // 过小：钳到最小窗口尺寸
        let s = clamp_size(Vec2::new(10.0, 10.0), Some(desktop));
        assert_eq!(s, Vec2::new(MIN_W, MIN_H));
        // 正常值不动
        let s = clamp_size(Vec2::new(320.0, 500.0), Some(desktop));
        assert_eq!(s, Vec2::new(320.0, 500.0));
        // 无桌面信息：宽松上限
        let s = clamp_size(Vec2::new(9999.0, 9999.0), None);
        assert_eq!(s.x, 4096.0);
    }

    #[test]
    fn placement_visibility() {
        let desktop = Rect::from_min_size(Pos2::ZERO, Vec2::new(1920.0, 1080.0));
        let size = Vec2::new(280.0, 420.0);
        // 完全在桌面内
        assert!(placement_visible(Pos2::new(100.0, 100.0), size, desktop));
        // 跨屏一半在外：可见（多屏第二块屏只覆盖到一部分坐标系）
        assert!(placement_visible(Pos2::new(1800.0, 900.0), size, desktop));
        // 刚出边缘但在容差内（标题区可抓）
        assert!(placement_visible(
            Pos2::new(1920.0 - 40.0, 500.0),
            size,
            desktop
        ));
        // 完全悬空（拔掉的副屏）：不可见，不恢复
        assert!(!placement_visible(Pos2::new(5000.0, 5000.0), size, desktop));
        assert!(!placement_visible(Pos2::new(-3000.0, 100.0), size, desktop));
    }
}
