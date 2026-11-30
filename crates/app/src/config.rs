//! 配置（M8）：`~/.config/lscreen/config.toml`（Win `%APPDATA%`、
//! mac `~/Library/Application Support`）。
//!
//! 原则：
//! - 零配置可用：无文件时一切走默认值，**不生成文件**；保存动作（配置面板）
//!   才落盘。
//! - 向前兼容：未知字段忽略、缺失字段取默认（serde 默认值，不拒绝未知键）。
//! - 解析失败（文件损坏）不致命：stderr 提示 + 全默认值。

use lscreen_core::{Rgba, Style, Tool};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// 默认文件名模板：`lscreen_20260819_101520.png`
pub const DEFAULT_TEMPLATE: &str = "lscreen_{YYYYMMDD}_{HHMMSS}";

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    Light,
    Dark,
    #[default]
    System,
}

impl ThemeMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Light => "浅色",
            Self::Dark => "夜间",
            Self::System => "自动",
        }
    }
}

/// 上传 hook（M15）：外部命令式上传，缺省不配置 = 无上传能力。
/// command 为 argv 数组（**不经 shell**，杜绝注入），产物路径经 stdin
/// 传给命令、stdout 第一个非空行作为 URL——契约见 app 层 `upload` 模块。
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct UploadConfig {
    /// 如 `["sup", "up"]` 或 `["/home/me/up.sh"]`；空 = 未配置
    pub command: Vec<String>,
}

/// 内置图床上传（M20）：在覆盖层工具栏加「上传到图床」按钮，把当前截图
/// 经 HTTPS 发到用户选定的免费图床，成功后把图片 URL 复制到剪贴板。
///
/// 安全边界（截图常含敏感内容）：
/// - `show_button` 默认 false、且必须配好 token 才显示按钮——零配置时
///   工具栏不出现上传入口，也不会发生任何网络请求；
/// - 每次点击先弹确认框，确认后才把字节发到第三方；
/// - token 只存本地 config.toml，不进日志/不进历史/不随 URL 回填。
///
/// `provider` = "smms" / "custom"（未知值按 custom 处理，见 image_host）。
/// custom 适配器用于对接任意兼容 multipart 的图床：请求 URL、文件字段名、
/// 可选认证头、返回体里取 URL 的 JSON 路径（点分，如 "data.url"）。
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(default)]
pub struct ImageHostConfig {
    /// 工具栏显示「上传到图床」按钮；默认 false（未配置不显示）
    pub show_button: bool,
    /// 图床标识：smms / custom
    pub provider: String,
    /// API Token（sm.ms 为 Authorization 头值；custom 由 auth_header 决定用法）
    pub token: String,
    /// custom：上传端点 URL（必须 https）
    pub custom_url: String,
    /// custom：multipart 文件字段名（默认 "smfile"）
    pub custom_field: String,
    /// custom：认证头名（如 "Authorization"）；空 = 不加认证头
    pub custom_auth_header: String,
    /// custom：认证头值模板，`{token}` 占位符替换为 token（如 "Bearer {token}"）
    pub custom_auth_value: String,
    /// custom：返回 JSON 里图片 URL 的点分路径（如 "data.url"）；
    /// 空 = 直接把响应体当纯文本 URL
    pub custom_url_json_path: String,
}

impl Default for ImageHostConfig {
    fn default() -> Self {
        Self {
            show_button: false,
            provider: "smms".into(),
            token: String::new(),
            custom_url: String::new(),
            custom_field: "smfile".into(),
            custom_auth_header: "Authorization".into(),
            custom_auth_value: "{token}".into(),
            custom_url_json_path: "data.url".into(),
        }
    }
}

impl ImageHostConfig {
    /// 是否具备可用配置：开关打开 + 凭据齐备。sm.ms 要 token；custom 要
    /// https URL + 字段名。不满足时工具栏不显示按钮（避免点了才报错）。
    pub fn usable(&self) -> bool {
        if !self.show_button {
            return false;
        }
        if self.is_smms() {
            !self.token.trim().is_empty()
        } else {
            self.custom_url.trim().starts_with("https://") && !self.custom_field.trim().is_empty()
        }
    }

