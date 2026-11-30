//! 导出：图元合成 → PNG 文件 / 系统剪贴板。

use lscreen_core::render::Renderer;
use lscreen_core::{Element, RectF};
use std::borrow::Cow;
use std::path::{Path, PathBuf};

/// 从整幅 RGBA 中裁剪出 region（图像物理像素坐标）。
///
/// 空选区返回 `None` 而不是整幅图：退化选区静默变成全屏截图会把选区外的
/// 内容泄漏到剪贴板/文件里，必须让调用方显式提示。
pub fn crop_rgba(rgba: &[u8], w: u32, h: u32, region: RectF) -> Option<(Vec<u8>, u32, u32)> {
    let x0 = (region.min.x.round().max(0.0) as u32).min(w);
    let y0 = (region.min.y.round().max(0.0) as u32).min(h);
    let x1 = (region.max.x.round().max(0.0) as u32).max(x0).min(w);
    let y1 = (region.max.y.round().max(0.0) as u32).max(y0).min(h);
    let (cw, ch) = (x1 - x0, y1 - y0);
    if cw == 0 || ch == 0 {
        return None;
    }
    let mut out = Vec::with_capacity((cw as usize) * (ch as usize) * 4);
    for y in y0..y1 {
        let start = ((y as usize) * (w as usize) + x0 as usize) * 4;
        out.extend_from_slice(&rgba[start..start + (cw as usize) * 4]);
    }
    Some((out, cw, ch))
}

/// 合成并裁剪出选区的 RGBA。region 为图像物理像素坐标。
pub fn compose(
    renderer: &Renderer,
    rgba: &[u8],
    w: u32,
    h: u32,
    elements: &[Element],
    region: RectF,
) -> Option<(Vec<u8>, u32, u32)> {
    let full = renderer.render(rgba, w, h, elements);
    crop_rgba(&full, w, h, region)
}

/// 默认保存路径（读取用户配置）：目录来自 config.save_dir（空则 ~/Pictures
/// 存在时/否则家目录），文件名由模板渲染；同秒内多次保存自动追加序号，
/// 不覆盖既有文件。ext 为扩展名（"png" / "gif"）：查重针对最终写入的文件名，
/// 先查 png 再改后缀会让 GIF 路径的防覆盖检查失效。
pub fn default_save_path(ext: &str) -> PathBuf {
    save_path(&crate::config::Config::load(), ext)
}

/// 按配置生成保存路径。
pub fn save_path(cfg: &crate::config::Config, ext: &str) -> PathBuf {
    // 运行时校验模板：配置面板保存时已挡过一道，但手改 config.toml 写入
    // 含 ../ 或分隔符的模板可把产物写到 save_dir 之外——非法回退默认模板
    let template = if crate::config::validate_template(&cfg.filename_template).is_ok() {
        cfg.filename_template.as_str()
    } else {
        crate::config::DEFAULT_TEMPLATE
    };
    let name = crate::config::render_template(template, save_time());
    let dir = cfg.save_dir_override().unwrap_or_else(default_dir);
    let mut path = dir.join(format!("{name}.{ext}"));
    let mut n = 1;
    while path.exists() {
        path = dir.join(format!("{name}_{n}.{ext}"));
        n += 1;
    }
    path
}

/// 默认保存目录：~/Pictures（存在时）或家目录。
pub fn default_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    match &home {
        Some(home) if home.join("Pictures").is_dir() => home.join("Pictures"),
        Some(home) => home.clone(),
        None => PathBuf::from("."),
    }
}

/// 当前本地时间 (年,月,日,时,分,秒)。
fn save_time() -> (i64, u32, u32, u32, u32, u32) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0) as i64;
    local_civil(secs)
}

/// unix 秒 → 本地时间 (年,月,日,时,分,秒)。
/// unix 平台走 libc localtime_r；其余平台退化为 UTC（civil-from-days 算法）。
pub(crate) fn local_civil(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    #[cfg(unix)]
    {
        let t = secs as libc::time_t;
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        if !unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
            return (
                tm.tm_year as i64 + 1900,
                tm.tm_mon as u32 + 1,
                tm.tm_mday as u32,
                tm.tm_hour as u32,
                tm.tm_min as u32,
                tm.tm_sec as u32,
            );
        }
    }
    utc_civil(secs)
}

