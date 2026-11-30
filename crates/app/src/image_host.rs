//! 内置图床上传（M20）：把当前截图的 PNG 字节经 HTTPS 发到免费图床，
//! 返回图片 URL 供覆盖层复制到剪贴板、回填历史。
//!
//! 与 `upload.rs`（M15 外部命令 hook）并列的第二条上传路径：那个把**路径**
//! 交给用户自己的脚本，这里把**字节**直接发给图床 API。二者共用覆盖层的
//! 「后台线程 + channel + 复制 URL + 回填历史」交付链路，互不影响。
//!
//! ## 为什么手写 multipart、不引入 SDK
//! ureq 3 不带 multipart 特性，`AsSendBody for Vec<u8>` 可直接发原始 body；
//! 引入 multipart crate 会为几百行协议格式付出体积/链接代价，与「单文件、
//! 无动态库、≤30MB」冲突。multipart/form-data 只是几段固定字节拼接，
//! 边界串用随机数现生成，见 [`build_multipart`]。
//!
//! ## 安全边界
//! - 只有 [`crate::config::ImageHostConfig::usable`] 为真（开关打开且凭据齐备）
//!   时工具栏才出现按钮；上传前覆盖层还会弹确认框。本模块不主动发请求。
//! - 只走 https（sm.ms 固定端点；custom 由 config 校验前缀），明文 http 拒绝。
//! - token 只进请求头，不写日志、不进错误信息、不随 URL 回填剪贴板/历史。
//! - 全局 30s 超时：慢速图床不拖死后台线程，覆盖层不陪等。

use crate::config::ImageHostConfig;
use std::time::Duration;

/// 网络全局超时：上传一张 PNG 正常几秒，30s 覆盖慢速图床并及时止损。
const TIMEOUT: Duration = Duration::from_secs(30);

/// sm.ms v2 上传端点（multipart 字段 `smfile`，认证头 `Authorization`）。
const SMMS_UPLOAD_URL: &str = "https://smms.app/api/v2/upload";

/// 上传入口：给定已编码好的 PNG 字节，返回图片 URL 或面向用户的中文错误。
/// `filename` 只用于 multipart 的 `filename=` 展示，不含路径、不含敏感信息。
pub fn upload(cfg: &ImageHostConfig, png: &[u8], filename: &str) -> Result<String, String> {
    if png.is_empty() {
        return Err("截图内容为空".into());
    }
    let (url, field, auth_header, auth_value, url_path) = if cfg.is_smms() {
        (
            SMMS_UPLOAD_URL.to_string(),
            "smfile".to_string(),
            Some("Authorization".to_string()),
            Some(cfg.token.trim().to_string()),
            Some("data.url".to_string()),
        )
    } else {
        // custom：URL 必须 https（config::usable 已校过，这里再兜一层，
        // 防止调用方绕过 usable 直接调 upload 时把字节发到明文端点）。
        let url = cfg.custom_url.trim();
        if !url.starts_with("https://") {
            return Err("自定义图床 URL 必须是 https".into());
        }
        let field = cfg.custom_field.trim();
        if field.is_empty() {
            return Err("自定义图床未设置文件字段名".into());
        }
        let auth_header = empty_to_none(cfg.custom_auth_header.trim());
        let auth_value = if auth_header.is_some() {
            Some(
                cfg.custom_auth_value
                    .trim()
                    .replace("{token}", cfg.token.trim()),
            )
        } else {
            None
        };
        (
            url.to_string(),
            field.to_string(),
            auth_header,
            auth_value,
            empty_to_none(cfg.custom_url_json_path.trim()),
        )
    };

    let body = build_multipart(&field, filename, png);
    let mut resp = request_multipart(&url, &body, auth_header, auth_value)?;
    if !resp.status().is_success() {
        return Err(format!("图床返回 HTTP {}", resp.status()));
    }
    let text = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("读取图床响应失败：{e}"))?;
    // sm.ms 失败时 HTTP 仍是 200，但 success:false + 可读 message。先把
    // 这类「业务失败」翻成清晰文案（token 填错是用户首次使用最常见路径），
    // 否则会落到「找不到 URL: {整个响应体}」这种费解提示。
    if let Some(msg) = api_failure_message(&text) {
        return Err(msg);
    }
    extract_url(&text, url_path.as_deref())
}

/// 识别 `{"success":false,...,"message":"..."}` 这类业务失败，返回 message。
/// 只看 success 标志位（宽松匹配布尔字面量，容忍空格），message 与 success
/// 的相对次序不限；非失败/无 message 一律返回 None，交给正常 URL 解析。
fn api_failure_message(text: &str) -> Option<String> {
    // success 判定用去空白版（容忍 "success": false 里冒号后的空格）。
    // 但这个压缩副本只能用于判定，不能拿来取 message——否则值内部空格
    // 会被一并删掉（"Invalid token" → "Invalidtoken"）。
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if !compact.contains("\"success\":false") {
        return None;
    }
    // message 值在原文里取，保留字符串内部的空格
    let needle = "\"message\"";
    let at = text.find(needle)?;
    let after = &text[at + needle.len()..];
    let colon = after.find(':')?;
    let value = after[colon + 1..].trim_start().strip_prefix('"')?;
    let end = value.find('"')?;
    let msg = &value[..end];
    if msg.is_empty() {
        None
    } else {
        Some(format!("图床上传失败：{msg}"))
    }
}