    /// sm.ms 适配器（provider 缺省/大小写不敏感按 smms 处理）。
    pub fn is_smms(&self) -> bool {
        !self.provider.trim().eq_ignore_ascii_case("custom")
    }

    /// 面向确认弹窗的图床名（不泄露 token）。
    pub fn display_name(&self) -> &str {
        if self.is_smms() {
            "sm.ms"
        } else {
            "自定义图床"
        }
    }
}

/// OCR 引擎偏好（M19）；未知/当前平台不支持的值归一化为自动，
/// 不影响同一配置文件里的其它设置。实际环境变量优先级由 OCR crate 处理。
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(default)]
pub struct OcrConfig {
    #[serde(deserialize_with = "deserialize_ocr_engine")]
    pub engine: String,
}

impl Default for OcrConfig {
    fn default() -> Self {
        Self {
            engine: "auto".into(),
        }
    }
}

/// 仅列出当前平台实现的引擎；不在 UI 线程探测系统进程或加载模型。
pub const OCR_ENGINE_NAMES: &[(&str, &str)] = &[
    ("auto", "自动（已下载的 PP-OCR 优先）"),
    ("ppocr", "PP-OCR（中文 / 英文，本地）"),
    ("ocrs", "ocrs（仅拉丁文字）"),
    #[cfg(target_os = "linux")]
    ("tesseract", "Tesseract（系统安装）"),
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    ("system", "系统 OCR"),
];

pub fn normalize_ocr_engine(value: &str) -> &'static str {
    OCR_ENGINE_NAMES
        .iter()
        .find(|(id, _)| value.trim().eq_ignore_ascii_case(id))
        .map(|(id, _)| *id)
        .unwrap_or("auto")
}