/// UTC 的 civil-from-days（Howard Hinnant 算法）。
fn utc_civil(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (h, mi, s) = (rem / 3600, rem % 3600 / 60, rem % 60);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32, h as u32, mi as u32, s as u32)
}

/// 把 RGBA 编码成 PNG 字节（不落盘，供图床上传 M20 用）。与 save_png 同
/// 编码路径，只是输出目标从文件换成内存；扩展名/建目录逻辑与此处无关。
pub fn encode_png_bytes(rgba: &[u8], w: u32, h: u32) -> Result<Vec<u8>, String> {
    let img = image::RgbaImage::from_raw(w, h, rgba.to_vec())
        .ok_or_else(|| "invalid image buffer".to_string())?;
    let mut buf = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    Ok(buf)
}

/// 保存 PNG。无扩展名时补 `.png`；其他扩展名直接报错——
/// `image::save` 按扩展名猜格式，RGBA→JPEG 之类的失败信息非常费解。
/// 父目录不存在时自动创建（自定义保存目录首次使用）。
/// 返回实际写入的路径（可能补过扩展名）。
pub fn save_png(rgba: &[u8], w: u32, h: u32, path: &Path) -> Result<PathBuf, String> {
    let (img, out) = prep_png(rgba, w, h, path)?;
    img.save_with_format(&out, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    Ok(out)
}

/// 防覆盖版 `save_png`：create_new（O_EXCL）独占创建，撞名按 `_N` 重试。
/// `save_path` 的 exists() 探测与写入之间是 TOCTOU——托盘 GUI 与 CLI 同秒
/// 并发保存会选中同一路径、后写者覆盖前者；独占创建从内核侧消除该窗口。
/// 显式指定输出路径的调用方仍走 `save_png`（CLI `-o` 覆盖既有文件是惯例）。
pub fn save_png_unique(rgba: &[u8], w: u32, h: u32, path: &Path) -> Result<PathBuf, String> {
    use std::io::Write;
    let (img, out) = prep_png(rgba, w, h, path)?;
    let stem = out
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = out
        .extension()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "png".into());
    let mut candidate = out.clone();
    for n in 1u32.. {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(f) => {
                let mut bw = std::io::BufWriter::new(f);
                img.write_to(&mut bw, image::ImageFormat::Png)
                    .map_err(|e| e.to_string())?;
                bw.flush().map_err(|e| e.to_string())?;
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 10_000 => {
                candidate = out.with_file_name(format!("{stem}_{n}.{ext}"));
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    unreachable!("循环内必经 return 或 Err")
}

/// 公共准备：缓冲校验、扩展名规范化（缺省补 .png、非 png 拒绝）、建目录。
fn prep_png(
    rgba: &[u8],
    w: u32,
    h: u32,
    path: &Path,
) -> Result<(image::RgbaImage, PathBuf), String> {
    let img = image::RgbaImage::from_raw(w, h, rgba.to_vec())
        .ok_or_else(|| "invalid image buffer".to_string())?;
    let mut out = path.to_path_buf();
    if out.extension().is_none() {
        out.set_extension("png");
    }
    if !out
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("png"))
    {
        return Err(format!("仅支持 PNG 输出: {}", out.display()));
    }
    if let Some(dir) = out.parent() {
        if !dir.as_os_str().is_empty() && !dir.is_dir() {
            std::fs::create_dir_all(dir).map_err(|e| format!("创建目录失败: {e}"))?;
        }
    }
    Ok((img, out))
}

/// 用系统默认程序打开文件（录屏点击播放、图片等按默认应用打开）。
/// 尽力而为，失败不报错。与 `open_in_file_manager` 的区别是这里把
/// 文件本身交给默认处理程序（如视频→播放器），而非只打开所在目录。
///
/// Linux 下对录屏产物（gif/mp4）优先用真正的视频播放器：`xdg-open` 把 GIF
/// 按 MIME 交给图像查看器，看到的只有首帧,和缩略图一模一样；先试常见
/// 播放器，失败再退回 xdg-open。
pub fn open_with_default(path: &Path) {
    #[cfg(target_os = "linux")]
    {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if matches!(ext.as_str(), "gif" | "mp4" | "webm" | "mkv") {
            for player in ["mpv", "vlc", "celluloid"] {
                if let Ok(mut c) = std::process::Command::new(player)
                    .arg(path)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                {
                    std::thread::spawn(move || {
                        let _ = c.wait();
                    });
                    return;
                }
            }
            // 常见播放器都没有：退回系统默认（Deepin 对 GIF 仍会开图片查看器，
            // 但至少尽力）
            let _ = std::process::Command::new("xdg-open")
                .arg(path)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
            return;
        }
        // 非视频（图片等）：直接 xdg-open
        let _ = std::process::Command::new("xdg-open")
            .arg(path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
    #[cfg(not(target_os = "linux"))]
    {
        let prog = if cfg!(target_os = "windows") {
            "explorer"
        } else {
            "open"
        };
        let _ = std::process::Command::new(prog)
            .arg(path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
}

/// 在文件管理器中打开文件所在目录（尽力而为，失败不报错）。
/// 平台命令：xdg-open / explorer / open；打开目录而非定位文件——
/// 定位接口三平台不一致（org.freedesktop.FileManager2 等），保持简单。
pub fn open_in_file_manager(dir: &Path) {
    let prog = if cfg!(target_os = "windows") {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(prog)
        .arg(dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// 在文件管理器中定位并选中某个文件（截图历史「打开目录并选中」用）。
/// 三平台命令：Windows `explorer /select`、macOS `open -R`、
/// Linux `org.freedesktop.FileManager1` D-Bus `ShowItems`（失败/无服务时
/// 降级为只开父目录，不定位）。
pub fn open_and_select(path: &Path) {
    if !path.exists() {
        // 文件已不存在：退化为打开父目录（若目录还在）
        if let Some(dir) = path.parent() {
            if dir.is_dir() {
                open_in_file_manager(dir);
            }
        }
        return;
    }
    let abspath = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("explorer")
            .arg(format!("/select,{}", abspath.display()))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open")
            .arg("-R")
            .arg(&abspath)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        // FileManager1 ShowItems 失败（无服务/无实现）时降级为只开父目录
        if !show_items_dbus(&abspath) {
            if let Some(dir) = abspath.parent() {
                if dir.is_dir() {
                    open_in_file_manager(dir);
                }
            }
        }
    }
}

/// Linux：`org.freedesktop.FileManager1` D-Bus `ShowItems` 定位文件。
/// 返回 false 表示未能定位（调用方降级为只开目录）。
#[cfg(all(unix, not(target_os = "macos")))]
fn show_items_dbus(path: &Path) -> bool {
    let Ok(conn) = zbus::blocking::Connection::session() else {
        return false;
    };
    let Ok(proxy) = zbus::blocking::Proxy::new(
        &conn,
        "org.freedesktop.FileManager1",
        "/org/freedesktop/FileManager1",
        "org.freedesktop.FileManager1",
    ) else {
        return false;
    };
    let uri = format!("file://{}", path.display());
    let result: Result<(), zbus::Error> = proxy.call("ShowItems", &(vec![uri], String::new()));
    result.is_ok()
}

/// Linux：发一条桌面通知（`org.freedesktop.Notifications.Notify`）。
///
/// 托盘拉起的 GUI 子进程 stdio 只落 `lscreen-tray.log`，致命错误用户完全
/// 看不到，表现为「按了热键什么都没发生」。这里补一条可见反馈，与 Windows
/// 无控制台时弹 MessageBox 同一语义。通知服务不可用时静默忽略——错误本身
/// 仍留在 stderr/日志里，不影响退出码。
#[cfg(target_os = "linux")]
pub fn notify_error(summary: &str, body: &str) {
    use std::collections::HashMap;
    use zbus::zvariant::Value;
    let Ok(conn) = zbus::blocking::Connection::session() else {
        return;
    };
    let Ok(proxy) = zbus::blocking::Proxy::new(
        &conn,
        "org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
    ) else {
        return;
    };
    let actions: Vec<&str> = Vec::new();
    let hints: HashMap<&str, Value<'_>> = HashMap::new();
    // Notify(s app_name, u replaces_id, s icon, s summary, s body,
    //        as actions, a{sv} hints, i timeout) -> u id
    let _: Result<u32, zbus::Error> = proxy.call(
        "Notify",
        &(
            "lscreen", 0u32, "lscreen", summary, body, actions, hints, 5000i32,
        ),
    );
}

pub fn copy_text_to_clipboard(text: &str) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        clipd_spawn(&format!("txt\n{text}").into_bytes())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut cb = arboard::Clipboard::new().map_err(|e| e.to_string())?;
        cb.set_text(text).map_err(|e| e.to_string())
    }
}

pub fn copy_to_clipboard(rgba: &[u8], w: u32, h: u32) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        let mut payload = format!("img {w} {h}\n").into_bytes();
        payload.extend_from_slice(rgba);
        clipd_spawn(&payload)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut cb = arboard::Clipboard::new().map_err(|e| e.to_string())?;
        cb.set_image(arboard::ImageData {
            width: w as usize,
            height: h as usize,
            bytes: Cow::Borrowed(rgba),
        })
        .map_err(|e| e.to_string())
    }
}

/// X11 剪贴板数据随所有者进程退出而消失。方案：用自身可执行文件拉起一个
/// 分离的守护子进程持有剪贴板（arboard wait()），内容被其他应用覆盖后自动退出。
/// 主进程写完数据立即返回，不必等剪贴板被接管。
#[cfg(target_os = "linux")]
fn clipd_spawn(payload: &[u8]) -> Result<(), String> {
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};

    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut child = Command::new(exe)
        .arg(CLIPD_ARG)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("启动剪贴板守护进程失败: {e}"))?;
    child
        .stdin
        .take()
        .ok_or_else(|| "无法写入守护进程".to_string())?
        .write_all(payload)
        .map_err(|e| e.to_string())?;
    // stdin 已随上面的 take() 作用域结束关闭（EOF），子进程开始处理。
    // 等确认字节：子进程拿到剪贴板前若失败会直接退出 → stdout EOF。
    // 守护线程读、主流程限时等——守护进程万一卡死（如子进程等待异常），
    // GUI 复制按钮不能跟着无限挂起。
    let mut out = child
        .stdout
        .take()
        .ok_or_else(|| "无法读取守护进程确认".to_string())?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut ack = [0u8; 1];
        let r = out
            .read_exact(&mut ack)
            .map(|_| ack[0])
            .map_err(|e| e.to_string());
        let _ = tx.send(r);
    });
    let ack = rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .map_err(|_| "剪贴板守护进程无响应（5s 超时）".to_string())?
        .map_err(|_| "剪贴板守护进程启动失败（连接中断）".to_string())?;
    if ack != CLIPD_ACK {
        let _ = child.wait(); // 已退出，顺手收割
        return Err("剪贴板守护进程启动失败（X 连接不可用？）".into());
    }
    // 守护进程被覆盖退出后需要有人 wait 收割，否则 GUI 长会话中积累僵尸。
    // 用分离线程等它；若本进程先退出，子进程被 init 收养，同样无僵尸。
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// 隐藏子命令名：`lscreen __clipd`
#[cfg(target_os = "linux")]
pub const CLIPD_ARG: &str = "__clipd";
/// 守护进程持有剪贴板前回写的确认字节。
#[cfg(target_os = "linux")]
const CLIPD_ACK: u8 = b'k';

/// 守护进程 stdin 协议：一行头部 + 数据体。
/// `txt\n<utf8>` 或 `img W H\n<raw rgba>`
#[cfg(target_os = "linux")]
enum Payload<'a> {
    Text(String),
    Img { w: usize, h: usize, body: &'a [u8] },
}

/// 守护进程入口：X11 剪贴板数据随所有者进程退出而消失，由本守护进程
/// （arboard wait()）持有 X 侧；Wayland 会话下**同时**写 wl-copy——niri 的
/// XWayland 桥不把 X 剪贴板回传给 Wayland 原生应用（实测 wl-paste 读不到），
/// 只写 X 侧会出现「提示已复制、Wayland 应用粘出旧内容」。两侧各自持有，
/// X11 客户端与 Wayland 客户端都能粘到；任一侧被覆盖即自行退出。
#[cfg(target_os = "linux")]
pub fn clipd_main() -> Result<(), String> {
    use arboard::SetExtLinux;
    use std::io::Read;

    let mut input = Vec::new();
    std::io::stdin()
        .read_to_end(&mut input)
        .map_err(|e| e.to_string())?;
    let nl = input
        .iter()
        .position(|&b| b == b'\n')
        .ok_or_else(|| "缺少协议头".to_string())?;
    let header = String::from_utf8_lossy(&input[..nl]).to_string();
    let body = &input[nl + 1..];

    // 先做完所有可失败的校验，再回执、再进入阻塞持有
    let payload = if header == "txt" {
        Payload::Text(String::from_utf8_lossy(body).to_string())
    } else if let Some(dims) = header.strip_prefix("img ") {
        let mut it = dims.split_whitespace();
        let (w, h): (usize, usize) = match (
            it.next().and_then(|v| v.parse().ok()),
            it.next().and_then(|v| v.parse().ok()),
        ) {
            (Some(w), Some(h)) => (w, h),
            _ => return Err("协议头尺寸无效".into()),
        };
        if body.len() != w * h * 4 {
            return Err("图像数据长度不符".into());
        }
        Payload::Img { w, h, body }
    } else {
        return Err(format!("未知协议头: {header}"));
    };

    // Wayland 侧（外部工具豁免，wl-clipboard 是 Wayland 桌面标配）：
    // wl-copy 自守护（fork 后台），前台进程拿到数据即退出
    let wl_res = if lscreen_capture::is_wayland() {
        Some(wl_copy_write(&payload))
    } else {
        None
    };
    let wl_err = match &wl_res {
        Some(Ok(())) => None,
        Some(Err(e)) => Some(e.clone()),
        None => None,
    };
    if matches!(wl_res, Some(Err(_))) {
        eprintln!("lscreen clipd: wl-copy 失败（Wayland 原生应用可能粘到旧内容）: {wl_err:?}");
    }

    let cb = match arboard::Clipboard::new() {
        Ok(cb) => Some(cb),
        Err(e) => {
            if wl_res.is_some_and(|r| r.is_ok()) {
                // Wayland 侧已成立（纯 Wayland 环境无 X 也是合法状态），
                // 不必因 X 不可用而报错
                return Ok(());
            }
            return Err(format!("wl-copy 不可用且 X 剪贴板连接失败: {e}"));
        }
    };

    // set().wait() 会阻塞到剪贴板被其他应用覆盖，无法在成功后再回写，
    // 因此确认点放在最后一个可失败步骤（X 连接 + 协议校验）之后、阻塞持有之前。
    {
        use std::io::Write;
        let mut out = std::io::stdout();
        out.write_all(&[CLIPD_ACK]).map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
    }

    match (payload, cb) {
        (_, None) => Ok(()), // 仅 Wayland 侧成立，X 侧无内容可持有
        (Payload::Text(text), Some(mut cb)) => {
            cb.set().wait().text(text).map_err(|e| e.to_string())
        }
        (Payload::Img { w, h, body }, Some(mut cb)) => cb
            .set()
            .wait()
            .image(arboard::ImageData {
                width: w,
                height: h,
                bytes: Cow::Borrowed(body),
            })
            .map_err(|e| e.to_string()),
    }
}

/// Wayland 原生侧写入：图像转 PNG 管给 `wl-copy`（文本原样）。
/// wl-copy 拿到完整 stdin 后 fork 到后台持有，前台进程随即退出——
/// wait() 只收割前台进程，被收养的服务进程随覆盖自退，无僵尸。
#[cfg(target_os = "linux")]
fn wl_copy_write(p: &Payload<'_>) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut cmd = Command::new("wl-copy");
    let mut buf: Vec<u8> = Vec::new();
    match p {
        Payload::Text(t) => buf.extend_from_slice(t.as_bytes()),
        Payload::Img { w, h, body } => {
            // wl-copy 按声明的 MIME 分发，图像走 PNG（纯 Rust 编码，已有依赖）
            let img = image::RgbaImage::from_raw(*w as u32, *h as u32, body.to_vec())
                .ok_or("图像尺寸与数据不符")?;
            img.write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
                .map_err(|e| format!("PNG 编码失败: {e}"))?;
            cmd.args(["--type", "image/png"]);
        }
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("启动 wl-copy 失败（需要 wl-clipboard 包）: {e}"))?;
    child
        .stdin
        .take()
        .ok_or_else(|| "无法写 wl-copy stdin".to_string())?
        .write_all(&buf)
        .map_err(|e| e.to_string())?;
    // wl-copy 默认 fork：前台父进程在 fork 后立即退出，wait() 即返回；
    // fork 出的服务进程持有选直到被覆盖，届时随 init 收养自退。
    // 注意 stderr 不能用管道收——服务进程会继承写端导致 EOF 永不到来，
    // wait_with_output 必卡死（ack 都发不出去，GUI 复制按钮直接挂起）。
    let status = child
        .wait()
        .map_err(|e| format!("等待 wl-copy 失败: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("wl-copy 退出失败: {status}"))
    }
}

// ---------------------------------------------------------------- 测试

#[cfg(test)]
mod tests {
    use lscreen_core::{RectF, P2};

    use super::*;

    /// 3×2 可辨识 RGBA：像素 (x,y) 的首通道 = x*40 + y*10。
    fn rgba_3x2() -> Vec<u8> {
        let mut v = Vec::new();
        for y in 0..2u8 {
            for x in 0..3u8 {
                v.extend_from_slice(&[x * 40 + y * 10, 0, 0, 0xff]);
            }
        }
        v
    }

    fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> RectF {
        RectF::from_points(P2::new(x0, y0), P2::new(x1, y1))
    }

    // ---- crop_rgba ----

    #[test]
    fn crop_interior_exact_pixels() {
        let img = rgba_3x2();
        let (out, w, h) = crop_rgba(&img, 3, 2, rect(1.0, 0.0, 3.0, 1.0)).unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(out.len(), 2 * 4);
        // 行 0 的 x=1..3 两个像素，逐字节比对
        assert_eq!(&out, &img[4..12]);
    }

    #[test]
    fn crop_clamps_to_image_bounds() {
        let img = rgba_3x2();
        // 负 origin / 越界 max 一律钳到图像范围，不 panic、不丢整幅
        let (out, w, h) = crop_rgba(&img, 3, 2, rect(-5.0, -5.0, 99.0, 99.0)).unwrap();
        assert_eq!((w, h), (3, 2));
        assert_eq!(out, img);
    }

    #[test]
    fn crop_rounds_fractional_coords() {
        let img = rgba_3x2();
        // 小数坐标按 round 取整：0.4→0、1.5→2
        let (out, w, h) = crop_rgba(&img, 3, 2, rect(0.4, 0.0, 1.5, 2.0)).unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(&out[..4], &img[0..4]);
        assert_eq!(&out[8..12], &img[3 * 4..4 * 4]); // 第二行首像素 = (0,1)
    }

    #[test]
    fn crop_degenerate_is_none() {
        let img = rgba_3x2();
        // 零面积（钳后退化）：绝不静默变成全图
        assert!(crop_rgba(&img, 3, 2, rect(1.0, 1.0, 1.0, 1.0)).is_none());
        // 完全落在图像外：钳成零宽
        assert!(crop_rgba(&img, 3, 2, rect(10.0, 10.0, 20.0, 20.0)).is_none());
        // 负方向的退化
        assert!(crop_rgba(&img, 3, 2, rect(-9.0, -9.0, -1.0, -1.0)).is_none());
    }

    // ---- 时间换算 ----

    #[test]
    fn utc_civil_known_values() {
        assert_eq!(utc_civil(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(utc_civil(86_399), (1970, 1, 1, 23, 59, 59));
        // 闰日：2000-02-29（400 年一遇的世纪闰年）
        assert_eq!(utc_civil(951_782_400), (2000, 2, 29, 0, 0, 0));
        // 2100-01-01：世纪年非闰的边界（2100-02 无 29 日）
        assert_eq!(utc_civil(4_102_444_800), (2100, 1, 1, 0, 0, 0));
        // 负秒（div_euclid/rem_euclid 语义，不容许负余数）
        assert_eq!(utc_civil(-1), (1969, 12, 31, 23, 59, 59));
    }

    #[test]
    fn local_civil_within_day_of_utc() {
        // 本地时与 UTC 偏移最大 ±14h：同一时刻的日期至多差一天
        let (y, m, d, ..) = local_civil(0);
        assert!(
            [(1969, 12, 31), (1970, 1, 1), (1970, 1, 2)].contains(&(y, m, d)),
            "unexpected local date for epoch: {y}-{m}-{d}"
        );
    }

    // ---- save_png / save_path ----

    #[test]
    fn save_png_appends_extension() {
        let dir = std::env::temp_dir().join(format!("lscreen-export-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let img = rgba_3x2();
        let out = save_png(&img, 3, 2, &dir.join("noext")).unwrap();
        assert_eq!(out.extension().unwrap(), "png");
        assert!(out.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_png_rejects_non_png() {
        let dir = std::env::temp_dir().join(format!("lscreen-export-test2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // RGBA→JPEG 的费解报错曾在 M1 review 修过：现在必须明确拒绝
        let err = save_png(&rgba_3x2(), 3, 2, &dir.join("x.jpg")).unwrap_err();
        assert!(err.contains("仅支持 PNG"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_path_never_returns_existing_file() {
        let dir = std::env::temp_dir().join(format!("lscreen-export-test3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = crate::config::Config {
            save_dir: dir.display().to_string(),
            ..Default::default()
        };
        let p1 = save_path(&cfg, "png");
        assert_eq!(p1.parent(), Some(dir.as_path()));
        assert_eq!(p1.extension().unwrap(), "png");
        // 占住 p1：下一次生成（无论同秒加 _1 还是跨秒新时间戳）都不得撞名
        std::fs::write(&p1, b"x").unwrap();
        let p2 = save_path(&cfg, "png");
        assert_ne!(p1, p2);
        assert!(!p2.exists());
        // 防覆盖探测针对最终扩展名（gif 查重不吃 png 的账）
        let g1 = save_path(&cfg, "gif");
        assert_eq!(g1.extension().unwrap(), "gif");
        assert_ne!(g1, p1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_path_falls_back_on_bad_template() {
        // 手改 config 注入路径穿越模板：运行时回退默认模板，产物留在 save_dir 内
        let dir = std::env::temp_dir().join(format!("lscreen-export-test4-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = crate::config::Config {
            save_dir: dir.display().to_string(),
            filename_template: "../../etc/pwned_{YYYY}".into(),
            ..Default::default()
        };
        let p = save_path(&cfg, "png");
        assert_eq!(p.parent(), Some(dir.as_path()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_png_unique_never_overwrites() {
        let dir = std::env::temp_dir().join(format!("lscreen-export-test5-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let img = rgba_3x2();
        // 预占目标名（模拟另一进程在 exists 检查与写入之间抢先落地）
        let first = dir.join("a.png");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&first, b"occupied").unwrap();
        // 独占创建必撞 AlreadyExists → 顺延 _1，且预占内容不被覆盖
        let out = save_png_unique(&img, 3, 2, &first).unwrap();
        assert_eq!(out, dir.join("a_1.png"));
        assert_eq!(std::fs::read(&first).unwrap(), b"occupied");
        assert!(out.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