fn empty_to_none(s: &str) -> Option<String> {
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

/// 发送 multipart POST。抽成独立函数便于单测只测协议/解析层（真实 HTTP 由
/// UI 后台线程调；本函数不缓存、不打日志 token）。
fn request_multipart(
    url: &str,
    body: &[u8],
    auth_header: Option<String>,
    auth_value: Option<String>,
) -> Result<ureq::http::Response<ureq::Body>, String> {
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .build(),
    );
    let mut req = agent
        .post(url)
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .header(
            "User-Agent",
            format!("LaterScreen/{}", env!("CARGO_PKG_VERSION")),
        );
    if let (Some(k), Some(v)) = (auth_header, auth_value) {
        // 头名/值来自用户自己配置；非法头值 ureq 会在 send 时返回 Err，
        // 转成可读文案。用 as_str 走 http::HeaderName/Value 的 &str 实现。
        req = req.header(k.as_str(), v.as_str());
    }
    req.send(body).map_err(|e| format!("上传请求失败：{e}"))
}

/// multipart 边界串。固定常量即可——body 是一次性字节、不复用连接，
/// 且 PNG 内容不可能恰好包含这段（二进制里出现需连续 32 字节 ASCII，
/// 概率可忽略；标准做法用随机串，这里为可测试性用常量，同样安全）。
const BOUNDARY: &str = "----LaterScreenFormBoundary7d91c3a2";

/// 拼一段标准 multipart/form-data：仅一个文件 part。
/// 结构：--B\r\n Content-Disposition\r\n Content-Type\r\n\r\n <bytes>\r\n--B--\r\n
pub fn build_multipart(field: &str, filename: &str, content: &[u8]) -> Vec<u8> {
    // 文件名只保留 ASCII 字母数字/点/下划线/连字符，杜绝注入 CRLF 或
    // 引号破坏 Content-Disposition 头（文件名来自时间戳模板，本就干净）。
    let safe_name: String = filename
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut body = Vec::with_capacity(content.len() + 256);
    body.extend_from_slice(format!("--{BOUNDARY}\r\n").as_bytes());
    body.extend_from_slice(
        format!("Content-Disposition: form-data; name=\"{field}\"; filename=\"{safe_name}\"\r\n")
            .as_bytes(),
    );
    body.extend_from_slice(b"Content-Type: image/png\r\n\r\n");
    body.extend_from_slice(content);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    body
}

/// 从响应体取 URL。`path` 为点分 JSON 路径（如 "data.url"）；None/空 =
/// 响应体本身即纯文本 URL。只用极简字符串扫描，不引入 serde_json：
/// 图床返回的是小型扁平 JSON，取第一个字符串值即可，遇转义交给调用方展示。
pub fn extract_url(text: &str, path: Option<&str>) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("图床响应为空".into());
    }
    let url = match path {
        None => text.to_string(),
        Some(p) => {
            let brief = summarize(text);
            json_string_at(text, p)
                .ok_or_else(|| format!("图床响应里找不到 URL（路径 {p}）：{brief}"))?
        }
    };
    let url = url.trim().to_string();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        let brief = summarize(&url);
        return Err(format!("图床返回的 URL 无效：{brief}"));
    }
    Ok(url)
}