fn deserialize_ocr_engine<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let value = String::deserialize(d)?;
    Ok(normalize_ocr_engine(&value).into())
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct Config {
    /// 图片保存目录；空 = 默认（~/Pictures，不存在则家目录）
    pub save_dir: String,
    /// 文件名模板，支持 {YYYYMMDD} {HHMMSS} {YYYY} {MM} {DD} {HH} {MI} {SS}，
    /// 未知 token 原样保留
    pub filename_template: String,
    /// 配置窗口主题：light / dark / system
    pub theme: ThemeMode,
    /// 默认工具（select/rect/ellipse/arrow/line/curve/marker/text/mosaic/eraser）
    pub default_tool: String,
    /// 默认颜色，#RRGGBB
    pub default_color: String,
    /// 默认线宽 1-12
    pub default_width: f32,
    /// 进入截图时的初始选区：window=最前窗口 / last=上次选区（M13，
    /// 布局变化自动作废回退窗口）/ fullscreen=全屏 / none=无（手动框选）
    pub default_selection: String,
    /// 复制到剪贴板后自动退出
    pub copy_auto_exit: bool,
    /// 保存文件后打开所在目录
    pub open_dir_after_save: bool,
    /// 截图覆盖层工具栏显示「长截图」按钮（点击把当前选区转交滚动截图）
    pub show_scroll_button: bool,
    /// 截图覆盖层工具栏显示二维码按钮组（识别二维码 + 生成二维码）
    pub show_qr_buttons: bool,
    /// 截图历史保留条数（1-50，默认 10）；超限裁最旧
    pub history_max: usize,
    /// 历史面板里点击缩略图复制成功后自动关闭面板
    pub history_close_after_copy: bool,
    /// 录制格式：gif / mp4（CLI --mp4 显式指定时优先于此配置）
    pub record_format: String,
    /// 录屏音频源（M14，仅 MP4 生效）：mic / system / both / off（mac 仅
    /// mic 可用，system/both 自动降级为 mic）；CLI --audio 显式指定时优先
    /// 于此配置。Linux 运行时依赖 arecord/parec + ffmpeg，Win/mac 走系统 API
    pub record_audio: String,
    /// 录制时在鼠标按下处叠加扩散圆环（点击高亮，M14）；Wayland 等无法
    /// 查询全局指针的环境自动静默关闭
    pub record_click_highlight: bool,
    /// 全局热键（托盘模式生效），如 "Ctrl+Alt+A"；留空 = 不注册。
    /// 截图默认 F1（Snipaste 惯例、系统冲突率低——Ctrl+Alt+A 在 Deepin
    /// 等桌面是系统截图键）；裸键仅允许 PrintScreen/F1-F12
    pub hotkey_screenshot: String,
    pub hotkey_delay: String,
    pub hotkey_picker: String,
    pub hotkey_pin: String,
    pub hotkey_record: String,
    pub hotkey_scroll: String,
    pub hotkey_history: String,
    /// 文字识别引擎（M19）：缺省自动，不主动下载 PP-OCR 模型。
    pub ocr: OcrConfig,
    /// 外部上传命令（M15）：缺省空 = 无上传能力，UI 不显示上传入口
    pub upload: UploadConfig,
    /// 内置图床上传（M20）：缺省关闭、无凭据 = UI 不显示、不发网络请求
    pub image_host: ImageHostConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            save_dir: String::new(),
            filename_template: DEFAULT_TEMPLATE.to_string(),
            theme: ThemeMode::default(),
            default_tool: "select".to_string(),
            default_color: crate::theme::ACCENT_HEX.to_string(),
            default_width: 3.0,
            default_selection: "window".to_string(),
            copy_auto_exit: true,
            open_dir_after_save: false,
            show_scroll_button: true,
            show_qr_buttons: true,
            history_max: 10,
            history_close_after_copy: false,
            record_format: "gif".to_string(),
            record_audio: "off".to_string(),
            record_click_highlight: true,
            hotkey_screenshot: "F1".to_string(),
            hotkey_delay: String::new(),
            hotkey_picker: String::new(),
            hotkey_pin: String::new(),
            hotkey_record: String::new(),
            hotkey_scroll: String::new(),
            hotkey_history: String::new(),
            ocr: OcrConfig::default(),
            upload: UploadConfig::default(),
            image_host: ImageHostConfig::default(),
        }
    }
}

impl Config {
    /// 读取配置：无文件 → 静默默认值（零配置原则，不生成文件不告警）；
    /// 损坏 → 默认值并提示（不中断业务）。
    pub fn load() -> Config {
        match Self::load_inner() {
            Ok(cfg) => cfg,
            Err((path, e)) => {
                eprintln!(
                    "lscreen: 配置文件解析失败，使用默认值（{e}）: {}",
                    path.display()
                );
                Config::default()
            }
        }
    }

    /// 热加载专用：解析失败返回 None 而非默认值——托盘轮询到 mtime 变化
    /// 时若文件恰好处于中间态/被手改坏，保留旧配置等下一轮，避免用户
    /// 热键被静默重置成默认 F1。
    pub fn load_ok() -> Option<Config> {
        Self::load_inner().ok()
    }

    fn load_inner() -> Result<Config, (PathBuf, String)> {
        let path = config_path().ok_or_else(|| (PathBuf::from("."), "无法定位配置目录".into()))?;
        // 无配置文件是正常形态，静默走默认值
        if !path.exists() {
            return Ok(Config::default());
        }
        let text = std::fs::read_to_string(&path).map_err(|e| (path.clone(), e.to_string()))?;
        toml::from_str(&text).map_err(|e| (path, e.to_string()))
    }

    /// 保存到配置文件（创建目录）。仅在配置面板点击保存时调用。
    /// 走同目录临时文件 + rename 的原子写：托盘每秒轮询 mtime 热加载，
    /// 直接 truncate 写会让托盘读到半截 TOML 而判"损坏"、整份回退默认值
    /// （与 history::save_index 同一模式；临时文件名带 PID 防多进程互踩）。
    pub fn save(&self) -> Result<(), String> {
        let path = config_path().ok_or_else(|| "无法定位配置目录".to_string())?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("创建配置目录失败: {e}"))?;
        }
        let text = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        let renamed = std::fs::write(&tmp, &text).and_then(|_| std::fs::rename(&tmp, &path));
        if renamed.is_err() {
            let _ = std::fs::remove_file(&tmp);
            std::fs::write(&path, text).map_err(|e| format!("写入配置失败: {e}"))
        } else {
            Ok(())
        }
    }

    /// 配置覆盖的保存目录；空串 = None（用默认目录）
    pub fn save_dir_override(&self) -> Option<PathBuf> {
        let d = self.save_dir.trim();
        if d.is_empty() {
            None
        } else {
            Some(PathBuf::from(d))
        }
    }

    pub fn tool(&self) -> Tool {
        tool_from_name(&self.default_tool).unwrap_or(Tool::Select)
    }

    /// 录制格式是否为 MP4（非法/未知值按 GIF 处理）
    pub fn record_mp4(&self) -> bool {
        self.record_format.trim().eq_ignore_ascii_case("mp4")
    }

    /// 已配置的上传命令（非空且首项非空白才 Some）
    pub fn upload_command(&self) -> Option<&[String]> {
        let cmd = &self.upload.command;
        if cmd.first().is_some_and(|p| !p.trim().is_empty()) {
            Some(cmd)
        } else {
            None
        }
    }

    /// 截图历史保留条数（钳到 1-50；0 或非法值回退默认 10）
    pub fn history_max(&self) -> usize {
        self.history_max.clamp(1, 50)
    }

    pub fn style(&self) -> Style {
        Style {
            color: parse_hex_color(&self.default_color).unwrap_or(Rgba::RED),
            width: default_width_clamp(self.default_width),
            font_size: 12.0 + default_width_clamp(self.default_width) * 4.0,
        }
    }

    pub fn initial_selection(&self) -> InitialSelection {
        match self.default_selection.trim().to_ascii_lowercase().as_str() {
            "fullscreen" => InitialSelection::Fullscreen,
            "none" => InitialSelection::None,
            "last" => InitialSelection::Last,
            _ => InitialSelection::Window,
        }
    }
}

/// 进入截图覆盖层时的初始选区（M9；M13 增 Last）
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InitialSelection {
    /// 最前（活跃）窗口矩形——一步 Enter/双击即可出图
    Window,
    /// 整个屏幕
    Fullscreen,
    /// 不预选，保持纯手动框选（旧行为）
    None,
    /// 上次交付选区（复制/保存/贴图/识别/录屏框选）；布局变了或无记录
    /// 时回退最前窗口（见 selcache）
    Last,
}

/// 配置文件路径。
pub fn config_path() -> Option<PathBuf> {
    Some(config_dir()?.join("config.toml"))
}

/// 平台配置目录：Linux `$XDG_CONFIG_HOME`/`~/.config`、Win `%APPDATA%`、
/// mac `~/Library/Application Support` 下的 `lscreen/`。
pub fn config_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .map(|d| d.join("lscreen"))
            // APPDATA 罕见缺失时退回 %USERPROFILE%\AppData\Roaming
            .or_else(|| home_dir().map(|h| h.join("AppData/Roaming/lscreen")))
    }
    #[cfg(target_os = "macos")]
    {
        home_dir().map(|h| h.join("Library/Application Support/lscreen"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME") {
            let p = PathBuf::from(dir);
            if p.is_absolute() {
                return Some(p.join("lscreen"));
            }
        }
        home_dir().map(|h| h.join(".config/lscreen"))
    }
}