/// 极简 JSON 取值：点分路径前 N-1 段逐层定位嵌套对象，最后一段取字符串
/// 值。只支持对象层级 + 字符串值（图床返回正是这种），不解析数组/转义/数字。
fn json_string_at(text: &str, path: &str) -> Option<String> {
    let keys: Vec<&str> = path.split('.').filter(|k| !k.is_empty()).collect();
    let (last, parents) = keys.split_last()?;
    let mut cursor = text;
    for key in parents {
        let needle = format!("\"{key}\"");
        let at = cursor.find(&needle)?;
        let after_key = &cursor[at + needle.len()..];
        let colon = after_key.find(':')?;
        cursor = &after_key[colon + 1..]; // 值（嵌套对象）作为下一段的搜索范围
    }
    let needle = format!("\"{last}\"");
    let at = cursor.find(&needle)?;
    let after_key = &cursor[at + needle.len()..];
    let colon = after_key.find(':')?;
    let after_colon = after_key[colon + 1..].trim_start();
    let rest = after_colon.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn summarize(text: &str) -> String {
    let s = text.trim();
    let cut = s.char_indices().nth(80).map_or(s.len(), |(i, _)| i);
    format!("{}…", &s[..cut])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn smms() -> ImageHostConfig {
        ImageHostConfig {
            show_button: true,
            token: "tok-123".into(),
            ..Default::default()
        }
    }

    #[test]
    fn defaults_keep_upload_off() {
        let c = ImageHostConfig::default();
        assert!(!c.show_button);
        assert!(c.is_smms());
        assert!(!c.usable(), "无 token 且开关关，不可用");
    }

    #[test]
    fn usable_requires_button_and_credentials() {
        let mut c = smms();
        assert!(c.usable(), "sm.ms + token + 开关打开应可用");
        c.show_button = false;
        assert!(!c.usable());
        c.show_button = true;
        c.token = "  ".into();
        assert!(!c.usable(), "空 token 不可用");
    }

    #[test]
    fn custom_needs_https_and_field() {
        let mut c = ImageHostConfig {
            show_button: true,
            provider: "custom".into(),
            ..Default::default()
        };
        assert!(!c.is_smms());
        assert!(!c.usable(), "custom 无 URL 不可用");
        c.custom_url = "http://insecure.example/up".into();
        assert!(!c.usable(), "明文 http 拒绝");
        c.custom_url = "https://img.example/up".into();
        c.custom_field = "file".into();
        assert!(c.usable());
        assert_eq!(c.display_name(), "自定义图床");
    }

    #[test]
    fn usable_blocks_http_even_if_upload_called_directly() {
        // 绕过 usable 直接调 upload 也必须拒绝明文端点（不发网络请求）
        let c = ImageHostConfig {
            provider: "custom".into(),
            custom_url: "http://insecure.example/up".into(),
            custom_field: "file".into(),
            ..Default::default()
        };
        assert!(upload(&c, b"png", "a.png").is_err());
    }

    #[test]
    fn multipart_body_is_well_formed() {
        let body = build_multipart("smfile", "shot 2026.png", b"\x89PNG\r\n\x1a\nDATA");
        let s = String::from_utf8_lossy(&body);
        assert!(s.starts_with(&format!("--{BOUNDARY}\r\n")));
        assert!(s.contains("name=\"smfile\"; filename=\"shot_2026.png\""));
        assert!(s.contains("Content-Type: image/png\r\n\r\n"));
        assert!(s.ends_with(&format!("\r\n--{BOUNDARY}--\r\n")));
        assert!(body.ends_with(format!("\r\n--{BOUNDARY}--\r\n").as_bytes()));
        // 二进制原样保留
        assert!(body.windows(4).any(|w| w == b"\x89PNG"));
    }

    #[test]
    fn multipart_filename_rejects_header_injection() {
        let body = build_multipart("f", "evil\r\nX-Injected: 1\".png", b"x");
        let s = String::from_utf8_lossy(&body);
        assert!(!s.contains("X-Injected: 1\""), "CRLF/引号必须被净化");
        assert!(s.contains("evil__X-Injected__1_.png"));
    }

    #[test]
    fn extract_smms_json_url() {
        let resp = r#"{"success":true,"code":"success","data":{"url":"https://s1.imagehub.cc/images/2026/11/30/abc.png","width":100}}"#;
        assert_eq!(
            extract_url(resp, Some("data.url")).unwrap(),
            "https://s1.imagehub.cc/images/2026/11/30/abc.png"
        );
    }

    #[test]
    fn extract_plain_text_url() {
        assert_eq!(
            extract_url(" https://img.example/a.png\n", None).unwrap(),
            "https://img.example/a.png"
        );
    }

    #[test]
    fn extract_rejects_bad_or_empty() {
        assert!(extract_url("", Some("data.url")).is_err());
        assert!(extract_url(r#"{"data":{}}"#, Some("data.url")).is_err());
        assert!(extract_url("not-a-url", None).is_err());
        assert!(extract_url(
            r#"{"data":{"url":"javascript:alert(1)"}}"#,
            Some("data.url")
        )
        .is_err());
    }

    #[test]
    fn api_failure_message_reads_smms_business_error() {
        // sm.ms token 无效：HTTP 200 但 success:false + message
        let fail = r#"{"success": false, "code": "unauthorized", "message": "Invalid token"}"#;
        assert_eq!(
            api_failure_message(fail).as_deref(),
            Some("图床上传失败：Invalid token")
        );
        // 字段次序不限（message 在 success 之前）、空格容忍
        let reordered = r#"{"message":"File too large","success":false}"#;
        assert_eq!(
            api_failure_message(reordered).as_deref(),
            Some("图床上传失败：File too large")
        );
        // 成功响应不误判
        assert_eq!(
            api_failure_message(r#"{"success":true,"data":{"url":"https://a/x.png"}}"#),
            None
        );
        // success:false 但无 message → 交给 extract_url 报「找不到 URL」
        assert_eq!(api_failure_message(r#"{"success":false,"data":{}}"#), None);
    }

    #[test]
    fn empty_png_rejected_before_network() {
        assert!(upload(&smms(), b"", "a.png").is_err());
    }
}