/// 平台缓存目录：Linux `$XDG_CACHE_HOME`/`~/.cache`、Win `%LOCALAPPDATA%`、
/// mac `~/Library/Caches` 下的 `lscreen/`。
///
/// 历史副本（可能几十 MB 的 PNG）属于「可再生的体积数据」，放配置目录不合规：
/// 配置目录常被同步/备份工具整体带走，且用户清理时不敢删。放缓存目录后系统
/// 清理工具能识别，用户也能安全地 `rm -rf ~/.cache/lscreen` 而不丢配置。
pub fn cache_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .map(|d| d.join("lscreen"))
            .or_else(|| home_dir().map(|h| h.join("AppData/Local/lscreen")))
    }
    #[cfg(target_os = "macos")]
    {
        home_dir().map(|h| h.join("Library/Caches/lscreen"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(dir) = std::env::var_os("XDG_CACHE_HOME") {
            let p = PathBuf::from(dir);
            if p.is_absolute() {
                return Some(p.join("lscreen"));
            }
        }
        home_dir().map(|h| h.join(".cache/lscreen"))
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

// ---------------------------------------------------------------- 工具名

pub const TOOL_NAMES: &[(&str, &str)] = &[
    ("select", "选择"),
    ("rect", "矩形"),
    ("ellipse", "椭圆"),
    ("arrow", "箭头"),
    ("line", "直线"),
    ("curve", "画笔"),
    ("marker", "标号"),
    ("text", "文本"),
    ("mosaic", "马赛克"),
    ("eraser", "橡皮"),
];

/// 初始选区选项：(配置值, 面板文案)
pub const SELECTION_NAMES: &[(&str, &str)] = &[
    ("window", "最前窗口"),
    ("last", "上次选区"),
    ("fullscreen", "全屏"),
    ("none", "无"),
];

/// 录制格式选项：(配置值, 面板文案)
pub const RECORD_FORMAT_NAMES: &[(&str, &str)] = &[("gif", "GIF 动图"), ("mp4", "MP4 视频")];

/// 录屏音频源（仅 MP4 生效）的中文名（配置面板下拉，三平台同表：
/// Linux 子进程链 / Win WASAPI / mac CoreAudio 麦克风 + ScreenCaptureKit 系统声）
pub const RECORD_AUDIO_NAMES: &[(&str, &str)] = &[
    ("off", "关"),
    ("mic", "麦克风"),
    ("system", "系统声"),
    ("both", "麦克风+系统声"),
];

pub fn tool_from_name(name: &str) -> Option<Tool> {
    Some(match name.trim().to_ascii_lowercase().as_str() {
        "select" => Tool::Select,
        "rect" | "rectangle" => Tool::Rect,
        "ellipse" | "circle" => Tool::Ellipse,
        "arrow" => Tool::Arrow,
        "line" => Tool::Line,
        "curve" | "pen" | "brush" => Tool::Curve,
        "marker" | "number" => Tool::Marker,
        "text" => Tool::Text,
        "mosaic" | "blur" => Tool::Mosaic,
        "eraser" => Tool::Eraser,
        _ => return None,
    })
}

// ---------------------------------------------------------------- 颜色

pub fn parse_hex_color(s: &str) -> Option<Rgba> {
    let s = s.trim().trim_start_matches('#');
    if s.len() != 6 || !s.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let v = u32::from_str_radix(s, 16).ok()?;
    let (r, g, b) = ((v >> 16) as u8, (v >> 8) as u8, v as u8);
    Some(Rgba([r, g, b, 0xff]))
}

pub fn hex_color(c: Rgba) -> String {
    format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b())
}

pub fn default_width_clamp(w: f32) -> f32 {
    if w.is_finite() {
        w.clamp(1.0, 12.0)
    } else {
        3.0
    }
}

// ---------------------------------------------------------------- 文件名模板

/// 渲染文件名模板。时间参数为 (年,月,日,时,分,秒)。
/// 未知 token 原样保留，方便用户写 `{n}` 之类自定义占位符再手动改。
pub fn render_template(template: &str, t: (i64, u32, u32, u32, u32, u32)) -> String {
    let (y, mo, d, h, mi, s) = t;
    let mut out = template.to_string();
    let pairs: [(&str, String); 8] = [
        ("{YYYYMMDD}", format!("{y:04}{mo:02}{d:02}")),
        ("{HHMMSS}", format!("{h:02}{mi:02}{s:02}")),
        ("{YYYY}", format!("{y:04}")),
        ("{MM}", format!("{mo:02}")),
        ("{DD}", format!("{d:02}")),
        ("{HH}", format!("{h:02}")),
        ("{MI}", format!("{mi:02}")),
        ("{SS}", format!("{s:02}")),
    ];
    for (token, val) in pairs {
        if out.contains(token) {
            out = out.replace(token, &val);
        }
    }
    out
}

/// 校验模板：渲染后不得为空、不得含路径分隔符（防止模板注入路径穿越）。
pub fn validate_template(template: &str) -> Result<(), String> {
    let rendered = render_template(template, (2026, 1, 2, 3, 4, 5));
    if rendered.trim().is_empty() {
        return Err("模板渲染结果为空".into());
    }
    if rendered.contains('/') || rendered.contains('\\') || rendered.contains("..") {
        return Err("文件名不能包含路径分隔符".into());
    }
    Ok(())
}

// ---------------------------------------------------------------- 测试

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(text: &str) -> Config {
        toml::from_str(text).unwrap()
    }

    #[test]
    fn defaults_on_empty() {
        let c = cfg("");
        assert_eq!(c, Config::default());
    }

    #[test]
    fn unknown_fields_ignored() {
        let c = cfg("future_field = 42\nfilename_template = \"shot_{YYYY}\"");
        assert_eq!(c.filename_template, "shot_{YYYY}");
    }

    /// 工具栏可选按钮开关：老配置缺省保持全部显示（零配置不变），
    /// 显式写 false 可分别关掉长截图 / 二维码按钮组。
    #[test]
    fn toolbar_button_toggles_default_on_and_can_be_disabled() {
        assert!(cfg("").show_scroll_button);
        assert!(cfg("").show_qr_buttons);
        let c = cfg("show_scroll_button = false\nshow_qr_buttons = false\n");
        assert!(!c.show_scroll_button);
        assert!(!c.show_qr_buttons);
        // 只关二维码时长截图仍开，互不串扰
        assert!(cfg("show_qr_buttons = false\n").show_scroll_button);
    }

    /// 图床配置（M20）：老配置无 [image_host] 节 → 缺省（按钮关、无 token、
    /// provider=smms），零配置绝不触发网络请求；字段可独立读写。
    #[test]
    fn image_host_defaults_off_for_old_configs() {
        let c = cfg("");
        let d = Config::default().image_host;
        assert_eq!(c.image_host, d);
        assert!(!c.image_host.show_button);
        assert!(!c.image_host.usable());
        assert!(c.image_host.is_smms());
        let c = cfg("[image_host]\nshow_button = true\nprovider = \"custom\"\n\
             token = \"tok\"\ncustom_url = \"https://img.example/up\"\n");
        assert!(c.image_host.show_button);
        assert!(!c.image_host.is_smms());
        assert_eq!(c.image_host.token, "tok");
        assert_eq!(c.image_host.custom_url, "https://img.example/up");
        assert!(
            c.image_host.usable(),
            "custom + https URL + 默认字段名应可用"
        );
    }

    #[test]
    fn roundtrip() {
        let c = Config {
            save_dir: "/tmp/pics".into(),
            default_tool: "arrow".into(),
            record_format: "mp4".into(),
            image_host: ImageHostConfig {
                show_button: true,
                token: "secret".into(),
                provider: "custom".into(),
                custom_url: "https://img.example/up".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let text = toml::to_string_pretty(&c).unwrap();
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(c, back);
    }

    #[test]
    fn ocr_defaults_to_auto_for_old_and_partial_configs() {
        assert_eq!(Config::default().ocr.engine, "auto");
        assert_eq!(cfg("save_dir = \"/tmp\"\n").ocr.engine, "auto");
        assert_eq!(cfg("[ocr]\n").ocr.engine, "auto");
        assert_eq!(cfg("[ocr]\nfuture = true\n").ocr.engine, "auto");
    }

    #[test]
    fn ocr_engines_roundtrip_and_participate_in_config_equality() {
        for (engine, _) in OCR_ENGINE_NAMES {
            let mut original = Config::default();
            original.ocr.engine = engine.to_string();
            let text = toml::to_string_pretty(&original).unwrap();
            assert!(text.contains("[ocr]"));
            assert_eq!(cfg(&text), original);
            assert_eq!(original == Config::default(), *engine == "auto");
        }
    }

    #[test]
    fn ocr_unknown_engine_normalizes_without_resetting_other_settings() {
        for engine in ["", "unknown", "ollama", "paddle"] {
            let c = cfg(&format!("history_max = 23\n[ocr]\nengine = {engine:?}\n"));
            assert_eq!(c.ocr.engine, "auto");
            assert_eq!(c.history_max, 23);
        }
        assert_eq!(cfg("[ocr]\nengine = \" PPocr \"\n").ocr.engine, "ppocr");
    }

    #[test]
    fn ocr_platform_options_and_normalization_agree() {
        for engine in ["auto", "ppocr", "ocrs"] {
            assert!(OCR_ENGINE_NAMES.iter().any(|(id, _)| *id == engine));
            assert_eq!(normalize_ocr_engine(engine), engine);
        }
        assert_eq!(
            OCR_ENGINE_NAMES.iter().any(|(id, _)| *id == "tesseract"),
            cfg!(target_os = "linux")
        );
        assert_eq!(
            OCR_ENGINE_NAMES.iter().any(|(id, _)| *id == "system"),
            cfg!(any(target_os = "windows", target_os = "macos"))
        );
        #[cfg(target_os = "linux")]
        assert_eq!(cfg("[ocr]\nengine = \"system\"\n").ocr.engine, "auto");
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        assert_eq!(cfg("[ocr]\nengine = \"tesseract\"\n").ocr.engine, "auto");
    }

    #[test]
    fn record_format_selection() {
        // 默认 gif；mp4 大小写不敏感；非法值按 gif
        assert!(!Config::default().record_mp4());
        assert!(Config {
            record_format: "mp4".into(),
            ..Default::default()
        }
        .record_mp4());
        assert!(Config {
            record_format: " MP4 ".into(),
            ..Default::default()
        }
        .record_mp4());
        assert!(!Config {
            record_format: "webm".into(),
            ..Default::default()
        }
        .record_mp4());
        // 旧配置文件无此字段 → 默认值（serde default）
        let back: Config = toml::from_str("save_dir = \"/tmp\"").unwrap();
        assert_eq!(back.record_format, "gif");
        // 点击高亮默认开；显式关闭可持久化
        assert!(back.record_click_highlight);
        let back: Config = toml::from_str("record_click_highlight = false").unwrap();
        assert!(!back.record_click_highlight);
        // 音频源默认 off（不录）；旧配置无此字段也是 off
        assert_eq!(Config::default().record_audio, "off");
        assert_eq!(back.record_audio, "off");
        let back: Config = toml::from_str("record_audio = \"system\"").unwrap();
        assert_eq!(back.record_audio, "system");
    }

    #[test]
    fn upload_section_parsing() {
        // 默认无上传能力
        assert!(Config::default().upload_command().is_none());
        // 旧配置（无 [upload] 节）→ 缺省
        let back: Config = toml::from_str("save_dir = \"/tmp\"").unwrap();
        assert!(back.upload_command().is_none());
        // argv 数组形式；首个空串/空白视同未配置
        let c = cfg("[upload]\ncommand = [\"sup\", \"up\"]\n");
        assert_eq!(
            c.upload_command(),
            Some(&["sup".to_string(), "up".to_string()][..])
        );
        let c = cfg("[upload]\ncommand = [\" \"]\n");
        assert!(c.upload_command().is_none());
        // 空数组 = 未配置
        let c = cfg("[upload]\ncommand = []\n");
        assert!(c.upload_command().is_none());
        // 节内未知字段忽略（向前兼容）
        let c = cfg("[upload]\ncommand = [\"x\"]\nfuture = 1\n");
        assert!(c.upload_command().is_some());
        // 往返持久化
        let c = Config {
            upload: UploadConfig {
                command: vec!["/opt/up.sh".into()],
            },
            ..Default::default()
        };
        let text = toml::to_string_pretty(&c).unwrap();
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back, c);
    }

    #[test]
    fn template_tokens() {
        let t = (2026, 8, 19, 10, 15, 20);
        assert_eq!(
            render_template(DEFAULT_TEMPLATE, t),
            "lscreen_20260819_101520"
        );
        assert_eq!(
            render_template("{YYYY}-{MM}-{DD} {HH}:{MI}:{SS}", t),
            "2026-08-19 10:15:20"
        );
        // 未知 token 原样保留
        assert_eq!(render_template("a{XX}b", t), "a{XX}b");
    }

    #[test]
    fn template_validation() {
        assert!(validate_template(DEFAULT_TEMPLATE).is_ok());
        assert!(validate_template("{YYYY}").is_ok());
        assert!(validate_template("").is_err());
        assert!(validate_template("../etc/{YYYY}").is_err());
        assert!(validate_template("a/b").is_err());
    }

    #[test]
    fn tools_and_colors() {
        assert_eq!(tool_from_name("Rect"), Some(Tool::Rect));
        assert_eq!(tool_from_name(" select "), Some(Tool::Select));
        assert_eq!(tool_from_name("nope"), None);
        assert!(parse_hex_color("#12345").is_none());
        assert!(parse_hex_color("red").is_none());
        // 默认标注色与 theme::ACCENT / 覆盖层选区同源（v0.14 由品牌红迁移到
        // 品牌蓝）：三者不同步就会出现「UI 是蓝的、画出来是红的」
        assert_eq!(Config::default().default_color, crate::theme::ACCENT_HEX);
    }

    #[test]
    fn initial_selection_parsing() {
        let c = Config::default();
        assert_eq!(c.initial_selection(), InitialSelection::Window);
        let c = cfg("default_selection = \"fullscreen\"\n");
        assert_eq!(c.initial_selection(), InitialSelection::Fullscreen);
        let c = cfg("default_selection = \"none\"\n");
        assert_eq!(c.initial_selection(), InitialSelection::None);
        let c = cfg("default_selection = \"last\"\n");
        assert_eq!(c.initial_selection(), InitialSelection::Last);
        // 未知值回退默认（最前窗口）
        let c = cfg("default_selection = \"bogus\"\n");
        assert_eq!(c.initial_selection(), InitialSelection::Window);
        // 配置文件缺字段（旧版本写入）→ serde 默认值
        let c = cfg("default_color = \"#ffffff\"\n");
        assert_eq!(c.default_selection, "window");
    }

    #[test]
    fn theme_defaults_and_labels() {
        assert_eq!(Config::default().theme, ThemeMode::System);
        assert_eq!(ThemeMode::Light.label(), "浅色");
        assert_eq!(ThemeMode::Dark.label(), "夜间");
        assert_eq!(ThemeMode::System.label(), "自动");
        assert_eq!(cfg("theme = \"dark\"\n").theme, ThemeMode::Dark);
    }

    #[test]
    fn old_config_gets_system_theme() {
        assert_eq!(
            cfg("default_color = \"#ffffff\"\n").theme,
            ThemeMode::System
        );
    }

    #[test]
    fn style_from_config() {
        let c = Config {
            default_width: 99.0, // 越界钳回 12
            default_color: "#00ff00".into(),
            ..Default::default()
        };
        let s = c.style();
        assert_eq!(s.width, 12.0);
        assert_eq!(s.color, Rgba([0x00, 0xff, 0x00, 0xff]));
        assert_eq!(s.font_size, 12.0 + 12.0 * 4.0);
    }
}
